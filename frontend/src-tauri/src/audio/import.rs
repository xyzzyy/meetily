// Audio file import module - allows importing external audio files as new meetings

use crate::api::TranscriptSegment;
use crate::audio::vad::get_speech_chunks_with_progress;
use crate::state::AppState;
use anyhow::{anyhow, Result};
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;

use super::audio_processing::create_meeting_folder;
use super::common::{
    create_transcript_segments, log_vad_stats, split_segment_at_silence, write_transcripts_json,
    BatchTranscriber,
};
use super::constants::AUDIO_EXTENSIONS;
use super::recording_preferences::get_default_recordings_folder;

/// Global flag to track if import is in progress
static IMPORT_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Global flag to signal cancellation
static IMPORT_CANCELLED: AtomicBool = AtomicBool::new(false);

/// RAII guard for IMPORT_IN_PROGRESS flag
/// Ensures flag is cleared even if import panics or returns early
struct ImportGuard;

impl ImportGuard {
    /// Create guard and set flag atomically
    fn acquire() -> Result<Self, String> {
        if IMPORT_IN_PROGRESS
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("Import already in progress".to_string());
        }
        Ok(ImportGuard)
    }
}

impl Drop for ImportGuard {
    fn drop(&mut self) {
        IMPORT_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

/// VAD redemption time in milliseconds - bridges natural pauses in speech
/// Batch processing needs longer redemption (2000ms) than the live pipeline
/// (500ms) because the entire file is processed at once by VAD with no
/// latency requirement, and short redemption fragments speech at every
/// natural sentence/topic pause (500ms-2s)
const VAD_REDEMPTION_TIME_MS: u32 = 2000;

/// Maximum file size: 20GB (prevents OOM and excessive processing time)
const MAX_FILE_SIZE_BYTES: u64 = 20 * 1024 * 1024 * 1024; // 20GB

/// Information about a selected audio file
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioFileInfo {
    pub path: String,
    pub filename: String,
    pub duration_seconds: f64,
    pub size_bytes: u64,
    pub format: String,
}

/// Progress update emitted during import
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportProgress {
    pub stage: String, // "copying", "decoding", "vad", "transcribing", "saving"
    pub progress_percentage: u32,
    pub message: String,
}

/// Result of import
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResult {
    pub meeting_id: String,
    pub title: String,
    pub segments_count: usize,
    pub duration_seconds: f64,
}

/// Error during import
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportError {
    pub error: String,
}

/// Warning emitted during import (non-fatal)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportWarning {
    pub warning: String,
    pub details: Option<String>,
}

/// Response when import is started
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportStarted {
    pub message: String,
}

/// Check if import is currently in progress
pub fn is_import_in_progress() -> bool {
    IMPORT_IN_PROGRESS.load(Ordering::SeqCst)
}

/// Cancel ongoing import
pub fn cancel_import() {
    IMPORT_CANCELLED.store(true, Ordering::SeqCst);
}

/// Validate an audio file and return its info using metadata-only approach
/// Falls back to full decode if metadata is unavailable
pub fn validate_audio_file(path: &Path) -> Result<AudioFileInfo> {
    // Check file exists
    if !path.exists() {
        return Err(anyhow!("File does not exist: {}", path.display()));
    }

    // Check extension
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();

    if !AUDIO_EXTENSIONS.contains(&extension.as_str()) {
        return Err(anyhow!(
            "Unsupported format: .{}. Supported: {}",
            extension,
            AUDIO_EXTENSIONS.join(", ")
        ));
    }

    // Get file size
    let metadata = std::fs::metadata(path).map_err(|e| anyhow!("Cannot read file: {}", e))?;
    let size_bytes = metadata.len();

    // Check file size limit
    if size_bytes > MAX_FILE_SIZE_BYTES {
        return Err(anyhow!(
            "File too large: {:.2}GB. Maximum supported size is {}GB",
            size_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            MAX_FILE_SIZE_BYTES / (1024 * 1024 * 1024)
        ));
    }

    // Get filename without extension for title
    let filename = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Imported Audio")
        .to_string();

    // Try metadata-only validation first: Symphonia, or the FFmpeg header probe
    // for the formats that FFmpeg decodes.
    let duration_seconds = match extract_duration_from_metadata(path) {
        Ok(duration) => {
            debug!("Got duration from metadata: {:.2}s (fast path)", duration);
            duration
        }
        Err(e) => {
            let header = super::decoder::probe_media_header(path);
            ensure_audio_stream(header.as_ref())?;
            if let Some(duration) = header.and_then(|header| header.audio_duration()) {
                debug!("Got duration from FFmpeg header probe: {:.2}s", duration);
                duration
            } else {
                warn!(
                    "Metadata extraction failed: {}, falling back to full decode",
                    e
                );
                super::decoder::decoded_duration(path)?
            }
        }
    };

    Ok(AudioFileInfo {
        path: path.to_string_lossy().to_string(),
        filename,
        duration_seconds,
        size_bytes,
        format: extension.to_uppercase(),
    })
}

/// Reject a file that FFmpeg can open but that has no audio, such as a screen
/// capture without sound. An unreadable header is left to the decoder.
fn ensure_audio_stream(header: Option<&super::decoder::MediaHeader>) -> Result<()> {
    if header.is_some_and(|header| !header.has_audio()) {
        return Err(anyhow!("The file has no audio stream"));
    }
    Ok(())
}

/// Extract duration from audio file metadata without full decode
/// Returns error if metadata is unavailable, triggering fallback to full decode
fn extract_duration_from_metadata(path: &Path) -> Result<f64> {
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    // Symphonia can report a container duration in timestamp units (MKV).
    if super::decoder::needs_ffmpeg_conversion(path) {
        return Err(anyhow!("FFmpeg validates this format"));
    }

    // Open the file
    let file =
        std::fs::File::open(path).map_err(|e| anyhow!("Failed to open audio file: {}", e))?;

    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    // Set up format hint based on file extension
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    // Probe the file format (lightweight operation)
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| anyhow!("Failed to probe audio format: {}", e))?;

    let format = probed.format;

    // Find the first audio track
    use symphonia::core::codecs::CODEC_TYPE_NULL;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow!("No audio track found in file"))?;

    // Extract duration from metadata
    let sample_rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| anyhow!("Unknown sample rate"))?;

    let n_frames = track
        .codec_params
        .n_frames
        .ok_or_else(|| anyhow!("Frame count not available in metadata"))?;

    let duration_seconds = n_frames as f64 / sample_rate as f64;

    debug!(
        "Extracted metadata: {}Hz, {} frames, {:.2}s",
        sample_rate, n_frames, duration_seconds
    );

    Ok(duration_seconds)
}

/// Start import of an audio file
pub async fn start_import<R: Runtime>(
    app: AppHandle<R>,
    source_path: String,
    title: String,
    language: Option<String>,
    model: Option<String>,
    provider: Option<String>,
) -> Result<ImportResult> {
    // Acquire guard - ensures flag is cleared even on panic/early return
    let _guard = ImportGuard::acquire().map_err(|e| anyhow!(e))?;

    // Reset cancellation flag
    IMPORT_CANCELLED.store(false, Ordering::SeqCst);

    let batch_engine = super::common::BatchEngine::from_provider(provider.as_deref());
    let result = run_import(app.clone(), source_path, title, language, model, provider).await;

    // Unload the engine after the batch job (success, failure, or cancellation)
    super::common::unload_engine_after_batch(batch_engine).await;

    // Guard will automatically clear flag on drop
    // No need for manual: IMPORT_IN_PROGRESS.store(false, Ordering::SeqCst);

    match &result {
        Ok(res) => {
            let _ = app.emit(
                "import-complete",
                serde_json::json!({
                    "meeting_id": res.meeting_id,
                    "title": res.title,
                    "segments_count": res.segments_count,
                    "duration_seconds": res.duration_seconds
                }),
            );
        }
        Err(e) => {
            let _ = app.emit(
                "import-error",
                ImportError {
                    error: e.to_string(),
                },
            );
        }
    }

    result
}

fn check_import_cancelled(cleanup_folder: Option<&Path>) -> Result<()> {
    if IMPORT_CANCELLED.load(Ordering::SeqCst) {
        if let Some(folder) = cleanup_folder {
            let _ = std::fs::remove_dir_all(folder);
        }
        return Err(anyhow!("Import cancelled"));
    }
    Ok(())
}

/// Internal function to run import
async fn run_import<R: Runtime>(
    app: AppHandle<R>,
    source_path: String,
    title: String,
    language: Option<String>,
    model: Option<String>,
    provider: Option<String>,
) -> Result<ImportResult> {
    let source = PathBuf::from(&source_path);
    if !source.exists() {
        return Err(anyhow!("Source file not found: {}", source.display()));
    }

    info!("Starting import for '{title}' from {source_path} (lang={language:?}, model={model:?}, provider={provider:?})");
    let batch_engine = super::common::BatchEngine::from_provider(provider.as_deref());
    // Fail before the meeting folder and the file copy exist.
    let path_for_probe = source.clone();
    let header = tokio::task::spawn_blocking(move || super::decoder::probe_media_header(&path_for_probe))
        .await
        .map_err(|e| anyhow!("Probe task join error: {e}"))?;
    ensure_audio_stream(header.as_ref())?;

    emit_progress(&app, "copying", 5, "Creating meeting folder...");
    check_import_cancelled(None)?;

    let meeting_folder = create_meeting_folder(&get_default_recordings_folder(), &title, false)?;
    emit_progress(&app, "copying", 10, "Copying audio file...");

    let dest_filename = format!("audio.{}", source.extension().and_then(|e| e.to_str()).unwrap_or("mp4"));
    let dest_path = meeting_folder.join(&dest_filename);
    let (src, dst) = (source.clone(), dest_path.clone());
    tokio::task::spawn_blocking(move || std::fs::copy(&src, &dst))
        .await
        .map_err(|e| anyhow!("Copy task join error: {e}"))?
        .map_err(|e| anyhow!("Failed to copy audio file: {e}"))?;

    check_import_cancelled(Some(&meeting_folder))?;
    emit_progress(&app, "decoding", 15, "Decoding audio file...");

    let app_for_decode = app.clone();
    let decode_progress = Box::new(move |progress: u32, msg: &str| {
        emit_progress(&app_for_decode, "decoding", 15 + ((progress as f32 * 0.05) as u32), msg);
    });
    let path_for_decode = dest_path.clone();
    let decoded = tokio::task::spawn_blocking(move || {
        super::decoder::decode_audio_to_16k_mono(&path_for_decode, Some(decode_progress))
    })
    .await
    .map_err(|e| anyhow!("Decode task join error: {e}"))??;
    let duration_seconds = decoded.duration_seconds;

    check_import_cancelled(Some(&meeting_folder))?;
    emit_progress(&app, "vad", 25, "Detecting speech segments...");

    let audio_samples = decoded.samples;
    let app_for_vad = app.clone();
    let speech_segments = tokio::task::spawn_blocking(move || {
        get_speech_chunks_with_progress(&audio_samples, VAD_REDEMPTION_TIME_MS, |vad_progress, found| {
            emit_progress(
                &app_for_vad,
                "vad",
                25 + (vad_progress as f32 * 0.05) as u32,
                &format!("Detecting speech segments... {vad_progress}% ({found} found)"),
            );
            !IMPORT_CANCELLED.load(Ordering::SeqCst)
        })
    })
    .await
    .map_err(|e| anyhow!("VAD task panicked: {e}"))?
    .map_err(|e| anyhow!("VAD processing failed: {e}"))?;

    let total_segments = speech_segments.len();
    log_vad_stats(&speech_segments.iter().collect::<Vec<_>>(), duration_seconds);
    if total_segments == 0 {
        warn!("No speech detected in audio");
        let _ = app.emit(
            "import-warning",
            ImportWarning {
                warning: "No speech detected in audio file".to_string(),
                details: Some(
                    "The file was imported successfully, but VAD did not detect any speech. \
                     The meeting was created but contains no transcripts."
                        .to_string(),
                ),
            },
        );
    }

    check_import_cancelled(Some(&meeting_folder))?;
    emit_progress(&app, "transcribing", 30, "Loading transcription engine...");

    let transcriber = if total_segments > 0 {
        Some(BatchTranscriber::init(&app, batch_engine, model.as_deref(), language.as_deref(), false).await?)
    } else {
        None
    };

    const MAX_SEGMENT_SAMPLES: usize = 25 * 16000;
    let mut processable_segments = Vec::new();
    for segment in &speech_segments {
        if segment.samples.len() > MAX_SEGMENT_SAMPLES {
            processable_segments.extend(split_segment_at_silence(segment, MAX_SEGMENT_SAMPLES));
        } else {
            processable_segments.push(segment.clone());
        }
    }

    let processable_count = processable_segments.len();
    let mut all_transcripts: Vec<(String, f64, f64)> = Vec::new();
    let mut total_confidence = 0.0f32;

    for (i, segment) in processable_segments.iter().enumerate() {
        check_import_cancelled(Some(&meeting_folder))?;

        let progress = 30 + ((i as f32 / processable_count.max(1) as f32) * 50.0) as u32;
        let dur_sec = (segment.end_timestamp_ms - segment.start_timestamp_ms) / 1000.0;
        emit_progress(
            &app,
            "transcribing",
            progress,
            &format!("Transcribing segment {} of {processable_count} ({dur_sec:.1}s)...", i + 1),
        );
        if segment.samples.len() < 1600 {
            continue;
        }

        use crate::audio::transcription::TranscriptionProvider;
        let (text, conf) = match transcriber.as_ref().unwrap() {
            BatchTranscriber::Whisper(engine) => {
                let (text, conf, _) = engine
                    .transcribe_audio_with_confidence(segment.samples.clone(), language.clone())
                    .await
                    .map_err(|e| anyhow!("Whisper transcription failed on segment {i}: {e}"))?;
                (text, conf)
            }
            BatchTranscriber::Parakeet(engine) => (
                engine
                    .transcribe_audio(segment.samples.clone())
                    .await
                    .map_err(|e| anyhow!("Parakeet transcription failed on segment {i}: {e}"))?,
                0.9f32,
            ),
            BatchTranscriber::FunAsr(p) => (
                p.transcribe(segment.samples.clone(), language.clone())
                    .await
                    .map_err(|e| anyhow!("{} transcription failed on segment {i}: {e}", p.provider_name()))?
                    .text,
                0.9f32,
            ),
            BatchTranscriber::Nemotron(p) => (
                p.transcribe(segment.samples.clone(), language.clone())
                    .await
                    .map_err(|e| anyhow!("{} transcription failed on segment {i}: {e}", p.provider_name()))?
                    .text,
                0.9f32,
            ),
            BatchTranscriber::Cohere(p) => (
                p.transcribe(segment.samples.clone(), language.clone())
                    .await
                    .map_err(|e| anyhow!("{} transcription failed on segment {i}: {e}", p.provider_name()))?
                    .text,
                0.9f32,
            ),
        };

        if !text.trim().is_empty() {
            all_transcripts.push((text, segment.start_timestamp_ms, segment.end_timestamp_ms));
            total_confidence += conf;
        }
    }

    let avg_conf = if all_transcripts.is_empty() { 0.0 } else { total_confidence / all_transcripts.len() as f32 };
    info!("Transcription complete: {}/{processable_count} segments, avg confidence: {avg_conf:.2}", all_transcripts.len());

    check_import_cancelled(Some(&meeting_folder))?;
    emit_progress(&app, "saving", 85, "Creating meeting...");

    let segments = create_transcript_segments(&all_transcripts);
    let app_state = app.try_state::<AppState>().ok_or_else(|| anyhow!("App state not available"))?;
    let meeting_id = create_meeting_with_transcripts(
        app_state.db_manager.pool(),
        &title,
        &segments,
        meeting_folder.to_string_lossy().to_string(),
    )
    .await?;

    emit_progress(&app, "saving", 90, "Writing transcript files...");
    if let Err(e) = write_transcripts_json(&meeting_folder, &segments) {
        warn!("Failed to write transcripts.json: {e}");
    }
    if let Err(e) = write_import_metadata(&meeting_folder, &meeting_id, &title, duration_seconds, &dest_filename, "import") {
        warn!("Failed to write metadata.json: {e}");
    }

    emit_progress(&app, "complete", 100, "Import complete");
    Ok(ImportResult { meeting_id, title, segments_count: segments.len(), duration_seconds })
}

/// Emit progress event
fn emit_progress<R: Runtime>(app: &AppHandle<R>, stage: &str, progress: u32, message: &str) {
    let _ = app.emit(
        "import-progress",
        ImportProgress {
            stage: stage.to_string(),
            progress_percentage: progress,
            message: message.to_string(),
        },
    );
}

/// Create a new meeting with transcripts in the database
async fn create_meeting_with_transcripts(
    pool: &sqlx::SqlitePool,
    title: &str,
    segments: &[TranscriptSegment],
    folder_path: String,
) -> Result<String> {
    let meeting_id = format!("meeting-{}", Uuid::new_v4());
    let now = chrono::Utc::now();

    // Start transaction
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| anyhow!("DB error: {}", e))?;
    let mut tx = sqlx::Connection::begin(&mut *conn)
        .await
        .map_err(|e| anyhow!("Failed to start transaction: {}", e))?;

    // Insert meeting
    sqlx::query(
        "INSERT INTO meetings (id, title, created_at, updated_at, folder_path)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&meeting_id)
    .bind(title)
    .bind(now)
    .bind(now)
    .bind(&folder_path)
    .execute(&mut *tx)
    .await
    .map_err(|e| anyhow!("Failed to create meeting: {}", e))?;

    // Insert transcripts
    for segment in segments {
        sqlx::query(
            "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&segment.id)
        .bind(&meeting_id)
        .bind(&segment.text)
        .bind(&segment.timestamp)
        .bind(segment.audio_start_time)
        .bind(segment.audio_end_time)
        .bind(segment.duration)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("Failed to insert transcript: {}", e))?;
    }

    tx.commit()
        .await
        .map_err(|e| anyhow!("Failed to commit transaction: {}", e))?;

    info!(
        "Created meeting '{}' with {} transcripts",
        meeting_id,
        segments.len()
    );

    Ok(meeting_id)
}

/// Write metadata.json to a meeting folder (atomic write with temp file)
fn write_import_metadata(
    folder: &Path,
    meeting_id: &str,
    title: &str,
    duration_seconds: f64,
    audio_filename: &str,
    source: &str,
) -> Result<()> {
    let metadata_path = folder.join("metadata.json");
    let temp_path = folder.join(".metadata.json.tmp");
    let now = chrono::Utc::now().to_rfc3339();

    let json = serde_json::json!({
        "version": "1.0",
        "meeting_id": meeting_id,
        "meeting_name": title,
        "created_at": now,
        "completed_at": now,
        "duration_seconds": duration_seconds,
        "audio_file": audio_filename,
        "transcript_file": "transcripts.json",
        "status": "completed",
        "source": source
    });

    let json_string = serde_json::to_string_pretty(&json)?;
    std::fs::write(&temp_path, &json_string)?;
    std::fs::rename(&temp_path, &metadata_path)?;

    info!("Wrote metadata.json to {}", metadata_path.display());
    Ok(())
}

// ============================================================================
// Tauri Commands
// ============================================================================

/// Select an audio file and validate it
#[tauri::command]
pub async fn select_and_validate_audio_command<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Option<AudioFileInfo>, String> {
    info!("Opening file dialog for audio import");

    // Use spawn_blocking to avoid blocking async runtime
    let app_clone = app.clone();
    let file_path = tokio::task::spawn_blocking(move || {
        app_clone
            .dialog()
            .file()
            .add_filter(
                "Audio Files",
                &AUDIO_EXTENSIONS.iter().map(|s| *s).collect::<Vec<_>>(),
            )
            .blocking_pick_file()
    })
    .await
    .map_err(|e| format!("File dialog task failed: {}", e))?;

    match file_path {
        Some(path) => {
            let path_str = path.to_string();
            info!("User selected: {}", path_str);

            match validate_off_runtime(path_str).await {
                Ok(info) => Ok(Some(info)),
                Err(e) => {
                    error!("Validation failed: {}", e);
                    Err(e)
                }
            }
        }
        None => {
            info!("User cancelled file selection");
            Ok(None)
        }
    }
}

/// Validate an audio file from a given path (for drag-drop)
#[tauri::command]
pub async fn validate_audio_file_command(path: String) -> Result<AudioFileInfo, String> {
    info!("Validating audio file: {}", path);
    validate_off_runtime(path).await
}

/// Validation can decode the whole file, so it does not run on an async worker.
async fn validate_off_runtime(path: String) -> Result<AudioFileInfo, String> {
    tokio::task::spawn_blocking(move || validate_audio_file(Path::new(&path)))
        .await
        .map_err(|e| format!("Validation task failed: {}", e))?
        .map_err(|e| e.to_string())
}

/// Start importing an audio file (Beta gated using configContext.betaFeatures)
#[tauri::command]
pub async fn start_import_audio_command<R: Runtime>(
    app: AppHandle<R>,
    source_path: String,
    title: String,
    language: Option<String>,
    model: Option<String>,
    provider: Option<String>,
) -> Result<ImportStarted, String> {
    // Check if import is already in progress (guard will be acquired in start_import)
    if IMPORT_IN_PROGRESS.load(Ordering::SeqCst) {
        return Err("Import already in progress".to_string());
    }

    let admission = super::common::acquire_engine_lifecycle_lock().await;
    if super::recording_commands::is_recording().await {
        return Err("Wait for the recording to finish before importing audio.".into());
    }
    let batch_guard = super::common::try_batch_processing()?;
    drop(admission);

    // Spawn import in background
    tauri::async_runtime::spawn(async move {
        let _batch_guard = batch_guard;
        let result = start_import(app, source_path, title, language, model, provider).await;

        if let Err(e) = result {
            error!("Import failed: {}", e);
        }
    });

    Ok(ImportStarted {
        message: "Import started".to_string(),
    })
}

/// Cancel ongoing import
#[tauri::command]
pub async fn cancel_import_command() -> Result<(), String> {
    if !is_import_in_progress() {
        return Err("No import in progress".to_string());
    }
    cancel_import();
    Ok(())
}

/// Check if import is in progress
#[tauri::command]
pub async fn is_import_in_progress_command() -> bool {
    is_import_in_progress()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_rejects_video_without_audio_and_reports_the_audio_length() {
        let directory = tempfile::tempdir().unwrap();
        let video = "color=size=32x32:duration=3:rate=5";
        let create = |name: &str, extra: &[&str]| {
            let path = directory.path().join(name);
            let ffmpeg = crate::audio::ffmpeg::find_ffmpeg_path().expect("this test needs FFmpeg");
            let status = std::process::Command::new(ffmpeg)
                .args(["-v", "error", "-f", "lavfi", "-i", video])
                .args(extra)
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success());
            path
        };

        for name in ["silent.mp4", "silent.mkv"] {
            let error = validate_audio_file(&create(name, &[])).unwrap_err();
            assert!(error.to_string().contains("no audio stream"), "{error}");
        }
        for name in ["long-video.mp4", "long-video.mkv"] {
            // Symphonia reads AAC in MKV, and reports the duration in the wrong unit.
            let path = create(name, &["-f", "lavfi", "-i", "sine=duration=1", "-c:a", "aac"]);
            let info = validate_audio_file(&path).unwrap();
            assert!((info.duration_seconds - 1.0).abs() < 0.15, "{name}: {}", info.duration_seconds);
        }
    }

    #[test]
    fn test_audio_extensions() {
        assert!(AUDIO_EXTENSIONS.contains(&"mp4"));
        assert!(AUDIO_EXTENSIONS.contains(&"wav"));
        assert!(AUDIO_EXTENSIONS.contains(&"mp3"));
        assert!(!AUDIO_EXTENSIONS.contains(&"txt"));
    }

    #[test]
    fn test_create_transcript_segments_empty() {
        let transcripts: Vec<(String, f64, f64)> = vec![];
        let segments = create_transcript_segments(&transcripts);
        assert!(segments.is_empty());
    }

    #[test]
    fn test_create_transcript_segments_single() {
        let transcripts = vec![("Hello world".to_string(), 0.0, 1500.0)];
        let segments = create_transcript_segments(&transcripts);

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "Hello world");
        assert_eq!(segments[0].audio_start_time, Some(0.0));
        assert_eq!(segments[0].audio_end_time, Some(1.5));
    }

    #[test]
    fn test_cancellation_flag() {
        IMPORT_CANCELLED.store(false, Ordering::SeqCst);
        IMPORT_IN_PROGRESS.store(false, Ordering::SeqCst);

        assert!(!is_import_in_progress());

        cancel_import();
        assert!(IMPORT_CANCELLED.load(Ordering::SeqCst));

        // Reset
        IMPORT_CANCELLED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn test_validate_audio_file_nonexistent() {
        let result = validate_audio_file(Path::new("/nonexistent/file.mp4"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("does not exist"));
    }

    #[test]
    fn test_validate_audio_file_wrong_extension() {
        // Create a temporary file with wrong extension
        let temp_dir = std::env::temp_dir();
        let temp_file = temp_dir.join("test_audio.txt");
        let _ = std::fs::write(&temp_file, b"dummy content");

        let result = validate_audio_file(&temp_file);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Unsupported format"));

        // Cleanup
        let _ = std::fs::remove_file(temp_file);
    }

    #[test]
    fn test_split_segment_at_silence_short_segment() {
        // Segment shorter than max — returned as-is
        let segment = crate::audio::vad::SpeechSegment {
            samples: vec![0.1; 16000], // 1 second
            start_timestamp_ms: 0.0,
            end_timestamp_ms: 1000.0,
            confidence: 0.9,
        };
        let result = split_segment_at_silence(&segment, 25 * 16000);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].samples.len(), 16000);
    }

    #[test]
    fn test_split_segment_at_silence_splits_long_segment() {
        // 60-second segment of low-level noise with a silent gap at ~25s
        let mut samples = vec![0.01f32; 60 * 16000];
        // Insert silence at 25 seconds (sample 400000)
        for i in (25 * 16000)..(25 * 16000 + 3200) {
            samples[i] = 0.0;
        }
        let segment = crate::audio::vad::SpeechSegment {
            samples,
            start_timestamp_ms: 0.0,
            end_timestamp_ms: 60_000.0,
            confidence: 0.9,
        };

        let result = split_segment_at_silence(&segment, 25 * 16000);
        assert!(
            result.len() >= 2,
            "Should split into at least 2 segments, got {}",
            result.len()
        );

        // All sub-segments should have samples
        for (i, seg) in result.iter().enumerate() {
            assert!(!seg.samples.is_empty(), "Segment {} is empty", i);
            assert!(
                seg.start_timestamp_ms < seg.end_timestamp_ms,
                "Segment {} has invalid timestamps: {} >= {}",
                i,
                seg.start_timestamp_ms,
                seg.end_timestamp_ms
            );
        }
    }

    #[test]
    fn test_split_segment_at_silence_no_silence_uses_overlap() {
        // Continuous speech (constant energy) — should still split with overlap
        let segment = crate::audio::vad::SpeechSegment {
            samples: vec![0.5f32; 60 * 16000], // 60 seconds of "speech"
            start_timestamp_ms: 0.0,
            end_timestamp_ms: 60_000.0,
            confidence: 0.9,
        };

        let result = split_segment_at_silence(&segment, 25 * 16000);
        assert!(result.len() >= 2);

        // Total samples should exceed input due to overlap
        let total_samples: usize = result.iter().map(|s| s.samples.len()).sum();
        assert!(
            total_samples >= 60 * 16000,
            "Overlap should not lose samples"
        );
    }

    #[test]
    fn test_write_transcripts_json() {
        let dir = tempfile::tempdir().unwrap();
        let segments = vec![
            TranscriptSegment {
                id: "t-1".to_string(),
                text: "Hello world".to_string(),
                timestamp: "2024-01-01T00:00:00Z".to_string(),
                audio_start_time: Some(0.0),
                audio_end_time: Some(1.5),
                duration: Some(1.5),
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
            },
            TranscriptSegment {
                id: "t-2".to_string(),
                text: "Second segment".to_string(),
                timestamp: "2024-01-01T00:00:01Z".to_string(),
                audio_start_time: Some(2.0),
                audio_end_time: Some(3.5),
                duration: Some(1.5),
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
            },
        ];

        let result = write_transcripts_json(dir.path(), &segments);
        assert!(
            result.is_ok(),
            "write_transcripts_json failed: {:?}",
            result
        );

        // Verify file exists and is valid JSON
        let path = dir.path().join("transcripts.json");
        assert!(path.exists());

        let content = std::fs::read_to_string(&path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(parsed["total_segments"], 2);
        assert_eq!(parsed["version"], "1.0");
        assert_eq!(parsed["segments"][0]["text"], "Hello world");
        assert_eq!(parsed["segments"][1]["text"], "Second segment");
        assert_eq!(parsed["segments"][0]["sequence_id"], 0);
        assert_eq!(parsed["segments"][1]["sequence_id"], 1);

        // Verify temp file was cleaned up
        assert!(!dir.path().join(".transcripts.json.tmp").exists());
    }

    #[test]
    fn test_write_import_metadata() {
        let dir = tempfile::tempdir().unwrap();

        let result = write_import_metadata(
            dir.path(),
            "meeting-123",
            "Test Meeting",
            1800.0,
            "audio.mp4",
            "import",
        );
        assert!(result.is_ok(), "write_import_metadata failed: {:?}", result);

        let path = dir.path().join("metadata.json");
        assert!(path.exists());

        let content = std::fs::read_to_string(&path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(parsed["version"], "1.0");
        assert_eq!(parsed["meeting_id"], "meeting-123");
        assert_eq!(parsed["meeting_name"], "Test Meeting");
        assert_eq!(parsed["duration_seconds"], 1800.0);
        assert_eq!(parsed["audio_file"], "audio.mp4");
        assert_eq!(parsed["status"], "completed");
        assert_eq!(parsed["source"], "import");
    }
}
