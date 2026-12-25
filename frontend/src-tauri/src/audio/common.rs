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

/// Unload the shared engine that recordings and batch jobs use. It takes no lifecycle
/// lock and ignores active recordings, so the recording stop path can call it.
pub(crate) async fn unload_shared_engine(engine: BatchEngine) {
    match engine {
        BatchEngine::Parakeet => {
            let engine = crate::parakeet_engine::commands::PARAKEET_ENGINE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(engine) = engine {
                engine.unload_model().await;
            }
        }
        BatchEngine::Whisper => {
            let engine = crate::whisper_engine::commands::WHISPER_ENGINE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(engine) = engine {
                engine.unload_model().await;
            }
        }
        BatchEngine::FunAsr | BatchEngine::Nemotron | BatchEngine::Cohere => {
            // Batch helpers belong to the job and stop when its provider drops.
            // Never unload the global recording engine here.
        }
    }
}

/// Unload the transcription engine after a batch job (import or retranscription).
/// Skips unloading if a live recording is currently in progress, since recording
/// uses the same global engine instances.
pub(crate) async fn unload_engine_after_batch(engine: BatchEngine) {
    let _engine_lifecycle_guard = acquire_engine_lifecycle_lock().await;

    if crate::audio::recording_commands::is_recording().await {
        info!("Skipping model unload after batch: recording in progress");
        return;
    }
    unload_shared_engine(engine).await;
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

    let rows = segments
        .iter()
        .enumerate()
        .map(|(i, segment)| -> Result<serde_json::Value> {
            let mut row = serde_json::to_value(segment)?;
            row["sequence_id"] = i.into();
            Ok(row)
        })
        .collect::<Result<Vec<_>>>()?;
    let json = serde_json::json!({
        "version": "1.0",
        "last_updated": chrono::Utc::now().to_rfc3339(),
        "total_segments": segments.len(),
        "segments": rows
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
/// split point, and cuts at the centre of the quietest one. The parts do not overlap.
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
                "No silence found near target (best RMS={:.4}), splitting at the quietest sample {}",
                best_rms, split_at
            );
        }

        let chunk_samples = segment.samples[pos..split_at].to_vec();
        let chunk_start_ms = segment.start_timestamp_ms + (pos as f64 * ms_per_sample);
        let chunk_end_ms = segment.start_timestamp_ms + (split_at as f64 * ms_per_sample);

        result.push(crate::audio::vad::SpeechSegment {
            samples: chunk_samples,
            start_timestamp_ms: chunk_start_ms,
            end_timestamp_ms: chunk_end_ms,
        });

        pos = split_at;
    }

    result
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

    #[test]
    fn noisy_speech_is_cut_at_the_quietest_window() {
        // Noise above the silence threshold everywhere, with one quieter window at 24 s.
        let mut samples = vec![0.5f32; 30 * 16000];
        let quiet = 24 * 16000;
        samples[quiet..quiet + 1600].fill(0.1);
        let segment = crate::audio::vad::SpeechSegment {
            samples: samples.clone(),
            start_timestamp_ms: 0.0,
            end_timestamp_ms: 30_000.0,
        };

        let parts = split_segment_at_silence(&segment, 25 * 16000);

        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].samples.len(), quiet + 800);
        assert_eq!(parts[0].end_timestamp_ms, parts[1].start_timestamp_ms);
        let joined: Vec<f32> = parts.into_iter().flat_map(|part| part.samples).collect();
        assert_eq!(joined, samples);
    }

    #[test]
    fn exported_transcripts_keep_speaker_labels() {
        let directory = tempfile::tempdir().unwrap();
        let mut segments = create_transcript_segments(&[("Hello".to_string(), 0.0, 1000.0)]);
        segments[0].speaker_label = Some("Alice".to_string());
        segments[0].candidate_speaker_ids = Some(vec!["alice".to_string()]);

        write_transcripts_json(directory.path(), &segments).unwrap();

        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(directory.path().join("transcripts.json")).unwrap(),
        )
        .unwrap();
        let row = &saved["segments"][0];
        assert_eq!(row["speaker_label"], "Alice");
        assert_eq!(row["candidate_speaker_ids"], serde_json::json!(["alice"]));
        assert_eq!(row["diarization_status"], "none");
        assert_eq!(row["sequence_id"], 0);
    }
}
