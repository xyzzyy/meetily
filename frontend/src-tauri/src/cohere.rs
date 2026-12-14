//! Offline Cohere Transcribe 2 (2B and Nano) through the native CrispASR server.
//!
//! Meetily downloads the pinned CrispASR runtime binary and the chosen GGUF
//! model, then runs `crispasr --server --backend cohere_v2` on a loopback port
//! with a random API key in its environment. Text-only requests (live recording
//! and import) use `response_format=json` so CrispASR skips the timestamp heads;
//! Enhance uses `response_format=verbose_json` to receive the model's native
//! 10 ms word timestamps.

use crate::audio::transcription::{TranscriptResult, TranscriptionError, TranscriptionProvider};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::Mutex,
};

#[path = "cohere_artifacts.rs"]
mod artifacts;
use artifacts::{current_runtime, Artifact, ModelSpec, RuntimeSpec, MODELS};

/// The model being downloaded, if any.
static DOWNLOADING: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static CANCEL: AtomicBool = AtomicBool::new(false);
static INSTALL_LOCK: Mutex<()> = Mutex::const_new(());

/// A connection that sends nothing for this long has failed.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Cohere Transcribe 2 chunks internally into 35 s windows with continuous word
/// timestamps. Bound each HTTP request to 5 minutes so cancellation and
/// progress updates stay responsive on long recordings.
const MAX_REQUEST_SAMPLES: usize = 300 * 16_000;
const MIN_SAMPLES: usize = 1600;
const LOAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// The 14 ISO 639-1 languages supported by Cohere Transcribe 2 / Nano.
pub const SUPPORTED_LANGUAGES: &[&str] = &[
    "ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh",
];

fn supported() -> bool {
    current_runtime().is_some()
}

fn unsupported_message() -> String {
    "Cohere Transcribe 2 is not available on this platform yet.".into()
}

fn root<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    Ok(crate::model_storage::owned_models_root(app)?.join("cohere"))
}

fn model_spec(id: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().find(|model| model.id == id)
}

fn binary(path: &Path, runtime: &RuntimeSpec) -> PathBuf {
    path.join("runtime").join(runtime.binary)
}

fn runtime_ready(path: &Path, runtime: &RuntimeSpec) -> bool {
    std::fs::read_to_string(path.join("runtime/.version"))
        .map(|version| version == runtime.version)
        .unwrap_or(false)
        && binary(path, runtime).is_file()
}

fn gguf(path: &Path, artifact: &Artifact) -> PathBuf {
    path.join("gguf").join(artifact.name)
}

/// Files are only renamed into place after their size and SHA-256 match.
fn file_ready(path: &Path, artifact: &Artifact) -> bool {
    gguf(path, artifact)
        .metadata()
        .map(|m| m.len() == artifact.size)
        .unwrap_or(false)
}

fn ready(path: &Path, model: &ModelSpec) -> bool {
    let Some(runtime) = current_runtime() else {
        return false;
    };
    runtime_ready(path, runtime) && file_ready(path, &model.file)
}

/// Normalizes a language preference to one of the 14 codes accepted by
/// `cohere_v2`. Returns `None` for auto-detect or unsupported codes so CrispASR
/// uses the model's native automatic language detection (`language=auto`).
pub fn normalize_language(language: Option<&str>) -> Option<&'static str> {
    let raw = language?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
        return None;
    }
    let lowered = raw.to_ascii_lowercase();
    SUPPORTED_LANGUAGES
        .iter()
        .copied()
        .find(|code| *code == lowered)
}

pub fn validate_install<R: Runtime>(app: &AppHandle<R>, model: &str) -> Result<(), String> {
    if !supported() {
        return Err(unsupported_message());
    }
    let spec = model_spec(model).ok_or("Select a Cohere Transcribe 2 model in Settings.")?;
    if !ready(&root(app)?, spec) {
        return Err("Download Cohere Transcribe 2 in Settings first.".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn cohere_init() -> Result<(), String> {
    Ok(())
}

#[tauri::command]
pub async fn cohere_get_available_models<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Vec<Value>, String> {
    let path = root(&app)?;
    let downloading = DOWNLOADING.lock().unwrap().clone();
    let runtime_size = current_runtime()
        .map(|runtime| runtime.archive.size)
        .unwrap_or(0);
    Ok(MODELS
        .iter()
        .map(|model| {
            let status = if downloading.as_deref() == Some(model.id) {
                json!({"Downloading": {"progress": 0}})
            } else if supported() && ready(&path, model) {
                json!("Available")
            } else {
                json!("Missing")
            };
            json!({
                "name": model.id,
                "display_name": model.display_name,
                "size_mb": (model.file.size + runtime_size) / 1_000_000,
                "memory": model.memory,
                "supported": supported(),
                "status": status,
            })
        })
        .collect())
}

#[tauri::command]
pub async fn cohere_has_available_models<R: Runtime>(app: AppHandle<R>) -> Result<bool, String> {
    let path = root(&app)?;
    Ok(supported() && MODELS.iter().any(|model| ready(&path, model)))
}

fn cancelled() -> Result<(), String> {
    if CANCEL.load(Ordering::SeqCst) {
        Err("Download cancelled.".into())
    } else {
        Ok(())
    }
}

fn progress<R: Runtime>(app: &AppHandle<R>, model: &str, phase: &str, percent: u64) {
    let _ = app.emit(
        "cohere-download-progress",
        json!({"model": model, "phase": phase, "percent": percent}),
    );
}

fn partial(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// Downloads one file to `dest`. An unfinished `.part` file is resumed with an
/// HTTP range request. The file is hashed as it arrives and is only renamed
/// into place when its size and SHA-256 match.
async fn fetch(
    url: &str,
    dest: &Path,
    artifact: &Artifact,
    on_progress: impl Fn(u64),
) -> Result<(), String> {
    cancelled()?;
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| e.to_string())?;
    }
    let part = partial(dest);
    let mut have = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if have > artifact.size {
        let _ = tokio::fs::remove_file(&part).await;
        have = 0;
    }
    let mut hash = Sha256::new();
    if have > 0 {
        let mut file = tokio::fs::File::open(&part)
            .await
            .map_err(|e| e.to_string())?;
        let mut buf = vec![0; 1024 * 1024];
        loop {
            cancelled()?;
            let n = file.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
    }
    if have < artifact.size {
        let client = reqwest::Client::builder()
            .connect_timeout(STALL_TIMEOUT)
            .build()
            .map_err(|e| e.to_string())?;
        let mut request = client.get(url);
        if have > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let response = tokio::time::timeout(STALL_TIMEOUT, request.send())
            .await
            .map_err(|_| "The download server stopped responding.".to_string())?
            .and_then(|response| response.error_for_status())
            .map_err(|e| e.to_string())?;
        if have > 0 && response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            // The server sent the whole file, so start again.
            have = 0;
            hash = Sha256::new();
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(have > 0)
            .truncate(have == 0)
            .open(&part)
            .await
            .map_err(|e| e.to_string())?;
        let mut stream = response.bytes_stream();
        loop {
            cancelled()?;
            let chunk = match tokio::time::timeout(STALL_TIMEOUT, stream.next()).await {
                Err(_) => return Err("The download stalled. Try again to resume it.".into()),
                Ok(None) => break,
                Ok(Some(chunk)) => chunk.map_err(|e| e.to_string())?,
            };
            have += chunk.len() as u64;
            if have > artifact.size {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(format!("{} is larger than expected.", artifact.name));
            }
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            hash.update(&chunk);
            on_progress(have);
        }
        file.flush().await.map_err(|e| e.to_string())?;
    }
    if have != artifact.size {
        return Err("The download ended early. Try again to resume it.".into());
    }
    if format!("{:x}", hash.finalize()) != artifact.sha256 {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(format!(
            "{} failed verification. Try the download again.",
            artifact.name
        ));
    }
    tokio::fs::rename(&part, dest)
        .await
        .map_err(|e| e.to_string())
}

fn model_url(model: &ModelSpec) -> String {
    format!(
        "https://huggingface.co/{}/resolve/{}/{}",
        model.repo, model.revision, model.file.name
    )
}

async fn run(command: &mut Command) -> Result<(), String> {
    let status = command
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("Runtime setup failed ({status})."));
    }
    Ok(())
}

/// Unpacks the CrispASR runtime archive into `runtime/`.
async fn install_runtime(path: &Path, archive: &Path, runtime: &RuntimeSpec) -> Result<(), String> {
    let staging = path.join("runtime-staging");
    let _ = tokio::fs::remove_dir_all(&staging).await;
    tokio::fs::create_dir_all(&staging)
        .await
        .map_err(|e| e.to_string())?;

    let mut unpack = if cfg!(target_os = "macos") {
        let mut cmd = Command::new("/usr/bin/tar");
        cmd.arg("-xzf");
        cmd
    } else if cfg!(windows) {
        let mut cmd = Command::new("tar");
        cmd.arg("-xf");
        cmd
    } else {
        let mut cmd = Command::new("tar");
        cmd.arg("-xzf");
        cmd
    };
    unpack.arg(archive).arg("-C").arg(&staging);
    run(&mut unpack).await?;

    let unpacked = staging.join(runtime.dir);
    if !unpacked.join(runtime.binary).is_file() {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err("The runtime archive has no crispasr program.".into());
    }
    let _ = tokio::fs::remove_dir_all(path.join("runtime")).await;
    tokio::fs::rename(&unpacked, path.join("runtime"))
        .await
        .map_err(|e| e.to_string())?;
    tokio::fs::write(path.join("runtime/.version"), runtime.version)
        .await
        .map_err(|e| e.to_string())?;
    let _ = tokio::fs::remove_dir_all(&staging).await;
    let _ = tokio::fs::remove_file(archive).await;
    Ok(())
}

async fn install<R: Runtime>(
    app: &AppHandle<R>,
    path: &Path,
    model: &ModelSpec,
    runtime: &RuntimeSpec,
) -> Result<(), String> {
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|e| e.to_string())?;
    let total = runtime.archive.size + model.file.size;
    let percent = |bytes: u64| (bytes * 100 / total).min(99);
    let last_emitted = std::sync::Mutex::new(None::<(&'static str, u64)>);
    let emit_progress = |phase: &'static str, pct: u64| {
        let mut last = last_emitted.lock().unwrap();
        if *last != Some((phase, pct)) {
            *last = Some((phase, pct));
            progress(app, model.id, phase, pct);
        }
    };
    let mut done = 0;
    if !runtime_ready(path, runtime) {
        emit_progress("Downloading runtime", 0);
        let archive = path.join(runtime.archive.name);
        fetch(runtime.url, &archive, &runtime.archive, |bytes| {
            emit_progress("Downloading runtime", percent(bytes))
        })
        .await?;
        install_runtime(path, &archive, runtime).await?;
    }
    done += runtime.archive.size;
    if !file_ready(path, &model.file) {
        emit_progress("Downloading model", percent(done));
        fetch(&model_url(model), &gguf(path, &model.file), &model.file, |bytes| {
            emit_progress("Downloading model", percent(done + bytes))
        })
        .await?;
    }
    emit_progress("Download complete", 100);
    Ok(())
}

struct DownloadGuard;
impl Drop for DownloadGuard {
    fn drop(&mut self) {
        *DOWNLOADING.lock().unwrap() = None;
    }
}

#[tauri::command]
pub async fn cohere_download_model<R: Runtime>(
    app: AppHandle<R>,
    model: String,
) -> Result<(), String> {
    let runtime = current_runtime().ok_or_else(unsupported_message)?;
    let spec = model_spec(&model).ok_or("Unknown Cohere Transcribe 2 model.")?;
    {
        let mut downloading = DOWNLOADING.lock().unwrap();
        if downloading.is_some() {
            return Err("A Cohere Transcribe 2 download is already running.".into());
        }
        *downloading = Some(spec.id.to_string());
    }
    let guard = DownloadGuard;
    let _lock = INSTALL_LOCK.lock().await;
    // Bound after the lock so the download clears before a waiting delete can take the lock.
    let _guard = guard;
    if ACTIVE.load(Ordering::SeqCst) > 0 {
        return Err("Stop transcription before downloading Cohere Transcribe 2.".into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    let result = install(&app, &root(&app)?, spec, runtime).await;
    let _ = app.emit(
        "cohere-download-finished",
        json!({"model": spec.id, "error": result.as_ref().err()}),
    );
    result
}

#[tauri::command]
pub async fn cohere_cancel_download() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// Removes one model file. Removing the last model also removes the shared
/// CrispASR runtime and the `cohere` folder.
async fn delete(path: &Path, model: &ModelSpec) -> Result<(), String> {
    let file = gguf(path, &model.file);
    for target in [partial(&file), file] {
        if target.exists() {
            tokio::fs::remove_file(&target)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    let others = MODELS.iter().any(|other| {
        let file = gguf(path, &other.file);
        other.id != model.id && (file.exists() || partial(&file).exists())
    });
    if !others && path.exists() {
        tokio::fs::remove_dir_all(path)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn lock_model_files_for_delete(
    lock: &Mutex<()>,
) -> Result<tokio::sync::MutexGuard<'_, ()>, String> {
    lock.try_lock()
        .map_err(|_| "Wait for the download to stop.".to_string())
}

#[tauri::command]
pub async fn cohere_delete_model<R: Runtime>(
    app: AppHandle<R>,
    model: String,
) -> Result<(), String> {
    let spec = model_spec(&model).ok_or("Unknown Cohere Transcribe 2 model.")?;
    let _lock = lock_model_files_for_delete(&INSTALL_LOCK)?;
    if DOWNLOADING.lock().unwrap().is_some() {
        return Err("Wait for the download to stop.".into());
    }
    if ACTIVE.load(Ordering::SeqCst) > 0 {
        return Err("Stop transcription before deleting Cohere Transcribe 2.".into());
    }
    delete(&root(&app)?, spec).await
}

/// 16 kHz mono 16-bit PCM WAV.
fn wav(audio: &[f32]) -> Vec<u8> {
    let data = (audio.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + data as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&16000u32.to_le_bytes());
    bytes.extend_from_slice(&32000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    for sample in audio {
        bytes.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    bytes
}

/// A word with times in seconds from the start of the request audio.
#[derive(Debug, Clone, PartialEq)]
struct Word {
    text: String,
    start: f64,
    end: f64,
}

#[derive(Debug, Default, PartialEq)]
struct Reply {
    text: String,
    words: Vec<Word>,
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn parse_text_reply(body: &Value) -> Result<Reply, String> {
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .ok_or("Cohere Transcribe 2 reply has no transcript.")?
        .trim()
        .to_string();
    Ok(Reply {
        text,
        words: Vec::new(),
    })
}

/// Parses CrispASR's `verbose_json` reply and copies the transcript's exact
/// spaces and punctuation onto the timed words so spaced and CJK scripts both
/// join cleanly without extra spaces.
fn parse_word_reply(body: &Value, duration_s: f64) -> Result<Reply, String> {
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .ok_or("Cohere Transcribe 2 reply has no transcript.")?
        .trim()
        .to_string();
    if text.is_empty() {
        return Ok(Reply::default());
    }

    let mut raw_words: Vec<Word> = Vec::new();
    if let Some(segments) = body.get("segments").and_then(Value::as_array) {
        for segment in segments {
            if let Some(words) = segment.get("words").and_then(Value::as_array) {
                for word in words {
                    let Some(word_text) = word.get("word").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some(start) = number(word, "start") else {
                        continue;
                    };
                    let Some(end) = number(word, "end") else {
                        continue;
                    };
                    if !start.is_finite() || !end.is_finite() {
                        continue;
                    }
                    let start = start.max(0.0);
                    let end = end.max(start);
                    raw_words.push(Word {
                        text: word_text.to_string(),
                        start,
                        end,
                    });
                }
            }
        }
    }

    let words = attach_transcript_spacing(&text, raw_words, duration_s);
    Ok(Reply { text, words })
}

/// Aligns word timestamps to slices of `text` so joining them with `""`
/// reproduces `text` exactly (including spaces for Latin scripts and no spaces
/// for CJK). Falls back to one segment-wide span when CrispASR omits or fails
/// word alignment for non-empty speech.
fn attach_transcript_spacing(text: &str, mut words: Vec<Word>, duration_s: f64) -> Vec<Word> {
    if text.is_empty() {
        return Vec::new();
    }
    static FORMATTING: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let formatting = FORMATTING.get_or_init(|| regex::Regex::new(r"[\s\p{P}]").unwrap());

    let stripped_text = formatting.replace_all(text, "");
    let stripped_words: String = words
        .iter()
        .map(|w| formatting.replace_all(&w.text, ""))
        .collect();

    if !words.is_empty() && !stripped_text.is_empty() && stripped_text == stripped_words {
        let positions: Vec<usize> = text
            .char_indices()
            .filter(|(_, c)| !formatting.is_match(&c.to_string()))
            .map(|(position, _)| position)
            .collect();
        words.retain(|w| !formatting.replace_all(&w.text, "").is_empty());
        let (mut character, mut byte) = (0, 0);
        for word in &mut words {
            character += formatting.replace_all(&word.text, "").chars().count();
            let end = positions.get(character).copied().unwrap_or(text.len());
            word.text = text[byte..end].to_string();
            byte = end;
        }
        return words;
    }

    // Fall back to a single span covering the audio or valid word bounds so
    // non-empty speech is never dropped.
    let start = words.first().map(|w| w.start).unwrap_or(0.0);
    let end = words
        .last()
        .map(|w| w.end)
        .unwrap_or(duration_s)
        .max(start);
    vec![Word {
        text: text.to_string(),
        start,
        end,
    }]
}

#[derive(Clone, Copy, PartialEq)]
enum Job {
    Text,
    Words,
}

enum RequestError {
    Segment(String),
    Server(String),
}

struct Server {
    child: Child,
    base: String,
    key: String,
    client: reqwest::Client,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

fn last_log_line(path: &Path) -> String {
    let log = std::fs::read_to_string(path).unwrap_or_default();
    let line = log.lines().rev().find(|line| !line.trim().is_empty());
    line.unwrap_or("no details")
        .trim()
        .chars()
        .take(300)
        .collect()
}

impl Server {
    async fn spawn(
        path: &Path,
        model: &ModelSpec,
        runtime: &RuntimeSpec,
    ) -> Result<Self, String> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .map_err(|e| e.to_string())?
            .port();
        // Other local programs could reach a loopback port. The key keeps them out.
        let key: String = rand::random::<[u8; 32]>()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let log_path = path.join("server.log");
        let log = std::fs::File::create(&log_path).map_err(|e| e.to_string())?;

        let mut command = Command::new(binary(path, runtime));
        command
            .arg("--server")
            .args(["--backend", "cohere_v2"])
            .arg("-m")
            .arg(gguf(path, &model.file))
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--lid-backend",
                "off",
                "--no-warmup",
            ])
            .env("CRISPASR_API_KEYS", &key)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .kill_on_drop(true);

        #[cfg(windows)]
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW

        let child = command.spawn().map_err(|e| e.to_string())?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        let mut server = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            key,
            client,
        };
        server.wait_ready(&log_path).await?;
        Ok(server)
    }

    async fn wait_ready(&mut self, log_path: &Path) -> Result<(), String> {
        let started = tokio::time::Instant::now();
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(format!(
                    "Cohere Transcribe 2 stopped while loading ({status}): {}. See cohere/server.log.",
                    last_log_line(log_path)
                ));
            }
            let ready = self
                .client
                .get(format!("{}/health", self.base))
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .map(|response| response.status().is_success())
                .unwrap_or(false);
            if ready {
                return Ok(());
            }
            if started.elapsed() > LOAD_TIMEOUT {
                return Err(
                    "Cohere Transcribe 2 took too long to load. See cohere/server.log.".into(),
                );
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn request(
        &mut self,
        audio: &[f32],
        job: Job,
        language: Option<&str>,
    ) -> Result<Reply, RequestError> {
        let duration_s = audio.len() as f64 / 16_000.0;
        // Allow plenty of headroom on CPU-only machines.
        let timeout =
            Duration::from_secs(300) + Duration::from_secs_f64(duration_s * 4.0);
        let file = reqwest::multipart::Part::bytes(wav(audio))
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| RequestError::Segment(e.to_string()))?;
        let format = match job {
            Job::Text => "json",
            Job::Words => "verbose_json",
        };
        let lang_value = normalize_language(language).unwrap_or("auto");
        let form = reqwest::multipart::Form::new()
            .part("file", file)
            .text("response_format", format)
            .text("language", lang_value);

        let response = self
            .client
            .post(format!("{}/v1/audio/transcriptions", self.base))
            .bearer_auth(&self.key)
            .multipart(form)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| RequestError::Server(format!("Cohere Transcribe 2 request failed: {e}")))?;
        let status = response.status();
        let reply: Value = response.json().await.map_err(|e| {
            RequestError::Server(format!("Cohere Transcribe 2 reply is invalid: {e}"))
        })?;
        if !status.is_success() {
            let message = reply
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| reply.get("error").and_then(Value::as_str))
                .unwrap_or("no details");
            let error = format!("Cohere Transcribe 2 ({status}): {message}");
            return Err(match self.child.try_wait() {
                Ok(None) => RequestError::Segment(error),
                _ => RequestError::Server(error),
            });
        }
        match job {
            Job::Text => parse_text_reply(&reply).map_err(RequestError::Segment),
            Job::Words => parse_word_reply(&reply, duration_s).map_err(RequestError::Segment),
        }
    }
}

pub struct CohereProvider {
    path: PathBuf,
    model: &'static ModelSpec,
    runtime: &'static RuntimeSpec,
    /// Empty after a server failure. The next request starts a new server.
    server: Mutex<Option<Server>>,
}

impl CohereProvider {
    /// Counts as active until dropped, which blocks download and delete.
    fn new(
        path: PathBuf,
        model: &'static ModelSpec,
        runtime: &'static RuntimeSpec,
        server: Option<Server>,
    ) -> Self {
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        Self {
            path,
            model,
            runtime,
            server: Mutex::new(server),
        }
    }
}

impl Drop for CohereProvider {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

fn lock_model_files_for_start(
    lock: &Mutex<()>,
) -> Result<tokio::sync::MutexGuard<'_, ()>, String> {
    lock.try_lock().map_err(|_| {
        "Cohere Transcribe 2 is downloading or loading a model. Wait for it to finish, or cancel the download in Settings, then try again."
            .to_string()
    })
}

pub async fn configured_provider<R: Runtime>(
    app: &AppHandle<R>,
    requested: Option<&str>,
) -> Result<CohereProvider, String> {
    let selected = match requested {
        Some(s) => s.to_string(),
        None => {
            let config = crate::api::api::api_get_transcript_config(app.clone(), app.state(), None)
                .await?
                .ok_or("Select a transcription model.")?;
            if config.provider != "cohere" {
                return Err("The saved model is not Cohere Transcribe 2.".into());
            }
            config.model
        }
    };
    validate_install(app, &selected)?;
    let runtime = current_runtime().ok_or_else(unsupported_message)?;
    let spec = model_spec(&selected).ok_or("Select a Cohere Transcribe 2 model in Settings.")?;
    let _lock = lock_model_files_for_start(&INSTALL_LOCK)?;
    if ACTIVE.load(Ordering::SeqCst) > 0 {
        return Err("Cohere Transcribe 2 is in use. Stop the current transcription first.".into());
    }
    let path = root(app)?;
    let server = Server::spawn(&path, spec, runtime).await?;
    Ok(CohereProvider::new(path, spec, runtime, Some(server)))
}

async fn wait_for(flag: &AtomicBool) {
    while !flag.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

impl CohereProvider {
    async fn requests(
        &self,
        audio: &[f32],
        job: Job,
        language: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<(Reply, f64)>, TranscriptionError> {
        if audio.len() < MIN_SAMPLES {
            return Err(TranscriptionError::AudioTooShort {
                samples: audio.len(),
                minimum: MIN_SAMPLES,
            });
        }
        if audio.iter().any(|s| !s.is_finite()) {
            return Err(TranscriptionError::EngineFailed(
                "Audio contains invalid samples.".into(),
            ));
        }
        let mut guard = self.server.lock().await;
        let mut parts = Vec::new();
        let ranges = crate::audio::transcription::funasr_provider::request_ranges(
            audio,
            MAX_REQUEST_SAMPLES,
        );
        for range in ranges {
            if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                return Err(TranscriptionError::EngineFailed("Cancelled.".into()));
            }
            let offset = range.start as f64 / 16_000.0;
            // Taken out so a failed or cancelled request drops, and stops, its server.
            let mut server = match guard.take() {
                Some(server) => server,
                None => {
                    log::warn!("Restarting the Cohere Transcribe 2 server after a failure");
                    Server::spawn(&self.path, self.model, self.runtime)
                        .await
                        .map_err(TranscriptionError::EngineFailed)?
                }
            };
            let piece = &audio[range];
            let result = match cancel {
                Some(flag) => tokio::select! {
                    result = server.request(piece, job, language) => result,
                    _ = wait_for(flag) => return Err(TranscriptionError::EngineFailed("Cancelled.".into())),
                },
                None => server.request(piece, job, language).await,
            };
            match result {
                Ok(reply) => {
                    *guard = Some(server);
                    parts.push((reply, offset));
                }
                Err(RequestError::Segment(error)) => {
                    *guard = Some(server);
                    return Err(TranscriptionError::EngineFailed(error));
                }
                Err(RequestError::Server(error)) => {
                    return Err(TranscriptionError::EngineFailed(error));
                }
            }
        }
        Ok(parts)
    }

    /// Words with start and end times in milliseconds from the start of `audio`.
    /// Each word carries the transcript's original spacing and punctuation.
    pub async fn transcribe_words(
        &self,
        audio: &[f32],
        language: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<(String, f64, f64)>, TranscriptionError> {
        let parts = self.requests(audio, Job::Words, language, cancel).await?;
        Ok(words_on_timeline(parts, audio.len() as f64 / 16.0))
    }
}

/// Moves request words onto one timeline in milliseconds, in order and inside
/// the audio duration.
fn words_on_timeline(parts: Vec<(Reply, f64)>, duration_ms: f64) -> Vec<(String, f64, f64)> {
    let mut words: Vec<(String, f64, f64)> = Vec::new();
    let mut previous = 0.0;
    for (reply, offset) in parts {
        if !reply.text.is_empty() {
            if let Some(last) = words.last_mut() {
                if !last.0.ends_with(char::is_whitespace) {
                    last.0.push(' ');
                }
            }
        }
        for word in reply.words {
            if !word.start.is_finite() || !word.end.is_finite() {
                continue;
            }
            let start = ((offset + word.start) * 1000.0).clamp(previous, duration_ms);
            let end = ((offset + word.end) * 1000.0).clamp(start, duration_ms);
            words.push((word.text, start, end));
            previous = start;
        }
    }
    words
}

#[async_trait]
impl TranscriptionProvider for CohereProvider {
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> Result<TranscriptResult, TranscriptionError> {
        let parts = self
            .requests(&audio, Job::Text, language.as_deref(), None)
            .await?;
        let text = parts
            .into_iter()
            .map(|(reply, _)| reply.text)
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Ok(TranscriptResult {
            text,
            confidence: None,
            is_partial: false,
        })
    }

    async fn is_model_loaded(&self) -> bool {
        true
    }

    async fn get_current_model(&self) -> Option<String> {
        Some(self.model.id.to_string())
    }

    fn provider_name(&self) -> &'static str {
        "Cohere Transcribe 2"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_only_supported_languages() {
        assert_eq!(normalize_language(None), None);
        assert_eq!(normalize_language(Some("")), None);
        assert_eq!(normalize_language(Some("auto")), None);
        assert_eq!(normalize_language(Some("AUTO")), None);
        assert_eq!(normalize_language(Some("auto-translate")), None);
        assert_eq!(normalize_language(Some("en")), Some("en"));
        assert_eq!(normalize_language(Some(" FR ")), Some("fr"));
        assert_eq!(normalize_language(Some("zh")), Some("zh"));
        assert_eq!(normalize_language(Some("ru")), None);
        assert_eq!(normalize_language(Some("sv")), None);
    }

    #[test]
    fn parses_text_reply() {
        let reply = parse_text_reply(&json!({"text": "  Hello world.  "})).unwrap();
        assert_eq!(reply.text, "Hello world.");
        assert!(reply.words.is_empty());
        assert!(parse_text_reply(&json!({})).is_err());
    }

    #[test]
    fn parses_verbose_json_preserving_latin_spacing_and_punctuation() {
        let body = json!({
            "text": "Hello world, today!",
            "segments": [{
                "id": 0,
                "start": 0.01,
                "end": 1.31,
                "text": "Hello world, today!",
                "words": [
                    {"word": "Hello", "start": 0.01, "end": 0.34},
                    {"word": "world,", "start": 0.34, "end": 0.75},
                    {"word": "today!", "start": 0.97, "end": 1.31}
                ]
            }]
        });
        let reply = parse_word_reply(&body, 1.5).unwrap();
        assert_eq!(reply.words.len(), 3);
        assert_eq!(reply.words[0].text, "Hello ");
        assert_eq!(reply.words[1].text, "world, ");
        assert_eq!(reply.words[2].text, "today!");
        let joined: String = reply.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(joined, "Hello world, today!");
    }

    #[test]
    fn parses_verbose_json_preserving_cjk_without_spaces() {
        let body = json!({
            "text": "你好，世界。",
            "segments": [{
                "words": [
                    {"word": "你好", "start": 0.10, "end": 0.50},
                    {"word": "世界", "start": 0.60, "end": 1.00}
                ]
            }]
        });
        let reply = parse_word_reply(&body, 1.2).unwrap();
        assert_eq!(reply.words.len(), 2);
        assert_eq!(reply.words[0].text, "你好，");
        assert_eq!(reply.words[1].text, "世界。");
        let joined: String = reply.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(joined, "你好，世界。");
    }

    #[test]
    fn falls_back_to_segment_span_when_words_are_missing() {
        let body = json!({
            "text": "Okay.",
            "segments": [{"id": 0, "start": 0.0, "end": 0.5, "text": "Okay."}]
        });
        let reply = parse_word_reply(&body, 0.5).unwrap();
        assert_eq!(reply.words.len(), 1);
        assert_eq!(reply.words[0].text, "Okay.");
        assert_eq!(reply.words[0].start, 0.0);
        assert_eq!(reply.words[0].end, 0.5);
    }

    #[test]
    fn silence_returns_empty_reply() {
        let body = json!({
            "text": "",
            "segments": [{"id": 0, "start": 0.0, "end": 1.0, "text": ""}]
        });
        let reply = parse_word_reply(&body, 1.0).unwrap();
        assert!(reply.text.is_empty());
        assert!(reply.words.is_empty());
    }

    #[test]
    fn timeline_clamps_and_separates_multi_part_clips() {
        let parts = vec![
            (
                Reply {
                    text: "First part.".into(),
                    words: vec![
                        Word { text: "First ".into(), start: 0.1, end: 0.4 },
                        Word { text: "part.".into(), start: 0.4, end: 0.8 },
                    ],
                },
                0.0,
            ),
            (
                Reply {
                    text: "Second.".into(),
                    words: vec![Word { text: "Second.".into(), start: 0.2, end: 0.9 }],
                },
                10.0,
            ),
        ];
        let words = words_on_timeline(parts, 11_000.0);
        assert_eq!(words.len(), 3);
        assert_eq!(words[1].0, "part. ");
        assert_eq!(words[2], ("Second.".into(), 10_200.0, 10_900.0));
    }

    #[test]
    fn wav_header_matches_16khz_mono_pcm() {
        let bytes = wav(&[0.0, 0.5, -0.5, 1.0]);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(bytes.len(), 44 + 8);
    }

    #[tokio::test]
    async fn delete_keeps_runtime_while_another_model_exists_and_removes_folder_after_last() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cohere");
        tokio::fs::create_dir_all(root.join("gguf")).await.unwrap();
        tokio::fs::create_dir_all(root.join("runtime")).await.unwrap();
        let nano = &MODELS[0];
        let full = &MODELS[1];
        tokio::fs::write(gguf(&root, &nano.file), b"nano").await.unwrap();
        tokio::fs::write(gguf(&root, &full.file), b"full").await.unwrap();
        tokio::fs::write(root.join("runtime/.version"), artifacts::RUNTIME_VERSION)
            .await
            .unwrap();

        delete(&root, nano).await.unwrap();
        assert!(!gguf(&root, &nano.file).exists());
        assert!(gguf(&root, &full.file).exists());
        assert!(root.join("runtime/.version").exists());

        delete(&root, full).await.unwrap();
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn delete_rejects_immediately_while_install_lock_is_held() {
        let lock = Mutex::new(());
        let _held = lock.lock().await;
        let err = lock_model_files_for_delete(&lock).unwrap_err();
        assert!(err.contains("Wait for the download"));
    }

    #[test]
    fn manifest_models_have_unique_ids_and_valid_hashes() {
        let mut ids = std::collections::HashSet::new();
        for model in MODELS {
            assert!(ids.insert(model.id), "duplicate model id: {}", model.id);
            assert_eq!(model.file.sha256.len(), 64);
            assert!(model.file.size > 0);
        }
        if let Some(rt) = current_runtime() {
            assert_eq!(rt.archive.sha256.len(), 64);
            assert!(rt.archive.size > 0);
        }
    }

    #[tokio::test]
    #[ignore = "requires staged CrispASR runtime, GGUF model, and 16kHz PCM WAV via env vars"]
    async fn live_server_transcribes_text_and_word_timestamps() {
        let root = PathBuf::from(
            std::env::var("MEETILY_COHERE_LIVE_ROOT").expect("set MEETILY_COHERE_LIVE_ROOT"),
        );
        let wav_path = PathBuf::from(
            std::env::var("MEETILY_COHERE_LIVE_WAV").expect("set MEETILY_COHERE_LIVE_WAV"),
        );
        let runtime = current_runtime().expect("supported platform");
        let spec = &MODELS[0]; // Nano Q8_0
        assert!(ready(&root, spec), "runtime and model must be staged in {:?}", root);

        let raw = std::fs::read(&wav_path).unwrap();
        assert!(raw.len() > 44 && &raw[0..4] == b"RIFF");
        // Find data chunk in WAV
        let mut pos = 12;
        let mut pcm = Vec::new();
        while pos + 8 <= raw.len() {
            let id = &raw[pos..pos + 4];
            let len = u32::from_le_bytes(raw[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if id == b"data" {
                let end = (pos + 8 + len).min(raw.len());
                for chunk in raw[pos + 8..end].chunks_exact(2) {
                    pcm.push(i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0);
                }
                break;
            }
            pos += 8 + len + (len % 2);
        }
        assert!(pcm.len() > MIN_SAMPLES, "expected PCM audio");

        let server = Server::spawn(&root, spec, runtime).await.unwrap();
        let provider = CohereProvider::new(root, spec, runtime, Some(server));

        let text_res = provider
            .transcribe(pcm.clone(), Some("en".into()))
            .await
            .unwrap();
        assert!(
            text_res.text.to_lowercase().contains("cohere transcribe"),
            "unexpected live text: {}",
            text_res.text
        );

        let words = provider
            .transcribe_words(&pcm, Some("auto"), None)
            .await
            .unwrap();
        assert!(words.len() >= 10, "expected word timestamps, got {}", words.len());
        let joined: String = words.iter().map(|(w, _, _)| w.as_str()).collect();
        assert!(
            joined.to_lowercase().contains("cohere transcribe"),
            "unexpected timed words: {}",
            joined
        );
        let rows = crate::audio::enhancement::nemotron_rows(words, None, None);
        assert!(!rows.is_empty());
        assert!(rows[0].1 < rows[0].2);
    }
}
