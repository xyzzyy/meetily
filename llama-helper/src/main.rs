use std::io::{self, BufRead, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use encoding_rs;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::gguf::GgufContext;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{AddBos, LlamaModel};
use serde::{Deserialize, Serialize};

/// Shortest answer worth returning when the context fills up before the model finishes.
const MIN_PARTIAL_TOKENS: i32 = 256;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    Generate {
        prompt: String,
        max_tokens: i32,
        context_size: u32,
        model_path: PathBuf,
        #[serde(flatten)]
        sampling: SamplingConfig,
        stop_tokens: Vec<String>,
    },
    Ping,
    Shutdown,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Response { text: String, error: Option<String> },
    Pong,
    Goodbye,
    Error { message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
struct SamplingConfig {
    temperature: f32,
    top_k: i32,
    top_p: f32,
    presence_penalty: f32,
    frequency_penalty: f32,
    repeat_penalty: f32,
    penalty_last_n: i32,
}

impl SamplingConfig {
    fn uses_penalties(&self) -> bool {
        self.penalty_last_n > 0
            && (self.presence_penalty > 0.0
                || self.frequency_penalty > 0.0
                || (self.repeat_penalty - 1.0).abs() > f32::EPSILON)
    }
}

/// Detect available VRAM in GB
fn detect_vram_gb() -> f32 {
    #[cfg(feature = "metal")]
    {
        if let Some(vram) = detect_metal_vram() {
            eprintln!("Metal VRAM detected: {:.2} GB", vram);
            return vram;
        }
    }

    #[cfg(feature = "cuda")]
    {
        if let Some(vram) = detect_cuda_vram() {
            eprintln!("CUDA VRAM detected: {:.2} GB", vram);
            return vram;
        }
    }

    // TODO: Vulkan VRAM detection

    eprintln!("VRAM detection not available, using conservative estimate");
    4.0 // Conservative fallback
}

#[cfg(feature = "metal")]
fn detect_metal_vram() -> Option<f32> {
    if let Ok(output) = std::process::Command::new("sysctl")
        .arg("hw.memsize")
        .output()
    {
        if let Ok(stdout) = String::from_utf8(output.stdout) {
            if let Some(bytes_str) = stdout.split(':').nth(1) {
                if let Ok(bytes) = bytes_str.trim().parse::<u64>() {
                    let gb = bytes as f32 / (1024.0 * 1024.0 * 1024.0);
                    // Assume GPU can use ~60% of system memory on Apple Silicon
                    return Some(gb * 0.6);
                }
            }
        }
    }
    None
}

#[cfg(feature = "cuda")]
fn detect_cuda_vram() -> Option<f32> {
    if let Ok(output) = std::process::Command::new("nvidia-smi")
        .args(&["--query-gpu=memory.free", "--format=csv,noheader,nounits"])
        .output()
    {
        if let Ok(stdout) = String::from_utf8(output.stdout) {
            return parse_free_vram_gb(&stdout);
        }
    }
    None
}

/// Add up the free memory (MiB) that nvidia-smi prints on one line per GPU.
/// llama.cpp splits the offloaded layers across all GPUs by default.
#[cfg(any(feature = "cuda", test))]
fn parse_free_vram_gb(stdout: &str) -> Option<f32> {
    let free_mib: Vec<f32> = stdout
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect();
    if free_mib.is_empty() {
        return None;
    }
    Some(free_mib.iter().sum::<f32>() / 1024.0)
}

/// Calculate safe GPU layer count based on VRAM, model file size, and context size
fn calculate_gpu_layers(
    file_size_gb: f32,
    model_layers: u32,
    vram_gb: f32,
    context_size: u32,
) -> u32 {
    // Heuristic: Estimate KV cache size
    // 7B models (approx > 2.5GB) usually have 4096 hidden dim -> ~256MB per 1k context
    // 1B models (approx < 2.5GB) usually have 2048 hidden dim -> ~128MB per 1k context
    let kv_per_1k_gb = if file_size_gb > 2.5 { 0.25 } else { 0.12 };
    let total_kv_gb = (context_size as f32 / 1000.0) * kv_per_1k_gb;

    // Safety buffer (500MB) for OS/Display
    let safe_vram = vram_gb - 0.5;
    if safe_vram <= 0.0 {
        return 0;
    }

    let gb_per_layer = (file_size_gb + total_kv_gb) / model_layers as f32;
    let safe_layers = (safe_vram / gb_per_layer).floor() as u32;
    safe_layers.min(model_layers)
}

/// Read how many layers llama.cpp can offload: the repeating blocks plus the output layer.
fn read_offloadable_layers(model_path: &Path) -> Option<u32> {
    let gguf = GgufContext::from_file(model_path)?;
    let architecture_key = gguf.find_key("general.architecture");
    if architecture_key < 0 {
        return None;
    }
    let block_count_key =
        gguf.find_key(&format!("{}.block_count", gguf.val_str(architecture_key)?));
    if block_count_key < 0 {
        return None;
    }
    Some(gguf.val_u32(block_count_key) + 1)
}

fn get_default_gpu_layers(model_path: &Path, context_size: u32) -> u32 {
    let file_size_gb = std::fs::metadata(model_path)
        .map(|m| m.len() as f32 / 1024.0 / 1024.0 / 1024.0)
        .unwrap_or(0.0);
    if file_size_gb == 0.0 {
        eprintln!("⚠️ Could not determine model file size, using CPU only");
        return 0;
    }

    // Without readable metadata, estimate total layers based on file size:
    // 7B models (Q4) are ~4.1GB and have ~32-35 layers
    // 1B models (Q4) are ~1.1GB and have ~20-28 layers
    let model_layers = read_offloadable_layers(model_path)
        .unwrap_or(if file_size_gb > 2.5 { 33 } else { 28 });

    let vram_gb = detect_vram_gb();
    let layers = calculate_gpu_layers(file_size_gb, model_layers, vram_gb, context_size);
    eprintln!(
        "Offloading {}/{} layers to GPU (model {:.2} GB, context {}, VRAM {:.2} GB)",
        layers, model_layers, file_size_gb, context_size, vram_gb
    );
    layers
}

struct ModelState {
    backend: LlamaBackend,
    model: Option<LlamaModel>,
    model_path: Option<PathBuf>,
    context_size: u32,
}

impl ModelState {
    fn new() -> Result<Self> {
        let backend = LlamaBackend::init().context("Failed to init LlamaBackend")?;
        Ok(Self {
            backend,
            model: None,
            model_path: None,
            context_size: 2048,
        })
    }

    fn load_model_if_needed(&mut self, model_path: PathBuf, context_size: u32) -> Result<()> {
        if let Some(ref loaded_path) = self.model_path {
            if loaded_path == &model_path && self.context_size == context_size {
                eprintln!("✓ Model already loaded");
                return Ok(());
            }
        }

        eprintln!("📥 Loading model: {}", model_path.display());

        let gpu_layers = get_default_gpu_layers(&model_path, context_size);

        let model_params = LlamaModelParams::default().with_n_gpu_layers(gpu_layers);
        let model_params = pin!(model_params);

        let model = LlamaModel::load_from_file(&self.backend, model_path.clone(), &model_params)
            .with_context(|| format!("unable to load model at {:?}", model_path))?;

        self.model = Some(model);
        self.model_path = Some(model_path);
        self.context_size = context_size;

        eprintln!("✅ Model loaded successfully");
        Ok(())
    }

    fn generate(
        &mut self,
        prompt: String,
        max_tokens: i32,
        sampling: SamplingConfig,
        stop_tokens: Vec<String>,
    ) -> Result<String> {
        let start_time = Instant::now();
        let model = self.model.as_ref().context("Model not loaded")?;

        // Calculate thread count (conservative default: max(1, (Cores / 2) + 2))
        // This ensures the UI thread is never starved
        let threads: i32 = std::thread::available_parallelism()
            .map(|n| {
                let cores = n.get() as i32;
                ((cores / 2) + 2).max(1)
            })
            .unwrap_or(2);

        let ctx_params = LlamaContextParams::default()
            .with_n_ctx(Some(
                NonZeroU32::new(self.context_size).context("Invalid ctx size")?,
            ))
            .with_n_batch(self.context_size)
            .with_n_threads(threads)
            .with_n_threads_batch(threads);

        let mut ctx = model
            .new_context(&self.backend, ctx_params)
            .context("unable to create the llama_context")?;

        let tokens_list = model
            .str_to_token(&prompt, AddBos::Always)
            .with_context(|| "failed to tokenize prompt")?;

        // Use context size for batch capacity to handle long prompts
        let batch_size = self.context_size as usize;
        if tokens_list.len() >= batch_size {
            bail!(
                "The prompt has {} tokens, but the model context holds only {}",
                tokens_list.len(),
                batch_size
            );
        }
        let mut batch = LlamaBatch::new(batch_size, 1);

        let last_index: i32 = (tokens_list.len() - 1) as i32;
        for (i, token) in (0_i32..).zip(tokens_list.into_iter()) {
            let is_last = i == last_index;
            batch
                .add(token, i, &[0], is_last)
                .context("Failed to add token to batch")?;
        }

        ctx.decode(&mut batch).context("llama_decode() failed")?;

        let n_prompt_tokens = batch.n_tokens();
        let mut n_cur = n_prompt_tokens;
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let mut output = String::new();

        use llama_cpp_2::sampling::LlamaSampler;

        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u32;
        let mut samplers = Vec::new();
        if sampling.uses_penalties() {
            samplers.push(LlamaSampler::penalties(
                sampling.penalty_last_n,
                sampling.repeat_penalty,
                sampling.frequency_penalty,
                sampling.presence_penalty,
            ));
        }
        if sampling.temperature <= 0.0 {
            samplers.push(LlamaSampler::greedy());
        } else {
            samplers.extend([
                LlamaSampler::top_k(sampling.top_k),
                LlamaSampler::top_p(sampling.top_p, 1),
                LlamaSampler::temp(sampling.temperature),
                LlamaSampler::dist(seed),
            ]);
        }
        let mut sampler = LlamaSampler::chain_simple(samplers);

        loop {
            if (n_cur - n_prompt_tokens) >= max_tokens {
                eprintln!("✓ Reached max_tokens limit");
                break;
            }

            // sample() also accepts the token, so the penalties already count it.
            let token = sampler.sample(&ctx, batch.n_tokens() - 1);

            if model.is_eog_token(token) {
                break;
            }

            let output_bytes = match model.token_to_piece_bytes(token, 32, true, None) {
                Err(llama_cpp_2::TokenToStringError::InsufficientBufferSpace(size)) => {
                    let required_size: usize = size
                        .checked_neg()
                        .context("Invalid token piece buffer size")?
                        .try_into()
                        .context("Invalid token piece buffer size")?;
                    model.token_to_piece_bytes(token, required_size, true, None)
                }
                result => result,
            }
            .context("Failed to convert token to bytes")?;

            let mut token_text = String::with_capacity(32);
            let _ = decoder.decode_to_string(&output_bytes, &mut token_text, false);
            output.push_str(&token_text);

            // Check for model-specific stop tokens
            let mut should_stop = false;
            for stop_token in &stop_tokens {
                if output.contains(stop_token) {
                    output = output.replace(stop_token, "").trim_end().to_string();
                    should_stop = true;
                    break;
                }
            }
            if should_stop {
                break;
            }

            if n_cur >= self.context_size as i32 {
                let generated = n_cur - n_prompt_tokens;
                ensure!(
                    generated >= MIN_PARTIAL_TOKENS,
                    "The prompt leaves too little room in the model context for an answer"
                );
                eprintln!("⚠️ Context is full, returning the text generated so far");
                break;
            }

            batch.clear();
            batch
                .add(token, n_cur, &[0], true)
                .context("Failed to add generated token to batch")?;
            n_cur += 1;
            ctx.decode(&mut batch).context("failed to eval")?;
        }

        eprintln!(
            "Generated {} tokens from a {}-token prompt in {:.2}s",
            n_cur - n_prompt_tokens,
            n_prompt_tokens,
            start_time.elapsed().as_secs_f64()
        );
        Ok(output)
    }
}

fn send_response(response: &Response) -> Result<()> {
    let json = serde_json::to_string(response)?;
    println!("{}", json);
    io::stdout().flush()?;
    Ok(())
}

fn main() -> Result<()> {
    eprintln!("🦙 llama-helper starting");

    let mut state = ModelState::new()?;

    let stdin = io::stdin();
    let mut stdin_lock = stdin.lock();
    let mut buffer = String::new();

    loop {
        buffer.clear();
        match stdin_lock.read_line(&mut buffer) {
            Ok(0) => {
                eprintln!("📪 EOF received, shutting down");
                break;
            }
            Ok(_) => {
                let line = buffer.trim();
                if line.is_empty() {
                    continue;
                }

                match serde_json::from_str::<Request>(line) {
                    Ok(Request::Generate {
                        prompt,
                        max_tokens,
                        context_size,
                        model_path,
                        sampling,
                        stop_tokens,
                    }) => {
                        if let Err(e) = state.load_model_if_needed(model_path, context_size) {
                            send_response(&Response::Response {
                                text: String::new(),
                                error: Some(format!("Failed to load model: {}", e)),
                            })?;
                            continue;
                        }

                        match state.generate(prompt, max_tokens, sampling, stop_tokens) {
                            Ok(text) => {
                                send_response(&Response::Response { text, error: None })?;
                            }
                            Err(e) => {
                                send_response(&Response::Response {
                                    text: String::new(),
                                    error: Some(format!("Generation failed: {}", e)),
                                })?;
                            }
                        }
                    }
                    Ok(Request::Ping) => {
                        send_response(&Response::Pong)?;
                    }
                    Ok(Request::Shutdown) => {
                        eprintln!("🛑 Shutdown requested");
                        send_response(&Response::Goodbye)?;
                        break;
                    }
                    Err(e) => {
                        eprintln!("❌ Failed to parse request: {}", e);
                        send_response(&Response::Error {
                            message: format!("Invalid request: {}", e),
                        })?;
                    }
                }
            }
            Err(e) => {
                eprintln!("❌ Error reading stdin: {}", e);
                break;
            }
        }
    }

    eprintln!("👋 llama-helper exiting");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_request_deserializes_qwen_penalties() {
        let json = r#"{"type":"generate","prompt":"summarize","max_tokens":4096,"context_size":32768,"model_path":"/models/qwen.gguf","temperature":0.5,"top_k":20,"top_p":0.8,"presence_penalty":0.3,"frequency_penalty":0.0,"repeat_penalty":1.05,"penalty_last_n":256,"stop_tokens":["<|im_end|>"]}"#;
        let Request::Generate { sampling, .. } = serde_json::from_str(json).unwrap() else {
            panic!("expected generate request");
        };

        assert_eq!(
            sampling,
            SamplingConfig {
                temperature: 0.5,
                top_k: 20,
                top_p: 0.8,
                presence_penalty: 0.3,
                frequency_penalty: 0.0,
                repeat_penalty: 1.05,
                penalty_last_n: 256,
            }
        );
        assert!(sampling.uses_penalties());
    }

    #[test]
    fn free_vram_is_summed_across_gpus() {
        assert_eq!(parse_free_vram_gb("8192\n"), Some(8.0));
        assert_eq!(parse_free_vram_gb("8192\r\n4096\r\n"), Some(12.0));
        assert_eq!(parse_free_vram_gb("[N/A]\n4096\n"), Some(4.0));
        assert_eq!(parse_free_vram_gb("no devices\n"), None);
    }

    #[test]
    fn gpu_layers_cover_the_whole_model_only_when_it_fits() {
        // Gemma 3 4B: 2.32 GB file, 34 blocks plus the output layer.
        assert_eq!(calculate_gpu_layers(2.32, 35, 24.0, 32768), 35);
        let partial = calculate_gpu_layers(2.32, 35, 4.0, 32768);
        assert!(partial > 0 && partial < 35);
        assert_eq!(calculate_gpu_layers(2.32, 35, 0.5, 32768), 0);
    }
}
