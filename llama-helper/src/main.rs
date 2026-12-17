use std::io::{self, BufRead, Write};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use encoding_rs;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{AddBos, LlamaModel};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    Generate(GenerateRequest),
    Ping,
    Shutdown,
}

#[derive(Debug, Deserialize)]
struct GenerateRequest {
    prompt: String,
    max_tokens: Option<i32>,
    context_size: Option<u32>,
    model_path: Option<String>,
    temperature: Option<f32>,
    top_k: Option<i32>,
    top_p: Option<f32>,
    presence_penalty: Option<f32>,
    frequency_penalty: Option<f32>,
    repeat_penalty: Option<f32>,
    penalty_last_n: Option<i32>,
    stop_tokens: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Response { text: String, error: Option<String> },
    Pong,
    Goodbye,
    Error { message: String },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SamplingConfig {
    temperature: f32,
    top_k: i32,
    top_p: f32,
    presence_penalty: f32,
    frequency_penalty: f32,
    repeat_penalty: f32,
    penalty_last_n: i32,
}

impl GenerateRequest {
    fn sampling(&self) -> SamplingConfig {
        let nonnegative = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        SamplingConfig {
            temperature: nonnegative(self.temperature.unwrap_or(1.0)),
            top_k: self.top_k.unwrap_or(64).max(1),
            top_p: match self.top_p.unwrap_or(0.95) {
                p if p > 0.0 && p <= 1.0 => p,
                _ => 1.0,
            },
            presence_penalty: nonnegative(self.presence_penalty.unwrap_or_default()),
            frequency_penalty: nonnegative(self.frequency_penalty.unwrap_or_default()),
            repeat_penalty: self
                .repeat_penalty
                .filter(|p| p.is_finite() && *p > 0.0)
                .unwrap_or(1.0),
            penalty_last_n: self.penalty_last_n.unwrap_or_default().max(0),
        }
    }

    fn run(self, state: &mut ModelState) -> Result<String, String> {
        let sampling = self.sampling();
        if let Some(path) = self.model_path {
            state
                .load_model_if_needed(path.into(), self.context_size.unwrap_or(2048))
                .map_err(|e| format!("Failed to load model: {e}"))?;
        }
        state
            .generate(
                self.prompt,
                self.max_tokens.unwrap_or(512),
                sampling,
                self.stop_tokens.unwrap_or_default(),
            )
            .map_err(|e| format!("Generation failed: {e}"))
    }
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
        // macOS Metal: Query recommended max working set size
        if let Some(vram) = detect_metal_vram() {
            eprintln!("Metal VRAM detected: {:.2} GB", vram);
            return vram;
        }
    }

    #[cfg(feature = "cuda")]
    {
        // NVIDIA CUDA: Query device memory
        if let Some(vram) = detect_cuda_vram() {
            eprintln!("CUDA VRAM detected: {:.2} GB", vram);
            return vram;
        }
    }

    eprintln!("VRAM detection not available, using conservative estimate");
    4.0 // Conservative fallback
}

#[cfg(feature = "metal")]
fn detect_metal_vram() -> Option<f32> {
    let output = std::process::Command::new("sysctl")
        .arg("hw.memsize")
        .output()
        .ok()?;
    let stdout = std::str::from_utf8(&output.stdout).ok()?;
    let bytes = stdout.split(':').nth(1)?.trim().parse::<u64>().ok()?;
    // Reserve 35% of unified memory for other uses.
    Some(bytes as f32 / (1024.0 * 1024.0 * 1024.0) * 0.65)
}

#[cfg(feature = "cuda")]
fn detect_cuda_vram() -> Option<f32> {
    // Use nvidia-smi to query VRAM
    if let Ok(output) = std::process::Command::new("nvidia-smi")
        .args(&["--query-gpu=memory.free", "--format=csv,noheader,nounits"])
        .output()
    {
        if let Ok(stdout) = String::from_utf8(output.stdout) {
            if let Ok(mb) = stdout.trim().parse::<f32>() {
                return Some(mb / 1024.0); // Convert MB to GB
            }
        }
    }
    None
}

/// Calculate safe GPU layer count based on VRAM, model file size, and context size.
/// Returns `999` (full offload; llama.cpp clamps to actual layer count) when weights + KV fit.
fn calculate_gpu_layers_for_size(file_size_gb: f32, vram_gb: f32, context_size: u32) -> u32 {
    if file_size_gb <= 0.0 {
        eprintln!("⚠️ Could not determine model file size, using conservative default");
        return 0;
    }

    // Modern GQA models (Qwen3.5/Gemma3/Llama3) use 4-8 KV heads:
    // ~0.04-0.12 GB per 1k context in F16 (much smaller than legacy MHA 0.25 GB/1k).
    let kv_per_1k_gb = if file_size_gb > 4.0 {
        0.12
    } else if file_size_gb > 2.0 {
        0.06
    } else {
        0.04
    };
    let total_kv_gb = (context_size as f32 / 1000.0) * kv_per_1k_gb;

    // Safety buffer (500MB) for OS/Display
    let safe_vram = vram_gb - 0.5;
    if safe_vram <= 0.0 {
        eprintln!("⚠️ No safe VRAM available, using CPU only");
        return 0;
    }

    if file_size_gb + total_kv_gb <= safe_vram {
        eprintln!(
            "✅ Full GPU offload ({:.2} GB weights + {:.2} GB KV <= {:.2} GB safe VRAM)",
            file_size_gb, total_kv_gb, safe_vram
        );
        return 999;
    }

    let estimated_layers: u32 = if file_size_gb > 4.0 {
        40
    } else if file_size_gb > 2.0 {
        36
    } else {
        28
    };
    let total_per_layer = (file_size_gb + total_kv_gb) / estimated_layers as f32;
    let layers = ((safe_vram / total_per_layer).floor() as u32).min(estimated_layers);
    eprintln!(
        "⚠️ Memory constrained ({:.2} GB safe VRAM). Offloading {}/{} estimated layers",
        safe_vram, layers, estimated_layers
    );
    layers
}

/// Get default GPU layer count with smart detection
fn get_default_gpu_layers(model_path: &PathBuf, context_size: u32) -> u32 {
    let vram = detect_vram_gb();
    let file_size_gb = std::fs::metadata(model_path)
        .map(|m| m.len() as f32 / 1024.0 / 1024.0 / 1024.0)
        .unwrap_or(0.0);
    calculate_gpu_layers_for_size(file_size_gb, vram, context_size)
}

struct ModelState {
    backend: LlamaBackend,
    model: Option<LlamaModel>,
    model_path: Option<PathBuf>,
    context_size: u32,
    last_activity: Arc<AtomicU64>,
}

impl ModelState {
    fn new() -> Result<Self> {
        let backend = LlamaBackend::init().context("Failed to init LlamaBackend")?;
        Ok(Self {
            backend,
            model: None,
            model_path: None,
            context_size: 2048,
            last_activity: Arc::new(AtomicU64::new(Self::current_timestamp())),
        })
    }

    fn current_timestamp() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn update_activity(&self) {
        self.last_activity
            .store(Self::current_timestamp(), Ordering::SeqCst);
    }

    fn seconds_since_activity(&self) -> u64 {
        Self::current_timestamp() - self.last_activity.load(Ordering::SeqCst)
    }

    fn load_model_if_needed(&mut self, model_path: PathBuf, context_size: u32) -> Result<()> {
        // Check if model is already loaded
        if let Some(ref loaded_path) = self.model_path {
            if loaded_path == &model_path && self.context_size == context_size {
                eprintln!("✓ Model already loaded");
                self.update_activity();
                return Ok(());
            }
        }

        eprintln!("📥 Loading model: {}", model_path.display());

        // Detect GPU layers
        let gpu_layers = get_default_gpu_layers(&model_path, context_size);

        // Configure model parameters with GPU offload
        let model_params = LlamaModelParams::default().with_n_gpu_layers(gpu_layers);
        let model_params = pin!(model_params);

        let model = LlamaModel::load_from_file(&self.backend, model_path.clone(), &model_params)
            .with_context(|| format!("unable to load model at {:?}", model_path))?;

        self.model = Some(model);
        self.model_path = Some(model_path);
        self.context_size = context_size;
        self.update_activity();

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

        let tokens_list = model
            .str_to_token(&prompt, AddBos::Always)
            .with_context(|| "failed to tokenize prompt")?;
        if tokens_list.is_empty() {
            anyhow::bail!("Prompt tokenized to zero tokens");
        }

        eprintln!("📝 Tokenized prompt: {} tokens", tokens_list.len());

        // Size context dynamically to what this request needs (bounded by configured max)
        // so short/medium prompts do not allocate a 32k KV cache on every call.
        let required_tokens = (tokens_list.len() as u32)
            .saturating_add(max_tokens.max(1) as u32)
            .saturating_add(64);
        let effective_ctx = required_tokens
            .checked_next_power_of_two()
            .unwrap_or(self.context_size)
            .clamp(2048.min(self.context_size), self.context_size)
            .max(required_tokens.min(self.context_size));
        let n_batch = effective_ctx.min(2048);

        let ctx_params = LlamaContextParams::default()
            .with_n_ctx(Some(
                NonZeroU32::new(effective_ctx).context("Invalid ctx size")?,
            ))
            .with_n_batch(n_batch)
            .with_n_ubatch(n_batch.min(512))
            .with_n_threads(threads)
            .with_n_threads_batch(threads);

        let mut ctx = model
            .new_context(&self.backend, ctx_params)
            .context("unable to create the llama_context")?;

        let mut batch = LlamaBatch::new(n_batch as usize, 1);

        // Decode prompt in n_batch chunks; only request logits on the very last prompt token.
        let total_prompt = tokens_list.len();
        let mut pos: i32 = 0;
        for chunk in tokens_list.chunks(n_batch as usize) {
            batch.clear();
            let chunk_start = pos as usize;
            for (offset, &token) in chunk.iter().enumerate() {
                let is_last = chunk_start + offset + 1 == total_prompt;
                batch
                    .add(token, pos, &[0], is_last)
                    .context("Failed to add token to batch")?;
                pos += 1;
            }
            ctx.decode(&mut batch).context("llama_decode() failed")?;
        }
        let prompt_time = start_time.elapsed();

        let n_prompt_tokens = total_prompt as i32;
        let mut n_cur = n_prompt_tokens;
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let mut output = String::with_capacity((max_tokens.max(0) as usize).min(4096) * 4);
        let mut token_text = String::with_capacity(64);

        eprintln!("🔄 Starting generation (max_tokens: {})", max_tokens);

        use llama_cpp_2::sampling::LlamaSampler;

        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u32;
        let sampler = if sampling.temperature <= 0.0 {
            if sampling.uses_penalties() {
                LlamaSampler::chain_simple([
                    LlamaSampler::penalties(
                        sampling.penalty_last_n,
                        sampling.repeat_penalty,
                        sampling.frequency_penalty,
                        sampling.presence_penalty,
                    ),
                    LlamaSampler::greedy(),
                ])
            } else {
                LlamaSampler::chain_simple([LlamaSampler::greedy()])
            }
        } else if sampling.uses_penalties() {
            LlamaSampler::chain_simple([
                LlamaSampler::penalties(
                    sampling.penalty_last_n,
                    sampling.repeat_penalty,
                    sampling.frequency_penalty,
                    sampling.presence_penalty,
                ),
                LlamaSampler::top_k(sampling.top_k),
                LlamaSampler::top_p(sampling.top_p, 1),
                LlamaSampler::temp(sampling.temperature),
                LlamaSampler::dist(seed),
            ])
        } else {
            LlamaSampler::chain_simple([
                LlamaSampler::top_k(sampling.top_k),
                LlamaSampler::top_p(sampling.top_p, 1),
                LlamaSampler::temp(sampling.temperature),
                LlamaSampler::dist(seed),
            ])
        };
        let mut sampler = pin!(sampler);

        loop {
            // Check if we've generated enough tokens
            if (n_cur - n_prompt_tokens) >= max_tokens {
                eprintln!("✓ Reached max_tokens limit");
                break;
            }

            let token = sampler.as_mut().sample(&ctx, batch.n_tokens() - 1);
            sampler.as_mut().accept(token);

            if model.is_eog_token(token) {
                eprintln!(
                    "✓ End-of-generation token reached (generated {} chars)",
                    output.len()
                );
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

            token_text.clear();
            let _ = decoder.decode_to_string(&output_bytes, &mut token_text, false);
            output.push_str(&token_text);

            // Check stop tokens only in the trailing window (O(1) per token instead of O(N^2)).
            let mut should_stop = false;
            for stop_token in &stop_tokens {
                if stop_token.is_empty() {
                    continue;
                }
                let raw_start = output
                    .len()
                    .saturating_sub(stop_token.len() + token_text.len());
                let mut scan_start = raw_start;
                while scan_start > 0 && !output.is_char_boundary(scan_start) {
                    scan_start -= 1;
                }
                if let Some(rel) = output[scan_start..].find(stop_token.as_str()) {
                    let cut = scan_start + rel;
                    eprintln!(
                        "✓ Stop token '{}' detected (generated {} chars)",
                        stop_token,
                        output.len()
                    );
                    output.truncate(cut);
                    let trimmed_len = output.trim_end().len();
                    output.truncate(trimmed_len);
                    should_stop = true;
                    break;
                }
            }
            if should_stop {
                break;
            }

            batch.clear();
            batch
                .add(token, n_cur, &[0], true)
                .context("Failed to add generated token to batch")?;
            n_cur += 1;
            ctx.decode(&mut batch).context("failed to eval")?;
        }

        // Generation statistics
        let total_time = start_time.elapsed();
        let gen_time = total_time.saturating_sub(prompt_time);
        let output_tokens = (n_cur - n_prompt_tokens) as u64;
        let prompt_tokens = n_prompt_tokens as u64;

        let tokens_per_sec = if gen_time.as_secs_f64() > 0.0 {
            output_tokens as f64 / gen_time.as_secs_f64()
        } else {
            0.0
        };

        eprintln!("📊 Generation Statistics:");
        eprintln!("   • Prompt tokens: {}", prompt_tokens);
        eprintln!("   • Output tokens: {}", output_tokens);
        eprintln!("   • Prompt processing: {:.2}s", prompt_time.as_secs_f64());
        eprintln!("   • Generation time: {:.2}s", gen_time.as_secs_f64());
        eprintln!("   • Total time: {:.2}s", total_time.as_secs_f64());
        eprintln!("   • Speed: {:.2} tokens/sec", tokens_per_sec);

        self.update_activity();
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
    // Get idle timeout from environment variable (default 5 minutes)
    let idle_timeout_secs = std::env::var("LLAMA_IDLE_TIMEOUT")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(300); // 5 minutes default

    eprintln!(
        "🦙 llama-helper starting (idle timeout: {}s)",
        idle_timeout_secs
    );

    let mut state = ModelState::new()?;

    let stdin = io::stdin();
    let mut stdin_lock = stdin.lock();
    let mut buffer = String::new();

    loop {
        // Check idle timeout
        if state.seconds_since_activity() > idle_timeout_secs {
            eprintln!("💤 Idle timeout reached, shutting down");
            send_response(&Response::Goodbye)?;
            break;
        }

        buffer.clear();
        match stdin_lock.read_line(&mut buffer) {
            Ok(0) => break,
            Ok(_) if buffer.trim().is_empty() => continue,
            Ok(_) => {}
            Err(e) => {
                eprintln!("❌ Error reading stdin: {e}");
                break;
            }
        }

        let response = match serde_json::from_str(buffer.trim()) {
            Ok(Request::Generate(request)) => match request.run(&mut state) {
                Ok(text) => Response::Response { text, error: None },
                Err(error) => Response::Response {
                    text: String::new(),
                    error: Some(error),
                },
            },
            Ok(Request::Ping) => {
                state.update_activity();
                Response::Pong
            }
            Ok(Request::Shutdown) => {
                send_response(&Response::Goodbye)?;
                break;
            }
            Err(e) => {
                eprintln!("❌ Failed to parse request: {e}");
                Response::Error {
                    message: format!("Invalid request: {e}"),
                }
            }
        };
        send_response(&response)?;
    }

    eprintln!("👋 llama-helper exiting");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_request_defaults_penalties_when_omitted() {
        let json =
            r#"{"type":"generate","prompt":"summarize","temperature":0.5,"top_k":20,"top_p":0.8}"#;
        let Request::Generate(request) = serde_json::from_str(json).unwrap() else {
            panic!("expected generate request");
        };
        let sampling = request.sampling();
        assert_eq!(sampling.presence_penalty, 0.0);
        assert_eq!(sampling.frequency_penalty, 0.0);
        assert_eq!(sampling.repeat_penalty, 1.0);
        assert_eq!(sampling.penalty_last_n, 0);
        assert!(!sampling.uses_penalties());
    }

    #[test]
    fn generate_request_deserializes_qwen_penalties() {
        let json = r#"{"type":"generate","prompt":"summarize","temperature":0.5,"top_k":20,"top_p":0.8,"presence_penalty":0.3,"frequency_penalty":0.0,"repeat_penalty":1.05,"penalty_last_n":256}"#;
        let Request::Generate(request) = serde_json::from_str(json).unwrap() else {
            panic!("expected generate request");
        };
        let sampling = request.sampling();
        assert_eq!(sampling.temperature, 0.5);
        assert_eq!(sampling.top_k, 20);
        assert_eq!(sampling.top_p, 0.8);
        assert_eq!(sampling.presence_penalty, 0.3);
        assert_eq!(sampling.frequency_penalty, 0.0);
        assert_eq!(sampling.repeat_penalty, 1.05);
        assert_eq!(sampling.penalty_last_n, 256);
        assert!(sampling.uses_penalties());
    }

    #[test]
    fn gpu_layers_fully_offload_builtin_4b_models_on_16gb_mac() {
        // 16 GB Apple Silicon unified memory (~10.4 GB Metal budget) with 32k context
        assert_eq!(calculate_gpu_layers_for_size(2.55, 10.4, 32768), 999);
        assert_eq!(calculate_gpu_layers_for_size(2.32, 10.4, 32768), 999);
        // Tight VRAM falls back to partial offload without crashing
        let partial = calculate_gpu_layers_for_size(4.5, 4.0, 32768);
        assert!(partial > 0 && partial < 40);
    }
}
