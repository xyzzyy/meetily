use crate::{api::api::TranscriptSegment, diarization::finalize::EnhancementSpeakerLabels};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Connection, SqliteConnection, SqlitePool};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    future::Future,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex, Weak,
    },
    time::Duration,
};
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

/// Holds the selected audio until its new transcript is ready.
const STAGING: &str = ".trim-staged";
/// Hash of the original audio, kept with the staged audio for recovery.
const ORIGINAL_HASH: &str = "original.sha256";
static PENDING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
/// Meetings whose trim has started to replace the saved recording.
static REPLACING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static SUMMARY_LOCKS: LazyLock<Mutex<HashMap<String, Weak<RwLock<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Replacing(String);

impl Drop for Replacing {
    fn drop(&mut self) {
        REPLACING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.0);
    }
}

/// Commit to replacing the saved recording unless cancellation already won.
fn begin_replacement(meeting_id: &str, cancelled: &AtomicBool) -> Result<Replacing> {
    let mut replacing = REPLACING
        .lock()
        .map_err(|_| anyhow!("Could not check the trim"))?;
    if cancelled.load(Ordering::SeqCst) {
        bail!("Trim cancelled. The saved recording was kept.");
    }
    replacing.insert(meeting_id.to_string());
    Ok(Replacing(meeting_id.to_string()))
}

/// Cancel a trim unless it has started to replace the saved recording.
pub(crate) fn request_cancel(meeting_id: &str, cancelled: &AtomicBool) -> Result<(), String> {
    let replacing = REPLACING
        .lock()
        .map_err(|_| "Could not check the trim".to_string())?;
    // A saved trim that did not finish has also started its replacement.
    if replacing.contains(meeting_id) || check_ready(meeting_id).is_err() {
        return Err(
            "The trim has started to replace the recording and cannot be cancelled.".into(),
        );
    }
    cancelled.store(true, Ordering::SeqCst);
    Ok(())
}

fn summary_lock(meeting_id: &str) -> Result<Arc<RwLock<()>>, String> {
    check_ready(meeting_id)?;
    let mut locks = SUMMARY_LOCKS
        .lock()
        .map_err(|_| "Could not lock the recording")?;
    locks.retain(|_, lock| lock.strong_count() > 0);
    Ok(locks
        .get(meeting_id)
        .and_then(Weak::upgrade)
        .unwrap_or_else(|| {
            let lock = Arc::new(RwLock::new(()));
            locks.insert(meeting_id.into(), Arc::downgrade(&lock));
            lock
        }))
}

/// Summary work can run together, but it must finish before audio is removed.
pub(crate) fn try_summary(meeting_id: &str) -> Result<OwnedRwLockReadGuard<()>, String> {
    summary_lock(meeting_id)?.try_read_owned().map_err(|_| {
        "Wait for the trim to finish before you change this meeting or its summary.".into()
    })
}

pub(crate) fn try_trim(meeting_id: &str) -> Result<OwnedRwLockWriteGuard<()>, String> {
    summary_lock(meeting_id)?
        .try_write_owned()
        .map_err(|_| "Wait for summary work to finish before trimming this recording.".into())
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub struct TrimRange {
    pub start_seconds: f64,
    pub end_seconds: f64,
}

impl TrimRange {
    fn check_bounds(self) -> Result<()> {
        if !self.start_seconds.is_finite()
            || !self.end_seconds.is_finite()
            || self.start_seconds < 0.0
            || self.end_seconds <= self.start_seconds
        {
            bail!(
                "Set a start and end time within the recording. The end must be after the start."
            );
        }
        Ok(())
    }

    fn validate(self, duration: f64) -> Result<()> {
        self.check_bounds()?;
        if !duration.is_finite() || self.end_seconds > duration {
            bail!(
                "Set a start and end time within the recording. The end must be after the start."
            );
        }
        if self.start_seconds == 0.0 && self.end_seconds == duration {
            bail!("Change the start or end time to trim the recording.");
        }
        Ok(())
    }
}

pub(crate) fn check_ready(meeting_id: &str) -> Result<(), String> {
    if PENDING
        .lock()
        .map_err(|_| "Could not check the saved trim")?
        .contains(meeting_id)
    {
        return Err("A saved trim is not finished. Make sure that the recording folder is available, then restart Meetily Branch. Until then, you cannot open or change this meeting. If the folder is permanently lost, you can delete the meeting.".into());
    }
    Ok(())
}

/// Release a meeting that has no saved trim to finish.
pub(crate) fn unlock(meeting_id: &str) {
    PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(meeting_id);
}

#[derive(Clone, sqlx::FromRow)]
struct TrimIntent {
    meeting_id: String,
    folder_path: String,
    original_filename: String,
    audio_hash: String,
    duration_seconds: f64,
    transcripts: String,
    speaker_labels: Option<String>,
}

/// The transcription of the selected audio.
pub(crate) struct NewText {
    pub segments: Vec<TranscriptSegment>,
    pub labels: Option<EnhancementSpeakerLabels>,
}

/// Removes the staged audio unless a saved trim now depends on it.
struct Staging(Option<PathBuf>);

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = remove_saved_path(path);
        }
    }
}

async fn durable_connection(pool: &SqlitePool) -> Result<SqliteConnection> {
    Ok(SqliteConnection::connect_with(
        &pool
            .connect_options()
            .as_ref()
            .clone()
            .synchronous(sqlx::sqlite::SqliteSynchronous::Full),
    )
    .await?)
}

async fn meeting_folder(core: &SqlitePool, meeting_id: &str) -> Result<PathBuf> {
    let stored: Option<Option<String>> =
        sqlx::query_scalar("SELECT folder_path FROM meetings WHERE id = ?")
            .bind(meeting_id)
            .fetch_optional(core)
            .await?;
    let folder = stored
        .flatten()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow!("This meeting has no saved recording folder."))?;
    let folder = fs::canonicalize(folder).context("The recording folder is not available")?;
    // Imported databases can contain two rows for the same folder. Do not
    // change audio that another meeting still uses.
    let others: Vec<String> = sqlx::query_scalar(
        "SELECT folder_path FROM meetings WHERE id <> ? AND folder_path IS NOT NULL",
    )
    .bind(meeting_id)
    .fetch_all(core)
    .await?;
    if others
        .iter()
        .any(|other| fs::canonicalize(other).ok().as_ref() == Some(&folder))
    {
        bail!("Another meeting uses this recording folder. Use a separate folder before trimming.");
    }
    Ok(folder)
}

fn source_audio(folder: &Path) -> Result<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let supported = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                super::constants::AUDIO_EXTENSIONS
                    .contains(&extension.to_ascii_lowercase().as_str())
            });
        if supported {
            if !fs::symlink_metadata(&path)?.file_type().is_file() {
                bail!("The saved audio must be a regular file.");
            }
            files.push(path);
        }
    }
    match files.len() {
        0 => bail!("This meeting has no saved audio."),
        1 => Ok(files.remove(0)),
        _ => bail!(
            "This folder contains more than one audio file. Move the extra files before trimming."
        ),
    }
}

fn hash_file(path: &Path) -> Result<String> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        bail!("The saved audio must be a regular file.");
    }
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        hash.update(&buffer[..size]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn sync_folder(folder: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(folder)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

fn remove_saved_path(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => fs::remove_dir_all(path)?,
        Ok(_) => fs::remove_file(path)?, // Remove links without following them.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn write_metadata(folder: &Path, intent: &TrimIntent) -> Result<()> {
    // A summary language save must not restore the values removed here.
    let _lock = crate::summary::metadata::lock_metadata_writes();
    let path = folder.join("metadata.json");
    let mut metadata = if path.exists() {
        if !fs::symlink_metadata(&path)?.file_type().is_file() {
            bail!("The recording metadata must be a regular file.");
        }
        serde_json::from_slice::<serde_json::Value>(&fs::read(&path)?)?
    } else {
        serde_json::json!({"meeting_id": intent.meeting_id, "version": "1.0"})
    };
    let object = metadata
        .as_object_mut()
        .ok_or_else(|| anyhow!("The recording metadata is not an object."))?;
    object.insert("audio_file".into(), serde_json::json!("audio.mp4"));
    object.insert(
        "duration_seconds".into(),
        serde_json::json!(intent.duration_seconds),
    );
    object.insert(
        "trimmed_at".into(),
        serde_json::json!(chrono::Utc::now().to_rfc3339()),
    );
    object.insert("status".into(), serde_json::json!("completed"));
    object.insert(
        "retranscribed_at".into(),
        serde_json::json!(chrono::Utc::now().to_rfc3339()),
    );
    object.insert(
        "transcript_file".into(),
        serde_json::json!("transcripts.json"),
    );
    object.remove("detected_summary_language");
    let temporary = folder.join(".trim-metadata.json.tmp");
    remove_saved_path(&temporary)?;
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec_pretty(&metadata)?)?;
    file.sync_all()?;
    fs::rename(temporary, path)?;
    sync_folder(folder)
}

fn finish_files(intent: &TrimIntent) -> Result<()> {
    let folder = Path::new(&intent.folder_path);
    let mut components = Path::new(&intent.original_filename).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        bail!("The saved trim has an invalid audio filename.");
    }
    let segments: Vec<TranscriptSegment> = serde_json::from_str(&intent.transcripts)?;
    let staging_dir = folder.join(STAGING);
    let staged = staging_dir.join("audio.mp4");
    let target = folder.join("audio.mp4");
    let original = folder.join(&intent.original_filename);
    let staging_present = match fs::symlink_metadata(&staging_dir) {
        Ok(metadata) if metadata.file_type().is_dir() => true,
        Ok(_) => bail!("The staged trim folder must be a real directory. Trim recovery stopped."),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let staged_present = if staging_present {
        match fs::symlink_metadata(&staged) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        }
    } else {
        false
    };
    if staged_present {
        if hash_file(&staged)? != intent.audio_hash {
            bail!("The staged trim changed. The saved audio was kept.");
        }
        let original_present = match fs::symlink_metadata(&original) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        if original_present {
            let original_hash = staging_dir.join(ORIGINAL_HASH);
            if !fs::symlink_metadata(&original_hash)
                .context("The original audio cannot be verified. Trim recovery stopped.")?
                .file_type()
                .is_file()
            {
                bail!("The original audio hash must be a regular file. Trim recovery stopped.");
            }
            let expected = fs::read_to_string(&original_hash)
                .context("The original audio cannot be verified. Trim recovery stopped.")?;
            if hash_file(&original)? != expected.trim() {
                bail!("The original audio changed. Trim recovery stopped.");
            }
        }
        let target_present = match fs::symlink_metadata(&target) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        if target_present {
            let same_original = original_present
                && fs::symlink_metadata(&target)?.file_type().is_file()
                && same_file::is_same_file(&original, &target)?;
            if !same_original {
                bail!("The recording folder already has audio.mp4. Trim recovery stopped.");
            }
        }
        // The staged audio and its recovery record are durable. Remove the
        // original before publication: audio.MP4 can name the same file as
        // audio.mp4 on a case-insensitive filesystem. After publication, never
        // remove an original filename that could now point at the new audio.
        if original_present {
            remove_saved_path(&original)?;
        }
        fs::rename(&staged, &target)?;
        sync_folder(folder)?;
    } else if hash_file(&target)? != intent.audio_hash {
        bail!("The trimmed audio is missing or changed. Trim recovery stopped.");
    }
    // These files can contain audio or text from outside the selected range.
    // New speaker work must use the trimmed mixed recording.
    for name in [
        STAGING,
        ".diarization",
        ".checkpoints",
        "transcripts.json",
        ".transcripts.json.tmp",
    ] {
        remove_saved_path(&folder.join(name))?;
    }
    super::common::write_transcripts_json(folder, &segments)?;
    write_metadata(folder, intent)?;
    sync_folder(folder)
}

async fn finish_intent(core: &SqlitePool, feature: &SqlitePool, intent: &TrimIntent) -> Result<()> {
    let meeting: Option<i64> = sqlx::query_scalar("SELECT 1 FROM meetings WHERE id = ?")
        .bind(&intent.meeting_id)
        .fetch_optional(core)
        .await?;
    if meeting.is_none() {
        // The user deleted the meeting, but its saved trim was not removed.
        sqlx::query("DELETE FROM recording_trims WHERE meeting_id = ?")
            .bind(&intent.meeting_id)
            .execute(feature)
            .await?;
        unlock(&intent.meeting_id);
        return Ok(());
    }
    let folder = meeting_folder(core, &intent.meeting_id).await?;
    if folder != Path::new(&intent.folder_path) {
        bail!("The meeting folder changed. Trim recovery stopped.");
    }
    let files = intent.clone();
    tokio::task::spawn_blocking(move || finish_files(&files)).await??;
    let segments: Vec<TranscriptSegment> = serde_json::from_str(&intent.transcripts)?;
    let labels = intent
        .speaker_labels
        .as_deref()
        .map(serde_json::from_str::<EnhancementSpeakerLabels>)
        .transpose()?;
    let mut connection = durable_connection(core).await?;
    let mut transaction = connection.begin().await?;
    for table in ["transcript_chunks", "summary_processes", "transcripts"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE meeting_id = ?"))
            .bind(&intent.meeting_id)
            .execute(&mut *transaction)
            .await?;
    }
    // One commit replaces the old text with the new text.
    for segment in &segments {
        sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration) VALUES (?, ?, ?, ?, ?, ?, ?)")
            .bind(&segment.id)
            .bind(&intent.meeting_id)
            .bind(&segment.text)
            .bind(&segment.timestamp)
            .bind(segment.audio_start_time)
            .bind(segment.audio_end_time)
            .bind(segment.duration)
            .execute(&mut *transaction)
            .await?;
    }
    sqlx::query("UPDATE meetings SET updated_at = ? WHERE id = ?")
        .bind(chrono::Utc::now())
        .bind(&intent.meeting_id)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    let mut connection = durable_connection(feature).await?;
    let mut transaction = connection.begin().await?;
    sqlx::query("DELETE FROM transcript_apply_rows WHERE run_id IN (SELECT id FROM diarization_runs WHERE meeting_id = ?)")
        .bind(&intent.meeting_id).execute(&mut *transaction).await?;
    for table in [
        "enhancement_publications",
        "enhancement_reviews", // Holds the removed transcript for Undo.
        "meeting_speaker_colors",
        "diarization_runs",
        "transcript_speakers",
        "speaker_segments",
        "meeting_diarization_status",
    ] {
        sqlx::query(&format!("DELETE FROM {table} WHERE meeting_id = ?"))
            .bind(&intent.meeting_id)
            .execute(&mut *transaction)
            .await?;
    }
    if let Some(labels) = &labels {
        labels.write(&mut transaction, &intent.meeting_id).await?;
    }
    sqlx::query("DELETE FROM recording_trims WHERE meeting_id = ?")
        .bind(&intent.meeting_id)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    unlock(&intent.meeting_id);
    Ok(())
}

/// Finish each saved trim. A trim that cannot finish stays saved, and its
/// meeting stays locked, so startup continues and the next start tries again.
pub(crate) async fn recover(core: &SqlitePool, feature: &SqlitePool) -> Result<()> {
    let intents: Vec<TrimIntent> = sqlx::query_as("SELECT * FROM recording_trims")
        .fetch_all(feature)
        .await?;
    PENDING
        .lock()
        .map_err(|_| anyhow!("Could not mark the saved trims"))?
        .extend(intents.iter().map(|intent| intent.meeting_id.clone()));
    for intent in intents {
        if let Err(error) = finish_intent(core, feature, &intent).await {
            log::error!(
                "Could not finish the saved trim for {}: {error:#}",
                intent.meeting_id
            );
        }
    }
    Ok(())
}

/// Tell the user about a trim that startup recovery could not finish.
pub(crate) fn report_unfinished<R: Runtime>(app: &AppHandle<R>) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    let pending: Vec<String> = match PENDING.lock() {
        Ok(pending) if !pending.is_empty() => pending.iter().cloned().collect(),
        _ => return,
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<crate::state::AppState>();
        let message = unfinished_message(state.db_manager.pool(), &pending).await;
        app.dialog()
            .message(message)
            .title("A trim is not finished")
            .kind(MessageDialogKind::Warning)
            .show(|_| {});
    });
}

async fn unfinished_message(core: &SqlitePool, meeting_ids: &[String]) -> String {
    let mut names = Vec::new();
    for id in meeting_ids {
        let title: Option<String> = sqlx::query_scalar("SELECT title FROM meetings WHERE id = ?")
            .bind(id)
            .fetch_optional(core)
            .await
            .ok()
            .flatten();
        names.push(format!("\u{2022} {}", title.as_deref().unwrap_or(id)));
    }
    names.sort();
    format!(
        "Meetily Branch could not finish a saved trim for:\n\n{}\n\nThe saved trim was kept. Make sure that the recording folder is available, then restart Meetily Branch. Until then, you cannot open or change these meetings.\n\nIf the folder is permanently lost, you can delete the meeting. Deletion removes its saved text and cannot be undone. If the folder is only disconnected, do not delete the meeting.",
        names.join("\n")
    )
}

/// Run FFmpeg without a console window, and stop it when the user cancels.
fn run_cancellable(mut command: Command, cancelled: &AtomicBool) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Could not read from FFmpeg."))?;
    // Read while FFmpeg runs, so a full pipe cannot stop it.
    let errors = std::thread::spawn(move || {
        let mut errors = Vec::new();
        let _ = stderr.read_to_end(&mut errors);
        errors
    });
    let status = super::decoder::wait_cancellable(&mut child, cancelled, || false)?;
    if !status.success() {
        bail!(
            "Could not trim the recording: {}",
            String::from_utf8_lossy(&errors.join().unwrap_or_default())
        );
    }
    Ok(())
}

/// Stream-decode only the selected range of a Symphonia-supported file into a
/// temporary `.f32le` file inside `staging`, checking `cancelled` on every
/// packet. Returns the temp file, sample rate, channel count, and the full
/// decoded source duration.
fn decode_symphonia_range(
    source: &Path,
    staging: &Path,
    range: TrimRange,
    cancelled: &AtomicBool,
) -> Result<(tempfile::TempPath, u32, u16, f64)> {
    range.check_bounds()?;
    let mut temp = tempfile::Builder::new()
        .prefix(".meetily_trim_")
        .suffix(".f32le")
        .tempfile_in(staging)?;
    let mut writer = std::io::BufWriter::new(temp.as_file_mut());
    let mut frame_index: u64 = 0;
    let mut written_frames: u64 = 0;
    let (sample_rate, channels, total_frames) =
        super::decoder::stream_symphonia_audio(source, Some(cancelled), |samples, rate, ch| {
            let frame_len = ch as usize;
            let block_frames = (samples.len() / frame_len) as u64;
            let block_start = frame_index;
            let block_end = frame_index + block_frames;
            let start_frame = (range.start_seconds * rate as f64).round().max(0.0) as u64;
            let end_frame = (range.end_seconds * rate as f64).round().max(0.0) as u64;
            let write_start = block_start.max(start_frame);
            let write_end = block_end.min(end_frame);
            if write_start < write_end {
                let slice_start = (write_start - block_start) as usize * frame_len;
                let slice_end = (write_end - block_start) as usize * frame_len;
                for sample in &samples[slice_start..slice_end] {
                    writer.write_all(&sample.to_le_bytes())?;
                }
                written_frames += write_end - write_start;
            }
            frame_index = block_end;
            Ok(())
        })?;
    writer.flush()?;
    drop(writer);
    let decoded_duration = total_frames as f64 / sample_rate as f64;
    range.validate(decoded_duration)?;
    if written_frames == 0 {
        bail!("The trimmed audio has an invalid duration. The saved recording was kept.");
    }
    Ok((temp.into_temp_path(), sample_rate, channels, decoded_duration))
}

/// Trim the saved recording. The caller owns the meeting edit and
/// retranscription guards. `transcribe` receives a folder that holds only the
/// selected audio. Nothing saved changes until it returns new text, so a failure
/// or cancellation keeps the recording. After that, the durable intent holds
/// both replacements and recovery always finishes them.
pub(crate) async fn trim_recording<F, Fut>(
    core: &SqlitePool,
    feature: &SqlitePool,
    meeting_id: &str,
    range: TrimRange,
    cancelled: &'static AtomicBool,
    transcribe: F,
) -> Result<()>
where
    F: FnOnce(PathBuf) -> Fut,
    Fut: Future<Output = Result<NewText>>,
{
    check_ready(meeting_id).map_err(|error| anyhow!(error))?;
    let folder = meeting_folder(core, meeting_id).await?;
    let prepare_folder = folder.clone();
    let (mut staging, filename, audio_hash, duration) =
        tokio::task::spawn_blocking(move || -> Result<_> {
            let source = source_audio(&prepare_folder)?;
            range.check_bounds()?;
            let original_hash = hash_file(&source)?;
            // Check metadata before the transcription, which can take a long time.
            let metadata = prepare_folder.join("metadata.json");
            if metadata.exists() {
                if !fs::symlink_metadata(&metadata)?.file_type().is_file() {
                    bail!("The recording metadata must be a regular file.");
                }
                let value: serde_json::Value = serde_json::from_slice(&fs::read(metadata)?)?;
                if !value.is_object() {
                    bail!("The recording metadata is not an object.");
                }
            }
            if cancelled.load(Ordering::SeqCst) {
                bail!("Trim cancelled. The saved recording was kept.");
            }
            let staging = prepare_folder.join(STAGING);
            remove_saved_path(&staging)?;
            let ffmpeg = super::ffmpeg::find_ffmpeg_path()
                .ok_or_else(|| anyhow!("FFmpeg is not available."))?;
            fs::create_dir(&staging)?;
            let guard = Staging(Some(staging.clone()));
            let staged = staging.join("audio.mp4");
            // Cut on the transcript timeline and track. For FFmpeg-decoded
            // formats, keep the source timestamps and fill a delayed start with
            // silence, letting FFmpeg choose its default audio stream. For
            // Symphonia-decoded formats, stream-decode only the selected range
            // into `.trim-staged` so gapless handling and padding match
            // transcription without buffering the whole file in memory.
            let mut command = Command::new(ffmpeg);
            command.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
            let decoded_pcm = if super::decoder::needs_ffmpeg_conversion(&source) {
                let source_duration =
                    super::decoder::decoded_duration_with_cancel(&source, Some(cancelled))?;
                range.validate(source_duration)?;
                command
                    .arg("-copyts")
                    .arg("-i")
                    .arg(&source)
                    .args(["-vn", "-af"])
                    .arg(format!(
                        "aresample=async=1000:first_pts=0,atrim=start={}:end={},asetpts=PTS-STARTPTS",
                        range.start_seconds, range.end_seconds
                    ));
                None
            } else {
                let (temp_path, sample_rate, channels, _) =
                    decode_symphonia_range(&source, &staging, range, cancelled)?;
                command
                    .args([
                        "-f",
                        "f32le",
                        "-ar",
                        &sample_rate.to_string(),
                        "-ac",
                        &channels.to_string(),
                        "-i",
                    ])
                    .arg(&temp_path)
                    .arg("-vn");
                Some(temp_path)
            };
            command
                .args([
                    "-c:a",
                    "aac",
                    "-b:a",
                    "192k",
                    "-map_metadata",
                    "-1",
                    "-movflags",
                    "+faststart",
                ])
                .arg(&staged);
            run_cancellable(command, cancelled)?;
            drop(decoded_pcm);
            let actual = super::import::validate_audio_file(&staged)?.duration_seconds;
            let expected = range.end_seconds - range.start_seconds;
            // The measured AAC length can include 1024 priming samples, which
            // last longest at 7350 Hz, the lowest AAC rate.
            let surplus = actual - expected;
            if !actual.is_finite()
                || actual <= 0.0
                || surplus < -0.1
                || surplus > 0.1 + 1024.0 / 7350.0
            {
                bail!("The trimmed audio has an invalid duration. The saved recording was kept.");
            }
            if cancelled.load(Ordering::SeqCst) {
                bail!("Trim cancelled. The saved recording was kept.");
            }
            // Windows requires a writable handle to flush file buffers.
            File::options().write(true).open(&staged)?.sync_all()?;
            let mut identity = File::options()
                .write(true)
                .create_new(true)
                .open(staging.join(ORIGINAL_HASH))?;
            identity.write_all(original_hash.as_bytes())?;
            identity.sync_all()?;
            sync_folder(&staging)?;
            sync_folder(&prepare_folder)?;
            Ok((
                guard,
                source.file_name().unwrap().to_string_lossy().into_owned(),
                hash_file(&staged)?,
                actual,
            ))
        })
        .await??;
    let text = transcribe(folder.join(STAGING)).await?;
    if text.segments.is_empty() {
        bail!("No transcript text was found.");
    }
    let _replacing = begin_replacement(meeting_id, cancelled)?;
    let intent = TrimIntent {
        meeting_id: meeting_id.into(),
        folder_path: folder.to_string_lossy().into_owned(),
        original_filename: filename,
        audio_hash,
        duration_seconds: duration,
        transcripts: serde_json::to_string(&text.segments)?,
        speaker_labels: text
            .labels
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?,
    };
    let mut connection = durable_connection(feature).await?;
    sqlx::query("INSERT INTO recording_trims (meeting_id, folder_path, original_filename, audio_hash, duration_seconds, transcripts, speaker_labels) VALUES (?, ?, ?, ?, ?, ?, ?)")
        .bind(meeting_id).bind(&intent.folder_path).bind(&intent.original_filename).bind(&intent.audio_hash).bind(duration)
        .bind(&intent.transcripts).bind(&intent.speaker_labels)
        .execute(&mut connection).await?;
    staging.0 = None;
    PENDING
        .lock()
        .map_err(|_| anyhow!("Could not mark the saved trim"))?
        .insert(meeting_id.into());
    finish_intent(core, feature, &intent)
        .await
        .context("The trim is saved but could not finish. Restart Meetily Branch to finish it")?;
    Ok(())
}

#[tauri::command]
pub async fn get_recording_trim_info<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
) -> Result<f64, String> {
    check_ready(&meeting_id)?;
    let state = app.state::<crate::state::AppState>();
    let folder = meeting_folder(state.db_manager.pool(), &meeting_id)
        .await
        .map_err(|error| error.to_string())?;
    tokio::task::spawn_blocking(move || -> Result<f64> {
        super::decoder::decoded_duration(&source_audio(&folder)?)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
    static NOT_CANCELLED: AtomicBool = AtomicBool::new(false);
    static CANCELLED: AtomicBool = AtomicBool::new(true);

    fn new_text() -> NewText {
        NewText {
            segments: crate::audio::common::create_transcript_segments(&[(
                "Selected meeting talk".into(),
                0.0,
                1000.0,
            )]),
            labels: None,
        }
    }

    const MIDDLE: TrimRange = TrimRange {
        start_seconds: 1.0,
        end_seconds: 2.0,
    };

    /// Trim with a transcription that succeeds without a model.
    async fn trim(
        fixture: &Fixture,
        range: TrimRange,
        cancelled: &'static AtomicBool,
    ) -> Result<()> {
        trim_recording(
            &fixture.core,
            &fixture.feature,
            &fixture.id,
            range,
            cancelled,
            |_| async { Ok(new_text()) },
        )
        .await
    }

    struct Fixture {
        _directory: tempfile::TempDir,
        folder: PathBuf,
        core: SqlitePool,
        feature: SqlitePool,
        id: String,
    }

    impl Fixture {
        async fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let folder = directory.path().join("meeting");
            fs::create_dir(&folder).unwrap();
            let folder = fs::canonicalize(folder).unwrap();
            let open = |name: &str| {
                SqliteConnectOptions::new()
                    .filename(directory.path().join(name))
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal)
            };
            let core = SqlitePoolOptions::new()
                .connect_with(open("core.sqlite"))
                .await
                .unwrap();
            let feature = SqlitePoolOptions::new()
                .connect_with(open("feature.sqlite"))
                .await
                .unwrap();
            sqlx::migrate!("./migrations").run(&core).await.unwrap();
            sqlx::migrate!("./speaker-migrations")
                .run(&feature)
                .await
                .unwrap();
            let id = uuid::Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at, folder_path) VALUES (?, 'Keep this title', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?)")
                .bind(&id).bind(folder.to_str().unwrap()).execute(&core).await.unwrap();
            sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp) VALUES ('old', ?, 'Unwanted office talk', '00:00')")
                .bind(&id).execute(&core).await.unwrap();
            sqlx::query("INSERT INTO summary_processes (meeting_id, status, created_at, updated_at, result, result_backup) VALUES (?, 'completed', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, 'Old summary', 'Old backup')")
                .bind(&id).execute(&core).await.unwrap();
            sqlx::query("INSERT INTO transcript_chunks (meeting_id, transcript_text, model, model_name, created_at) VALUES (?, 'Old source', 'test', 'test', CURRENT_TIMESTAMP)")
                .bind(&id).execute(&core).await.unwrap();
            sqlx::query("INSERT INTO diarization_runs (id, meeting_id, status, method, transcript_backup) VALUES ('run', ?, 'applying', 'test', 'Old transcript backup')")
                .bind(&id).execute(&feature).await.unwrap();
            sqlx::query("INSERT INTO transcript_apply_rows (run_id, row_kind, ordinal, transcript_id, transcript_json) VALUES ('run', 'live', 0, 'old', 'Old text')")
                .execute(&feature).await.unwrap();
            sqlx::query("INSERT INTO transcript_speakers (transcript_id, meeting_id, speaker_id) VALUES ('old', ?, 'S1')")
                .bind(&id).execute(&feature).await.unwrap();
            sqlx::query("INSERT INTO speaker_segments (id, meeting_id, source, start_time, end_time, diarization_status) VALUES ('s1', ?, 'mixed', 0, 3, 'final')")
                .bind(&id).execute(&feature).await.unwrap();
            sqlx::query("INSERT INTO enhancement_publications (meeting_id, original_rows, proposed_rows, core_backup) VALUES (?, 'Old text', 'New text', 'Backup text')")
                .bind(&id).execute(&feature).await.unwrap();
            sqlx::query("INSERT INTO enhancement_reviews (id, meeting_id, payload) VALUES ('review', ?, 'Old transcript')")
                .bind(&id).execute(&feature).await.unwrap();
            fs::write(folder.join("metadata.json"), br#"{"meeting_name":"Keep this title","audio_file":"original.wav","detected_summary_language":"en","summary_language":"fr"}"#).unwrap();
            for name in [".diarization", ".checkpoints"] {
                fs::create_dir(folder.join(name)).unwrap();
                fs::write(folder.join(name).join("retained-audio"), b"original audio").unwrap();
            }
            fs::write(folder.join("transcripts.json"), b"Old text").unwrap();
            fs::write(folder.join(".transcripts.json.tmp"), b"Old backup text").unwrap();
            Self {
                _directory: directory,
                folder,
                core,
                feature,
                id,
            }
        }

        fn audio(&self) {
            self.audio_at(16000);
        }

        fn audio_at(&self, rate: u32) {
            // Three distinct tones. Only the middle tone must remain.
            let ffmpeg = super::super::ffmpeg::find_ffmpeg_path()
                .expect("FFmpeg must be available for trim tests");
            let tones = format!("aevalsrc=0.3*sin(2*PI*if(lt(t\\,1)\\,440\\,if(lt(t\\,2)\\,880\\,1320))*t):s={rate}:d=3");
            let output = Command::new(ffmpeg)
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    &tones,
                    "-y",
                ])
                .arg(self.folder.join("original.wav"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        async fn intent(&self) -> TrimIntent {
            fs::write(self.folder.join("original.wav"), b"original audio").unwrap();
            fs::write(self.folder.join("staged.mp4"), b"trimmed audio").unwrap();
            let intent = TrimIntent {
                meeting_id: self.id.clone(),
                folder_path: self.folder.to_str().unwrap().into(),
                original_filename: "original.wav".into(),
                audio_hash: hash_file(&self.folder.join("staged.mp4")).unwrap(),
                duration_seconds: 1.0,
                transcripts: serde_json::to_string(&new_text().segments).unwrap(),
                speaker_labels: None,
            };
            fs::create_dir(self.folder.join(STAGING)).unwrap();
            fs::write(
                self.folder.join(STAGING).join(ORIGINAL_HASH),
                hash_file(&self.folder.join("original.wav")).unwrap(),
            )
            .unwrap();
            fs::rename(
                self.folder.join("staged.mp4"),
                self.folder.join(STAGING).join("audio.mp4"),
            )
            .unwrap();
            sqlx::query("INSERT INTO recording_trims VALUES (?, ?, ?, ?, ?, ?, ?)")
                .bind(&intent.meeting_id)
                .bind(&intent.folder_path)
                .bind(&intent.original_filename)
                .bind(&intent.audio_hash)
                .bind(intent.duration_seconds)
                .bind(&intent.transcripts)
                .bind(&intent.speaker_labels)
                .execute(&self.feature)
                .await
                .unwrap();
            intent
        }

        /// The trim stays saved, the meeting stays locked, and no text is lost.
        async fn assert_unfinished(&self) {
            assert!(check_ready(&self.id).is_err());
            let found = crate::api::api::search_ready_transcripts(&self.core, "Unwanted")
                .await
                .unwrap();
            assert!(found.is_empty(), "search returned a locked meeting");
            let warning = unfinished_message(&self.core, &[self.id.clone()]).await;
            assert!(warning.contains("Keep this title"));
            let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recording_trims")
                .fetch_one(&self.feature)
                .await
                .unwrap();
            assert_eq!(pending, 1);
            let text: String =
                sqlx::query_scalar("SELECT transcript FROM transcripts WHERE meeting_id = ?")
                    .bind(&self.id)
                    .fetch_one(&self.core)
                    .await
                    .unwrap();
            assert_eq!(text, "Unwanted office talk");
            assert!(self.folder.join("transcripts.json").exists());
        }

        async fn assert_cleared(&self) {
            let text: Vec<String> =
                sqlx::query_scalar("SELECT transcript FROM transcripts WHERE meeting_id = ?")
                    .bind(&self.id)
                    .fetch_all(&self.core)
                    .await
                    .unwrap();
            assert_eq!(text, ["Selected meeting talk"]);
            for table in ["summary_processes", "transcript_chunks"] {
                let count: i64 = sqlx::query_scalar(&format!(
                    "SELECT COUNT(*) FROM {table} WHERE meeting_id = ?"
                ))
                .bind(&self.id)
                .fetch_one(&self.core)
                .await
                .unwrap();
                assert_eq!(count, 0, "{table}");
            }
            for table in [
                "recording_trims",
                "enhancement_publications",
                "enhancement_reviews",
                "meeting_speaker_colors",
                "diarization_runs",
                "transcript_speakers",
                "speaker_segments",
                "meeting_diarization_status",
            ] {
                let count: i64 = sqlx::query_scalar(&format!(
                    "SELECT COUNT(*) FROM {table} WHERE meeting_id = ?"
                ))
                .bind(&self.id)
                .fetch_one(&self.feature)
                .await
                .unwrap();
                assert_eq!(count, 0, "{table}");
            }
            let apply: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transcript_apply_rows")
                .fetch_one(&self.feature)
                .await
                .unwrap();
            assert_eq!(apply, 0);
            for name in [
                "original.wav",
                STAGING,
                ".diarization",
                ".checkpoints",
                ".transcripts.json.tmp",
            ] {
                assert!(!self.folder.join(name).exists(), "{name} was retained");
            }
            let metadata: serde_json::Value =
                serde_json::from_slice(&fs::read(self.folder.join("metadata.json")).unwrap())
                    .unwrap();
            assert_eq!(metadata["audio_file"], "audio.mp4");
            assert_eq!(metadata["status"], "completed");
            let exported = fs::read_to_string(self.folder.join("transcripts.json")).unwrap();
            assert!(exported.contains("Selected meeting talk"));
            assert!(!exported.contains("Old text"));
            assert_eq!(metadata["summary_language"], "fr");
            assert!(metadata.get("detected_summary_language").is_none());
            assert_eq!(metadata["transcript_file"], "transcripts.json");
            let title: String = sqlx::query_scalar("SELECT title FROM meetings WHERE id = ?")
                .bind(&self.id)
                .fetch_one(&self.core)
                .await
                .unwrap();
            assert_eq!(title, "Keep this title");
            assert!(check_ready(&self.id).is_ok());
        }
    }

    #[tokio::test]
    async fn trims_both_ends_and_removes_old_audio_text_and_recovery_data() {
        for format in ["wav", "mp4"] {
            let fixture = Fixture::new().await;
            fixture.audio();
            if format == "mp4" {
                let output = Command::new(super::super::ffmpeg::find_ffmpeg_path().unwrap())
                    .args(["-hide_banner", "-loglevel", "error", "-i"])
                    .arg(fixture.folder.join("original.wav"))
                    .args(["-c:a", "aac", "-y"])
                    .arg(fixture.folder.join("audio.mp4"))
                    .output()
                    .unwrap();
                assert!(output.status.success());
                fs::remove_file(fixture.folder.join("original.wav")).unwrap();
            }
            trim(&fixture, MIDDLE, &NOT_CANCELLED).await.unwrap();
            fixture.assert_cleared().await;
            let decoded =
                super::super::decoder::decode_audio_file(&fixture.folder.join("audio.mp4"))
                    .unwrap();
            assert!((decoded.duration_seconds - 1.0).abs() < 0.1);
            // Skip AAC boundary padding. Neither the 440 Hz start nor the 1320 Hz
            // end may remain in either half of the retained audio.
            let rate = decoded.sample_rate as usize;
            for fraction in [0.1, 0.6] {
                let start = (fraction * rate as f64) as usize;
                let samples = &decoded.samples[start..start + rate / 4];
                let crossings = samples
                    .windows(2)
                    .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
                    .count();
                let frequency = crossings as f64 * 4.0;
                assert!(
                    (frequency - 880.0).abs() < 25.0,
                    "retained frequency: {frequency}"
                );
            }
        }
    }

    #[tokio::test]
    async fn trim_cuts_delayed_audio_on_the_transcript_timeline() {
        let fixture = Fixture::new().await;
        let sources = tempfile::tempdir().unwrap();
        let plain = sources.path().join("plain.m4a");
        let ffmpeg = super::super::ffmpeg::find_ffmpeg_path().unwrap();
        let run = |args: &[&str], output: &Path| {
            let status = Command::new(&ffmpeg)
                .args(["-hide_banner", "-loglevel", "error", "-y"])
                .args(args)
                .arg(output)
                .status()
                .unwrap();
            assert!(status.success());
        };
        // A tone in the second media second. With the 1 s delay, it is at 2 to 3 s.
        let tone = "aevalsrc=0.3*sin(2*PI*880*t)*between(t\\,1\\,2):s=16000:d=3";
        run(&["-f", "lavfi", "-i", tone, "-c:a", "aac"], &plain);
        run(
            &[
                "-itsoffset",
                "1",
                "-i",
                plain.to_str().unwrap(),
                "-c",
                "copy",
                "-copyts",
            ],
            &fixture.folder.join("audio.mp4"),
        );
        let range = TrimRange {
            start_seconds: 2.0,
            end_seconds: 3.0,
        };
        trim(&fixture, range, &NOT_CANCELLED).await.unwrap();
        let decoded =
            super::super::decoder::decode_audio_file(&fixture.folder.join("audio.mp4")).unwrap();
        let rate = decoded.sample_rate as usize;
        let middle = &decoded.samples[rate / 4..rate * 3 / 4];
        let level = middle.iter().map(|sample| sample.abs()).sum::<f32>() / middle.len() as f32;
        assert!(level > 0.1, "the selected tone is missing: {level}");
    }

    fn zero_crossing_frequency(samples: &[f32], rate: usize, start_s: f64, len_s: f64) -> f64 {
        let start = (start_s * rate as f64) as usize;
        let len = (len_s * rate as f64) as usize;
        let slice = &samples[start..start + len];
        let crossings = slice
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        crossings as f64 / len_s
    }

    #[tokio::test]
    async fn trim_keeps_the_default_audio_track_that_the_decoder_reads() {
        let fixture = Fixture::new().await;
        let ffmpeg = super::super::ffmpeg::find_ffmpeg_path().unwrap();
        let source = fixture.folder.join("original.mkv");
        let status = Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=0.3*sin(2*PI*440*t):s=16000:d=3",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=0.3*sin(2*PI*880*t):s=16000:d=3",
                "-map",
                "0:a:0",
                "-map",
                "1:a:0",
                "-c:a",
                "pcm_s16le",
                "-disposition:a:0",
                "0",
                "-disposition:a:1",
                "default",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());

        let original = super::super::decoder::decode_audio_to_16k_mono(&source, None).unwrap();
        let original_freq = zero_crossing_frequency(&original.samples, 16000, 1.25, 0.25);
        assert!(
            (original_freq - 880.0).abs() < 25.0,
            "expected decoder to choose the default 880 Hz track, got {original_freq}"
        );

        trim(&fixture, MIDDLE, &NOT_CANCELLED).await.unwrap();
        fixture.assert_cleared().await;
        let decoded =
            super::super::decoder::decode_audio_file(&fixture.folder.join("audio.mp4")).unwrap();
        let trimmed_freq =
            zero_crossing_frequency(&decoded.samples, decoded.sample_rate as usize, 0.25, 0.25);
        assert!(
            (trimmed_freq - 880.0).abs() < 25.0,
            "expected trim to keep the default 880 Hz track, got {trimmed_freq}"
        );
    }

    #[tokio::test]
    async fn trim_matches_symphonia_timeline_and_default_end_for_all_formats() {
        let ffmpeg = super::super::ffmpeg::find_ffmpeg_path().unwrap();
        for (ext, rate, args) in [
            ("wav", 16000u32, vec!["-c:a", "pcm_s16le"]),
            ("flac", 16000, vec!["-c:a", "flac"]),
            ("ogg", 16000, vec!["-ac", "2", "-c:a", "vorbis", "-strict", "-2"]),
            ("mp3", 8000, vec!["-c:a", "libmp3lame", "-b:a", "32k"]),
            ("mp3", 16000, vec!["-c:a", "libmp3lame", "-b:a", "64k"]),
        ] {
            let fixture = Fixture::new().await;
            let source = fixture.folder.join(format!("original.{ext}"));
            let tones = format!("aevalsrc=0.3*sin(2*PI*if(lt(t\\,0.5)\\,440\\,880)*t):s={rate}:d=2");
            let status = Command::new(&ffmpeg)
                .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", &tones])
                .args(&args)
                .arg(&source)
                .status()
                .unwrap();
            assert!(status.success(), "{ext} {rate}");

            let info = super::super::import::validate_audio_file(&source).unwrap();
            let before = super::super::decoder::decode_audio_to_16k_mono(&source, None).unwrap();
            let start = 0.5;
            let range = TrimRange {
                start_seconds: start,
                end_seconds: info.duration_seconds,
            };
            trim(&fixture, range, &NOT_CANCELLED)
                .await
                .unwrap_or_else(|e| panic!("{ext} {rate} failed: {e:#}"));

            let after =
                super::super::decoder::decode_audio_to_16k_mono(&fixture.folder.join("audio.mp4"), None)
                    .unwrap();
            let expected_len = info.duration_seconds - start;
            assert!(
                (after.duration_seconds - expected_len).abs() < 0.12,
                "{ext} {rate}: expected ~{expected_len:.3}s, got {:.3}s",
                after.duration_seconds
            );
            // Compare the start of the cut directly to the transcript decoder's
            // timeline starting at 0.5 s. For 8 kHz MP3 with gapless off, the
            // decoder still has ~0.138 s of 440 Hz/padding after 0.5 s.
            let win = (0.08 * 16000.0) as usize;
            let src_start = (start * 16000.0) as usize;
            let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
            let src_first_rms = rms(&before.samples[src_start..src_start + win]);
            let dst_first_rms = rms(&after.samples[..win]);
            let src_tail_rms = rms(&before.samples[before.samples.len() - win..]);
            let dst_tail_rms = rms(&after.samples[after.samples.len() - win..]);
            // Find where a steady 880 Hz tone starts on both timelines.
            let find_880_start = |samples: &[f32]| -> Option<f64> {
                let step = 160; // 10 ms
                let window = 800; // 50 ms
                let is_880 = |pos: usize| {
                    pos + window <= samples.len()
                        && rms(&samples[pos..pos + window]) > 0.05
                        && (zero_crossing_frequency(
                            samples,
                            16000,
                            pos as f64 / 16000.0,
                            window as f64 / 16000.0,
                        ) - 880.0)
                            .abs()
                            < 80.0
                };
                let mut pos = 0;
                while pos + window <= samples.len() {
                    if is_880(pos) && is_880(pos + step * 2) && is_880(pos + step * 4) {
                        return Some(pos as f64 / 16000.0);
                    }
                    pos += step;
                }
                None
            };
            let before_880 = find_880_start(&before.samples).expect("880 Hz in source");
            let after_880 = find_880_start(&after.samples).expect("880 Hz in trimmed");
            let expected_after_880 = (before_880 - start).max(0.0);
            assert!(
                (after_880 - expected_after_880).abs() < 0.05,
                "{ext} {rate}: 880 Hz transition shifted (source={before_880:.3}s, expected trimmed={expected_after_880:.3}s, got={after_880:.3}s, rms start {src_first_rms:.3} vs {dst_first_rms:.3}, tail {src_tail_rms:.3} vs {dst_tail_rms:.3})"
            );
        }
    }

    #[tokio::test]
    async fn trims_low_rate_audio_with_a_long_aac_priming_delay() {
        let fixture = Fixture::new().await;
        fixture.audio_at(8000);
        trim(&fixture, MIDDLE, &NOT_CANCELLED).await.unwrap();
        fixture.assert_cleared().await;
    }

    #[cfg(unix)]
    #[test]
    fn cancel_stops_a_running_ffmpeg_process() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let started = std::time::Instant::now();
        let error = run_cancellable(command, &CANCELLED).unwrap_err();
        assert!(error.to_string().contains("Trim cancelled"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn rejects_invalid_or_unchanged_ranges() {
        for (start_seconds, end_seconds) in [
            (f64::NAN, 2.0),
            (0.0, f64::INFINITY),
            (-1.0, 2.0),
            (2.0, 1.0),
            (1.0, 1.0),
            (0.0, 3.1),
            (0.0, 3.0),
        ] {
            assert!(TrimRange {
                start_seconds,
                end_seconds
            }
            .validate(3.0)
            .is_err());
        }
        assert!(TrimRange {
            start_seconds: 0.5,
            end_seconds: 2.5
        }
        .validate(3.0)
        .is_ok());
    }

    #[test]
    fn summaries_can_run_together_but_cannot_overlap_a_trim_of_the_same_meeting() {
        let first = try_summary("trim-summary-lock").unwrap();
        let second = try_summary("trim-summary-lock").unwrap();
        assert!(try_trim("trim-summary-lock").is_err());
        assert!(try_trim("other-trim-summary-lock").is_ok());
        drop(first);
        assert!(try_trim("trim-summary-lock").is_err());
        drop(second);
        let trim = try_trim("trim-summary-lock").unwrap();
        assert!(try_summary("trim-summary-lock").is_err());
        drop(trim);
        assert!(try_summary("trim-summary-lock").is_ok());
    }

    #[tokio::test]
    async fn cancel_and_invalid_range_keep_the_original_files_and_transcript() {
        let fixture = Fixture::new().await;
        fixture.audio();
        let before = hash_file(&fixture.folder.join("original.wav")).unwrap();
        for (range, cancelled) in [
            (
                TrimRange {
                    start_seconds: 0.0,
                    end_seconds: 4.0,
                },
                &NOT_CANCELLED,
            ),
            (
                TrimRange {
                    start_seconds: 1.0,
                    end_seconds: 2.0,
                },
                &CANCELLED,
            ),
        ] {
            assert!(trim(&fixture, range, cancelled).await.is_err());
            assert_eq!(
                hash_file(&fixture.folder.join("original.wav")).unwrap(),
                before
            );
            assert!(fixture.folder.join("transcripts.json").exists());
            assert!(!fixture.folder.join(STAGING).exists());
            let text: String =
                sqlx::query_scalar("SELECT transcript FROM transcripts WHERE meeting_id = ?")
                    .bind(&fixture.id)
                    .fetch_one(&fixture.core)
                    .await
                    .unwrap();
            assert_eq!(text, "Unwanted office talk");
        }
    }

    #[tokio::test]
    async fn startup_finishes_each_interrupted_file_transition_before_speaker_recovery() {
        for step in 0..4 {
            let fixture = Fixture::new().await;
            let intent = fixture.intent().await;
            if step == 1 || step == 2 {
                fs::remove_file(fixture.folder.join("original.wav")).unwrap();
            }
            if step == 2 {
                fs::rename(
                    fixture.folder.join(STAGING).join("audio.mp4"),
                    fixture.folder.join("audio.mp4"),
                )
                .unwrap();
            } else if step == 3 {
                finish_files(&intent).unwrap();
            }
            crate::diarization::finalize::reconcile_interrupted_runs(
                &fixture.core,
                &fixture.feature,
            )
            .await
            .unwrap();
            fixture.assert_cleared().await;
            assert_eq!(
                fs::read(fixture.folder.join("audio.mp4")).unwrap(),
                b"trimmed audio"
            );
        }
    }

    #[tokio::test]
    async fn database_failure_keeps_intent_and_blocks_edits_until_recovery_finishes() {
        let fixture = Fixture::new().await;
        fixture.audio();
        sqlx::raw_sql("CREATE TRIGGER fail_trim BEFORE DELETE ON recording_trims BEGIN SELECT RAISE(FAIL, 'test disk failure'); END;")
            .execute(&fixture.feature).await.unwrap();
        let error = trim(&fixture, MIDDLE, &NOT_CANCELLED).await.unwrap_err();
        assert!(error.to_string().contains("Restart Meetily Branch"));
        assert!(crate::diarization::operations::try_meeting_edit(&fixture.id).is_err());
        let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recording_trims")
            .fetch_one(&fixture.feature)
            .await
            .unwrap();
        assert_eq!(pending, 1);
        // The job still unloads its engine. A cancel must not hide this failure.
        assert!(request_cancel(&fixture.id, &AtomicBool::new(false)).is_err());
        sqlx::raw_sql("DROP TRIGGER fail_trim")
            .execute(&fixture.feature)
            .await
            .unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        fixture.assert_cleared().await;
    }

    #[tokio::test]
    async fn recovery_does_not_mistake_original_audio_for_a_missing_trim() {
        let fixture = Fixture::new().await;
        fixture.intent().await;
        fs::rename(
            fixture.folder.join("original.wav"),
            fixture.folder.join("audio.mp4"),
        )
        .unwrap();
        fs::remove_dir_all(fixture.folder.join(STAGING)).unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        fixture.assert_unfinished().await;
        assert_eq!(
            fs::read(fixture.folder.join("audio.mp4")).unwrap(),
            b"original audio"
        );
    }

    #[tokio::test]
    async fn uppercase_import_extension_does_not_remove_the_trimmed_output() {
        let fixture = Fixture::new().await;
        let mut intent = fixture.intent().await;
        intent.original_filename = "audio.MP4".into();
        fs::rename(
            fixture.folder.join("original.wav"),
            fixture.folder.join("audio.MP4"),
        )
        .unwrap();
        sqlx::query(
            "UPDATE recording_trims SET original_filename = 'audio.MP4' WHERE meeting_id = ?",
        )
        .bind(&fixture.id)
        .execute(&fixture.feature)
        .await
        .unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        assert_eq!(
            fs::read(fixture.folder.join("audio.mp4")).unwrap(),
            b"trimmed audio"
        );
        let media: Vec<_> = fs::read_dir(&fixture.folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("mp4"))
            })
            .collect();
        assert_eq!(media.len(), 1);
        // Recovery after the audio rename must not remove the output either.
        sqlx::query("INSERT INTO recording_trims VALUES (?, ?, ?, ?, ?, ?, ?)")
            .bind(&intent.meeting_id)
            .bind(&intent.folder_path)
            .bind(&intent.original_filename)
            .bind(&intent.audio_hash)
            .bind(intent.duration_seconds)
            .bind(&intent.transcripts)
            .bind(&intent.speaker_labels)
            .execute(&fixture.feature)
            .await
            .unwrap();
        let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recording_trims")
            .fetch_one(&fixture.feature)
            .await
            .unwrap();
        assert_eq!(pending, 1);
        recover(&fixture.core, &fixture.feature).await.unwrap();
        fixture.assert_cleared().await;
        assert_eq!(
            fs::read(fixture.folder.join("audio.mp4")).unwrap(),
            b"trimmed audio"
        );
    }

    #[tokio::test]
    async fn recovery_keeps_a_replacement_recording_at_the_original_path() {
        let fixture = Fixture::new().await;
        fixture.intent().await;
        fs::write(
            fixture.folder.join("original.wav"),
            b"replacement recording",
        )
        .unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        fixture.assert_unfinished().await;
        assert_eq!(
            fs::read(fixture.folder.join("original.wav")).unwrap(),
            b"replacement recording"
        );
        assert!(!fixture.folder.join("audio.mp4").exists());
        assert_eq!(
            fs::read(fixture.folder.join(STAGING).join("audio.mp4")).unwrap(),
            b"trimmed audio"
        );
    }

    #[tokio::test]
    async fn recovery_keeps_an_unexpected_audio_mp4_at_the_destination() {
        let fixture = Fixture::new().await;
        fixture.intent().await;
        fs::write(fixture.folder.join("audio.mp4"), b"another recording").unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        fixture.assert_unfinished().await;
        assert_eq!(
            fs::read(fixture.folder.join("audio.mp4")).unwrap(),
            b"another recording"
        );
        assert_eq!(
            fs::read(fixture.folder.join("original.wav")).unwrap(),
            b"original audio"
        );
        assert_eq!(
            fs::read(fixture.folder.join(STAGING).join("audio.mp4")).unwrap(),
            b"trimmed audio"
        );
    }

    #[tokio::test]
    async fn changed_staged_audio_is_rejected_before_the_original_is_removed() {
        let fixture = Fixture::new().await;
        fixture.intent().await;
        fs::write(
            fixture.folder.join(STAGING).join("audio.mp4"),
            b"unexpected contents",
        )
        .unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        fixture.assert_unfinished().await;
        assert_eq!(
            fs::read(fixture.folder.join("original.wav")).unwrap(),
            b"original audio"
        );
    }

    #[tokio::test]
    async fn refuses_shared_folders_extra_audio_and_paths_outside_the_meeting() {
        let fixture = Fixture::new().await;
        fixture.audio();
        fs::write(fixture.folder.join("extra.wav"), b"another recording").unwrap();
        assert!(source_audio(&fixture.folder)
            .unwrap_err()
            .to_string()
            .contains("more than one"));
        fs::remove_file(fixture.folder.join("extra.wav")).unwrap();
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at, folder_path) VALUES ('other', 'Other', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?)")
            .bind(fixture.folder.to_str().unwrap()).execute(&fixture.core).await.unwrap();
        assert!(meeting_folder(&fixture.core, &fixture.id)
            .await
            .unwrap_err()
            .to_string()
            .contains("Another meeting"));
        let mut intent = fixture.intent().await;
        intent.original_filename = "../outside.wav".into();
        assert!(finish_files(&intent).is_err());
        assert!(fixture.folder.join(STAGING).join("audio.mp4").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn links_do_not_read_or_remove_audio_outside_the_meeting() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new().await;
        let outside = fixture._directory.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("audio.wav"), b"external audio").unwrap();
        symlink(
            outside.join("audio.wav"),
            fixture.folder.join("original.wav"),
        )
        .unwrap();
        assert!(source_audio(&fixture.folder).is_err());
        fs::remove_file(fixture.folder.join("original.wav")).unwrap();
        fixture.intent().await;
        fs::remove_dir_all(fixture.folder.join(".diarization")).unwrap();
        symlink(&outside, fixture.folder.join(".diarization")).unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        assert_eq!(
            fs::read(outside.join("audio.wav")).unwrap(),
            b"external audio"
        );
        assert!(!fixture.folder.join(".diarization").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recovery_refuses_a_symlinked_staging_directory() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new().await;
        fixture.intent().await;
        let outside = fixture._directory.path().join("outside");
        fs::rename(fixture.folder.join(STAGING), &outside).unwrap();
        symlink(&outside, fixture.folder.join(STAGING)).unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        fixture.assert_unfinished().await;
        assert_eq!(
            fs::read(fixture.folder.join("original.wav")).unwrap(),
            b"original audio"
        );
        assert!(!fixture.folder.join("audio.mp4").exists());
        assert_eq!(
            fs::read(outside.join("audio.mp4")).unwrap(),
            b"trimmed audio"
        );
    }

    #[tokio::test]
    async fn startup_continues_when_a_trim_cannot_finish_and_a_later_start_finishes_it() {
        let fixture = Fixture::new().await;
        fixture.intent().await;
        // The user moved the recording folder.
        let moved = fixture.folder.with_extension("moved");
        fs::rename(&fixture.folder, &moved).unwrap();
        crate::diarization::finalize::reconcile_interrupted_runs(&fixture.core, &fixture.feature)
            .await
            .unwrap();
        assert!(check_ready(&fixture.id).is_err());
        assert_eq!(
            fs::read(moved.join("original.wav")).unwrap(),
            b"original audio"
        );
        fs::rename(&moved, &fixture.folder).unwrap();
        fixture.assert_unfinished().await;

        crate::diarization::finalize::reconcile_interrupted_runs(&fixture.core, &fixture.feature)
            .await
            .unwrap();
        fixture.assert_cleared().await;
    }

    async fn delete(fixture: &Fixture) -> Result<bool, sqlx::Error> {
        crate::api::api::delete_meeting_and_cleanup(&fixture.core, &fixture.feature, &fixture.id)
            .await
    }

    #[tokio::test]
    async fn user_can_delete_a_meeting_when_its_recording_folder_is_lost() {
        let fixture = Fixture::new().await;
        fixture.intent().await;
        fs::remove_dir_all(&fixture.folder).unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        assert!(check_ready(&fixture.id).is_err());

        assert!(delete(&fixture).await.unwrap());
        assert!(check_ready(&fixture.id).is_ok());
        let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recording_trims")
            .fetch_one(&fixture.feature)
            .await
            .unwrap();
        assert_eq!(pending, 0);
    }

    #[tokio::test]
    async fn delete_of_an_unfinished_trim_keeps_the_files_in_a_disconnected_folder() {
        let fixture = Fixture::new().await;
        fixture.intent().await;
        let unplugged = fixture.folder.with_extension("unplugged");
        fs::rename(&fixture.folder, &unplugged).unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();

        assert!(delete(&fixture).await.unwrap());
        assert_eq!(
            fs::read(unplugged.join("original.wav")).unwrap(),
            b"original audio"
        );
        assert_eq!(
            fs::read(unplugged.join(STAGING).join("audio.mp4")).unwrap(),
            b"trimmed audio"
        );
    }

    #[tokio::test]
    async fn startup_removes_a_saved_trim_whose_meeting_was_deleted() {
        let fixture = Fixture::new().await;
        fixture.intent().await;
        // The app stopped after the delete, before it removed the saved trim.
        sqlx::query("DELETE FROM meetings WHERE id = ?")
            .bind(&fixture.id)
            .execute(&fixture.core)
            .await
            .unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        assert!(check_ready(&fixture.id).is_ok());
        let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recording_trims")
            .fetch_one(&fixture.feature)
            .await
            .unwrap();
        assert_eq!(pending, 0);
    }

    #[tokio::test]
    async fn cancellation_is_rejected_after_the_replacement_starts() {
        let fixture = Fixture::new().await;
        fixture.audio();
        let cancelled: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        // Hold the feature write lock so the trim waits after it commits to replacing.
        let mut blocker = fixture.feature.acquire().await.unwrap();
        sqlx::raw_sql("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .unwrap();
        let core = fixture.core.clone();
        let feature = fixture.feature.clone();
        let id = fixture.id.clone();
        let task = tokio::spawn(async move {
            trim_recording(&core, &feature, &id, MIDDLE, cancelled, |_| async {
                Ok(new_text())
            })
            .await
        });
        let mut started = false;
        for _ in 0..100 {
            if REPLACING
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&fixture.id)
            {
                started = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(started, "the trim must start its replacement");
        let error = request_cancel(&fixture.id, cancelled).unwrap_err();
        assert!(error.contains("cannot be cancelled"));
        assert!(!cancelled.load(Ordering::SeqCst));
        sqlx::raw_sql("ROLLBACK")
            .execute(&mut *blocker)
            .await
            .unwrap();
        drop(blocker);
        task.await.unwrap().unwrap();
        fixture.assert_cleared().await;
    }

    #[tokio::test]
    async fn failed_transcription_keeps_the_original_audio_and_text() {
        let fixture = Fixture::new().await;
        fixture.audio();
        let before = hash_file(&fixture.folder.join("original.wav")).unwrap();
        for failure in [true, false] {
            let error = trim_recording(
                &fixture.core,
                &fixture.feature,
                &fixture.id,
                MIDDLE,
                &NOT_CANCELLED,
                |staging| async move {
                    assert!(staging.join("audio.mp4").is_file());
                    if failure {
                        bail!("test model load failure");
                    }
                    Ok(NewText {
                        segments: Vec::new(),
                        labels: None,
                    })
                },
            )
            .await;
            assert!(error.is_err());
            assert_eq!(
                hash_file(&fixture.folder.join("original.wav")).unwrap(),
                before
            );
            assert!(!fixture.folder.join(STAGING).exists());
            assert!(fixture.folder.join("transcripts.json").exists());
            assert!(fixture.folder.join(".diarization").exists());
            assert!(check_ready(&fixture.id).is_ok());
            for (pool, table, count) in [
                (&fixture.core, "transcripts", 1),
                (&fixture.core, "summary_processes", 1),
                (&fixture.feature, "enhancement_reviews", 1),
                (&fixture.feature, "recording_trims", 0),
            ] {
                let rows: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                    .fetch_one(pool)
                    .await
                    .unwrap();
                assert_eq!(rows, count, "{table}");
            }
        }
    }

    #[tokio::test]
    async fn vbr_mp3_without_xing_header_uses_decoded_duration() {
        let fixture = Fixture::new().await;
        let ffmpeg = super::super::ffmpeg::find_ffmpeg_path().unwrap();
        let source = fixture.folder.join("original.mp3");
        // High-bitrate noise at the start followed by low-bitrate silence causes
        // Symphonia's metadata estimate (without a Xing header) to be far shorter
        // than the real decoded length.
        let status = Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "anoisesrc=d=1:r=16000:a=0.3",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=d=29:r=16000",
                "-filter_complex",
                "[0:a][1:a]concat=n=2:v=0:a=1[out]",
                "-map",
                "[out]",
                "-c:a",
                "libmp3lame",
                "-q:a",
                "0",
                "-write_xing",
                "0",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());

        let estimated = super::super::import::validate_audio_file(&source)
            .unwrap()
            .duration_seconds;
        let decoded = super::super::decoder::decoded_duration(&source).unwrap();
        assert!(
            decoded - estimated > 10.0,
            "expected VBR estimate ({estimated:.2}s) to underestimate decoded length ({decoded:.2}s)"
        );

        let range = TrimRange {
            start_seconds: 1.0,
            end_seconds: decoded,
        };
        trim(&fixture, range, &NOT_CANCELLED).await.unwrap();
        let after = super::super::decoder::decode_audio_to_16k_mono(
            &fixture.folder.join("audio.mp4"),
            None,
        )
        .unwrap();
        assert!(
            (after.duration_seconds - (decoded - 1.0)).abs() < 0.2,
            "expected ~{:.2}s after trim, got {:.2}s",
            decoded - 1.0,
            after.duration_seconds
        );
    }

    #[tokio::test]
    async fn recovery_removes_leftover_temp_pcm_inside_staging() {
        let fixture = Fixture::new().await;
        fixture.intent().await;
        let leftover = fixture
            .folder
            .join(STAGING)
            .join(".meetily_trim_leftover.f32le");
        fs::write(&leftover, b"leftover raw audio").unwrap();
        recover(&fixture.core, &fixture.feature).await.unwrap();
        fixture.assert_cleared().await;
        assert!(!leftover.exists());
        assert!(!fixture.folder.join(STAGING).exists());
    }

    #[test]
    fn symphonia_range_writes_only_selected_audio_inside_staging_and_cancels_mid_stream() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("long.wav");
        let staging = dir.path().join(STAGING);
        fs::create_dir(&staging).unwrap();
        let ffmpeg = super::super::ffmpeg::find_ffmpeg_path().unwrap();
        let status = Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=16000:duration=10",
                "-ac",
                "2",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());

        let (temp_path, sample_rate, channels, decoded_duration) = decode_symphonia_range(
            &source,
            &staging,
            TrimRange {
                start_seconds: 1.0,
                end_seconds: 2.0,
            },
            &NOT_CANCELLED,
        )
        .unwrap();
        assert_eq!(sample_rate, 16000);
        assert_eq!(channels, 2);
        assert!((decoded_duration - 10.0).abs() < 0.05);
        assert_eq!(temp_path.parent(), Some(staging.as_path()));
        let expected_bytes = 16000u64 * 2 * 4;
        assert_eq!(fs::metadata(&temp_path).unwrap().len(), expected_bytes);
        drop(temp_path);

        let cancel_flag = AtomicBool::new(false);
        let mut calls = 0usize;
        let error = super::super::decoder::stream_symphonia_audio(
            &source,
            Some(&cancel_flag),
            |_, _, _| {
                calls += 1;
                cancel_flag.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("Trim cancelled"), "{error}");
        assert_eq!(calls, 1, "decode loop must stop on the next packet after cancel");
    }

    #[test]
    fn adjacent_symphonia_cuts_at_48khz_do_not_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("tone48k.wav");
        let staging = dir.path().join(STAGING);
        fs::create_dir(&staging).unwrap();
        let ffmpeg = super::super::ffmpeg::find_ffmpeg_path().unwrap();
        let status = Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1",
                "-ac",
                "1",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());

        // 0.29 * 48000.0 == 13919.999999999998 in f64. Both cuts must round the
        // boundary the same way so adjacent ranges neither overlap nor drop a frame.
        let (first, _, _, _) = decode_symphonia_range(
            &source,
            &staging,
            TrimRange {
                start_seconds: 0.0,
                end_seconds: 0.29,
            },
            &NOT_CANCELLED,
        )
        .unwrap();
        let (second, _, _, _) = decode_symphonia_range(
            &source,
            &staging,
            TrimRange {
                start_seconds: 0.29,
                end_seconds: 0.58,
            },
            &NOT_CANCELLED,
        )
        .unwrap();
        let expected_bytes = 13920u64 * 4;
        assert_eq!(fs::metadata(&first).unwrap().len(), expected_bytes);
        assert_eq!(fs::metadata(&second).unwrap().len(), expected_bytes);
    }
}
