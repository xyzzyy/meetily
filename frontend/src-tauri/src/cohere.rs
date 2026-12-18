//! Offline Cohere Transcribe 2 (2B and Nano) through the native CrispASR server.
//!
//! Meetily downloads the pinned CrispASR runtime binary and the chosen GGUF
//! model, then runs `crispasr --server --backend cohere_v2` on a loopback port
//! with a random API key in its environment. Text-only requests (live recording
//! and import) use `response_format=json` so CrispASR skips the timestamp heads;
//! Enhance uses `response_format=verbose_json` to receive the model's native
//! 10 ms word timestamps.

use crate::audio::transcription::{TranscriptResult, TranscriptionError, TranscriptionProvider};
use crate::gguf_server::{
    emit_progress, file_ready, gguf, number, remove_model_files, resolve_configured_model,
    unpack_runtime, wait_for, wav, words_on_timeline as map_words_on_timeline, DownloadGuard,
    GgufServer, Word,
};
use crate::http::partial;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Runtime};
use tokio::{process::Command, sync::Mutex};

#[path = "cohere_artifacts.rs"]
mod artifacts;
use artifacts::{current_runtime, ModelSpec, RuntimeSpec, MODELS};

/// The model being downloaded, if any.
static DOWNLOADING: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static CANCEL: AtomicBool = AtomicBool::new(false);
static INSTALL_LOCK: Mutex<()> = Mutex::const_new(());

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

fn model_url(model: &ModelSpec) -> String {
    format!("https://huggingface.co/{}/resolve/{}/{}", model.repo, model.revision, model.file.name)
}

async fn install<R: Runtime>(
    app: &AppHandle<R>,
    path: &Path,
    model: &ModelSpec,
    runtime: &RuntimeSpec,
) -> Result<(), String> {
    tokio::fs::create_dir_all(path).await.map_err(|e| e.to_string())?;
    let total = runtime.archive.size + model.file.size;
    let percent = |bytes: u64| (bytes * 100 / total).min(99);
    let last_emitted = std::sync::Mutex::new(None::<(&'static str, u64)>);
    let emit = |phase: &'static str, pct: u64| {
        let mut last = last_emitted.lock().unwrap();
        if *last != Some((phase, pct)) {
            *last = Some((phase, pct));
            emit_progress(app, "cohere-download-progress", model.id, phase, pct);
        }
    };
    if !runtime_ready(path, runtime) {
        emit("Downloading runtime", 0);
        let archive = path.join(runtime.archive.name);
        crate::http::fetch_verified_artifact(runtime.url, &archive, &runtime.archive, &CANCEL, |b| {
            emit("Downloading runtime", percent(b))
        })
        .await?;
        unpack_runtime(path, &archive, runtime.dir, runtime.binary, runtime.version, "The runtime archive has no crispasr program.").await?;
    }
    let done = runtime.archive.size;
    if !file_ready(path, &model.file) {
        emit("Downloading model", percent(done));
        crate::http::fetch_verified_artifact(&model_url(model), &gguf(path, &model.file), &model.file, &CANCEL, |b| {
            emit("Downloading model", percent(done + b))
        })
        .await?;
    }
    emit("Download complete", 100);
    Ok(())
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
    let guard = DownloadGuard(&DOWNLOADING);
    let _lock = INSTALL_LOCK.lock().await;
    // Bound after the lock so the download clears before a waiting delete can take the lock.
    let _guard = guard;
    if ACTIVE.load(Ordering::SeqCst) > 0 {
        return Err("Stop transcription before downloading Cohere Transcribe 2.".into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    let result = install(&app, &root(&app)?, spec, runtime).await;
    let _ = app.emit("cohere-download-finished", json!({"model": spec.id, "error": result.as_ref().err()}));
    result
}

#[tauri::command]
pub async fn cohere_cancel_download() {
    CANCEL.store(true, Ordering::SeqCst);
}

async fn delete(path: &Path, model: &ModelSpec) -> Result<(), String> {
    let others = MODELS.iter().any(|other| {
        let file = gguf(path, &other.file);
        other.id != model.id && (file.exists() || partial(&file).exists())
    });
    remove_model_files(path, &model.file, others).await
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

#[derive(Debug, Default, PartialEq)]
struct Reply {
    text: String,
    words: Vec<Word>,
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
            .filter(|(_, c)| {
                let mut buf = [0u8; 4];
                !formatting.is_match(c.encode_utf8(&mut buf))
            })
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

struct Server(GgufServer);

impl Server {
    async fn spawn(path: &Path, model: &ModelSpec, runtime: &RuntimeSpec) -> Result<Self, String> {
        let server = GgufServer::spawn(
            path,
            "/health",
            "Cohere Transcribe 2",
            "cohere/server.log",
            LOAD_TIMEOUT,
            Duration::from_millis(200),
            |port, key| {
                let mut cmd = Command::new(binary(path, runtime));
                cmd.arg("--server")
                    .args(["--backend", "cohere_v2"])
                    .arg("-m")
                    .arg(gguf(path, &model.file))
                    .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--lid-backend", "off", "--no-warmup"])
                    .env("CRISPASR_API_KEYS", key);
                cmd
            },
        )
        .await?;
        Ok(Self(server))
    }

    async fn request(
        &mut self,
        audio: &[f32],
        job: Job,
        language: Option<&str>,
    ) -> Result<Reply, RequestError> {
        let duration_s = audio.len() as f64 / 16_000.0;
        let timeout = Duration::from_secs(300) + Duration::from_secs_f64(duration_s * 4.0);
        let file = reqwest::multipart::Part::bytes(wav(audio))
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| RequestError::Segment(e.to_string()))?;
        let format = match job {
            Job::Text => "json",
            Job::Words => "verbose_json",
        };
        let form = reqwest::multipart::Form::new()
            .part("file", file)
            .text("response_format", format)
            .text("language", normalize_language(language).unwrap_or("auto"));

        let response = self
            .0
            .client
            .post(format!("{}/v1/audio/transcriptions", self.0.base))
            .bearer_auth(&self.0.key)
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
            return Err(match self.0.child.try_wait() {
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
    let selected = resolve_configured_model(app, requested, "cohere", "Cohere Transcribe 2").await?;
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

fn words_on_timeline(parts: Vec<(Reply, f64)>, duration_ms: f64) -> Vec<(String, f64, f64)> {
    map_words_on_timeline(
        parts
            .into_iter()
            .map(|(reply, offset)| (reply.text, reply.words, offset))
            .collect(),
        duration_ms,
    )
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
