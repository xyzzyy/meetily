use std::ffi::CString;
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

/// Shortest answer worth returning when the context fills before the model finishes.
const MIN_PARTIAL_TOKENS: i32 = 256;

/// Rejects an answer that a full context cut after only a few tokens.
fn ensure_partial_answer(generated: i32) -> Result<()> {
    if generated < MIN_PARTIAL_TOKENS {
        anyhow::bail!("The prompt leaves too little room in the model context for an answer");
    }
    Ok(())
}

/// Memory left free on each GPU for the system and other apps.
const GPU_MEMORY_MARGIN: usize = 1 << 30;

fn thread_count() -> i32 {
    // Conservative default, so the UI thread is not starved.
    std::thread::available_parallelism()
        .map(|n| ((n.get() as i32 / 2) + 2).max(1))
        .unwrap_or(2)
}

fn context_params(n_ctx: u32) -> LlamaContextParams {
    let n_batch = n_ctx.min(2048);
    let threads = thread_count();
    LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new(n_ctx))
        .with_n_batch(n_batch)
        .with_n_ubatch(n_batch.min(512))
        .with_n_threads(threads)
        .with_n_threads_batch(threads)
}

/// Parameters that use no GPU. Zero layers is not sufficient, because llama.cpp
/// still starts the GPU and can send work to it.
fn cpu_only_params() -> Result<LlamaModelParams> {
    Ok(LlamaModelParams::default()
        .with_devices(&[])?
        .with_n_gpu_layers(0))
}

/// Rejects a prompt that leaves no space in the context for output.
fn ensure_prompt_fits(prompt_tokens: usize, context_size: u32) -> Result<()> {
    if prompt_tokens >= context_size as usize {
        anyhow::bail!(
            "Prompt is too long: {prompt_tokens} tokens, and the context holds {context_size}"
        );
    }
    Ok(())
}

/// Context size for one request: the next power of two, at least 2048 and not
/// more than the configured size.
fn request_context_size(prompt_tokens: usize, max_tokens: i32, configured: u32) -> u32 {
    (prompt_tokens as u32)
        .saturating_add(max_tokens.max(1) as u32)
        .saturating_add(64)
        .checked_next_power_of_two()
        .unwrap_or(configured)
        .max(2048)
        .min(configured)
}

/// Cuts `output` at the first stop token that ends in the newest piece.
fn truncate_at_stop(output: &mut String, piece_len: usize, stop_tokens: &[String]) -> bool {
    for stop_token in stop_tokens.iter().filter(|token| !token.is_empty()) {
        // Search only the end, where a stop token split across pieces can be.
        let mut start = output.len().saturating_sub(stop_token.len() + piece_len);
        while !output.is_char_boundary(start) {
            start -= 1;
        }
        if let Some(found) = output[start..].find(stop_token.as_str()) {
            eprintln!("✓ Stop token '{}' detected", stop_token);
            output.truncate(start + found);
            output.truncate(output.trim_end().len());
            return true;
        }
    }
    false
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

        // llama.cpp measures the memory that this model needs with the largest
        // context, and puts as many layers on the GPU as fit.
        let path = CString::new(model_path.to_str().context("model path is not UTF-8")?)?;
        let mut model_params = pin!(LlamaModelParams::default());
        let mut margins = vec![GPU_MEMORY_MARGIN; llama_cpp_2::max_devices()];
        let fit = model_params.as_mut().fit_params(
            &path,
            &mut context_params(context_size),
            &mut margins,
            context_size,
            3, // GGML_LOG_LEVEL_WARN
        );
        if let Err(e) = fit {
            eprintln!("⚠️ Could not fit the model on the GPU ({e}), using CPU only");
            model_params.set(cpu_only_params()?);
        }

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

        let tokens_list = model
            .str_to_token(&prompt, AddBos::Always)
            .with_context(|| "failed to tokenize prompt")?;
        if tokens_list.is_empty() {
            anyhow::bail!("Prompt tokenized to zero tokens");
        }

        eprintln!("📝 Tokenized prompt: {} tokens", tokens_list.len());

        // Reject before any decoding.
        ensure_prompt_fits(tokens_list.len(), self.context_size)?;

        // Size the context to this request, so a short transcript does not
        // allocate the largest cache.
        let effective_ctx = request_context_size(tokens_list.len(), max_tokens, self.context_size);
        let n_batch = effective_ctx.min(2048);
        let ctx_params = context_params(effective_ctx);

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

            if truncate_at_stop(&mut output, token_text.len(), &stop_tokens) {
                break;
            }

            // Keep the output when the context is full. One more decode fails.
            if n_cur as u32 >= ctx.n_ctx() {
                ensure_partial_answer(n_cur - n_prompt_tokens)?;
                eprintln!("✓ Reached the context limit");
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
    fn context_size_follows_the_request_within_limits() {
        assert_eq!(request_context_size(10, 512, 32768), 2048);
        assert_eq!(request_context_size(1985, 0, 32768), 4096);
        assert_eq!(request_context_size(1983, 1, 32768), 2048);
        assert_eq!(request_context_size(30_000, 4096, 32768), 32768);
        assert_eq!(request_context_size(10, 512, 1024), 1024);
    }

    #[test]
    fn prompt_must_leave_space_for_output() {
        assert!(ensure_prompt_fits(32767, 32768).is_ok());
        let error = ensure_prompt_fits(32768, 32768).unwrap_err();
        assert!(error.to_string().starts_with("Prompt is too long"));
    }

    #[test]
    fn full_context_keeps_only_a_useful_answer() {
        assert!(ensure_partial_answer(255).is_err());
        assert!(ensure_partial_answer(256).is_ok());
    }

    #[test]
    fn cpu_fallback_selects_no_gpu() {
        let params = cpu_only_params().unwrap();
        assert_eq!(params.n_gpu_layers(), 0);
        assert!(params.devices().is_empty());
    }

    #[test]
    fn stop_token_split_across_pieces_is_removed() {
        let stops = vec![String::new(), "<end_of_turn>".to_string()];
        let mut output = "Réunion terminée \n<end_of".to_string();
        assert!(!truncate_at_stop(&mut output, 7, &stops));
        output.push_str("_turn>");
        assert!(truncate_at_stop(&mut output, 6, &stops));
        assert_eq!(output, "Réunion terminée");
    }
}
