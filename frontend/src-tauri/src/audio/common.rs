use crate::api::TranscriptSegment;
use anyhow::Result;
use log::{debug, info};
use once_cell::sync::Lazy;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use uuid::Uuid;

static ENGINE_LIFECYCLE_LOCK: Lazy<Arc<AsyncMutex<()>>> =
    Lazy::new(|| Arc::new(AsyncMutex::new(())));

pub(crate) async fn acquire_engine_lifecycle_lock() -> OwnedMutexGuard<()> {
    ENGINE_LIFECYCLE_LOCK.clone().lock_owned().await
}

static BATCH_PROCESSING: Lazy<Arc<AsyncMutex<()>>> =
    Lazy::new(|| Arc::new(AsyncMutex::new(())));

pub(crate) fn try_batch_processing() -> Result<OwnedMutexGuard<()>, String> {
    BATCH_PROCESSING.clone().try_lock_owned()
        .map_err(|_| "Another audio processing job is in progress. Wait for it to finish.".into())
}

pub(crate) fn batch_processing_active() -> bool {
    BATCH_PROCESSING.clone().try_lock_owned().is_err()
}

/// Local engine used for a batch job (import or retranscription).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BatchEngine {
    Whisper,
    Parakeet,
    FunAsr,
    Nemotron,
    Cohere,
}

/// Input policy belongs to the backend, not to the shared Enhance workflow.
/// Context is a target for joining nearby speech; it never pads a model input
/// with invented audio or removes the pauses between utterances.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct EnhancementInputPolicy {
    pub context_target_ms: f64,
    pub max_input_samples: usize,
}

impl BatchEngine {
    pub(crate) fn enhancement_input_policy(self) -> EnhancementInputPolicy {
        match self {
            // Whisper encodes 30-second windows. Keep the short-phrase context
            // that passed the checked recording, without a live latency limit.
            Self::Whisper => EnhancementInputPolicy {
                context_target_ms: 8_000.0,
                max_input_samples: 30 * 16_000,
            },
            // The input limit is a bounded local ONNX memory budget, so long
            // continuous speech needs no Whisper-sized ceiling. Joining 30
            // seconds of context made the INT8 model skip whole clauses on
            // the checked call; 8 seconds kept more of the speech.
            Self::Parakeet => EnhancementInputPolicy {
                context_target_ms: 8_000.0,
                max_input_samples: 60 * 16_000,
            },
            // Native Nemotron supplies word times and bounds its own requests
            // to one minute, with shorter retries if alignment fails.
            Self::Nemotron => EnhancementInputPolicy {
                context_target_ms: 8_000.0,
                max_input_samples: 300 * 16_000,
            },
            // Cohere Transcribe 2 chunks internally in 35 s windows and
            // supplies native 10 ms word timestamps.
            Self::Cohere => EnhancementInputPolicy {
                context_target_ms: 8_000.0,
                max_input_samples: 300 * 16_000,
            },
            // Respect the actual helper protocol. FUN-ASR returns no word
            // times, so each input becomes one row; longer context made rows
            // coarser without better words on the checked recording.
            Self::FunAsr => EnhancementInputPolicy {
                context_target_ms: 8_000.0,
                max_input_samples: crate::funasr_engine::MAX_AUDIO_SAMPLES,
            },
        }
    }
    /// Map a transcript provider name to its batch engine. Unknown or missing
    /// providers use Whisper, as before.
    pub(crate) fn from_provider(provider: Option<&str>) -> Self {
        match provider {
            Some("parakeet") => Self::Parakeet,
            Some("funasr") => Self::FunAsr,
            Some("nemotron") => Self::Nemotron,
            Some("cohere") => Self::Cohere,
            _ => Self::Whisper,
        }
    }
}

/// Unload the transcription engine after a batch job (import or retranscription).
/// Skips unloading if a live recording is currently in progress, since recording
/// uses the same global engine instances.
pub(crate) async fn unload_engine_after_batch(engine: BatchEngine) {
    let _engine_lifecycle_guard = acquire_engine_lifecycle_lock().await;

    if crate::audio::recording_commands::is_recording().await {
        log::info!("Skipping model unload after batch: recording in progress");
        return;
    }

    match engine {
        BatchEngine::Parakeet => {
            use crate::parakeet_engine::commands::PARAKEET_ENGINE;
            let engine = {
                let guard = PARAKEET_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                guard.as_ref().cloned()
            };
            if let Some(e) = engine {
                e.unload_model().await;
            }
        }
        BatchEngine::FunAsr | BatchEngine::Nemotron | BatchEngine::Cohere => {
            // Batch helpers belong to the job and stop when its provider drops.
            // Never unload the global recording engine here.
        }
        BatchEngine::Whisper => {
            use crate::whisper_engine::commands::WHISPER_ENGINE;
            let engine = {
                let guard = WHISPER_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                guard.as_ref().cloned()
            };
            if let Some(e) = engine {
                e.unload_model().await;
            }
        }
    }
}

/// Load the exact requested or saved model in a job-owned FUN-ASR engine.
pub(crate) async fn get_or_init_funasr<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    requested_model: Option<&str>,
    language: Option<&str>,
) -> Result<Arc<crate::funasr_engine::FunAsrEngine>> {
    use crate::funasr_engine::commands::{batch_engine, configured_funasr_model, funasr_init};
    use tauri::Manager;
    crate::funasr_engine::normalize_language(language).map_err(anyhow::Error::msg)?;
    funasr_init().await.map_err(anyhow::Error::msg)?;
    let selected = match requested_model {
        Some(model) => model.to_string(),
        None => configured_funasr_model(
            crate::api::api::api_get_transcript_config(app.clone(), app.state(), None).await,
        )
        .map_err(anyhow::Error::msg)?,
    };
    let engine = batch_engine().map_err(anyhow::Error::msg)?;
    engine.load_selected_model(&selected).await?;
    Ok(engine)
}

/// Create transcript segments from transcription results.
/// Each tuple is (text, start_ms, end_ms) from VAD timestamps.
pub(crate) fn create_transcript_segments(
    transcripts: &[(String, f64, f64)],
) -> Vec<TranscriptSegment> {
    transcripts
        .iter()
        .map(|(text, start_ms, end_ms)| {
            let start_seconds = start_ms / 1000.0;
            let end_seconds = end_ms / 1000.0;
            let duration = end_seconds - start_seconds;

            TranscriptSegment {
                id: format!("transcript-{}", Uuid::new_v4()),
                text: text.trim().to_string(),
                timestamp: chrono::Utc::now().to_rfc3339(),
                audio_start_time: Some(start_seconds),
                audio_end_time: Some(end_seconds),
                duration: Some(duration),
                speaker_id: None,
                speaker_label: None,
                speaker_profile_id: None,
                speaker_source: None,
                speaker_color: None,
                is_overlap: Some(false),
                candidate_speaker_ids: None,
                diarization_status: Some("none".to_string()),
                diarization_method: None,
                diarization_confidence: None,
            }
        })
        .collect()
}

/// Write transcripts.json to a meeting folder (atomic write with temp file)
pub(crate) fn write_transcripts_json(folder: &Path, segments: &[TranscriptSegment]) -> Result<()> {
    let transcript_path = folder.join("transcripts.json");
    let temp_path = folder.join(".transcripts.json.tmp");

    let json = serde_json::json!({
        "version": "1.0",
        "last_updated": chrono::Utc::now().to_rfc3339(),
        "total_segments": segments.len(),
        "segments": segments.iter().enumerate().map(|(i, s)| {
            serde_json::json!({
                "id": s.id,
                "text": s.text,
                "timestamp": s.timestamp,
                "audio_start_time": s.audio_start_time,
                "audio_end_time": s.audio_end_time,
                "duration": s.duration,
                "sequence_id": i
            })
        }).collect::<Vec<_>>()
    });

    let json_string = serde_json::to_string_pretty(&json)?;
    std::fs::write(&temp_path, &json_string)?;
    std::fs::rename(&temp_path, &transcript_path)?;

    info!(
        "Wrote transcripts.json with {} segments to {}",
        segments.len(),
        transcript_path.display()
    );
    Ok(())
}

/// Split a long speech segment at the lowest-energy (silence) point near the target size.
///
/// Scans for 100ms windows with minimal RMS energy within +/-3 seconds of each target
/// split point. If no clear silence is found, falls back to a 1-second overlap split
/// to avoid cutting words at boundaries.
pub(crate) fn split_segment_at_silence(
    segment: &crate::audio::vad::SpeechSegment,
    max_samples: usize,
) -> Vec<crate::audio::vad::SpeechSegment> {
    const SAMPLE_RATE: usize = 16000;
    // 100ms window for energy measurement (1600 samples at 16kHz)
    const ENERGY_WINDOW: usize = SAMPLE_RATE / 10;
    // Search +/-3 seconds around the target split point
    const SEARCH_RADIUS: usize = SAMPLE_RATE * 3;
    // RMS threshold below which we consider a window "silent"
    const SILENCE_RMS_THRESHOLD: f32 = 0.02;
    // Overlap to use when no silence boundary is found (1 second)
    const FALLBACK_OVERLAP: usize = SAMPLE_RATE;

    let total = segment.samples.len();
    if total <= max_samples {
        return vec![segment.clone()];
    }

    let ms_per_sample =
        (segment.end_timestamp_ms - segment.start_timestamp_ms) / segment.samples.len() as f64;
    let mut result = Vec::new();
    let mut pos = 0usize;

    while pos < total {
        let remaining = total - pos;
        if remaining <= max_samples {
            // Last chunk - take everything remaining
            let chunk_samples = segment.samples[pos..].to_vec();
            let chunk_start_ms = segment.start_timestamp_ms + (pos as f64 * ms_per_sample);
            let chunk_end_ms = segment.end_timestamp_ms;
            result.push(crate::audio::vad::SpeechSegment {
                samples: chunk_samples,
                start_timestamp_ms: chunk_start_ms,
                end_timestamp_ms: chunk_end_ms,
                confidence: segment.confidence,
            });
            break;
        }

        // Target split point
        let target = pos + max_samples;

        // Search window: [target - SEARCH_RADIUS, target + SEARCH_RADIUS]
        let search_start = target.saturating_sub(SEARCH_RADIUS).max(pos + SAMPLE_RATE);
        let search_end = (target + SEARCH_RADIUS).min(total.saturating_sub(ENERGY_WINDOW));

        // Find the lowest-energy 100ms window in the search range
        let mut best_split = target.min(total); // fallback: exact target
        let mut best_rms = f32::MAX;

        if search_start + ENERGY_WINDOW <= search_end {
            let mut idx = search_start;
            while idx + ENERGY_WINDOW <= search_end {
                let window = &segment.samples[idx..idx + ENERGY_WINDOW];
                let rms = (window.iter().map(|s| s * s).sum::<f32>() / ENERGY_WINDOW as f32).sqrt();
                if rms < best_rms {
                    best_rms = rms;
                    best_split = idx + ENERGY_WINDOW / 2; // split at center of quiet window
                }
                // Step by 10ms (160 samples) for efficiency
                idx += SAMPLE_RATE / 100;
            }
        }

        let split_at = best_split;
        if best_rms <= SILENCE_RMS_THRESHOLD {
            debug!(
                "Splitting at silence boundary: sample {} (RMS={:.4})",
                split_at, best_rms
            );
        } else {
            debug!(
                "No silence found near target (best RMS={:.4}), splitting with overlap at sample {}",
                best_rms, split_at
            );
        }

        // Determine the actual end of this chunk (with overlap if no silence)
        let chunk_end = if best_rms > SILENCE_RMS_THRESHOLD {
            (split_at + FALLBACK_OVERLAP).min(total)
        } else {
            split_at
        };

        let chunk_samples = segment.samples[pos..chunk_end].to_vec();
        let chunk_start_ms = segment.start_timestamp_ms + (pos as f64 * ms_per_sample);
        let chunk_end_ms = segment.start_timestamp_ms + (chunk_end as f64 * ms_per_sample);

        result.push(crate::audio::vad::SpeechSegment {
            samples: chunk_samples,
            start_timestamp_ms: chunk_start_ms,
            end_timestamp_ms: chunk_end_ms,
            confidence: segment.confidence,
        });

        // Advance position to where the current chunk actually ends
        // to avoid transcribing the overlap region twice
        pos = chunk_end;
    }

    result
}

/// Read the configured model name for `provider_type` ("whisper" or "parakeet") from SQLite.
/// When `strict_whisper` is true, returns an error if the saved provider is not Whisper.
pub(crate) async fn get_configured_local_model<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    provider_type: &str,
    strict_whisper: bool,
) -> Result<String> {
    use tauri::Manager;
    let app_state = app
        .try_state::<crate::state::AppState>()
        .ok_or_else(|| anyhow::anyhow!("App state not available"))?;

    let result: Option<(String, String)> =
        sqlx::query_as("SELECT provider, model FROM transcript_settings WHERE id = '1'")
            .fetch_optional(app_state.db_manager.pool())
            .await
            .map_err(|e| anyhow::anyhow!("Failed to query transcript config: {}", e))?;

    let default_model = if provider_type == "parakeet" {
        crate::config::DEFAULT_PARAKEET_MODEL
    } else {
        crate::config::DEFAULT_WHISPER_MODEL
    };

    match result {
        Some((provider, model)) => {
            let matches = (provider_type == "whisper"
                && (provider == "localWhisper" || provider == "whisper"))
                || (provider_type == "parakeet" && provider == "parakeet");
            if matches {
                Ok(model)
            } else if strict_whisper && provider_type == "whisper" {
                Err(anyhow::anyhow!(
                    "Retranscription requires Whisper. Current provider '{}' does not support retranscription with language selection.",
                    provider
                ))
            } else {
                Ok(default_model.to_string())
            }
        }
        None => Ok(default_model.to_string()),
    }
}

/// Get or initialize the Whisper engine and ensure `requested_model` (or configured model) is loaded.
pub(crate) async fn get_or_init_whisper<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    requested_model: Option<&str>,
    strict_config: bool,
) -> Result<std::sync::Arc<crate::whisper_engine::WhisperEngine>> {
    use crate::whisper_engine::commands::WHISPER_ENGINE;
    let engine = WHISPER_ENGINE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Whisper engine not initialized"))?;

    let target_model = match requested_model {
        Some(model) => model.to_string(),
        None => get_configured_local_model(app, "whisper", strict_config).await?,
    };
    if engine.get_current_model().await.as_deref() != Some(target_model.as_str()) {
        if let Err(e) = engine.discover_models().await {
            log::warn!("Whisper model discovery error (continuing): {}", e);
        }
        engine
            .load_model(&target_model)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to load Whisper model '{}': {}", target_model, e))?;
    }
    Ok(engine)
}

/// Get or initialize the Parakeet engine and ensure `requested_model` (or configured model) is loaded.
pub(crate) async fn get_or_init_parakeet<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    requested_model: Option<&str>,
) -> Result<std::sync::Arc<crate::parakeet_engine::ParakeetEngine>> {
    use crate::parakeet_engine::commands::PARAKEET_ENGINE;
    let engine = PARAKEET_ENGINE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Parakeet engine not initialized"))?;

    let target_model = match requested_model {
        Some(model) => model.to_string(),
        None => get_configured_local_model(app, "parakeet", false).await?,
    };
    if engine.get_current_model().await.as_deref() != Some(target_model.as_str()) {
        if let Err(e) = engine.discover_models().await {
            log::warn!("Parakeet model discovery error (continuing): {}", e);
        }
        engine
            .load_model(&target_model)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to load Parakeet model '{}': {}", target_model, e))?;
    }
    Ok(engine)
}

/// Log summary statistics for a batch of VAD speech segments.
pub(crate) fn log_vad_stats<T: std::ops::Deref<Target = crate::audio::vad::SpeechSegment>>(
    segments: &[T],
    duration_seconds: f64,
) {
    if segments.is_empty() {
        return;
    }
    let mut total_ms = 0.0f64;
    let mut min_ms = f64::INFINITY;
    let mut max_ms = f64::NEG_INFINITY;
    for s in segments {
        let d = s.end_timestamp_ms - s.start_timestamp_ms;
        total_ms += d;
        min_ms = min_ms.min(d);
        max_ms = max_ms.max(d);
    }
    info!(
        "VAD segment stats: avg={:.0}ms, min={:.0}ms, max={:.0}ms, total_speech={:.1}s/{:.1}s ({:.0}%)",
        total_ms / segments.len() as f64,
        min_ms,
        max_ms,
        total_ms / 1000.0,
        duration_seconds,
        (total_ms / 1000.0 / duration_seconds) * 100.0
    );
}

/// Initialized local engine for batch transcription (import and retranscription).
pub(crate) enum BatchTranscriber {
    Whisper(std::sync::Arc<crate::whisper_engine::WhisperEngine>),
    Parakeet(std::sync::Arc<crate::parakeet_engine::ParakeetEngine>),
    FunAsr(crate::audio::transcription::FunAsrProvider),
    Nemotron(crate::nemotron::NemotronProvider),
    Cohere(crate::cohere::CohereProvider),
}

impl BatchTranscriber {
    pub(crate) async fn init<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        engine: BatchEngine,
        model: Option<&str>,
        language: Option<&str>,
        strict_whisper: bool,
    ) -> Result<Self> {
        Ok(match engine {
            BatchEngine::Whisper => {
                Self::Whisper(get_or_init_whisper(app, model, strict_whisper).await?)
            }
            BatchEngine::Parakeet => Self::Parakeet(get_or_init_parakeet(app, model).await?),
            BatchEngine::FunAsr => Self::FunAsr(crate::audio::transcription::FunAsrProvider::new(
                get_or_init_funasr(app, model, language).await?,
            )),
            BatchEngine::Nemotron => Self::Nemotron(
                crate::nemotron::configured_provider(app, model)
                    .await
                    .map_err(anyhow::Error::msg)?,
            ),
            BatchEngine::Cohere => Self::Cohere(
                crate::cohere::configured_provider(app, model)
                    .await
                    .map_err(anyhow::Error::msg)?,
            ),
        })
    }

    pub(crate) async fn effective_model(&self, fallback: Option<String>) -> Option<String> {
        match self {
            Self::Whisper(e) => e.get_current_model().await,
            Self::Parakeet(e) => e.get_current_model().await,
            _ => fallback,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_engine_lifecycle_lock_serializes_acquirers() {
        let guard = acquire_engine_lifecycle_lock().await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (acquired_tx, mut acquired_rx) = tokio::sync::oneshot::channel();
        let waiter = tokio::spawn(async {
            started_tx.send(()).unwrap();
            let _guard = acquire_engine_lifecycle_lock().await;
            acquired_tx.send(()).unwrap();
        });

        started_rx.await.unwrap();
        assert!(acquired_rx.try_recv().is_err());
        drop(guard);

        acquired_rx.await.unwrap();
        waiter.await.unwrap();
    }
}
