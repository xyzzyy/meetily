// Retranscription module - allows re-processing stored audio with different settings

use super::common::{create_transcript_segments, log_vad_stats, write_transcripts_json, BatchTranscriber};
use super::constants::AUDIO_EXTENSIONS;
use crate::state::AppState;
use anyhow::{anyhow, Result};
use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::collections::HashMap;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// The active meeting remains available when the webview reloads.
static RETRANSCRIPTION_MEETING: Mutex<Option<String>> = Mutex::new(None);
static RETRANSCRIPTION_OUTCOMES: LazyLock<Mutex<HashMap<String, &'static str>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Global flag to signal cancellation
static RETRANSCRIPTION_CANCELLED: AtomicBool = AtomicBool::new(false);

/// Active per-operation cancellation token for concurrent prepare/VAD stages.
static ACTIVE_OP_CANCELLED: Mutex<Option<std::sync::Arc<AtomicBool>>> = Mutex::new(None);

/// Keep the active meeting until the background job ends, including on failure.
struct RetranscriptionGuard;

impl RetranscriptionGuard {
    fn acquire(meeting_id: &str) -> Result<Self, String> {
        let mut active = RETRANSCRIPTION_MEETING.lock().unwrap_or_else(|error| error.into_inner());
        if active.is_some() {
            return Err("Retranscription already in progress".to_string());
        }
        *active = Some(meeting_id.to_string());
        Ok(RetranscriptionGuard)
    }
}

impl Drop for RetranscriptionGuard {
    fn drop(&mut self) {
        *RETRANSCRIPTION_MEETING.lock().unwrap_or_else(|error| error.into_inner()) = None;
    }
}

/// Detect short speech spans, then keep nearby phrases and pauses together.
/// This is recording preparation, so all Enhance engines use the same rule.
const ENHANCEMENT_VAD_REDEMPTION_TIME_MS: u32 = 500;

/// Progress update emitted during retranscription
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionProgress {
    pub meeting_id: String,
    pub stage: String, // "decoding", "transcribing", "saving"
    pub progress_percentage: u32,
    pub message: String,
}

/// Result of retranscription
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionResult {
    pub meeting_id: String,
    pub segments_count: usize,
    pub duration_seconds: f64,
    pub language: Option<String>,
    pub review_id: String,
    pub warning: Option<String>,
}

/// Error during retranscription
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionError {
    pub meeting_id: String,
    pub error: String,
    pub cancelled: bool,
}

/// Check if retranscription is currently in progress
pub fn is_retranscription_in_progress() -> bool {
    RETRANSCRIPTION_MEETING.lock().unwrap_or_else(|error| error.into_inner()).is_some()
}

/// Cancel ongoing retranscription
pub fn cancel_retranscription() {
    RETRANSCRIPTION_CANCELLED.store(true, Ordering::SeqCst);
    if let Some(op) = ACTIVE_OP_CANCELLED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
    {
        op.store(true, Ordering::SeqCst);
    }
}

/// Start retranscription of a meeting's audio
pub async fn start_retranscription<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    language: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    assign_speakers: bool,
    preserve_speakers: bool,
) -> Result<RetranscriptionResult> {
    let _speaker_operation = crate::diarization::operations::try_meeting_edit(&meeting_id)
        .map_err(|error| anyhow!(error))?;

    let _processing = if assign_speakers {
        let state = app.state::<AppState>();
        let settings =
            crate::database::repositories::diarization::DiarizationRepository::get_settings(
                state.speaker_store.pool(),
            )
            .await?;
        if settings.enabled == 0 {
            return Err(anyhow!("Enable speaker labels before assigning speakers."));
        }
        Some(
            crate::diarization::operations::try_processing_slot()
                .map_err(|error| anyhow!(error))?,
        )
    } else {
        None
    };
    let batch_engine = super::common::BatchEngine::from_provider(provider.as_deref());
    let result = run_retranscription(
        app.clone(),
        meeting_id.clone(),
        meeting_folder_path,
        language,
        model,
        provider,
        assign_speakers,
        preserve_speakers,
    )
    .await;

    // Unload the engine after the batch job (success, failure, or cancellation)
    super::common::unload_engine_after_batch(batch_engine).await;

    result
}

/// Find audio file in meeting folder
/// Tries common names first, then scans for any file with an audio extension
fn find_audio_file(folder: &Path) -> Result<PathBuf> {
    let candidates = [
        "audio.mp4",
        "audio.m4a",
        "audio.wav",
        "audio.mp3",
        "audio.flac",
        "audio.ogg",
        "recording.mp4",
        "audio.mkv",
        "audio.webm",
        "audio.wma",
    ];

    for name in candidates {
        let path = folder.join(name);
        if path.exists() {
            return Ok(path);
        }
    }

    // Fallback: scan folder for any file with an audio extension
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(ext) = path.extension() {
                let ext = ext.to_string_lossy().to_lowercase();
                if AUDIO_EXTENSIONS.contains(&ext.as_str()) {
                    return Ok(path);
                }
            }
        }
    }

    Err(anyhow!("No audio file found in: {}", folder.display()))
}

/// Internal function to run retranscription
async fn run_retranscription<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    language: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    assign_speakers: bool,
    preserve_speakers: bool,
) -> Result<RetranscriptionResult> {
    let folder_path = PathBuf::from(&meeting_folder_path);
    let audio_path = find_audio_file(&folder_path)?;
    let original = crate::diarization::finalize::load_transcripts(
        app.state::<AppState>().db_manager.pool(),
        &meeting_id,
    )
    .await?;

    let batch_engine = super::common::BatchEngine::from_provider(provider.as_deref());
    let use_nemotron = batch_engine == super::common::BatchEngine::Nemotron;

    info!(
        "Starting retranscription for meeting {} with language {:?}, model {:?}, provider {:?}",
        meeting_id, language, model, provider
    );

    // Emit progress: decoding
    emit_progress(&app, &meeting_id, "decoding", 5, "Decoding audio file...");

    // Check for cancellation
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }

    // Decode the audio file (CPU-intensive, run in blocking task)
    let path_for_decode = audio_path.clone();
    let decoded = tokio::task::spawn_blocking(move || {
        super::enhancement::decode_enhancement_audio(&path_for_decode)
    })
    .await
    .map_err(|e| anyhow!("Decode task panicked: {}", e))??;
    let duration_seconds = decoded.duration_seconds;

    info!(
        "Decoded audio: {:.2}s, {}Hz, {} channels",
        duration_seconds, decoded.sample_rate, decoded.channels
    );

    emit_progress(
        &app,
        &meeting_id,
        "decoding",
        15,
        "Converting audio format...",
    );

    // Check for cancellation
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }

    if use_nemotron && assign_speakers {
        // Convert to 16kHz mono format (CPU-intensive, run in blocking task)
        let audio_samples = tokio::task::spawn_blocking(move || decoded.to_whisper_format())
            .await
            .map_err(|e| anyhow!("Resample task panicked: {}", e))?;
        info!(
            "Converted to 16kHz mono format: {} samples",
            audio_samples.len()
        );
        let (transcripts, analysis) =
            nemotron_with_speakers(&app, &meeting_id, &folder_path, model.as_deref(), &audio_samples, language.as_deref())
                .await?;
        let transcript_sources = vec![None; transcripts.len()];
        return save_retranscription(
            &app,
            meeting_id,
            meeting_folder_path,
            original,
            duration_seconds,
            language,
            transcripts,
            Some(analysis),
            transcript_sources,
            provider,
            model,
            preserve_speakers,
        )
        .await;
    }

    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }

    // Compute mixed-capture decision once off the async thread, then run speaker
    // diarization and VAD concurrently because they are independent.
    let decoded = std::sync::Arc::new(decoded);
    let decoded_for_mixed = decoded.clone();
    let use_mixed = tokio::task::spawn_blocking(move || {
        super::enhancement::use_mixed_capture(&decoded_for_mixed)
    })
    .await
    .map_err(|e| anyhow!("Capture check panicked: {}", e))?;

    if assign_speakers {
        emit_progress(
            &app,
            &meeting_id,
            "speakers",
            18,
            "Identifying speakers and detecting speech...",
        );
    } else {
        emit_progress(&app, &meeting_id, "vad", 20, "Detecting speech segments...");
    }

    let app_for_vad = app.clone();
    let meeting_id_for_vad = meeting_id.clone();
    let redemption_time_ms = ENHANCEMENT_VAD_REDEMPTION_TIME_MS;
    let known_speech = original.clone();
    let decoded_for_vad = decoded.clone();
    // Per-operation cancellation flag so either branch failing (or cancel_retranscription)
    // stops the other branch immediately, and `tokio::join!` waits for both workers
    // before releasing the retranscription processing lock.
    let op_cancelled = std::sync::Arc::new(AtomicBool::new(
        RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst),
    ));
    {
        let mut slot = ACTIVE_OP_CANCELLED
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *slot = Some(op_cancelled.clone());
    }
    struct ActiveOpCancelGuard;
    impl Drop for ActiveOpCancelGuard {
        fn drop(&mut self) {
            let mut slot = ACTIVE_OP_CANCELLED
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *slot = None;
        }
    }
    let _active_op_guard = ActiveOpCancelGuard;
    // Re-check after publishing to avoid missing a concurrent cancel_retranscription().
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        op_cancelled.store(true, Ordering::SeqCst);
    }
    let op_cancelled_for_speakers = op_cancelled.clone();
    let op_cancelled_for_vad = op_cancelled.clone();
    let first_failure = std::sync::Arc::new(Mutex::new(None::<&'static str>));
    let first_failure_for_speakers = first_failure.clone();
    let first_failure_for_vad = first_failure.clone();

    let speakers_fut = async {
        let res = if assign_speakers {
            crate::diarization::finalize::prepare_enhancement(
                &app,
                &meeting_id,
                &folder_path,
                use_mixed,
                &op_cancelled_for_speakers,
            )
            .await
            .map(Some)
        } else {
            Ok::<_, anyhow::Error>(None)
        };
        if res.is_err() {
            let mut slot = first_failure_for_speakers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some("speakers");
            }
            op_cancelled_for_speakers.store(true, Ordering::SeqCst);
        }
        res
    };

    let vad_fut = async {
        let res = tokio::task::spawn_blocking(move || {
            let on_progress = |vad_progress, segments_found| {
                if op_cancelled_for_vad.load(Ordering::SeqCst) {
                    return false;
                }
                let overall_progress = 20 + (vad_progress as f32 * 0.05) as u32;
                emit_progress(
                    &app_for_vad,
                    &meeting_id_for_vad,
                    "vad",
                    overall_progress,
                    &format!(
                        "Detecting speech segments... {}% ({} found)",
                        vad_progress, segments_found
                    ),
                );
                !op_cancelled_for_vad.load(Ordering::SeqCst)
            };
            super::enhancement::recognition_inputs_with_mode(
                &decoded_for_vad,
                batch_engine,
                redemption_time_ms,
                &known_speech,
                use_mixed,
                on_progress,
            )
        })
        .await
        .map_err(|e| anyhow!("VAD task panicked: {}", e))
        .and_then(|inner| inner.map_err(|e| anyhow!("VAD processing failed: {}", e)));
        if res.is_err() {
            let mut slot = first_failure_for_vad
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some("vad");
            }
            op_cancelled.store(true, Ordering::SeqCst);
        }
        res
    };

    let (speakers_res, vad_res) = tokio::join!(speakers_fut, vad_fut);
    drop(_active_op_guard);
    let (speaker_analysis, speech_segments) =
        if *first_failure.lock().unwrap_or_else(|e| e.into_inner()) == Some("vad") {
            let speech_segments = vad_res?;
            let speaker_analysis = speakers_res?;
            (speaker_analysis, speech_segments)
        } else {
            let speaker_analysis = speakers_res?;
            let speech_segments = vad_res?;
            (speaker_analysis, speech_segments)
        };

    let total_segments = speech_segments.len();
    info!(
        "VAD detected {} speech segments (redemption_time={}ms)",
        total_segments, redemption_time_ms
    );
    log_vad_stats(&speech_segments, duration_seconds);

    if total_segments == 0 {
        warn!("No speech detected in audio");
        return Err(anyhow!("No speech detected in audio file"));
    }

    emit_progress(
        &app,
        &meeting_id,
        "transcribing",
        25,
        "Loading transcription engine...",
    );

    let transcriber =
        BatchTranscriber::init(&app, batch_engine, model.as_deref(), language.as_deref(), true)
            .await?;

    let mut processable_segments = Vec::new();
    for segment in &speech_segments {
        processable_segments.extend(
            super::enhancement::input_chunks(
                segment,
                batch_engine.enhancement_input_policy().max_input_samples,
            )
            .into_iter()
            .map(|chunk| super::enhancement::RecognitionInput {
                segment: chunk,
                source: segment.source.clone(),
            }),
        );
    }

    let processable_count = processable_segments.len();
    info!("Processing {} segments (after splitting)", processable_count);

    let mut all_transcripts: Vec<(String, f64, f64)> = Vec::new();
    let mut total_confidence = 0.0f32;
    let mut transcript_sources = Vec::new();

    for (i, segment) in processable_segments.iter().enumerate() {
        if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
            return Err(anyhow!("Retranscription cancelled"));
        }

        let progress = 25 + ((i as f32 / processable_count as f32) * 55.0) as u32;
        let segment_duration_sec = (segment.end_timestamp_ms - segment.start_timestamp_ms) / 1000.0;
        emit_progress(
            &app,
            &meeting_id,
            "transcribing",
            progress,
            &format!(
                "Transcribing segment {} of {} ({:.1}s)...",
                i + 1,
                processable_count,
                segment_duration_sec
            ),
        );

        if segment.samples.len() < 1600 {
            continue;
        }

        let offset_words = |words: Vec<(String, f64, f64)>| {
            let shifted = words
                .into_iter()
                .map(|(text, start, end)| {
                    (
                        text,
                        segment.start_timestamp_ms + start,
                        segment.start_timestamp_ms + end,
                    )
                })
                .collect();
            super::enhancement::nemotron_rows(
                shifted,
                speaker_analysis.as_ref(),
                segment.source.as_deref(),
            )
        };

        let (rows, confidence) = match &transcriber {
            BatchTranscriber::Nemotron(provider) => {
                let words = provider
                    .transcribe_words(&segment.samples, language.as_deref())
                    .await
                    .map_err(|e| anyhow!("Nemotron transcription failed on segment {i}: {e}"))?;
                (offset_words(words), 0.9f32)
            }
            BatchTranscriber::Cohere(provider) => {
                let words = provider
                    .transcribe_words(
                        &segment.samples,
                        language.as_deref(),
                        Some(&RETRANSCRIPTION_CANCELLED),
                    )
                    .await
                    .map_err(|e| anyhow!("Cohere Transcribe 2 failed on segment {i}: {e}"))?;
                (offset_words(words), 0.9f32)
            }
            BatchTranscriber::FunAsr(provider) => {
                use crate::audio::transcription::TranscriptionProvider;
                let result = provider
                    .transcribe(segment.samples.clone(), language.clone())
                    .await
                    .map_err(|e| anyhow!("FUN-ASR transcription failed on segment {i}: {e}"))?;
                let rows = super::enhancement::untimed_row(
                    result.text,
                    segment.start_timestamp_ms,
                    segment.end_timestamp_ms,
                )
                .into_iter()
                .collect();
                (rows, 0.9f32)
            }
            BatchTranscriber::Parakeet(engine) => {
                let result = engine
                    .transcribe_audio_timed(segment.samples.clone())
                    .await
                    .map_err(|error| {
                        anyhow!("Parakeet transcription failed on segment {i}: {error}")
                    })?;
                let rows = if result.text.trim().is_empty() {
                    Vec::new()
                } else {
                    super::enhancement::parakeet_rows(
                        &result,
                        segment.start_timestamp_ms,
                        segment.end_timestamp_ms - segment.start_timestamp_ms,
                        speaker_analysis.as_ref(),
                        segment.source.as_deref(),
                    )?
                };
                (rows, 0.9f32)
            }
            BatchTranscriber::Whisper(engine) => {
                let (text, confidence, _) = engine
                    .transcribe_batch_audio_with_confidence(
                        segment.samples.clone(),
                        language.clone(),
                    )
                    .await
                    .map_err(|error| {
                        anyhow!("Whisper transcription failed on segment {i}: {error}")
                    })?;
                let rows: Vec<_> = super::enhancement::untimed_row(
                    text,
                    segment.start_timestamp_ms,
                    segment.end_timestamp_ms,
                )
                .into_iter()
                .collect();
                (rows, confidence)
            }
        };
        total_confidence += confidence * rows.len() as f32;
        transcript_sources.extend(std::iter::repeat(segment.source.clone()).take(rows.len()));
        all_transcripts.extend(rows);
    }
    let mut ordered: Vec<_> = all_transcripts
        .into_iter()
        .zip(transcript_sources)
        .collect();
    ordered.sort_by(|a, b| a.0 .1.total_cmp(&b.0 .1).then(a.1.cmp(&b.1)));
    let (all_transcripts, transcript_sources): (Vec<_>, Vec<_>) = ordered.into_iter().unzip();

    let transcribed_count = all_transcripts.len();
    let avg_confidence = if transcribed_count > 0 {
        total_confidence / transcribed_count as f32
    } else {
        0.0
    };

    info!(
        "Transcription complete: {} segments transcribed out of {}, avg confidence: {:.2}",
        transcribed_count, processable_count, avg_confidence
    );

    let effective_model = transcriber.effective_model(model).await;
    save_retranscription(
        &app,
        meeting_id,
        meeting_folder_path,
        original,
        duration_seconds,
        language,
        all_transcripts,
        speaker_analysis,
        transcript_sources,
        provider,
        effective_model,
        preserve_speakers,
    )
    .await
}

/// Transcribes the whole recording with Nemotron, using the speakers the model
/// finds. Rows come from its word times and end where the speaker changes.
async fn nemotron_with_speakers<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    folder_path: &Path,
    model: Option<&str>,
    audio_samples: &[f32],
    language: Option<&str>,
) -> Result<(
    Vec<(String, f64, f64)>,
    crate::diarization::finalize::EnhancementSpeakerAnalysis,
)> {
    emit_progress(app, meeting_id, "transcribing", 25, "Loading Nemotron...");
    let provider = crate::nemotron::configured_provider(app, model)
        .await
        .map_err(anyhow::Error::msg)?;
    let minutes = audio_samples.len() as f64 / 16000.0 / 60.0;
    emit_progress(
        app,
        meeting_id,
        "transcribing",
        30,
        &format!("Transcribing {minutes:.0} min and identifying speakers with Nemotron..."),
    );
    let meeting = provider
        .transcribe_meeting(audio_samples, &RETRANSCRIPTION_CANCELLED, language)
        .await;
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }
    let meeting = meeting.map_err(|e| anyhow!("Nemotron transcription failed: {e}"))?;
    drop(provider);
    emit_progress(app, meeting_id, "speakers", 75, "Matching speakers...");
    let analysis = crate::diarization::finalize::prepare_enhancement_from_turns(
        app,
        meeting_id,
        folder_path,
        &meeting.turns,
        &RETRANSCRIPTION_CANCELLED,
    )
    .await?;
    Ok((
        super::enhancement::nemotron_rows(meeting.words, Some(&analysis), None),
        analysis,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn save_retranscription<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    original: Vec<crate::database::models::Transcript>,
    duration_seconds: f64,
    language: Option<String>,
    all_transcripts: Vec<(String, f64, f64)>,
    speaker_analysis: Option<crate::diarization::finalize::EnhancementSpeakerAnalysis>,
    transcript_sources: Vec<Option<String>>,
    provider: Option<String>,
    model: Option<String>,
    preserve_speakers: bool,
) -> Result<RetranscriptionResult> {
    let app = app.clone();
    // Check for cancellation
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }

    emit_progress(&app, &meeting_id, "saving", 80, "Saving transcripts...");

    // Create transcript segments with proper timestamps from VAD
    let segments = create_transcript_segments(&all_transcripts);

    let rows = super::enhancement::transcript_rows(&meeting_id, &segments);
    let labels = speaker_analysis
        .map(|analysis| analysis.label_with_sources(&rows, &transcript_sources))
        .transpose()?;
    let state = app.state::<AppState>();
    let review_id = super::enhancement_review::stage(
        state.db_manager.pool(),
        state.speaker_store.pool(),
        super::enhancement_review::Proposal {
            meeting_id: meeting_id.clone(),
            folder: meeting_folder_path,
            original,
            segments,
            labels,
            preserve_speakers,
            duration_seconds,
            language: language.clone(),
            provider,
            model,
            core_backup: Vec::new(),
            speaker_backup: String::new(),
            publication_rows: String::new(),
            warnings: Vec::new(),
        },
    )
    .await?;
    let warning = apply_review_content(&app, &meeting_id, &review_id, &RETRANSCRIPTION_CANCELLED)
        .await
        .map_err(|e| anyhow!(e))?;
    emit_progress(
        &app,
        &meeting_id,
        "complete",
        100,
        "Enhancement applied. Undo is available.",
    );
    Ok(RetranscriptionResult {
        meeting_id,
        segments_count: rows.len(),
        duration_seconds,
        language,
        review_id,
        warning,
    })
}

/// Emit progress event
fn emit_progress<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    stage: &str,
    progress: u32,
    message: &str,
) {
    let _ = app.emit(
        "retranscription-progress",
        RetranscriptionProgress {
            meeting_id: meeting_id.to_string(),
            stage: stage.to_string(),
            progress_percentage: progress,
            message: message.to_string(),
        },
    );
}

/// Write or update metadata.json for retranscription (preserves existing fields, adds retranscribed_at)
fn write_retranscription_metadata(
    folder: &Path,
    meeting_id: &str,
    duration_seconds: f64,
    audio_filename: &str,
) -> Result<()> {
    let metadata_path = folder.join("metadata.json");
    let temp_path = folder.join(".metadata.json.tmp");
    let now = chrono::Utc::now().to_rfc3339();

    // Try to read existing metadata and update it
    let json = if metadata_path.exists() {
        let existing = std::fs::read_to_string(&metadata_path)?;
        let mut value: serde_json::Value = serde_json::from_str(&existing)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert(
                "duration_seconds".to_string(),
                serde_json::json!(duration_seconds),
            );
            obj.insert("retranscribed_at".to_string(), serde_json::json!(now));
            obj.insert("status".to_string(), serde_json::json!("completed"));
            obj.insert(
                "transcript_file".to_string(),
                serde_json::json!("transcripts.json"),
            );
            obj.remove("detected_summary_language");
        }
        value
    } else {
        serde_json::json!({
            "version": "1.0",
            "meeting_id": meeting_id,
            "created_at": now,
            "completed_at": now,
            "retranscribed_at": now,
            "duration_seconds": duration_seconds,
            "audio_file": audio_filename,
            "transcript_file": "transcripts.json",
            "status": "completed",
            "source": "retranscription"
        })
    };

    let json_string = serde_json::to_string_pretty(&json)?;
    std::fs::write(&temp_path, &json_string)?;
    std::fs::rename(&temp_path, &metadata_path)?;

    info!("Wrote metadata.json to {}", metadata_path.display());
    Ok(())
}

// Tauri commands

/// Response when retranscription is started
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionStarted {
    pub meeting_id: String,
    pub message: String,
}

// Start retranscription (Beta gated using configContext.betaFeatures)
#[tauri::command]
pub async fn start_retranscription_command<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    language: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    assign_speakers: Option<bool>,
    preserve_speakers: Option<bool>,
) -> Result<RetranscriptionStarted, String> {
    // Recording startup uses this same lock until its engine and state are ready.
    let admission = super::common::acquire_engine_lifecycle_lock().await;
    if super::recording_commands::is_recording().await {
        return Err("Wait for the recording to finish before enhancing a meeting.".into());
    }
    let batch_guard = super::common::try_batch_processing()?;
    let guard = RetranscriptionGuard::acquire(&meeting_id)?;
    RETRANSCRIPTION_CANCELLED.store(false, Ordering::SeqCst);
    drop(admission);

    // Clone values for the spawned task
    let meeting_id_clone = meeting_id.clone();

    // Spawn the retranscription in a background task
    tauri::async_runtime::spawn(async move {
        let result = start_retranscription(
            app.clone(),
            meeting_id_clone.clone(),
            meeting_folder_path,
            language,
            model,
            provider,
            assign_speakers.unwrap_or(false),
            preserve_speakers.unwrap_or(false),
        )
        .await;

        let cancelled = result.is_err() && RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst);
        let outcome = if result.is_ok() { "completed" } else if cancelled { "cancelled" } else { "failed" };
        RETRANSCRIPTION_OUTCOMES.lock().unwrap_or_else(|error| error.into_inner())
            .insert(meeting_id_clone.clone(), outcome);
        // Retain the outcome before clearing active state or emitting the event.
        drop(guard);
        drop(batch_guard);
        match result {
            Ok(res) => {
                let _ = app.emit("retranscription-complete", serde_json::json!({
                    "meeting_id": res.meeting_id,
                    "segments_count": res.segments_count,
                    "duration_seconds": res.duration_seconds,
                    "language": res.language,
                    "review_id": res.review_id,
                    "warning": res.warning,
                }));
            }
            Err(e) => {
                let _ = app.emit("retranscription-error", RetranscriptionError {
                    meeting_id: meeting_id_clone,
                    error: e.to_string(),
                    cancelled,
                });
                error!("Retranscription failed: {}", e);
            }
        }
    });

    Ok(RetranscriptionStarted {
        meeting_id,
        message: "Retranscription started".to_string(),
    })
}

#[tauri::command]
pub async fn get_enhancement_review<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
) -> Result<Option<super::enhancement_review::ReviewPreview>, String> {
    super::enhancement_review::latest(app.state::<AppState>().speaker_store.pool(), &meeting_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn discard_enhancement_review<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    review_id: String,
) -> Result<(), String> {
    let _edit = crate::diarization::operations::try_meeting_edit(&meeting_id)?;
    super::enhancement_review::discard(
        app.state::<AppState>().speaker_store.pool(),
        &meeting_id,
        &review_id,
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn apply_enhancement_review<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    review_id: String,
) -> Result<Option<String>, String> {
    let _edit = crate::diarization::operations::try_meeting_edit(&meeting_id)?;
    apply_review_content(&app, &meeting_id, &review_id, &AtomicBool::new(false)).await
}

async fn apply_review_content<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    review_id: &str,
    cancelled: &AtomicBool,
) -> Result<Option<String>, String> {
    let state = app.state::<AppState>();
    let proposal =
        super::enhancement_review::load(state.speaker_store.pool(), &meeting_id, &review_id)
            .await
            .map_err(|e| e.to_string())?;
    let speaker_snapshot =
        super::enhancement_review::speaker_snapshot(state.speaker_store.pool(), &meeting_id)
            .await
            .map_err(|e| e.to_string())?;
    if speaker_snapshot != proposal.speaker_backup {
        return Err("Speaker labels changed while Enhance was running. The saved transcript was kept. Run Enhance again.".into());
    }
    super::enhancement::publish_with_speaker_policy(
        state.db_manager.pool(),
        state.speaker_store.pool(),
        &meeting_id,
        &proposal.original,
        &proposal.segments,
        proposal.labels.as_ref(),
        proposal.preserve_speakers,
        cancelled,
    )
    .await
    .map_err(|e| e.to_string())?;
    emit_speaker_refresh(app, meeting_id);
    let folder = PathBuf::from(&proposal.folder);
    let transcript_export = write_transcripts_json(&folder, &proposal.segments);
    let audio = find_audio_file(&folder)
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "audio.mp4".into());
    let metadata_export =
        write_retranscription_metadata(&folder, &meeting_id, proposal.duration_seconds, &audio);
    let mut warnings = proposal.warnings;
    if transcript_export.is_err() || metadata_export.is_err() {
        warnings.push("The transcript is saved in the app, but its recording folder export could not be updated.".into());
    }
    Ok((!warnings.is_empty()).then(|| warnings.join(" ")))
}

#[tauri::command]
pub async fn undo_enhancement<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    review_id: String,
) -> Result<Option<String>, String> {
    let _edit = crate::diarization::operations::try_meeting_edit(&meeting_id)?;
    let state = app.state::<AppState>();
    let proposal = super::enhancement_review::undo(
        state.db_manager.pool(),
        state.speaker_store.pool(),
        &meeting_id,
        &review_id,
    )
    .await
    .map_err(|e| e.to_string())?;
    emit_speaker_refresh(&app, &meeting_id);
    let segments =
        super::enhancement_review::original_segments(&proposal).map_err(|e| e.to_string())?;
    if write_transcripts_json(&PathBuf::from(&proposal.folder), &segments).is_err() {
        return Ok(Some("Undo restored the transcript in the app, but its recording folder export could not be updated.".into()));
    }
    Ok(None)
}

fn emit_speaker_refresh<R: Runtime>(app: &AppHandle<R>, meeting_id: &str) {
    let _ = app.emit(
        "diarization-progress",
        serde_json::json!({
            "meetingId": meeting_id, "status": "completed", "progress": 100, "error": null,
        }),
    );
}

#[tauri::command]
pub async fn cancel_retranscription_command() -> Result<(), String> {
    if !is_retranscription_in_progress() {
        return Err("No retranscription in progress".to_string());
    }
    cancel_retranscription();
    Ok(())
}

#[tauri::command]
pub async fn is_retranscription_in_progress_command(meeting_id: Option<String>) -> bool {
    let active = RETRANSCRIPTION_MEETING.lock().unwrap_or_else(|error| error.into_inner());
    match meeting_id {
        Some(id) => active.as_ref() == Some(&id),
        None => active.is_some(),
    }
}

#[tauri::command]
pub async fn get_retranscription_outcome(meeting_id: String) -> &'static str {
    let active = RETRANSCRIPTION_MEETING.lock().unwrap_or_else(|error| error.into_inner());
    if active.as_ref() == Some(&meeting_id) {
        return "running";
    }
    RETRANSCRIPTION_OUTCOMES.lock().unwrap_or_else(|error| error.into_inner())
        .get(&meeting_id).copied().unwrap_or("unknown")
}
