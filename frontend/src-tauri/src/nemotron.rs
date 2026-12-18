//! Offline Nemotron 3.5 Transcribe through NVIDIA's NeMo-Speech.cpp server.
//!
//! Meetily downloads NVIDIA's native runtime and a GGUF decoder with its shared
//! encoder, then runs `nemo-speech serve` on a loopback port with a random API
//! key. The server returns word times and speaker labels, so Enhance can send
//! whole recordings and still split rows where the speaker changes.
use crate::audio::transcription::{TranscriptResult, TranscriptionError, TranscriptionProvider};
use crate::gguf_server::{
    emit_progress, file_ready, gguf, number, remove_model_files, resolve_configured_model,
    unpack_runtime, wait_for, wav, words_on_timeline as map_words_on_timeline, DownloadGuard,
    GgufServer, Word,
};
use crate::http::{partial, Artifact};
use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Runtime};
use tokio::{process::Command, sync::Mutex};
#[path = "nemotron_artifacts.rs"]
mod artifacts;
use artifacts::{
    Decoder, DECODERS, ENCODER, REPO, REVISION, RUNTIME, RUNTIME_DIR, RUNTIME_URL, RUNTIME_VERSION,
};

/// The model being downloaded, if any.
static DOWNLOADING: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static CANCEL: AtomicBool = AtomicBool::new(false);
static INSTALL_LOCK: Mutex<()> = Mutex::const_new(());

/// Nemotron writes text nobody said on long requests. On a 17 minute meeting,
/// one 5 minute piece came back as an invented talk about database sharding,
/// and with a language hint another became a Python tutorial. Its alignment
/// still reported success. Every 1 minute piece of that meeting and another
/// matched the saved transcript.
const MAX_TEXT_SAMPLES: usize = 60 * 16000;
/// NeMo-Speech.cpp v0.3.0 budgets 12.5 audio tokens and 6 output tokens per
/// second, plus 152 tokens. A one-minute text request fits in 2048 cells.
/// Speaker-only requests finish in the encoder and do not use this context.
const TEXT_CONTEXT_TOKENS: usize = 2048;
const RETRY_TEXT_SAMPLES: usize = 20 * 16000;
/// Speaker turns cover up to one hour per request, the server's limit, so
/// speaker numbers stay the same across a meeting.
const MAX_SPEAKER_SAMPLES: usize = 3600 * 16000;
const MIN_SAMPLES: usize = 1600;
/// Model loading reads up to 21 GB from disk.
const LOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

fn supported() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
}
fn root<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    Ok(crate::model_storage::owned_models_root(app)?.join("nemotron"))
}
fn decoder(id: &str) -> Option<&'static Decoder> {
    DECODERS.iter().find(|decoder| decoder.id == id)
}
fn binary(path: &Path) -> PathBuf {
    path.join("runtime/bin/nemo-speech")
}
fn runtime_ready(path: &Path) -> bool {
    std::fs::read_to_string(path.join("runtime/.version"))
        .map(|version| version == RUNTIME_VERSION)
        .unwrap_or(false)
        && binary(path).is_file()
}
fn ready(path: &Path, decoder: &Decoder) -> bool {
    runtime_ready(path) && file_ready(path, &ENCODER) && file_ready(path, &decoder.file)
}
pub fn validate_install<R: Runtime>(app: &AppHandle<R>, model: &str) -> Result<(), String> {
    if !supported() {
        return Err("Nemotron Transcribe requires macOS on Apple silicon.".into());
    }
    let decoder = decoder(model).ok_or("Select a Nemotron model in Settings.")?;
    if !ready(&root(app)?, decoder) {
        return Err("Download Nemotron in Settings first.".into());
    }
    Ok(())
}
#[tauri::command]
pub async fn nemotron_init() -> Result<(), String> {
    Ok(())
}
#[tauri::command]
pub async fn nemotron_get_available_models<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Vec<Value>, String> {
    let path = root(&app)?;
    remove_retired_q2_l(&path).await;
    let downloading = DOWNLOADING.lock().unwrap().clone();
    Ok(DECODERS
        .iter()
        .map(|decoder| {
            let status = if downloading.as_deref() == Some(decoder.id) {
                json!({"Downloading":{"progress":0}})
            } else if supported() && ready(&path, decoder) {
                json!("Available")
            } else {
                json!("Missing")
            };
            json!({
                "name": decoder.id,
                "display_name": decoder.display_name,
                "size_mb": (decoder.file.size + ENCODER.size) / 1_000_000,
                "memory": decoder.memory,
                "supported": supported(),
                "status": status,
            })
        })
        .collect())
}
#[tauri::command]
pub async fn nemotron_has_available_models<R: Runtime>(app: AppHandle<R>) -> Result<bool, String> {
    let path = root(&app)?;
    Ok(supported() && DECODERS.iter().any(|decoder| ready(&path, decoder)))
}
async fn fetch(
    url: &str,
    dest: &Path,
    artifact: &Artifact,
    on_progress: impl Fn(u64),
) -> Result<(), String> {
    crate::http::fetch_verified_artifact(url, dest, artifact, &CANCEL, on_progress).await
}

fn model_url(artifact: &Artifact) -> String {
    format!("https://huggingface.co/{REPO}/resolve/{REVISION}/{}", artifact.name)
}

async fn install<R: Runtime>(app: &AppHandle<R>, path: &Path, decoder: &Decoder) -> Result<(), String> {
    tokio::fs::create_dir_all(path).await.map_err(|e| e.to_string())?;
    let total = RUNTIME.size + ENCODER.size + decoder.file.size;
    let percent = |bytes: u64| (bytes * 100 / total).min(99);
    let last_emitted = std::sync::Mutex::new(None::<(&'static str, u64)>);
    let emit = |phase: &'static str, pct: u64| {
        let mut last = last_emitted.lock().unwrap();
        if *last != Some((phase, pct)) {
            *last = Some((phase, pct));
            emit_progress(app, "nemotron-download-progress", decoder.id, phase, pct);
        }
    };
    if !runtime_ready(path) {
        emit("Downloading runtime", 0);
        let archive = path.join(RUNTIME.name);
        fetch(RUNTIME_URL, &archive, &RUNTIME, |b| emit("Downloading runtime", percent(b))).await?;
        unpack_runtime(path, &archive, RUNTIME_DIR, "bin/nemo-speech", RUNTIME_VERSION, "The runtime archive has no nemo-speech program.").await?;
    }
    let enc_done = std::sync::atomic::AtomicU64::new(if file_ready(path, &ENCODER) { ENCODER.size } else { 0 });
    let dec_done = std::sync::atomic::AtomicU64::new(if file_ready(path, &decoder.file) { decoder.file.size } else { 0 });
    let report_models = || {
        emit("Downloading model", percent(RUNTIME.size + enc_done.load(Ordering::Relaxed) + dec_done.load(Ordering::Relaxed)));
    };
    let enc_fut = async {
        if !file_ready(path, &ENCODER) {
            fetch(&model_url(&ENCODER), &gguf(path, &ENCODER), &ENCODER, |b| {
                enc_done.store(b, Ordering::Relaxed);
                report_models();
            })
            .await?;
            enc_done.store(ENCODER.size, Ordering::Relaxed);
            report_models();
        }
        Ok::<(), String>(())
    };
    let dec_fut = async {
        if !file_ready(path, &decoder.file) {
            fetch(&model_url(&decoder.file), &gguf(path, &decoder.file), &decoder.file, |b| {
                dec_done.store(b, Ordering::Relaxed);
                report_models();
            })
            .await?;
            dec_done.store(decoder.file.size, Ordering::Relaxed);
            report_models();
        }
        Ok::<(), String>(())
    };
    tokio::try_join!(enc_fut, dec_fut)?;
    emit_progress(app, "nemotron-download-progress", decoder.id, "Download complete", 100);
    Ok(())
}

#[tauri::command]
pub async fn nemotron_download_model<R: Runtime>(app: AppHandle<R>, model: String) -> Result<(), String> {
    if !supported() {
        return Err("Nemotron Transcribe requires macOS on Apple silicon.".into());
    }
    let decoder = decoder(&model).ok_or("Unknown Nemotron model.")?;
    {
        let mut downloading = DOWNLOADING.lock().unwrap();
        if downloading.is_some() {
            return Err("A Nemotron download is already running.".into());
        }
        *downloading = Some(decoder.id.to_string());
    }
    let guard = DownloadGuard(&DOWNLOADING);
    let _lock = INSTALL_LOCK.lock().await;
    let _guard = guard;
    if ACTIVE.load(Ordering::SeqCst) > 0 {
        return Err("Stop transcription before downloading Nemotron.".into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    let result = install(&app, &root(&app)?, decoder).await;
    let _ = app.emit("nemotron-download-finished", json!({"model":decoder.id,"error":result.as_ref().err()}));
    result
}

#[tauri::command]
pub async fn nemotron_cancel_download() {
    CANCEL.store(true, Ordering::SeqCst);
}

async fn remove_retired_q2_l(path: &Path) {
    let file = path.join("gguf/NVIDIA-Nemotron-3.5-Transcribe-30B-A4B-AD-Q2_0_L.gguf");
    for target in [partial(&file), file] {
        if let Err(error) = tokio::fs::remove_file(target).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Could not remove the retired Q2_0_L file: {error}");
            }
        }
    }
}

async fn delete(path: &Path, decoder: &Decoder) -> Result<(), String> {
    remove_retired_q2_l(path).await;
    let others = DECODERS.iter().any(|other| {
        let file = gguf(path, &other.file);
        other.id != decoder.id && (file.exists() || partial(&file).exists())
    });
    remove_model_files(path, &decoder.file, others).await
}
#[tauri::command]
pub async fn nemotron_delete_model<R: Runtime>(
    app: AppHandle<R>,
    model: String,
) -> Result<(), String> {
    let decoder = decoder(&model).ok_or("Unknown Nemotron model.")?;
    let _lock = INSTALL_LOCK.lock().await;
    if DOWNLOADING.lock().unwrap().is_some() {
        return Err("Wait for the download to stop.".into());
    }
    if ACTIVE.load(Ordering::SeqCst) > 0 {
        return Err("Stop transcription before deleting Nemotron.".into());
    }
    delete(&root(&app)?, decoder).await
}

/// One stretch of speaker activity, in seconds from the start of the request audio.
#[derive(Debug, Clone, PartialEq)]
struct Turn {
    speaker: String,
    start: f64,
    end: f64,
}
#[derive(Debug, Default, PartialEq)]
struct Reply {
    text: String,
    words: Vec<Word>,
    turns: Vec<Turn>,
}
fn parse_reply(body: &Value) -> Result<Reply, String> {
    let text = body
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or("Nemotron reply has no transcript.")?
        .trim()
        .to_string();
    let transcription = body.get("transcription").cloned().unwrap_or(Value::Null);
    let words = transcription
        .get("words")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|word| {
            Some(Word {
                text: word.get("word")?.as_str()?.to_string(),
                start: number(word, "start")?,
                end: number(word, "end")?,
            })
        })
        .collect();
    Ok(Reply {
        text,
        words,
        turns: Vec::new(),
    })
}

fn parse_word_reply(body: &Value) -> Result<Reply, String> {
    let mut reply = parse_reply(body)?;
    let timed_text = reply
        .words
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    // The runtime times Chinese, Japanese and Thai per character and omits
    // punctuation. Compare retained speech, keeping combining marks (Thai
    // vowels, for example), while ignoring those formatting differences.
    static FORMATTING: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let formatting = FORMATTING.get_or_init(|| regex::Regex::new(r"[\s\p{P}]").unwrap());
    let text = formatting.replace_all(&reply.text, "");
    let timed = formatting.replace_all(&timed_text, "");
    // Silence is returned without a decoder run. Generated tokens with no
    // retained text are a failed decode, not evidence that this clip was silent.
    let empty_decode = text.is_empty()
        && body
            .pointer("/usage/completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0;
    if empty_decode
        || text != timed
        || reply
            .words
            .iter()
            .any(|word| !word.start.is_finite() || !word.end.is_finite() || word.end <= word.start)
    {
        return Err("Nemotron did not return valid times for the complete transcript. The saved transcript was kept.".into());
    }
    // Keep the transcript's spelling, spaces and punctuation. The timestamp
    // tokens can omit punctuation and use different word boundaries.
    let positions: Vec<_> = reply.text.char_indices()
        .filter(|(_, c)| {
            let mut buf = [0u8; 4];
            !formatting.is_match(c.encode_utf8(&mut buf))
        })
        .map(|(position, _)| position)
        .collect();
    reply.words.retain(|word| !formatting.replace_all(&word.text, "").is_empty());
    let (mut character, mut byte) = (0, 0);
    for word in &mut reply.words {
        character += formatting.replace_all(&word.text, "").chars().count();
        let end = positions.get(character).copied().unwrap_or(reply.text.len());
        word.text = reply.text[byte..end].to_string();
        byte = end;
    }
    Ok(reply)
}

/// Only the times are used. Tagged text can have a different word order.
fn parse_speaker_word_reply(body: &Value) -> Reply {
    let words = body
        .pointer("/transcription/words")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|word| {
            let start = number(word, "start")?;
            let end = number(word, "end")?;
            if !start.is_finite() || !end.is_finite() {
                return None;
            }
            Some(Word {
                text: word.get("word")?.as_str()?.to_string(),
                start,
                end: end.max(start),
            })
        })
        .collect();
    Reply {
        words,
        ..Reply::default()
    }
}

/// Speaker turns from `/v1/audio/diarizations`.
fn parse_turns(body: &Value) -> Result<Vec<Turn>, String> {
    let segments = body
        .get("segments")
        .and_then(Value::as_array)
        .ok_or("Nemotron reply has no speaker turns.")?;
    Ok(segments
        .iter()
        .filter_map(|turn| {
            Some(Turn {
                speaker: turn.get("speaker")?.as_u64()?.to_string(),
                start: number(turn, "start")?,
                end: number(turn, "end")?,
            })
        })
        .collect())
}

/// What a request asks the server for.
#[derive(Clone, Copy, PartialEq)]
enum Job {
    Text,
    Words,
    /// Words with NVIDIA's speaker-tag instruction, used only for their times.
    SpeakerWords,
    Speakers,
}
/// NVIDIA's prompt guide instruction for "who said what, with punctuation".
/// Tagging speakers changes how the runtime lines words up with the audio:
/// on a checked meeting, plain requests packed four sentences seconds early
/// into the other person's turn, and tagged requests timed all four right.
/// Their words were less accurate, so only their times are used.
const SPEAKER_INSTRUCTION: &str = "Transcribe this audio with punctuation and capitalization. Include all spoken words and verbal fillers. Write numbers in their standard written form. Put speaker tags <spk:0> <spk:1> <spk:2> <spk:3> on the transcription.";
fn max_request_samples(job: Job) -> usize {
    if job == Job::Speakers {
        MAX_SPEAKER_SAMPLES
    } else {
        MAX_TEXT_SAMPLES
    }
}

/// Why a request failed, and whether its server can take the next request.
enum RequestError {
    /// The server rejected this audio and is still running.
    Segment(String),
    /// Text and word times disagree, or a decode produced no usable text.
    Alignment(String),
    /// The server stopped or cannot be reached. It must be replaced.
    Server(String),
}
struct Server(GgufServer);
// Language names from NeMo-Speech.cpp v0.3.0 salm_policy.cpp.
// Custom instructions bypass the runtime's language hint, so speaker requests
// need the same hint in their instruction as well as the HTTP field.
const LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("en", "English"),
    ("ar", "Arabic"),
    ("zh", "Chinese"),
    ("fr", "French"),
    ("de", "German"),
    ("hi", "Hindi"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("es", "Spanish"),
    ("ko", "Korean"),
    ("pt", "Portuguese"),
    ("ru", "Russian"),
    ("th", "Thai"),
    ("hy", "Armenian"),
    ("nn", "Norwegian"),
    ("nb", "Norwegian"),
    ("no", "Norwegian"),
    ("bg", "Bulgarian"),
    ("hr", "Croatian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("nl", "Dutch"),
    ("et", "Estonian"),
    ("fi", "Finnish"),
    ("el", "Greek"),
    ("he", "Hebrew"),
    ("hu", "Hungarian"),
    ("id", "Indonesian"),
    ("lv", "Latvian"),
    ("lt", "Lithuanian"),
    ("mt", "Maltese"),
    ("ta", "Tamil"),
    ("bn", "Bengali"),
    ("pl", "Polish"),
    ("ro", "Romanian"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("sv", "Swedish"),
    ("tr", "Turkish"),
    ("tl", "Filipino"),
    ("fil", "Filipino"),
    ("uk", "Ukrainian"),
    ("vi", "Vietnamese"),
];

fn chat_request(audio: &[f32], job: Job, language: Option<&str>) -> Value {
    let hint = language.and_then(|code| LANGUAGE_NAMES.iter().find(|(key, _)| *key == code));
    let mut content = vec![json!({"type": "input_audio", "input_audio": {"data": STANDARD.encode(wav(audio)), "format": "wav"}})];
    if job == Job::SpeakerWords {
        let instruction = match hint {
            Some((_, name)) => format!("{SPEAKER_INSTRUCTION} The speech is in {name}."),
            None => SPEAKER_INSTRUCTION.to_string(),
        };
        content.insert(0, json!({"type": "text", "text": instruction}));
    }
    let mut body = json!({
        "model": "nemotron",
        "word_timestamps": job != Job::Text,
        "messages": [{"role": "user", "content": content}],
    });
    if let Some((code, _)) = hint {
        body["language"] = json!(code);
    }
    body
}

impl Server {
    async fn spawn(path: &Path, decoder: &Decoder) -> Result<Self, String> {
        let server = GgufServer::spawn(
            path,
            "/ready",
            "Nemotron",
            "nemotron/server.log",
            LOAD_TIMEOUT,
            Duration::from_millis(500),
            |port, key| {
                let mut cmd = Command::new(binary(path));
                cmd.arg("serve")
                    .arg("--asr-model")
                    .arg(gguf(path, &decoder.file))
                    .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--no-ui"])
                    .args(["--asr.model.name", "nemotron"])
                    .args(["--asr.salm.max_sequences", "1"])
                    .args(["--asr.salm.n_ctx_per_sequence", &TEXT_CONTEXT_TOKENS.to_string()])
                    .args(["--asr.salm.max_context", &TEXT_CONTEXT_TOKENS.to_string()])
                    .args(["--asr.salm.n_batch", "256"])
                    .args(["--asr.salm.encoder_max_batch", "2"])
                    .args(["--threads", "8", "--read-timeout", "600", "--write-timeout", "600"])
                    .env("NEMO_SPEECH_HTTP_API_KEY", key);
                cmd
            },
        )
        .await?;
        Ok(Self(server))
    }

    async fn request(&mut self, audio: &[f32], job: Job, language: Option<&str>) -> Result<Reply, RequestError> {
        let timeout = Duration::from_secs(600) + Duration::from_secs_f64(audio.len() as f64 / 8000.0);
        let request = if job == Job::Speakers {
            let file = reqwest::multipart::Part::bytes(wav(audio))
                .file_name("audio.wav")
                .mime_str("audio/wav")
                .map_err(|e| RequestError::Segment(e.to_string()))?;
            self.0
                .client
                .post(format!("{}/v1/audio/diarizations", self.0.base))
                .multipart(reqwest::multipart::Form::new().part("file", file))
        } else {
            self.0
                .client
                .post(format!("{}/v1/chat/completions", self.0.base))
                .json(&chat_request(audio, job, language))
        };
        let response = request
            .bearer_auth(&self.0.key)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| RequestError::Server(format!("Nemotron request failed: {e}")))?;
        let status = response.status();
        let reply: Value = response
            .json()
            .await
            .map_err(|e| RequestError::Server(format!("Nemotron reply is invalid: {e}")))?;
        if !status.is_success() {
            let message = reply.pointer("/error/message").and_then(Value::as_str).unwrap_or("no details");
            let error = format!("Nemotron ({status}): {message}");
            return Err(match self.0.child.try_wait() {
                Ok(None) => RequestError::Segment(error),
                _ => RequestError::Server(error),
            });
        }
        match job {
            Job::Speakers => parse_turns(&reply)
                .map(|turns| Reply { turns, ..Reply::default() })
                .map_err(RequestError::Segment),
            Job::SpeakerWords => Ok(parse_speaker_word_reply(&reply)),
            Job::Words => parse_word_reply(&reply).map_err(RequestError::Alignment),
            Job::Text => parse_reply(&reply).map_err(RequestError::Segment),
        }
    }
}

/// A whole recording with speakers.
pub struct MeetingTranscript {
    /// Text, start and end in milliseconds.
    pub words: Vec<(String, f64, f64)>,
    /// Speaker key, start and end in seconds.
    pub turns: Vec<(String, f64, f64)>,
}

pub struct NemotronProvider {
    path: PathBuf,
    decoder: &'static Decoder,
    /// Empty after a server failure. The next request starts a new server.
    server: Mutex<Option<Server>>,
}
impl NemotronProvider {
    /// Counts as active until dropped, which blocks download and delete.
    fn new(path: PathBuf, decoder: &'static Decoder, server: Option<Server>) -> Self {
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        Self {
            path,
            decoder,
            server: Mutex::new(server),
        }
    }
}
impl Drop for NemotronProvider {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}
fn lock_model_files_for_start(lock: &Mutex<()>) -> Result<tokio::sync::MutexGuard<'_, ()>, String> {
    lock.try_lock().map_err(|_| {
        "Nemotron is downloading or loading a model. Wait for it to finish, or cancel the download in Settings, then try again.".to_string()
    })
}

pub async fn configured_provider<R: Runtime>(
    app: &AppHandle<R>,
    requested: Option<&str>,
) -> Result<NemotronProvider, String> {
    let selected = resolve_configured_model(app, requested, "nemotron", "Nemotron").await?;
    validate_install(app, &selected)?;
    let decoder = decoder(&selected).ok_or("Select a Nemotron model in Settings.")?;
    let _lock = lock_model_files_for_start(&INSTALL_LOCK)?;
    if ACTIVE.load(Ordering::SeqCst) > 0 {
        return Err("Nemotron is in use. Stop the current transcription first.".into());
    }
    let path = root(app)?;
    let server = Server::spawn(&path, decoder).await?;
    Ok(NemotronProvider::new(path, decoder, Some(server)))
}
impl NemotronProvider {
    /// Sends audio in pieces cut at quiet points. Each part is the request's
    /// reply and its offset in seconds. Cancelling stops the server.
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
        let mut pending: std::collections::VecDeque<_> =
            crate::audio::transcription::funasr_provider::request_ranges(audio, max_request_samples(job)).into();
        while let Some(range) = pending.pop_front() {
            let offset = range.start as f64 / 16000.0;
            // Taken out so a failed or cancelled request drops, and stops, its server.
            let mut server = match guard.take() {
                Some(server) => server,
                None => {
                    log::warn!("Restarting the Nemotron server after a failure");
                    Server::spawn(&self.path, self.decoder)
                        .await
                        .map_err(TranscriptionError::EngineFailed)?
                }
            };
            let piece = &audio[range.clone()];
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
                Err(RequestError::Alignment(error)) => {
                    *guard = Some(server);
                    if piece.len() <= RETRY_TEXT_SAMPLES {
                        return Err(TranscriptionError::EngineFailed(error));
                    }
                    log::warn!("Nemotron returned incomplete word times; retrying this clip in shorter parts");
                    for retry in crate::audio::transcription::funasr_provider::request_ranges(piece, RETRY_TEXT_SAMPLES).into_iter().rev() {
                        pending.push_front(range.start + retry.start..range.start + retry.end);
                    }
                }
                Err(RequestError::Server(error)) => {
                    return Err(TranscriptionError::EngineFailed(error));
                }
            }
        }
        Ok(parts)
    }

    /// Words with start and end times in milliseconds from the start of `audio`.
    pub async fn transcribe_words(
        &self,
        audio: &[f32],
        language: Option<&str>,
    ) -> Result<Vec<(String, f64, f64)>, TranscriptionError> {
        let parts = self.requests(audio, Job::Words, language, None).await?;
        Ok(words_on_timeline(parts, audio.len() as f64 / 16.0))
    }

    /// Transcribes a whole recording with word times and speakers. Speakers
    /// come from one request per hour, so their numbers hold across pieces
    /// of text.
    pub async fn transcribe_meeting(
        &self,
        audio: &[f32],
        cancel: &AtomicBool,
        language: Option<&str>,
    ) -> Result<MeetingTranscript, TranscriptionError> {
        let duration_ms = audio.len() as f64 / 16.0;
        let speakers = self.requests(audio, Job::Speakers, None, Some(cancel)).await?;
        let text = self.requests(audio, Job::Words, language, Some(cancel)).await?;
        let mut words = words_on_timeline(text, duration_ms);
        match self.requests(audio, Job::SpeakerWords, language, Some(cancel)).await {
            Ok(timed) => words = times_from(words, &words_on_timeline(timed, duration_ms)),
            Err(error) if cancel.load(Ordering::SeqCst) => return Err(error),
            Err(error) => log::warn!("Nemotron kept its plain word times: {error}"),
        }
        Ok(MeetingTranscript {
            words,
            turns: bridge_turn_gaps(turns_on_timeline(speakers), duration_ms / 1000.0),
        })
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

/// Gives `words` the times of the same words in `timed`, matched in order.
/// Words without a match use the speech intervals of skipped tagged words.
/// Without that evidence, they are spread between their matched neighbours.
/// The text and its order are unchanged.
fn times_from(
    mut words: Vec<(String, f64, f64)>,
    timed: &[(String, f64, f64)],
) -> Vec<(String, f64, f64)> {
    /// Words per matching block, which bounds memory on long recordings.
    const BLOCK: usize = 300;
    /// Maximum difference between matching word starts.
    const REACH_MS: f64 = 30_000.0;
    const MIN_WIDTH_MS: f64 = 1.0;
    let key = |text: &str| -> String {
        text.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let mut matched: Vec<Option<usize>> = vec![None; words.len()];
    let mut cursor = 0;
    for first in (0..words.len()).step_by(BLOCK) {
        let last = (first + BLOCK).min(words.len());
        let lookahead = (last + BLOCK).min(words.len());
        // The tagged window must reach the lookahead words too, or they can
        // take this block's matches.
        let limit = words[lookahead - 1].2 + REACH_MS;
        let end = (cursor..timed.len())
            .find(|&j| timed[j].1 > limit)
            .unwrap_or(timed.len());
        let a: Vec<String> = words[first..lookahead].iter().map(|w| key(&w.0)).collect();
        let b: Vec<String> = timed[cursor..end].iter().map(|w| key(&w.0)).collect();
        let matches = |i: usize, j: usize| {
            !a[i].is_empty()
                && a[i] == b[j]
                && (timed[cursor + j].1 - words[first + i].1).abs() <= REACH_MS
                && timed[cursor + j].2 > timed[cursor + j].1
        };
        // Longest common subsequence, traced from the start.
        let mut table = vec![vec![0u32; b.len() + 1]; a.len() + 1];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                table[i][j] = if matches(i, j) {
                    table[i + 1][j + 1] + 1
                } else {
                    table[i + 1][j].max(table[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        // Include the next block in the LCS, but save only this block's matches.
        while i < last - first && j < b.len() {
            if matches(i, j) {
                matched[first + i] = Some(cursor + j);
                i += 1;
                j += 1;
            } else if table[i + 1][j] >= table[i][j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }
        // Adjust repeats only after the original trace is complete. Each
        // replacement stays before the next saved pair. Keep the last pair
        // fixed when another block follows, so its next cursor stays the same.
        let mut pairs: Vec<_> = matched[first..last]
            .iter()
            .enumerate()
            .filter_map(|(i, j)| j.map(|j| (i, j)))
            .collect();
        // The final block has no next cursor to protect. Use the window ends
        // as bounds so its last pair can also move to a nearer repeat.
        if last == words.len() {
            pairs.push((last - first, end));
        }
        for pair in pairs.windows(2) {
            let (mut i, mut j) = pair[0];
            let (next_i, next_j) = pair[1];
            loop {
                let distance = |i: usize, j: usize| (timed[j].1 - words[first + i].1).abs();
                let nearest = (i + 1..next_i)
                    .map(|k| (k, j))
                    .chain((j + 1..next_j).map(|k| (i, k)))
                    .filter(|&(i, j)| matches(i, j - cursor))
                    .min_by(|&(a, b), &(c, d)| distance(a, b).total_cmp(&distance(c, d)));
                let Some((near_i, near_j)) = nearest
                    .filter(|&(near_i, near_j)| distance(near_i, near_j) < distance(i, j))
                else {
                    break;
                };
                matched[first + i] = None;
                matched[first + near_i] = Some(near_j);
                (i, j) = (near_i, near_j);
            }
        }
        if let Some(last_match) = matched[first..last].iter().rev().flatten().next() {
            cursor = last_match + 1;
        }
    }
    let original = words.clone();
    for (i, found) in matched.iter().enumerate() {
        if let Some(j) = found {
            words[i].1 = timed[*j].1;
            words[i].2 = timed[*j].2;
        }
    }
    // Bound unmatched words by the skipped tagged speech when available.
    // The entire gap between matches can include a long pause.
    let mut i = 0;
    while i < words.len() {
        if matched[i].is_some() {
            i += 1;
            continue;
        }
        let run = i..(i..words.len()).find(|&k| matched[k].is_some()).unwrap_or(words.len());
        let from = (run.start > 0).then(|| words[run.start - 1].2);
        let to = words.get(run.end).map(|w| w.1);
        if let (Some(from), Some(to)) = (from, to) {
            let from = from.min(to);
            let left = matched[run.start - 1].unwrap() + 1;
            let right = matched[run.end].unwrap();
            let mut speech: Vec<(f64, f64)> = Vec::new();
            for word in &timed[left..right] {
                let (start, end) = (word.1.max(from), word.2.min(to));
                if end <= start {
                    continue;
                }
                if let Some(last) = speech.last_mut() {
                    if start <= last.1 {
                        last.1 = last.1.max(end);
                        continue;
                    }
                }
                speech.push((start, end));
            }
            if speech.is_empty() {
                let step = (to - from).max(0.0) / run.len() as f64;
                for (n, k) in run.clone().enumerate() {
                    words[k].1 = from + step * n as f64;
                    words[k].2 = from + step * (n + 1) as f64;
                }
            } else {
                // Divide words between speech intervals by their duration.
                // Assign each word within one interval before the minimum-width check.
                let total: f64 = speech.iter().map(|(start, end)| end - start).sum();
                let (mut elapsed, mut first) = (0.0, run.start);
                for (start, end) in speech {
                    elapsed += end - start;
                    let last = (run.start + (elapsed / total * run.len() as f64).round() as usize)
                        .min(run.end);
                    if last > first {
                        let step = (end - start) / (last - first) as f64;
                        for (n, k) in (first..last).enumerate() {
                            words[k].1 = start + step * n as f64;
                            words[k].2 = start + step * (n + 1) as f64;
                        }
                    }
                    first = last;
                }
            }
        } else {
            for k in run.clone() {
                words[k].1 = original[k].1;
                words[k].2 = original[k].2;
                if let Some(to) = to {
                    words[k].1 = words[k].1.min(to - MIN_WIDTH_MS);
                    words[k].2 = words[k].2.min(to).max(words[k].1 + MIN_WIDTH_MS);
                } else if let Some(from) = from {
                    words[k].1 = words[k].1.max(from);
                    words[k].2 = words[k].2.max(words[k].1 + MIN_WIDTH_MS);
                }
            }
        }
        i = run.end;
    }
    // Keep starts in order and give every word a positive duration, even
    // when its matched neighbours leave no room. This can extend a word
    // past a very short speech interval.
    let mut previous = 0.0;
    for word in &mut words {
        word.1 = word.1.max(previous);
        word.2 = word.2.max(word.1 + MIN_WIDTH_MS);
        previous = word.1;
    }
    words
}

/// Moves speaker turns onto one timeline in seconds. Speaker numbers are per
/// request, so each hour of a longer recording gets its own keys.
fn turns_on_timeline(parts: Vec<(Reply, f64)>) -> Vec<(String, f64, f64)> {
    let several = parts.len() > 1;
    let mut turns = Vec::new();
    for (index, (reply, offset)) in parts.into_iter().enumerate() {
        for turn in reply.turns {
            if turn.start.is_finite() && turn.end.is_finite() && turn.end > turn.start {
                let key = if several {
                    format!("nemotron-{}-{}", index + 1, turn.speaker)
                } else {
                    format!("nemotron-{}", turn.speaker)
                };
                turns.push((key, offset + turn.start, offset + turn.end));
            }
        }
    }
    turns
}

/// Word times and speaker turns come from different heads. A turn's first or
/// last word often ends exactly where the turn begins, or sits in the short
/// pause beside it, so it matched no speaker and became a row of its own.
/// Each pause goes to the turns on either side, up to one second each. The
/// first and last turns also reach up to one second toward the recording's
/// start and end.
fn bridge_turn_gaps(
    mut turns: Vec<(String, f64, f64)>,
    duration: f64,
) -> Vec<(String, f64, f64)> {
    const MAX_BRIDGE: f64 = 1.0;
    turns.sort_by(|a, b| a.1.total_cmp(&b.1));
    if let Some(first) = turns.first_mut() {
        first.1 = (first.1 - MAX_BRIDGE).max(0.0).min(first.1);
    }
    let mut latest: Option<usize> = None;
    for index in 0..turns.len() {
        if let Some(previous) = latest {
            let gap = turns[index].1 - turns[previous].2;
            if gap > 0.0 {
                let bridge = (gap / 2.0).min(MAX_BRIDGE);
                turns[previous].2 += bridge;
                turns[index].1 -= bridge;
            }
        }
        if latest.map_or(true, |previous| turns[index].2 > turns[previous].2) {
            latest = Some(index);
        }
    }
    if let Some(last) = latest {
        turns[last].2 = (turns[last].2 + MAX_BRIDGE).min(duration).max(turns[last].2);
    }
    turns
}

#[async_trait]
impl TranscriptionProvider for NemotronProvider {
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> Result<TranscriptResult, TranscriptionError> {
        let parts = self.requests(&audio, Job::Text, language.as_deref(), None).await?;
        Ok(TranscriptResult {
            text: parts
                .into_iter()
                .map(|(reply, _)| reply.text)
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
            confidence: None,
            is_partial: false,
        })
    }
    async fn is_model_loaded(&self) -> bool {
        // The install cannot change while a provider is active, and a stopped server restarts on use.
        true
    }
    async fn get_current_model(&self) -> Option<String> {
        Some(self.decoder.id.to_string())
    }
    fn provider_name(&self) -> &'static str {
        "Nemotron"
    }
}
