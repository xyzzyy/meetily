// Commit name to recover the serial whisper engine processing for smaller meetings [Slower processing but dooes not fail] - "before parallel processing implementation"

use std::path::{PathBuf};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Mutex, RwLock};
use tokio_util::sync::CancellationToken;
use whisper_rs::{WhisperContext, WhisperContextParameters, FullParams, SamplingStrategy};
use serde::{Serialize, Deserialize};
use anyhow::{Result, anyhow};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use crate::config::WHISPER_MODEL_CATALOG;
use super::acceleration::{whisper_context_acceleration_for, WhisperCompiledBackend};

#[cfg(test)]
#[derive(Default, Deserialize)]
pub(crate) struct DiagnosticDecodeOptions {
    pub beam_size: Option<i32>,
    pub temperature: Option<f32>,
    pub temperature_increment: Option<f32>,
    pub no_timestamps: Option<bool>,
    pub token_timestamps: Option<bool>,
    pub suppress_non_speech: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ModelStatus {
    Available,
    Missing,
    Downloading { progress: u8 },
    Error(String),
    Corrupted { file_size: u64, expected_min_size: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub name: String,
    pub path: PathBuf,
    pub size_mb: u32,
    pub accuracy: String,
    pub speed: String,
    pub status: ModelStatus,
    pub description: String,
}

struct ActiveDownload {
    cancellation: CancellationToken,
    completion: watch::Sender<bool>,
}

#[cfg(test)]
struct DownloadStateTestHook {
    cancellation_first_lock_acquired: tokio::sync::Notify,
    continue_cancellation: tokio::sync::Notify,
    discovery_active_lock_acquired: tokio::sync::Notify,
    continue_discovery: tokio::sync::Notify,
}

#[derive(Debug, thiserror::Error)]
#[error("Download cancelled by user")]
pub(crate) struct DownloadCancelled;

pub(crate) fn is_download_cancelled(error: &anyhow::Error) -> bool {
    error.downcast_ref::<DownloadCancelled>().is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CancelDownloadOutcome {
    Cancelled,
    Pending,
}

const CANCEL_DOWNLOAD_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Keeps a pause-heavy chunk from stalling the single live transcription worker.
const MAX_LIVE_RETRY_SLICES: usize = 4;

struct LoadedWhisper {
    state: std::sync::Mutex<whisper_rs::WhisperState>,
    first_special_token: whisper_rs::WhisperToken,
}

pub struct WhisperEngine {
    models_dir: PathBuf,
    shared_models_dir: Option<PathBuf>,
    // One state is reused between requests. It keeps its context alive.
    current_context: Arc<RwLock<Option<LoadedWhisper>>>,
    current_model: Arc<RwLock<Option<String>>>,
    available_models: Arc<RwLock<HashMap<String, ModelInfo>>>,
    // A model remains active until its owning worker has completed cleanup.
    active_downloads: Arc<Mutex<HashMap<String, Arc<ActiveDownload>>>>,
    #[cfg(test)]
    download_state_test_hook: std::sync::Mutex<Option<Arc<DownloadStateTestHook>>>,
}

impl WhisperEngine {

    pub fn new() -> Result<Self> {
        Self::new_with_models_dir(None)
    }

    pub fn new_with_models_dir(models_dir: Option<PathBuf>) -> Result<Self> {
        // These C libraries log outside the Rust logger. Keep errors only.
        std::env::set_var("GGML_METAL_LOG_LEVEL", "1");
        std::env::set_var("WHISPER_LOG_LEVEL", "1");

        let models_dir = match models_dir {
            Some(dir) => dir,
            None if cfg!(debug_assertions) => {
                let cwd = std::env::current_dir().map_err(|e| anyhow!("Failed to get current directory: {}", e))?;
                if cwd.join("models").exists() {
                    cwd.join("models")
                } else if cwd.join("../models").exists() {
                    cwd.join("../models")
                } else {
                    cwd.join("models")
                }
            }
            None => dirs::data_dir()
                .or_else(dirs::home_dir)
                .ok_or_else(|| anyhow!("Could not find system data directory"))?
                .join("Meetily")
                .join("models"),
        };

        log::info!(
            "WhisperEngine using models directory: {} (backend={})",
            models_dir.display(),
            WhisperCompiledBackend::current().as_str()
        );

        Ok(Self {
            models_dir,
            shared_models_dir: None,
            current_context: Arc::new(RwLock::new(None)),
            current_model: Arc::new(RwLock::new(None)),
            available_models: Arc::new(RwLock::new(HashMap::new())),
            active_downloads: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(test)]
            download_state_test_hook: std::sync::Mutex::new(None),
        })
    }

    /// Add an optional shared directory used only for model reads.
    pub fn with_shared_models_dir(mut self, shared_models_dir: Option<PathBuf>) -> Self {
        self.shared_models_dir = shared_models_dir;
        self
    }

    #[cfg(test)]
    fn test_hook(&self) -> Option<Arc<DownloadStateTestHook>> {
        self.download_state_test_hook
            .lock()
            .expect("download state test hook mutex should not be poisoned")
            .clone()
    }
    
    pub async fn discover_models(&self) -> Result<Vec<ModelInfo>> {
        let mut models = Vec::new();
        // Use centralized model catalog from config.rs
        let model_configs = WHISPER_MODEL_CATALOG;

        for &(name, filename, size_mb, accuracy, speed, description) in model_configs {
            let model_path = crate::model_storage::resolve_model_for_read(
                &self.models_dir,
                self.shared_models_dir.as_deref(),
                filename,
            ).map_err(anyhow::Error::msg)?;
            let status = if model_path.exists() {
                // Check if file size is reasonable (at least 1MB for a valid model)
                match std::fs::metadata(&model_path) {
                    Ok(metadata) => {
                        let file_size_bytes = metadata.len();
                        let file_size_mb = file_size_bytes / (1024 * 1024);
                        let expected_min_size_mb = (size_mb as f64 * 0.9) as u64; // Allow 90% of expected size as minimum for more accurate corruption detection

                        if file_size_mb >= expected_min_size_mb && file_size_mb > 1 {
                            // File size looks good, but let's also check if it's a valid GGML file
                            match self.validate_model_file(&model_path).await {
                                Ok(_) => ModelStatus::Available,
                                Err(_) => {
                                    log::warn!("Model file {} has correct size but appears corrupted (failed validation)",
                                             filename);
                                    ModelStatus::Corrupted {
                                        file_size: file_size_bytes,
                                        expected_min_size: (expected_min_size_mb * 1024 * 1024) as u64
                                    }
                                }
                            }
                        } else if file_size_mb > 0 {
                            log::warn!("Model file {} exists but is corrupted ({} MB, expected ~{} MB)",
                                     filename, file_size_mb, size_mb);
                            ModelStatus::Corrupted {
                                file_size: file_size_bytes,
                                expected_min_size: (expected_min_size_mb * 1024 * 1024) as u64
                            }
                        } else {
                            ModelStatus::Missing
                        }
                    }
                    Err(_) => ModelStatus::Missing
                }
            } else {
                ModelStatus::Missing
            };
            
            let model_info = ModelInfo {
                name: name.to_string(),
                path: model_path,
                size_mb: size_mb as u32,
                accuracy: accuracy.to_string(),
                speed: speed.to_string(),
                status,
                description: description.to_string(),
            };
            
            models.push(model_info);
        }
        
        let active_downloads = self.active_downloads.lock().await;
        #[cfg(test)]
        if let Some(hook) = self.test_hook() {
            hook.discovery_active_lock_acquired.notify_one();
            hook.continue_discovery.notified().await;
        }
        let mut available_models = self.available_models.write().await;
        for model in &mut models {
            if active_downloads.contains_key(&model.name) {
                let progress = available_models
                    .get(&model.name)
                    .and_then(|cached| match cached.status {
                        ModelStatus::Downloading { progress } => Some(progress),
                        _ => None,
                    })
                    .unwrap_or(0);
                model.status = ModelStatus::Downloading { progress };
            }
        }
        available_models.clear();
        for model in &models {
            available_models.insert(model.name.clone(), model.clone());
        }
        
        Ok(models)
    }
    
    /// Load the configured model, or the first available one if none is
    /// configured. A missing configured model is an error: another model must
    /// not replace the one the user selected.
    pub async fn load_configured_model(&self, configured: Option<&str>) -> Result<String> {
        if let Some(loaded) = self.get_current_model().await {
            if configured.map_or(true, |name| name == loaded) {
                return Ok(loaded);
            }
        }

        let models = self.discover_models().await?;
        let model_name = match configured {
            Some(name) => name.to_string(),
            None => models
                .into_iter()
                .find(|model| matches!(model.status, ModelStatus::Available))
                .map(|model| model.name)
                .ok_or_else(|| {
                    anyhow!("No Whisper models are available. Please download a model to enable transcription.")
                })?,
        };
        // A different model can still be loaded.
        self.unload_model().await;
        self.load_model(&model_name).await.map_err(|error| {
            anyhow!("Could not load Whisper model '{model_name}': {error}. Check this model in Settings or select another one.")
        })?;
        Ok(model_name)
    }

    pub async fn load_model(&self, model_name: &str) -> Result<()> {
        let models = self.available_models.read().await;
        let model_info = models.get(model_name)
            .ok_or_else(|| anyhow!("Model {} not found", model_name))?;

        match model_info.status {
            ModelStatus::Available => {
                // FIX 5: Check if this model is already loaded
                if let Some(current_model) = self.current_model.read().await.as_ref() {
                    if current_model == model_name {
                        log::info!("Model {} is already loaded, skipping reload", model_name);
                        return Ok(());
                    }

                    // FIX 5: Unload current model before loading new one
                    log::info!("Unloading current model '{}' before loading '{}'", current_model, model_name);
                    self.unload_model().await;
                }

                log::info!("Loading model: {}", model_name);

                // PERFORMANCE OPTIMIZATION: Use comprehensive hardware profile for optimal GPU configuration
                let hardware_profile = crate::audio::HardwareProfile::detect();
                let adaptive_config = hardware_profile.get_whisper_config();
                let acceleration = whisper_context_acceleration_for(
                    WhisperCompiledBackend::current(),
                    hardware_profile.gpu_type,
                    hardware_profile.performance_tier,
                );

                let context_param = WhisperContextParameters {
                    use_gpu: acceleration.use_gpu,
                    gpu_device: acceleration.gpu_device,
                    flash_attn: acceleration.flash_attn,
                    ..Default::default()
                };

                log::info!(
                    "Whisper acceleration decision: compiled_backend={} runtime_detected_gpu={:?} use_gpu={} flash_attn={} gpu_device={}",
                    acceleration.compiled_backend.as_str(),
                    acceleration.runtime_detected_gpu,
                    acceleration.use_gpu,
                    acceleration.flash_attn,
                    acceleration.gpu_device,
                );

                let model_path_str = model_info.path.to_string_lossy().to_string();
                let model_name_owned = model_name.to_string();
                let loaded = tokio::task::spawn_blocking(move || -> Result<_> {
                    let ctx = WhisperContext::new_with_params(&model_path_str, context_param)
                        .map_err(|e| anyhow!("Failed to load model {}: {}", model_name_owned, e))?;
                    let state = ctx
                        .create_state()
                        .map_err(|e| anyhow!("Failed to create whisper state for {}: {}", model_name_owned, e))?;
                    Ok(LoadedWhisper {
                        state: std::sync::Mutex::new(state),
                        first_special_token: ctx.token_eot(),
                    })
                })
                .await
                .map_err(|e| anyhow!("Model load task failed: {}", e))??;

                // Update current context and model
                *self.current_context.write().await = Some(loaded);
                *self.current_model.write().await = Some(model_name.to_string());

                // Enhanced acceleration status reporting
                let acceleration_status = acceleration.status_label();

                log::info!("Successfully loaded model: {} with {} (Performance Tier: {:?}, Beam Size: {}, Threads: {:?})",
                          model_name, acceleration_status, hardware_profile.performance_tier,
                          adaptive_config.beam_size, adaptive_config.max_threads);
                Ok(())
            },
            ModelStatus::Missing => {
                Err(anyhow!("Model {} is not downloaded", model_name))
            },
            ModelStatus::Downloading { .. } => {
                Err(anyhow!("Model {} is currently downloading", model_name))
            },
            ModelStatus::Error(ref err) => {
                Err(anyhow!("Model {} has error: {}", model_name, err))
            },
            ModelStatus::Corrupted { .. } => {
                Err(anyhow!("Model {} is corrupted and cannot be loaded", model_name))
            }
        }
    }

    pub async fn unload_model(&self) -> bool  {
        let mut ctx_guard = self.current_context.write().await;
        let unloaded = ctx_guard.take().is_some();
        if unloaded {
            log::info!("📉Whisper model unloaded");
        }

        let mut model_name_guard = self.current_model.write().await;
        model_name_guard.take();

        unloaded
    }

    pub async fn get_current_model(&self) -> Option<String> {
        self.current_model.read().await.clone()
    }
    
    pub async fn is_model_loaded(&self) -> bool {
        self.current_context.read().await.is_some()
    }
    
    /// Transcribe audio with streaming support for partial results and adaptive quality
    pub async fn transcribe_audio_with_confidence(&self, audio_data: Vec<f32>, language: Option<String>) -> Result<(String, f32, bool)> {
        self.transcribe_with_options(audio_data, language, false).await
    }

    /// Saved recordings have no live latency limit. Use a broader beam search
    /// with a zero starting temperature; whisper.cpp can still use its fallback.
    pub async fn transcribe_batch_audio_with_confidence(&self, audio_data: Vec<f32>, language: Option<String>) -> Result<(String, f32, bool)> {
        self.transcribe_with_options(audio_data, language, true).await
    }

    async fn transcribe_with_options(&self, audio_data: Vec<f32>, language: Option<String>, batch: bool) -> Result<(String, f32, bool)> {
        self.transcribe_with_param_overrides(audio_data,language,batch,None,|_|{}).await
    }

    #[cfg(test)]
    pub(crate) async fn transcribe_diagnostic(&self, audio: Vec<f32>,language: Option<String>,batch:bool,options:DiagnosticDecodeOptions) -> Result<(String,f32,bool)> {
        self.transcribe_with_param_overrides(audio,language,batch,options.beam_size,move |params| {
            if let Some(value)=options.temperature {params.set_temperature(value);}
            if let Some(value)=options.temperature_increment {params.set_temperature_inc(value);}
            if let Some(value)=options.no_timestamps {params.set_no_timestamps(value);}
            if let Some(value)=options.token_timestamps {params.set_token_timestamps(value);}
            if let Some(value)=options.suppress_non_speech {params.set_suppress_non_speech_tokens(value);}
        }).await
    }

    async fn transcribe_with_param_overrides(&self,audio_data:Vec<f32>,language:Option<String>,batch:bool,
        beam_override:Option<i32>,configure:impl Fn(&mut FullParams<'_, '_>) + Send + 'static) -> Result<(String,f32,bool)> {
        // The owned guard moves into the blocking task, so unload_model still
        // waits for an active transcription before it frees the model.
        let loaded = self.current_context.clone().read_owned().await;
        if loaded.is_none() {
            return Err(anyhow!("No model loaded. Please load a model first."));
        }

        let hardware_profile = crate::audio::HardwareProfile::detect();
        let adaptive_config = hardware_profile.get_whisper_config();
        let beam_size = beam_override.unwrap_or(if batch { 5 } else { adaptive_config.beam_size as i32 });
        let duration_seconds = audio_data.len() as f64 / 16000.0;
        let is_partial = duration_seconds < 15.0;

        tokio::task::spawn_blocking(move || -> Result<(String, f32, bool)> {
            // Digital silence has no speech. Do not set an amplitude floor
            // that could remove quiet speakers.
            if audio_data.iter().all(|&sample| sample == 0.0) {
                return Ok((String::new(), 0.0, is_partial));
            }
            let (language_code, should_translate) = match language.as_deref() {
                Some("auto") | None => (None, false),
                Some("auto-translate") => (None, true),
                Some(lang) => (Some(lang), false),
            };
            let build_params = || {
                let sampling = if beam_size <= 1 {
                    SamplingStrategy::Greedy { best_of: 1 }
                } else {
                    SamplingStrategy::BeamSearch {
                        beam_size,
                        patience: 1.0,
                    }
                };
                let mut params = FullParams::new(sampling);
                params.set_language(language_code);
                params.set_translate(should_translate);

                // CRITICAL: Disable timestamp tokens to prevent whisper.cpp chunking heuristics.
                // The "single timestamp ending - skip entire chunk" optimization incorrectly
                // discards complete, valid transcriptions. Nothing reads token-level
                // timestamps, so skip that alignment as well.
                params.set_no_timestamps(true);
                params.set_token_timestamps(false);

                params.set_print_special(false);
                params.set_print_progress(false);
                params.set_print_realtime(false);
                params.set_print_timestamps(false);

                params.set_suppress_blank(true);
                params.set_suppress_non_speech_tokens(true);
                params.set_temperature(if batch { 0.0 } else { adaptive_config.temperature });
                params.set_max_initial_ts(1.0);
                params.set_entropy_thold(2.4);
                params.set_logprob_thold(-1.0);
                // Batch decoding must not inherit the live display's character limit.
                params.set_max_len(if batch { 0 } else { 200 });
                params.set_single_segment(false);

                if let Some(max_threads) = adaptive_config.max_threads {
                    // Do not go below whisper.cpp's own default of min(4, cores).
                    let default_threads = hardware_profile.cpu_cores.min(4) as usize;
                    params.set_n_threads(max_threads.max(default_threads).max(1) as i32);
                }

                // Reuse the allocation without retaining prompts from previous recordings.
                params.set_no_context(true);
                configure(&mut params);
                params
            };
            // whisper.cpp resets the state for each request, so a panic in an
            // earlier request must not make the model unusable.
            let model = loaded.as_ref()
                .ok_or_else(|| anyhow!("No model loaded. Please load a model first."))?;
            let lock_state = || {
                model.state.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            };
            let mut transcript = super::transcript::Transcript::default();
            Self::decode_into_transcript(
                &mut lock_state(),
                model.first_special_token,
                build_params(),
                &audio_data,
                &mut transcript,
            )?;

            let mut audio_evidence = None;
            if transcript.has_loop() {
                // Only inspect the audio when Whisper emits a repeated run. The
                // state is unlocked, so that this does not delay other requests.
                let speech = crate::audio::vad::analyze_speech(&audio_data, 400).ok();
                let evidence = super::transcript::AudioLoopEvidence::analyze(
                    &audio_data,
                    speech.as_ref().map(|analysis| analysis.speech_seconds),
                );

                // Splitting on 400 ms pauses can break decoder loops and drop
                // non-speech tails without altering normal speech.
                let max_slices = if batch { usize::MAX } else { MAX_LIVE_RETRY_SLICES };
                let slices = speech
                    .as_ref()
                    .filter(|_| transcript.needs_retry(&evidence))
                    .and_then(|analysis| {
                        Self::loop_retry_slices(&audio_data, &analysis.segments, max_slices)
                    });
                if let Some(slices) = slices {
                    let mut state = lock_state();
                    let mut redecoded = super::transcript::Transcript::default();
                    let mut ok = true;
                    for slice in slices {
                        if slice.iter().all(|&sample| sample == 0.0) {
                            continue;
                        }
                        if Self::decode_into_transcript(
                            &mut state,
                            model.first_special_token,
                            build_params(),
                            slice,
                            &mut redecoded,
                        )
                        .is_err()
                        {
                            ok = false;
                            break;
                        }
                    }
                    if ok && transcript.accepts_retry(&redecoded, &evidence) {
                        transcript = redecoded;
                    }
                }
                audio_evidence = Some(evidence);
            }

            let (text, confidence) = transcript.finish_with_audio(audio_evidence.as_ref());
            Ok((text, confidence, is_partial))
        })
        .await
        .map_err(|e| anyhow!("Whisper transcription task failed: {}", e))?
    }

    /// Build audio slices for a one-shot retry when Whisper emits a repeated run.
    /// - When VAD finds one speech span that trims >= 25% non-speech (such as a
    ///   long silent or noisy tail), retry that span alone (if >= 1 s).
    /// - When VAD finds multiple speech spans, split the full chunk at the
    ///   midpoints of the quiet gaps between spans so no quiet speech is dropped,
    ///   keeping every slice >= 1.5 s to avoid whisper.cpp short-input issues.
    /// - Above `max_slices`, join the slices at the smallest gaps.
    fn loop_retry_slices<'a>(
        audio: &'a [f32],
        segments: &[crate::audio::vad::SpeechSegment],
        max_slices: usize,
    ) -> Option<Vec<&'a [f32]>> {
        const SAMPLE_RATE: f64 = 16_000.0;
        const MIN_TRIMMED_SAMPLES: usize = 16_000; // 1.0 s
        const MIN_SPLIT_SAMPLES: usize = 24_000; // 1.5 s

        let sample_bounds = |seg: &crate::audio::vad::SpeechSegment| -> (usize, usize) {
            let start = ((seg.start_timestamp_ms * SAMPLE_RATE / 1000.0).round() as usize)
                .min(audio.len());
            let end = ((seg.end_timestamp_ms * SAMPLE_RATE / 1000.0).round() as usize)
                .min(audio.len())
                .max(start);
            (start, end)
        };

        if segments.len() == 1 {
            let (start, end) = sample_bounds(&segments[0]);
            let len = end - start;
            if len >= MIN_TRIMMED_SAMPLES && len * 4 <= audio.len() * 3 {
                return Some(vec![&audio[start..end]]);
            }
            return None;
        }

        if segments.len() < 2 {
            return None;
        }

        // (sample to split at, length of the quiet gap)
        let mut splits: Vec<(usize, usize)> = Vec::new();
        let mut cursor = 0usize;
        for pair in segments.windows(2) {
            let (_, prev_end) = sample_bounds(&pair[0]);
            let (next_start, _) = sample_bounds(&pair[1]);
            let split = prev_end.min(next_start) + prev_end.abs_diff(next_start) / 2;
            if split >= cursor + MIN_SPLIT_SAMPLES && audio.len() >= split + MIN_SPLIT_SAMPLES {
                splits.push((split, next_start.saturating_sub(prev_end)));
                cursor = split;
            }
        }
        while splits.len() >= max_slices.max(1) {
            let smallest = (0..splits.len()).min_by_key(|&i| splits[i].1)?;
            splits.remove(smallest);
        }
        if splits.is_empty() {
            return None;
        }
        let mut slices = Vec::with_capacity(splits.len() + 1);
        let mut cursor = 0usize;
        for (split, _) in splits {
            slices.push(&audio[cursor..split]);
            cursor = split;
        }
        slices.push(&audio[cursor..]);
        Some(slices)
    }

    fn decode_into_transcript(
        state: &mut whisper_rs::WhisperState,
        first_special_token: whisper_rs::WhisperToken,
        params: FullParams<'_, '_>,
        samples: &[f32],
        transcript: &mut super::transcript::Transcript,
    ) -> Result<()> {
        state.full(params, samples)?;
        for i in 0..state.full_n_segments()? {
            let Ok(text) = state.full_get_segment_text_lossy(i) else {
                continue;
            };
            let probabilities = (0..state.full_n_tokens(i)?)
                .filter_map(|j| state.full_get_token_data(i, j).ok())
                .filter(|token| token.id < first_special_token)
                .map(|token| token.p);
            transcript.push(&text, probabilities);
        }
        Ok(())
    }

    pub async fn transcribe_audio(
        &self,
        audio_data: Vec<f32>,
        language: Option<String>,
    ) -> Result<String> {
        self.transcribe_with_param_overrides(audio_data, language, false, None, |params| {
            params.set_temperature(0.3);
        }).await.map(|(text, _, _)| text)
    }
    
    pub async fn get_models_directory(&self) -> PathBuf {
        self.models_dir.clone()
    }

    /// Validate if a model file is a valid GGML file by checking its header
    async fn validate_model_file(&self, model_path: &PathBuf) -> Result<()> {
        use tokio::io::AsyncReadExt;

        let mut file = fs::File::open(model_path).await
            .map_err(|e| anyhow!("Failed to open model file: {}", e))?;

        // Read the first 8 bytes to check for GGML magic number
        let mut buffer = [0u8; 8];
        file.read_exact(&mut buffer).await
            .map_err(|e| anyhow!("Failed to read model file header: {}", e))?;

        // Check for GGML magic number (various versions and endianness)
        if buffer.starts_with(b"ggml") || buffer.starts_with(b"GGUF") || buffer.starts_with(b"ggmf") ||
           buffer.starts_with(b"lmgg") || buffer.starts_with(b"FUGU") || buffer.starts_with(b"fmgg") {
            Ok(())
        } else {
            Err(anyhow!("Invalid model file: missing GGML/GGUF magic number. Found: {:?}",
                       String::from_utf8_lossy(&buffer[..4])))
        }
    }

    pub async fn delete_model(&self, model_name: &str) -> Result<String> {
        let model_info = self
            .available_models
            .read()
            .await
            .get(model_name)
            .cloned()
            .ok_or_else(|| anyhow!("Model '{}' not found", model_name))?;
        if !model_info.path.starts_with(&self.models_dir) {
            return Err(anyhow!("Shared models are read-only and cannot be deleted"));
        }
        let is_corrupted = match &model_info.status {
            ModelStatus::Corrupted { .. } => true,
            ModelStatus::Available => false,
            other => {
                return Err(anyhow!(
                    "Can only delete corrupted or available models. Model '{}' has status: {:?}",
                    model_name, other
                ));
            }
        };
        if model_info.path.exists() {
            fs::remove_file(&model_info.path)
                .await
                .map_err(|e| anyhow!("Failed to delete file '{}': {}", model_info.path.display(), e))?;
        }
        if let Some(model) = self.available_models.write().await.get_mut(model_name) {
            model.status = ModelStatus::Missing;
        }
        Ok(if is_corrupted {
            format!("Successfully deleted corrupted model '{}'", model_name)
        } else {
            format!("Successfully deleted model '{}'", model_name)
        })
    }
    
    async fn reserve_active_download(&self, model_name: &str) -> Result<Arc<ActiveDownload>> {
        let mut active_downloads = self.active_downloads.lock().await;
        if active_downloads.contains_key(model_name) {
            return Err(anyhow!("Download already in progress for model: {}", model_name));
        }

        let (completion, _) = watch::channel(false);
        let active_download = Arc::new(ActiveDownload {
            cancellation: CancellationToken::new(),
            completion,
        });

        active_downloads.insert(model_name.to_string(), Arc::clone(&active_download));
        Ok(active_download)
    }

    async fn finish_download(
        &self,
        model_name: &str,
        active_download: &Arc<ActiveDownload>,
        file_path: &PathBuf,
        mut result: Result<()>,
    ) -> Result<()> {
        let active_owner_matches = {
            let active_downloads = self.active_downloads.lock().await;
            matches!(
                active_downloads.get(model_name),
                Some(current) if Arc::ptr_eq(current, active_download)
            )
        };
        if !active_owner_matches {
            log::warn!("Download owner for {} was no longer active during finalization", model_name);
            active_download.completion.send_replace(true);
            return result;
        }

        if result.is_ok() && !active_download.cancellation.is_cancelled() {
            result = self.validate_model_file(file_path).await;

            if result.is_ok() {
                let expected_min_size = WHISPER_MODEL_CATALOG
                    .iter()
                    .find(|model| model.0 == model_name)
                    .map(|model| ((model.2 as f64 * 0.9) as u64) * 1024 * 1024);

                result = match expected_min_size {
                    Some(expected_min_size) => match fs::metadata(file_path).await {
                        Ok(metadata) if metadata.len() >= expected_min_size => Ok(()),
                        Ok(metadata) => Err(anyhow!(
                            "Downloaded model file is too small: {} bytes (expected at least {} bytes)",
                            metadata.len(),
                            expected_min_size
                        )),
                        Err(e) => Err(anyhow!(
                            "Failed to read downloaded model file metadata: {}",
                            e
                        )),
                    },
                    None => Err(anyhow!(
                        "Unsupported model for download validation: {}",
                        model_name
                    )),
                };
            }
        }

        if result.is_err() && !active_download.cancellation.is_cancelled() && file_path.exists() {
            if let Err(e) = fs::remove_file(file_path).await {
                log::warn!("Failed to clean up failed download file: {}", e);
            } else {
                log::info!("Cleaned up failed download file: {}", file_path.display());
            }
        }

        let (released_active_owner, cancellation_won) = {
            let mut active_downloads = self.active_downloads.lock().await;
            match active_downloads.get(model_name) {
                Some(current) if Arc::ptr_eq(current, active_download) => {
                    if active_download.cancellation.is_cancelled() {
                        (false, true)
                    } else {
                        active_downloads.remove(model_name);
                        (true, false)
                    }
                }
                _ => {
                    log::warn!("Download owner for {} was no longer active during finalization", model_name);
                    (false, active_download.cancellation.is_cancelled())
                }
            }
        };

        if cancellation_won {
            result = Err(DownloadCancelled.into());
            if file_path.exists() {
                if let Err(e) = fs::remove_file(file_path).await {
                    log::warn!("Failed to clean up cancelled download file: {}", e);
                } else {
                    log::info!("Cleaned up cancelled download file: {}", file_path.display());
                }
            }

            let removed = {
                let mut active_downloads = self.active_downloads.lock().await;
                #[cfg(test)]
                if let Some(hook) = self.test_hook() {
                    hook.cancellation_first_lock_acquired.notify_one();
                    hook.continue_cancellation.notified().await;
                }

                let mut models = self.available_models.write().await;
                match active_downloads.get(model_name) {
                    Some(current) if Arc::ptr_eq(current, active_download) => {
                        if let Some(model_info) = models.get_mut(model_name) {
                            model_info.status = ModelStatus::Missing;
                        }
                        active_downloads.remove(model_name);
                        true
                    }
                    _ => false,
                }
            };
            if !removed {
                log::warn!("Download owner for {} was no longer active during cancellation cleanup", model_name);
            }
        } else if released_active_owner {
            let mut models = self.available_models.write().await;
            if let Some(model_info) = models.get_mut(model_name) {
                if result.is_ok() {
                    model_info.status = ModelStatus::Available;
                    model_info.path = file_path.clone();
                } else {
                    model_info.status = ModelStatus::Missing;
                }
            }
        }

        active_download.completion.send_replace(true);
        result
    }

    pub async fn download_model(&self, model_name: &str, progress_callback: Option<Box<dyn Fn(u8) + Send>>) -> Result<()> {
        let filename = WHISPER_MODEL_CATALOG
            .iter()
            .find(|(name, ..)| *name == model_name)
            .map(|(_, filename, ..)| *filename)
            .ok_or_else(|| anyhow!("Unsupported model: {}", model_name))?;
        let model_url = format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}", filename);
        self.download_model_from_url(model_name, &model_url, progress_callback).await
    }

    async fn download_model_from_url(
        &self,
        model_name: &str,
        model_url: &str,
        progress_callback: Option<Box<dyn Fn(u8) + Send>>,
    ) -> Result<()> {
        let active_download = self.reserve_active_download(model_name).await?;
        let file_path = self.models_dir.join(format!("ggml-{}.bin", model_name));

        let result = self
            .download_model_with_owner(
                model_name,
                model_url,
                &file_path,
                &active_download,
                progress_callback,
            )
            .await;

        self.finish_download(model_name, &active_download, &file_path, result)
            .await
    }

    async fn download_model_with_owner(
        &self,
        model_name: &str,
        model_url: &str,
        file_path: &PathBuf,
        active_download: &ActiveDownload,
        progress_callback: Option<Box<dyn Fn(u8) + Send>>,
    ) -> Result<()> {
        if active_download.cancellation.is_cancelled() {
            return Err(DownloadCancelled.into());
        }

        if !self.models_dir.exists() {
            fs::create_dir_all(&self.models_dir)
                .await
                .map_err(|e| anyhow!("Failed to create models directory: {}", e))?;
        }

        {
            let mut models = self.available_models.write().await;
            if let Some(model_info) = models.get_mut(model_name) {
                model_info.status = ModelStatus::Downloading { progress: 0 };
            }
        }

        let client = crate::http::download_client();
        let response = tokio::select! {
            biased;
            _ = active_download.cancellation.cancelled() => return Err(DownloadCancelled.into()),
            response = tokio::time::timeout(Duration::from_secs(30), client.get(model_url).send()) => response
                .map_err(|_| anyhow!("Download timed out waiting for response headers"))?
                .map_err(|e| anyhow!("Failed to start download: {}", e))?,
        };

        if !response.status().is_success() {
            return Err(anyhow!("Download failed with status: {}", response.status()));
        }

        let total_size = response.content_length().unwrap_or(0);
        let raw_file = fs::File::create(file_path)
            .await
            .map_err(|e| anyhow!("Failed to create file: {}", e))?;
        let mut file = tokio::io::BufWriter::with_capacity(
            crate::http::DOWNLOAD_WRITE_BUFFER,
            raw_file,
        );

        use futures_util::StreamExt;
        let mut stream = response.bytes_stream();
        let mut downloaded = 0u64;
        let mut last_progress_report = 0u8;
        let mut last_report_time = std::time::Instant::now();

        if let Some(ref callback) = progress_callback {
            callback(0);
        }

        loop {
            let chunk_result = tokio::select! {
                biased;
                _ = active_download.cancellation.cancelled() => return Err(DownloadCancelled.into()),
                chunk_result = stream.next() => chunk_result,
            };

            let Some(chunk_result) = chunk_result else {
                break;
            };

            if active_download.cancellation.is_cancelled() {
                return Err(DownloadCancelled.into());
            }

            let chunk = chunk_result.map_err(|e| anyhow!("Failed to read chunk: {}", e))?;
            file.write_all(&chunk)
                .await
                .map_err(|e| anyhow!("Failed to write chunk to file: {}", e))?;

            downloaded += chunk.len() as u64;
            let progress = if total_size > 0 {
                ((downloaded as f64 / total_size as f64) * 100.0) as u8
            } else {
                0
            };

            let time_since_last_report = last_report_time.elapsed().as_secs();
            if progress >= last_progress_report + 1 || progress == 100 || time_since_last_report >= 2 {
                let mut models = self.available_models.write().await;
                if let Some(model_info) = models.get_mut(model_name) {
                    model_info.status = ModelStatus::Downloading { progress };
                }

                if let Some(ref callback) = progress_callback {
                    callback(progress);
                }

                last_progress_report = progress;
                last_report_time = std::time::Instant::now();
            }
        }

        {
            let mut models = self.available_models.write().await;
            if let Some(model_info) = models.get_mut(model_name) {
                model_info.status = ModelStatus::Downloading { progress: 100 };
            }
        }

        if let Some(ref callback) = progress_callback {
            callback(100);
        }

        file.flush()
            .await
            .map_err(|e| anyhow!("Failed to flush file: {}", e))?;

        if active_download.cancellation.is_cancelled() {
            return Err(DownloadCancelled.into());
        }


        Ok(())
    }

    pub async fn cancel_download(&self, model_name: &str) -> Result<CancelDownloadOutcome> {
        self.cancel_download_with_timeout(model_name, CANCEL_DOWNLOAD_CLEANUP_TIMEOUT)
            .await
    }

    async fn cancel_download_with_timeout(
        &self,
        model_name: &str,
        cleanup_timeout: Duration,
    ) -> Result<CancelDownloadOutcome> {
        log::info!("Cancelling download for model: {}", model_name);

        let Some(active_download) = self.active_downloads.lock().await.get(model_name).cloned() else {
            return Ok(CancelDownloadOutcome::Cancelled);
        };

        active_download.cancellation.cancel();

        let mut completion = active_download.completion.subscribe();
        if !*completion.borrow() {
            match tokio::time::timeout(cleanup_timeout, completion.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    return Err(anyhow!("Download worker ended before completing cancellation cleanup"));
                }
                Err(_) => {
                    return Ok(CancelDownloadOutcome::Pending);
                }
            }
        }

        Ok(CancelDownloadOutcome::Cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::time::{timeout, Duration};

    fn tiny_model(models: &[ModelInfo]) -> &ModelInfo {
        models
            .iter()
            .find(|model| model.name == "tiny")
            .expect("tiny should be present in the Whisper model catalog")
    }

    #[tokio::test]
    async fn a_loaded_model_is_reused_only_if_it_is_the_configured_one() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();
        *engine.current_model.write().await = Some("base".to_string());

        assert_eq!(engine.load_configured_model(Some("base")).await.unwrap(), "base");
        assert_eq!(engine.load_configured_model(None).await.unwrap(), "base");
        let error = engine
            .load_configured_model(Some("tiny"))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("tiny") && error.contains("not downloaded"), "{error}");
    }

    #[tokio::test]
    async fn shared_model_discovery_prefers_owned_and_protects_shared_deletion() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let owned = dir.path().join("owned");
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let shared_model = shared.join("ggml-tiny.bin");
        let mut file = std::fs::File::create(&shared_model).unwrap();
        file.write_all(b"ggml\0\0\0\0").unwrap();
        file.set_len(75 * 1024 * 1024).unwrap();
        drop(file);
        let engine = WhisperEngine::new_with_models_dir(Some(owned.clone()))
            .unwrap()
            .with_shared_models_dir(Some(shared));

        let models = engine.discover_models().await.unwrap();
        assert_eq!(tiny_model(&models).path, shared_model);
        assert!(matches!(tiny_model(&models).status, ModelStatus::Available));
        assert!(engine
            .delete_model("tiny")
            .await
            .unwrap_err()
            .to_string()
            .contains("read-only"));
        assert_eq!(engine.get_models_directory().await, owned);

        std::fs::create_dir_all(&owned).unwrap();
        let owned_model = owned.join("ggml-tiny.bin");
        std::fs::File::create(&owned_model)
            .unwrap()
            .set_len(2 * 1024 * 1024)
            .unwrap();
        let models = engine.discover_models().await.unwrap();
        assert_eq!(tiny_model(&models).path, owned_model);
        assert!(!matches!(
            tiny_model(&models).status,
            ModelStatus::Available
        ));
        engine.delete_model("tiny").await.unwrap();
        assert!(!owned_model.exists());
        assert_eq!(
            std::fs::metadata(&shared_model).unwrap().len(),
            75 * 1024 * 1024
        );
    }

    #[tokio::test]
    async fn discover_models_keeps_active_downloads_downloading_before_a_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();

        let _active_download = engine.reserve_active_download("tiny").await.unwrap();
        engine.available_models.write().await.insert(
            "tiny".to_string(),
            ModelInfo {
                name: "tiny".to_string(),
                path: dir.path().join("ggml-tiny.bin"),
                size_mb: 75,
                accuracy: "Basic".to_string(),
                speed: "Fast".to_string(),
                status: ModelStatus::Downloading { progress: 42 },
                description: "test model".to_string(),
            },
        );

        let absent = engine.discover_models().await.unwrap();
        assert!(matches!(
            tiny_model(&absent).status,
            ModelStatus::Downloading { progress: 42 }
        ));

        std::fs::write(dir.path().join("ggml-tiny.bin"), b"").unwrap();
        let zero_byte = engine.discover_models().await.unwrap();
        assert!(matches!(
            tiny_model(&zero_byte).status,
            ModelStatus::Downloading { progress: 42 }
        ));

        std::fs::write(dir.path().join("ggml-tiny.bin"), [0_u8; 32]).unwrap();
        let partial = engine.discover_models().await.unwrap();
        assert!(matches!(
            tiny_model(&partial).status,
            ModelStatus::Downloading { progress: 42 }
        ));
    }

    #[tokio::test]
    async fn discover_models_uses_disk_state_after_a_download_is_no_longer_active() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();

        let model_path = dir.path().join("ggml-tiny.bin");
        std::fs::write(&model_path, b"").unwrap();
        let missing_models = engine.discover_models().await.unwrap();
        assert!(matches!(tiny_model(&missing_models).status, ModelStatus::Missing));

        std::fs::write(&model_path, vec![0_u8; 2 * 1024 * 1024]).unwrap();
        let corrupted_models = engine.discover_models().await.unwrap();

        assert!(matches!(
            tiny_model(&corrupted_models).status,
            ModelStatus::Corrupted { .. }
        ));
    }

    #[tokio::test]
    async fn finish_download_publishes_available_after_releasing_active_owner() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();
        let model_path = dir.path().join("ggml-tiny.bin");

        std::fs::write(&model_path, b"ggml\0\0\0\0").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&model_path)
            .unwrap()
            .set_len(68 * 1024 * 1024)
            .unwrap();

        engine.discover_models().await.unwrap();
        let active_download = engine.reserve_active_download("tiny").await.unwrap();
        let active_models = engine.discover_models().await.unwrap();
        assert!(matches!(
            tiny_model(&active_models).status,
            ModelStatus::Downloading { progress: 0 }
        ));

        engine
            .finish_download("tiny", &active_download, &model_path, Ok(()))
            .await
            .unwrap();

        assert!(!engine.active_downloads.lock().await.contains_key("tiny"));
        assert!(matches!(
            engine
                .available_models
                .read()
                .await
                .get("tiny")
                .expect("tiny should remain cached")
                .status,
            ModelStatus::Available
        ));

        let rediscovered_models = engine.discover_models().await.unwrap();
        assert!(matches!(
            tiny_model(&rediscovered_models).status,
            ModelStatus::Available
        ));
    }

    #[tokio::test]
    async fn finish_download_rejects_invalid_header_and_cleans_file() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();
        let model_path = dir.path().join("ggml-tiny.bin");
        std::fs::write(&model_path, b"not-a-model").unwrap();

        engine.discover_models().await.unwrap();
        let active_download = engine.reserve_active_download("tiny").await.unwrap();
        let error = engine
            .finish_download("tiny", &active_download, &model_path, Ok(()))
            .await
            .unwrap_err();

        assert!(error
            .to_string()
            .contains("Invalid model file: missing GGML/GGUF magic number"));
        assert!(!engine.active_downloads.lock().await.contains_key("tiny"));
        assert!(!model_path.exists());
        assert!(matches!(
            engine
                .available_models
                .read()
                .await
                .get("tiny")
                .expect("tiny should remain cached")
                .status,
            ModelStatus::Missing
        ));
    }

    #[tokio::test]
    async fn unsupported_download_does_not_leave_an_active_transfer() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();

        assert!(engine.download_model("not-a-model", None).await.is_err());
        assert!(!engine.active_downloads.lock().await.contains_key("not-a-model"));
    }

    #[tokio::test]
    async fn duplicate_download_reservation_is_rejected_while_the_first_owner_is_active() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();

        let _first_owner = engine.reserve_active_download("tiny").await.unwrap();
        assert!(engine.reserve_active_download("tiny").await.is_err());
    }

    #[tokio::test]
    async fn cancelled_finalization_holds_active_ownership_before_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Arc::new(WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap());
        engine.discover_models().await.unwrap();

        let active_download = engine.reserve_active_download("tiny").await.unwrap();
        active_download.cancellation.cancel();

        let hook = Arc::new(DownloadStateTestHook {
            cancellation_first_lock_acquired: tokio::sync::Notify::new(),
            continue_cancellation: tokio::sync::Notify::new(),
            discovery_active_lock_acquired: tokio::sync::Notify::new(),
            continue_discovery: tokio::sync::Notify::new(),
        });
        *engine.download_state_test_hook.lock().unwrap() = Some(Arc::clone(&hook));

        let finalization_engine = Arc::clone(&engine);
        let finalization_owner = Arc::clone(&active_download);
        let model_path = dir.path().join("ggml-tiny.bin");
        let finalization = tokio::spawn(async move {
            finalization_engine
                .finish_download(
                    "tiny",
                    &finalization_owner,
                    &model_path,
                    Err(DownloadCancelled.into()),
                )
                .await
        });

        timeout(
            Duration::from_secs(1),
            hook.cancellation_first_lock_acquired.notified(),
        )
        .await
        .expect("cancellation finalization should reach its first lock");

        let discovery_engine = Arc::clone(&engine);
        let discovery = tokio::spawn(async move { discovery_engine.discover_models().await });

        assert!(
            timeout(
                Duration::from_millis(100),
                hook.discovery_active_lock_acquired.notified(),
            )
            .await
            .is_err(),
            "discovery must wait for cancellation to release active ownership"
        );

        hook.continue_cancellation.notify_one();
        let finalization_result = timeout(Duration::from_secs(1), finalization)
            .await
            .expect("cancelled finalization should complete")
            .unwrap()
            .unwrap_err();
        assert!(is_download_cancelled(&finalization_result));

        timeout(
            Duration::from_secs(1),
            hook.discovery_active_lock_acquired.notified(),
        )
        .await
        .expect("discovery should acquire active ownership after cancellation finalizes");
        hook.continue_discovery.notify_one();

        let models = timeout(Duration::from_secs(1), discovery)
            .await
            .expect("discovery should complete")
            .unwrap()
            .unwrap();
        assert!(matches!(tiny_model(&models).status, ModelStatus::Missing));
        assert!(!engine.active_downloads.lock().await.contains_key("tiny"));
    }

    #[tokio::test]
    async fn cancelling_an_unresponsive_download_keeps_ownership_reserved() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();
        let active_download = engine.reserve_active_download("tiny").await.unwrap();

        let outcome = engine
            .cancel_download_with_timeout("tiny", Duration::from_millis(1))
            .await
            .expect("an unresponsive download should report cancellation pending");

        assert_eq!(outcome, CancelDownloadOutcome::Pending);
        assert!(active_download.cancellation.is_cancelled());
        assert!(matches!(
            engine.active_downloads.lock().await.get("tiny"),
            Some(current) if Arc::ptr_eq(current, &active_download)
        ));
        assert!(engine.reserve_active_download("tiny").await.is_err());
    }

    #[tokio::test]
    async fn late_cancellation_preserves_a_completed_model_state() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();
        let model_path = dir.path().join("ggml-tiny.bin");

        std::fs::write(&model_path, b"ggml\0\0\0\0").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&model_path)
            .unwrap()
            .set_len(68 * 1024 * 1024)
            .unwrap();

        engine.discover_models().await.unwrap();
        let active_download = engine.reserve_active_download("tiny").await.unwrap();
        engine
            .finish_download("tiny", &active_download, &model_path, Ok(()))
            .await
            .unwrap();

        assert_eq!(
            engine
                .cancel_download_with_timeout("tiny", Duration::from_millis(1))
                .await
                .unwrap(),
            CancelDownloadOutcome::Cancelled
        );
        assert!(matches!(
            tiny_model(&engine.discover_models().await.unwrap()).status,
            ModelStatus::Available
        ));
    }

    async fn stalled_http_server(
    ) -> (
        String,
        oneshot::Receiver<()>,
        oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (headers_sent, headers_ready) = oneshot::channel();
        let (release_body, body_released) = oneshot::channel();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            socket.read(&mut request).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            socket.flush().await.unwrap();
            headers_sent.send(()).unwrap();
            let _ = body_released.await;
            let _ = socket.write_all(b"test").await;
        });

        (format!("http://{address}/model.bin"), headers_ready, release_body, server)
    }

    async fn response_http_server(
        content_length: usize,
        body: &'static [u8],
    ) -> (
        String,
        oneshot::Receiver<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (request_sent, request_received) = oneshot::channel();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                let bytes_read = socket.read(&mut buffer).await.unwrap();
                if bytes_read == 0 {
                    break;
                }

                request.extend_from_slice(&buffer[..bytes_read]);
                if request.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            request_sent.send(request).unwrap();

            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
            socket.flush().await.unwrap();
        });

        (format!("http://{address}/model.bin"), request_received, server)
    }

    #[tokio::test]
    async fn downloaded_model_sends_user_agent_and_rejects_undersized_valid_header() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();
        engine.discover_models().await.unwrap();
        let (url, request, server) = response_http_server(8, b"ggml\0\0\0\0").await;

        let error = engine.download_model_from_url("tiny", &url, None).await.unwrap_err();
        let request = String::from_utf8(request.await.unwrap()).unwrap();
        server.await.unwrap();

        assert!(error.to_string().contains("too small"));
        assert!(request.to_ascii_lowercase().contains(&format!(
            "user-agent: meetily/{}",
            env!("CARGO_PKG_VERSION")
        )));
        assert!(!engine.active_downloads.lock().await.contains_key("tiny"));
        assert!(!dir.path().join("ggml-tiny.bin").exists());
        assert!(matches!(
            engine
                .available_models
                .read()
                .await
                .get("tiny")
                .expect("tiny should remain cached")
                .status,
            ModelStatus::Missing
        ));
    }


    #[tokio::test]
    async fn cancelling_a_stalled_download_waits_for_cleanup_before_retry_can_start() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Arc::new(WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap());
        let (url_a, headers_a, release_a, server_a) = stalled_http_server().await;

        let download_a_engine = Arc::clone(&engine);
        let download_a = tokio::spawn(async move {
            download_a_engine
                .download_model_from_url("tiny", &url_a, None)
                .await
        });

        timeout(Duration::from_secs(1), headers_a)
            .await
            .expect("first request should receive response headers")
            .unwrap();

        assert!(engine.active_downloads.lock().await.contains_key("tiny"));
        let status_while_active = engine.discover_models().await.unwrap();
        assert!(matches!(
            tiny_model(&status_while_active).status,
            ModelStatus::Downloading { progress: 0 }
        ));

        timeout(Duration::from_secs(1), engine.cancel_download("tiny"))
            .await
            .expect("cancellation should not wait for a stalled response body")
            .unwrap();

        let download_a_result = timeout(Duration::from_secs(1), download_a)
            .await
            .expect("cancelled worker should finish promptly")
            .unwrap();
        assert!(is_download_cancelled(&download_a_result.unwrap_err()));
        assert!(!engine.active_downloads.lock().await.contains_key("tiny"));
        assert!(!dir.path().join("ggml-tiny.bin").exists());

        let (url_b, headers_b, release_b, server_b) = stalled_http_server().await;
        let download_b_engine = Arc::clone(&engine);
        let download_b = tokio::spawn(async move {
            download_b_engine
                .download_model_from_url("tiny", &url_b, None)
                .await
        });
        timeout(Duration::from_secs(1), headers_b)
            .await
            .expect("retry should reserve the released model slot")
            .unwrap();
        assert!(engine.active_downloads.lock().await.contains_key("tiny"));

        timeout(Duration::from_secs(1), engine.cancel_download("tiny"))
            .await
            .expect("retry cancellation should also complete promptly")
            .unwrap();
        assert!(is_download_cancelled(
            &timeout(Duration::from_secs(1), download_b)
                .await
                .expect("retry worker should finish promptly")
                .unwrap()
                .unwrap_err()
        ));

        let _ = release_a.send(());
        let _ = release_b.send(());
        let _ = server_a.await;
        let _ = server_b.await;
    }

    #[tokio::test]
    async fn incomplete_response_cleans_partial_file_and_cache() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();
        let model_path = dir.path().join("ggml-tiny.bin");
        engine.discover_models().await.unwrap();
        let (url, _request, server) = response_http_server(8, b"ggml").await;

        let error = engine
            .download_model_from_url("tiny", &url, None)
            .await
            .unwrap_err();
        server.await.unwrap();

        assert!(error.to_string().contains("Failed to read chunk"));
        assert!(!engine.active_downloads.lock().await.contains_key("tiny"));
        assert!(!model_path.exists());
        assert!(matches!(
            engine
                .available_models
                .read()
                .await
                .get("tiny")
                .expect("tiny should remain cached")
                .status,
            ModelStatus::Missing
        ));

        let models = engine.discover_models().await.unwrap();
        assert!(matches!(tiny_model(&models).status, ModelStatus::Missing));
    }

    #[tokio::test]
    async fn terminal_download_error_releases_the_active_transfer() {
        let dir = tempfile::tempdir().unwrap();
        let engine = WhisperEngine::new_with_models_dir(Some(dir.path().to_path_buf())).unwrap();
        let model_path = dir.path().join("ggml-tiny.bin");
        std::fs::write(&model_path, vec![0_u8; 2 * 1024 * 1024]).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            socket.read(&mut request).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });

        assert!(engine
            .download_model_from_url("tiny", &format!("http://{address}/model.bin"), None)
            .await
            .is_err());
        server.await.unwrap();

        assert!(!engine.active_downloads.lock().await.contains_key("tiny"));
        assert!(!model_path.exists());
        let models = engine.discover_models().await.unwrap();
        assert!(matches!(tiny_model(&models).status, ModelStatus::Missing));
    }

    #[test]
    fn loop_retry_slices_covers_full_audio_and_respects_minimum_lengths() {
        let seg = |start_ms: f64, end_ms: f64| crate::audio::vad::SpeechSegment {
            samples: Vec::new(),
            start_timestamp_ms: start_ms,
            end_timestamp_ms: end_ms,
            confidence: 0.9,
        };

        // Single segment trimming >= 25% non-speech trims the tail.
        let ten_seconds = vec![0.1_f32; 160_000];
        let trimmed = WhisperEngine::loop_retry_slices(&ten_seconds, &[seg(0.0, 3_000.0)], 4).unwrap();
        assert_eq!(trimmed.len(), 1);
        assert_eq!(trimmed[0].len(), 48_000);

        // Single segment covering most of the chunk skips redundant re-decode.
        assert!(WhisperEngine::loop_retry_slices(&ten_seconds, &[seg(0.0, 9_000.0)], 4).is_none());

        // Multiple segments split at gap midpoints without dropping audio or creating <1.5s slices.
        let multi = WhisperEngine::loop_retry_slices(
            &ten_seconds,
            &[seg(0.0, 2_000.0), seg(3_000.0, 3_600.0), seg(4_000.0, 9_500.0)],
            usize::MAX,
        )
        .unwrap();
        assert_eq!(multi.len(), 2);
        assert_eq!(multi.iter().map(|s| s.len()).sum::<usize>(), ten_seconds.len());
        assert!(multi.iter().all(|s| s.len() >= 24_000));

        // Overlapping padded VAD spans split at the midpoint of the overlap.
        let overlap = WhisperEngine::loop_retry_slices(
            &ten_seconds,
            &[seg(0.0, 2_400.0), seg(2_200.0, 9_500.0)],
            usize::MAX,
        )
        .unwrap();
        assert_eq!(overlap.len(), 2);
        assert_eq!(overlap[0].len(), 36_800); // 2.3 s
        assert_eq!(overlap[0].len() + overlap[1].len(), ten_seconds.len());

        // The cap keeps the largest gaps and all of the audio.
        let thirty_seconds = vec![0.1_f32; 480_000];
        let pauses: Vec<_> = (0..10)
            .map(|i| {
                let start = f64::from(i) * 3_000.0;
                // Longer pauses follow segments 1, 4 and 7.
                let end = start + if i % 3 == 1 { 1_500.0 } else { 2_500.0 };
                seg(start, end)
            })
            .collect();
        let all =
            WhisperEngine::loop_retry_slices(&thirty_seconds, &pauses, usize::MAX).unwrap();
        assert_eq!(all.len(), 10);
        let capped = WhisperEngine::loop_retry_slices(&thirty_seconds, &pauses, 4).unwrap();
        assert_eq!(capped.len(), 4);
        assert_eq!(capped.iter().map(|s| s.len()).sum::<usize>(), thirty_seconds.len());
        assert!(capped.iter().all(|s| s.len() >= 24_000));
        assert_eq!(capped[0].len(), 84_000); // Midpoint of the 4.5 s to 6.0 s pause.
    }
}
