//! Shared helpers for local GGUF transcription HTTP servers (Cohere Transcribe 2 & Nemotron).

use crate::audio::transcription::TranscriptionError;
use crate::http::{partial, Artifact};
use serde_json::{json, Value};
use std::{
    future::Future,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::process::{Child, Command};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;
/// Shortest audio the providers accept (16 kHz samples).
const MIN_SAMPLES: usize = 1600;

/// A word with times in seconds from the start of the request audio.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Word {
    pub(crate) text: String,
    pub(crate) start: f64,
    pub(crate) end: f64,
}

/// Install and usage state of one local provider. It keeps downloads, deletes
/// and running servers from touching the same model files.
pub(crate) struct ProviderState {
    label: &'static str,
    /// Prefix of the provider's download event names.
    prefix: &'static str,
    downloading: Mutex<Option<&'static str>>,
    active: AtomicUsize,
    pub(crate) cancel: AtomicBool,
    install_lock: tokio::sync::Mutex<()>,
}

struct DownloadGuard<'a>(&'a ProviderState);
impl Drop for DownloadGuard<'_> {
    fn drop(&mut self) {
        *self.0.downloading.lock().unwrap() = None;
    }
}

/// Counts as active until dropped, which blocks download and delete.
pub(crate) struct ActiveUse(&'static ProviderState);
impl Drop for ActiveUse {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ProviderState {
    pub(crate) const fn new(label: &'static str, prefix: &'static str) -> Self {
        Self {
            label,
            prefix,
            downloading: Mutex::new(None),
            active: AtomicUsize::new(0),
            cancel: AtomicBool::new(false),
            install_lock: tokio::sync::Mutex::const_new(()),
        }
    }

    /// The model being downloaded, if any.
    pub(crate) fn downloading(&self) -> Option<&'static str> {
        *self.downloading.lock().unwrap()
    }

    pub(crate) fn activate(&'static self) -> ActiveUse {
        self.active.fetch_add(1, Ordering::SeqCst);
        ActiveUse(self)
    }

    /// Runs `install` for `model` as this provider's only download.
    pub(crate) async fn download<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        model: &'static str,
        install: impl Future<Output = Result<(), String>>,
    ) -> Result<(), String> {
        {
            let mut downloading = self.downloading.lock().unwrap();
            if downloading.is_some() {
                return Err(format!("A {} download is already running.", self.label));
            }
            *downloading = Some(model);
            // Cleared here so a cancel while waiting for the lock below still counts.
            self.cancel.store(false, Ordering::SeqCst);
        }
        let result = {
            let _downloading = DownloadGuard(self);
            let _lock = self.install_lock.lock().await;
            if self.active.load(Ordering::SeqCst) > 0 {
                Err(format!("Stop transcription before downloading {}.", self.label))
            } else {
                install.await
            }
        };
        let _ = app.emit(
            &format!("{}-download-finished", self.prefix),
            json!({"model": model, "error": result.as_ref().err()}),
        );
        result
    }

    /// Never waits: a delete that ran after a long download or model load would
    /// surprise the user.
    pub(crate) fn lock_for_delete(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, String> {
        let lock = self.install_lock.try_lock();
        if self.downloading().is_some() {
            return Err("Wait for the download to stop.".into());
        }
        let lock = lock.map_err(|_| {
            format!("{} is loading or deleting a model. Wait for it to finish, then try again.", self.label)
        })?;
        if self.active.load(Ordering::SeqCst) > 0 {
            return Err(format!("Stop transcription before deleting {}.", self.label));
        }
        Ok(lock)
    }

    pub(crate) fn lock_for_start(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, String> {
        let lock = self.install_lock.try_lock().map_err(|_| {
            format!(
                "{} is downloading or loading a model. Wait for it to finish, or cancel the download in Settings, then try again.",
                self.label
            )
        })?;
        if self.active.load(Ordering::SeqCst) > 0 {
            return Err(format!("{} is in use. Stop the current transcription first.", self.label));
        }
        Ok(lock)
    }

    /// Emits a download's progress and skips repeats of the same phase and percent.
    pub(crate) fn progress_emitter<'a, R: Runtime>(
        &self,
        app: &'a AppHandle<R>,
        model: &'static str,
    ) -> impl Fn(&'static str, u64) + 'a {
        let event = format!("{}-download-progress", self.prefix);
        let last_emitted = Mutex::new(None::<(&'static str, u64)>);
        move |phase: &'static str, percent: u64| {
            let mut last = last_emitted.lock().unwrap();
            if *last != Some((phase, percent)) {
                *last = Some((phase, percent));
                let _ = app.emit(&event, json!({"model": model, "phase": phase, "percent": percent}));
            }
        }
    }

    /// A model's status in the model list.
    pub(crate) fn model_status(&self, model: &str, ready: bool) -> Value {
        if self.downloading() == Some(model) {
            json!({"Downloading": {"progress": 0}})
        } else if ready {
            json!("Available")
        } else {
            json!("Missing")
        }
    }

    /// Whether deleting this model would free files of an unfinished download.
    /// Deletion removes `shared` files only when no model file is left, so they
    /// count only then, and never while a download is writing them.
    pub(crate) fn has_partial_download<'a>(
        &self,
        path: &Path,
        artifact: &Artifact,
        mut all_models: impl Iterator<Item = &'a Artifact>,
        shared: &[PathBuf],
    ) -> bool {
        model_files_exist(path, artifact)
            || (self.downloading().is_none()
                && !all_models.any(|other| model_files_exist(path, other))
                && shared.iter().any(|file| file.exists() || partial(file).exists()))
    }
}

pub(crate) fn gguf(path: &Path, artifact: &Artifact) -> PathBuf {
    path.join("gguf").join(artifact.name)
}

/// Files are only renamed into place after their size and SHA-256 match.
pub(crate) fn file_ready(path: &Path, artifact: &Artifact) -> bool {
    gguf(path, artifact)
        .metadata()
        .map(|m| m.len() == artifact.size)
        .unwrap_or(false)
}

/// The model file or its partial download exists.
pub(crate) fn model_files_exist(path: &Path, artifact: &Artifact) -> bool {
    let file = gguf(path, artifact);
    file.exists() || partial(&file).exists()
}

pub(crate) fn runtime_ready(path: &Path, binary: &Path, version: &str) -> bool {
    std::fs::read_to_string(path.join("runtime/.version"))
        .map(|installed| installed == version)
        .unwrap_or(false)
        && binary.is_file()
}

async fn run(command: &mut Command) -> Result<(), String> {
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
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

/// Unpacks a tar archive into `path/runtime` and records `.version`.
pub(crate) async fn unpack_runtime(
    path: &Path,
    archive: &Path,
    runtime_dir: &str,
    binary_rel: &str,
    version: &str,
    missing_err: &str,
) -> Result<(), String> {
    let staging = path.join("runtime-staging");
    let _ = tokio::fs::remove_dir_all(&staging).await;
    tokio::fs::create_dir_all(&staging).await.map_err(|e| e.to_string())?;

    // `-xf` finds the compression itself. The Windows archive is a zip.
    let tar = if cfg!(target_os = "macos") { "/usr/bin/tar" } else { "tar" };
    run(Command::new(tar).arg("-xf").arg(archive).arg("-C").arg(&staging)).await?;

    let unpacked = staging.join(runtime_dir);
    if !unpacked.join(binary_rel).is_file() {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(missing_err.into());
    }
    let _ = tokio::fs::remove_dir_all(path.join("runtime")).await;
    tokio::fs::rename(&unpacked, path.join("runtime")).await.map_err(|e| e.to_string())?;
    tokio::fs::write(path.join("runtime/.version"), version).await.map_err(|e| e.to_string())?;
    let _ = tokio::fs::remove_dir_all(&staging).await;
    let _ = tokio::fs::remove_file(archive).await;
    Ok(())
}

pub(crate) async fn remove_model_files(
    path: &Path,
    artifact: &Artifact,
    has_other_models: bool,
) -> Result<(), String> {
    let file = gguf(path, artifact);
    for target in [partial(&file), file] {
        if target.exists() {
            tokio::fs::remove_file(&target).await.map_err(|e| e.to_string())?;
        }
    }
    if !has_other_models && path.exists() {
        tokio::fs::remove_dir_all(path).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) async fn resolve_configured_model<R: Runtime>(
    app: &AppHandle<R>,
    requested: Option<&str>,
    provider_id: &str,
    provider_label: &str,
) -> Result<String, String> {
    match requested {
        Some(s) => Ok(s.to_string()),
        None => {
            let config = crate::api::api::api_get_transcript_config(app.clone(), app.state(), None)
                .await?
                .ok_or("Select a transcription model.")?;
            if config.provider != provider_id {
                return Err(format!("The saved model is not {provider_label}."));
            }
            Ok(config.model)
        }
    }
}

/// The model servers this app started.
struct ServerRegistry {
    closed: bool,
    servers: Vec<Weak<Mutex<Child>>>,
}

static SERVERS: Mutex<ServerRegistry> = Mutex::new(ServerRegistry::new());

impl ServerRegistry {
    const fn new() -> Self {
        Self {
            closed: false,
            servers: Vec::new(),
        }
    }

    fn start(&mut self, command: &mut Command) -> Result<Arc<Mutex<Child>>, String> {
        if self.closed {
            return Err("Meetily is closing.".into());
        }
        let child = Arc::new(Mutex::new(command.spawn().map_err(|e| e.to_string())?));
        self.servers.retain(|server| server.strong_count() > 0);
        self.servers.push(Arc::downgrade(&child));
        Ok(child)
    }

    fn stop_all(&mut self) {
        self.closed = true;
        for child in self.servers.drain(..).filter_map(|server| server.upgrade()) {
            kill(&child);
        }
    }
}

fn kill(child: &Mutex<Child>) {
    let _ = child
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .start_kill();
}

/// Stops every running model server and blocks new ones. Call this when the app
/// exits: the process ends without dropping its providers, so a server that is
/// loading or transcribing would keep its memory (up to 20 GB) and port.
pub(crate) fn shutdown_servers() {
    SERVERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .stop_all();
}

pub(crate) struct GgufServer {
    child: Arc<Mutex<Child>>,
    pub(crate) base: String,
    pub(crate) key: String,
    pub(crate) client: reqwest::Client,
}

impl Drop for GgufServer {
    fn drop(&mut self) {
        kill(&self.child);
    }
}

impl GgufServer {
    pub(crate) async fn spawn(
        path: &Path,
        health_path: &str,
        label: &str,
        log_hint: &str,
        load_timeout: Duration,
        poll_interval: Duration,
        configure: impl FnOnce(u16, &str) -> Command,
    ) -> Result<Self, String> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_err(|e| e.to_string())?
            .port();
        // Other local programs could reach a loopback port. The key keeps them out.
        let key: String = rand::random::<[u8; 32]>().iter().map(|b| format!("{b:02x}")).collect();
        let log_path = path.join("server.log");
        let log = std::fs::File::create(&log_path).map_err(|e| e.to_string())?;
        let mut command = configure(port, &key);
        command
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let child = SERVERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .start(&mut command)?;
        let server = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            key,
            client: crate::http::loopback_client().clone(),
        };
        let started = tokio::time::Instant::now();
        loop {
            if let Ok(Some(status)) = server.exit_status() {
                return Err(format!(
                    "{label} stopped while loading ({status}): {}. See {log_hint}.",
                    last_log_line(&log_path)
                ));
            }
            let ready = server
                .client
                .get(format!("{}{health_path}", server.base))
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            if ready {
                return Ok(server);
            }
            if started.elapsed() > load_timeout {
                return Err(format!("{label} took too long to load. See {log_hint}."));
            }
            tokio::time::sleep(poll_interval).await;
        }
    }

    fn exit_status(&self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .try_wait()
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(self.exit_status(), Ok(None))
    }
}

pub(crate) fn validate_audio(audio: &[f32]) -> Result<(), TranscriptionError> {
    if audio.len() < MIN_SAMPLES {
        return Err(TranscriptionError::AudioTooShort {
            samples: audio.len(),
            minimum: MIN_SAMPLES,
        });
    }
    if audio.iter().any(|s| !s.is_finite()) {
        return Err(TranscriptionError::EngineFailed("Audio contains invalid samples.".into()));
    }
    Ok(())
}

/// 16 kHz mono 16-bit PCM WAV.
pub(crate) fn wav(audio: &[f32]) -> Vec<u8> {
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

pub(crate) fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

pub(crate) fn last_log_line(path: &Path) -> String {
    let log = std::fs::read_to_string(path).unwrap_or_default();
    let line = log.lines().rev().find(|line| !line.trim().is_empty());
    line.unwrap_or("no details").trim().chars().take(300).collect()
}

/// Finishes `work`, or drops it as soon as `cancel` is set.
pub(crate) async fn unless_cancelled<T>(
    cancel: Option<&AtomicBool>,
    work: impl Future<Output = T>,
) -> Result<T, TranscriptionError> {
    let cancelled = async {
        match cancel {
            Some(flag) => {
                while !flag.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        result = work => Ok(result),
        _ = cancelled => Err(TranscriptionError::EngineFailed("Cancelled.".into())),
    }
}

/// `text` without spaces and punctuation. Combining marks (Thai vowels, for
/// example) are speech and stay.
pub(crate) fn spoken_text(text: &str) -> std::borrow::Cow<'_, str> {
    static FORMATTING: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    FORMATTING
        .get_or_init(|| regex::Regex::new(r"[\s\p{P}]").unwrap())
        .replace_all(text, "")
}

/// Copies the transcript's spelling, spaces and punctuation onto timed words,
/// so joining them gives `text` again. The runtimes time Chinese, Japanese and
/// Thai per character, omit punctuation and use other word boundaries. Returns
/// `None` when the words do not hold the same speech as `text`.
pub(crate) fn align_words(text: &str, mut words: Vec<Word>) -> Option<Vec<Word>> {
    let timed: String = words.iter().map(|word| spoken_text(&word.text)).collect();
    if spoken_text(text) != timed {
        return None;
    }
    let positions: Vec<usize> = text
        .char_indices()
        .filter(|(_, c)| !spoken_text(c.encode_utf8(&mut [0u8; 4])).is_empty())
        .map(|(position, _)| position)
        .collect();
    words.retain(|word| !spoken_text(&word.text).is_empty());
    let (mut character, mut byte) = (0, 0);
    for word in &mut words {
        character += spoken_text(&word.text).chars().count();
        let end = positions.get(character).copied().unwrap_or(text.len());
        word.text = text[byte..end].to_string();
        byte = end;
    }
    Some(words)
}

/// Moves request words onto one timeline in milliseconds, in order and inside
/// the audio duration.
pub(crate) fn words_on_timeline(
    parts: Vec<(String, Vec<Word>, f64)>,
    duration_ms: f64,
) -> Vec<(String, f64, f64)> {
    let mut words: Vec<(String, f64, f64)> = Vec::new();
    let mut previous = 0.0;
    for (text, part_words, offset) in parts {
        if !text.is_empty() {
            if let Some(last) = words.last_mut() {
                if !last.0.ends_with(char::is_whitespace) {
                    last.0.push(' ');
                }
            }
        }
        for word in part_words {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_stops_running_servers_and_blocks_new_ones() {
        let mut registry = ServerRegistry::new();
        let mut command = Command::new("/bin/sleep");
        command.arg("60").kill_on_drop(true);
        let child = registry.start(&mut command).unwrap();
        assert!(child.lock().unwrap().try_wait().unwrap().is_none());

        registry.stop_all();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = child.lock().unwrap().try_wait().unwrap();
                if status.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("exit must stop a running server");
        assert!(registry.start(&mut command).is_err(), "a retry must not start a new server");
    }

    #[tokio::test]
    async fn start_and_delete_never_wait_for_a_download_or_model_load() {
        let state = ProviderState::new("Test", "test");
        let lock = state.install_lock.lock().await;
        assert!(state.lock_for_start().unwrap_err().contains("cancel the download in Settings"));
        assert!(state.lock_for_delete().unwrap_err().contains("loading or deleting"));
        *state.downloading.lock().unwrap() = Some("model");
        assert!(state.lock_for_delete().unwrap_err().contains("Wait for the download"));
        drop(lock);
        assert!(state.lock_for_delete().is_err(), "the download has not finished");
        *state.downloading.lock().unwrap() = None;
        assert!(state.lock_for_delete().is_ok());
        assert!(state.lock_for_start().is_ok());
    }

    #[test]
    fn active_use_blocks_start_and_delete_until_dropped() {
        static STATE: ProviderState = ProviderState::new("Test", "test");
        let active = STATE.activate();
        assert!(STATE.lock_for_delete().unwrap_err().contains("Stop transcription"));
        assert!(STATE.lock_for_start().unwrap_err().contains("in use"));
        drop(active);
        assert!(STATE.lock_for_delete().is_ok());
    }

    #[tokio::test]
    async fn a_cancelled_download_is_reported_as_partial_until_deleted() {
        const FIRST: Artifact = Artifact { name: "first.gguf", size: 8, sha256: "" };
        const SECOND: Artifact = Artifact { name: "second.gguf", size: 8, sha256: "" };
        let state = ProviderState::new("Test", "test");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider");
        let shared = [path.join("runtime.zip"), path.join("runtime")];
        let has_partial = |artifact: &Artifact| {
            state.has_partial_download(&path, artifact, [&FIRST, &SECOND].into_iter(), &shared)
        };
        assert!(!has_partial(&FIRST));

        // Cancelled while the shared runtime was downloading.
        std::fs::create_dir_all(path.join("gguf")).unwrap();
        std::fs::write(partial(&shared[0]), "part").unwrap();
        assert!(has_partial(&FIRST) && has_partial(&SECOND));
        *state.downloading.lock().unwrap() = Some("first");
        assert!(!has_partial(&SECOND), "the running download still writes the file");
        *state.downloading.lock().unwrap() = None;

        // Cancelled later. Deleting the other model would keep the runtime.
        std::fs::write(partial(&gguf(&path, &FIRST)), "part").unwrap();
        assert!(has_partial(&FIRST));
        assert!(!has_partial(&SECOND));
        remove_model_files(&path, &FIRST, false).await.unwrap();
        assert!(!has_partial(&FIRST));
        assert!(!path.exists());
    }
}
