//! Shared helpers for local GGUF transcription HTTP servers (Cohere Transcribe 2 & Nemotron).

use crate::http::{partial, Artifact};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::process::{Child, Command};

/// A word with times in seconds from the start of the request audio.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Word {
    pub(crate) text: String,
    pub(crate) start: f64,
    pub(crate) end: f64,
}

pub(crate) struct DownloadGuard(pub(crate) &'static std::sync::Mutex<Option<String>>);
impl Drop for DownloadGuard {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = None;
    }
}

pub(crate) fn emit_progress<R: Runtime>(
    app: &AppHandle<R>,
    event: &str,
    model: &str,
    phase: &str,
    percent: u64,
) {
    let _ = app.emit(event, json!({"model": model, "phase": phase, "percent": percent}));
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

/// Whether deleting this model would free files of an unfinished download.
/// Deletion removes `shared` files only when no model file is left, so they
/// count only then, and never while a download is writing them.
pub(crate) fn has_partial_download<'a>(
    path: &Path,
    artifact: &Artifact,
    mut all_models: impl Iterator<Item = &'a Artifact>,
    shared: &[PathBuf],
    downloading: bool,
) -> bool {
    model_files_exist(path, artifact)
        || (!downloading
            && !all_models.any(|other| model_files_exist(path, other))
            && shared.iter().any(|file| file.exists() || partial(file).exists()))
}

pub(crate) async fn run(command: &mut Command) -> Result<(), String> {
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

    let (tar_bin, flag) = if cfg!(target_os = "macos") {
        ("/usr/bin/tar", "-xzf")
    } else if cfg!(windows) {
        ("tar", "-xf")
    } else {
        ("tar", "-xzf")
    };
    run(Command::new(tar_bin).arg(flag).arg(archive).arg("-C").arg(&staging)).await?;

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

pub(crate) struct GgufServer {
    pub(crate) child: Child,
    pub(crate) base: String,
    pub(crate) key: String,
    pub(crate) client: reqwest::Client,
}

impl Drop for GgufServer {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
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
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let child = command.spawn().map_err(|e| e.to_string())?;
        let mut server = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            key,
            client: crate::http::loopback_client().clone(),
        };
        let started = tokio::time::Instant::now();
        loop {
            if let Ok(Some(status)) = server.child.try_wait() {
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

pub(crate) async fn wait_for(flag: &AtomicBool) {
    while !flag.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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

    #[tokio::test]
    async fn a_cancelled_download_is_reported_as_partial_until_deleted() {
        const FIRST: Artifact = Artifact { name: "first.gguf", size: 8, sha256: "" };
        const SECOND: Artifact = Artifact { name: "second.gguf", size: 8, sha256: "" };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider");
        let shared = [path.join("runtime.zip"), path.join("runtime")];
        let has_partial = |artifact: &Artifact, downloading: bool| {
            has_partial_download(&path, artifact, [&FIRST, &SECOND].into_iter(), &shared, downloading)
        };
        assert!(!has_partial(&FIRST, false));

        // Cancelled while the shared runtime was downloading.
        std::fs::create_dir_all(path.join("gguf")).unwrap();
        std::fs::write(partial(&shared[0]), "part").unwrap();
        assert!(has_partial(&FIRST, false) && has_partial(&SECOND, false));
        assert!(!has_partial(&SECOND, true), "the running download still writes the file");

        // Cancelled later. Deleting the other model would keep the runtime.
        std::fs::write(partial(&gguf(&path, &FIRST)), "part").unwrap();
        assert!(has_partial(&FIRST, false));
        assert!(!has_partial(&SECOND, false));
        remove_model_files(&path, &FIRST, false).await.unwrap();
        assert!(!has_partial(&FIRST, false));
        assert!(!path.exists());
    }
}
