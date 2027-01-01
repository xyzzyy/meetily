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
    emit_progress, file_ready, gguf, has_partial_download, model_files_exist, number,
    remove_model_files, resolve_configured_model, unpack_runtime, wait_for, wav,
    words_on_timeline as map_words_on_timeline, DownloadGuard, GgufServer, Word,
};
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
    let runtime = current_runtime();
    let runtime_size = runtime.map_or(0, |runtime| runtime.archive.size);
    let mut shared = vec![path.join("runtime")];
    shared.extend(runtime.map(|runtime| path.join(runtime.archive.name)));
    Ok(MODELS
        .iter()
        .map(|model| {
            let ready = supported() && ready(&path, model);
            let status = if downloading.as_deref() == Some(model.id) {
                json!({"Downloading": {"progress": 0}})
            } else if ready {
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
                "has_partial_download": !ready
                    && has_partial_download(&path, &model.file, MODELS.iter().map(|m| &m.file), &shared, downloading.is_some()),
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
    let others = MODELS
        .iter()
        .any(|other| other.id != model.id && model_files_exist(path, &other.file));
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
