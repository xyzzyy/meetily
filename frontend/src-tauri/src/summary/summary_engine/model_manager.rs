// Model manager for built-in AI models - handles downloads and lifecycle
// Follows the same pattern as whisper_engine/whisper_engine.rs for consistency

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::fs;

use super::models::{get_available_models, get_model_by_name, ModelDef};
use crate::http::{fetch_verified_artifact, partial, Artifact};

const MIB: f64 = 1024.0 * 1024.0;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);
/// Also bounds a slow stream that never stalls.
const DOWNLOAD_DEADLINE: Duration = Duration::from_secs(3600);

// ============================================================================
// Model Status Types
// ============================================================================

/// Detailed download progress info (MB-based with speed)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadProgress {
    /// Bytes downloaded so far
    pub downloaded_bytes: u64,
    /// Total file size in bytes
    pub total_bytes: u64,
    /// Downloaded in MB (for display)
    pub downloaded_mb: f64,
    /// Total size in MB (for display)
    pub total_mb: f64,
    /// Download speed in MB/s
    pub speed_mbps: f64,
    /// Percentage complete (0-100)
    pub percent: u8,
}

impl DownloadProgress {
    pub fn new(downloaded: u64, total: u64, speed_mbps: f64) -> Self {
        let percent = if total > 0 {
            ((downloaded as f64 / total as f64) * 100.0) as u8
        } else {
            0
        };
        Self {
            downloaded_bytes: downloaded,
            total_bytes: total,
            downloaded_mb: downloaded as f64 / MIB,
            total_mb: total as f64 / MIB,
            speed_mbps,
            percent,
        }
    }
}

/// Model status in the system
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelStatus {
    /// Model is not yet downloaded
    NotDownloaded,

    /// Model is currently being downloaded (progress 0-100)
    Downloading { progress: u8 },

    /// Model is downloaded and ready to use
    Available,

    /// Model file is corrupted and needs redownload
    Corrupted { file_size: u64, expected_min_size: u64 },

    /// Error occurred with the model
    Error { #[serde(rename = "Error")] message: String },
}

/// Model information for UI display
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    /// Model name (e.g., "gemma3:1b")
    pub name: String,

    /// Display name for UI
    pub display_name: String,

    /// Current status
    pub status: ModelStatus,

    /// File path (if available)
    pub path: PathBuf,

    /// Size in MB
    pub size_mb: u64,

    /// Context window size in tokens
    pub context_size: u32,

    /// Description
    pub description: String,

    /// GGUF filename on disk
    pub gguf_file: String,

    /// Deletion would remove only an unfinished download, not a model file
    pub has_partial_download: bool,
}

// ============================================================================
// Model Manager
// ============================================================================

pub struct ModelManager {
    /// Directory where models are stored
    models_dir: PathBuf,
    shared_models_dir: Option<PathBuf>,

    /// Currently available models with their status
    available_models: Arc<Mutex<HashMap<String, ModelInfo>>>,

    /// Cancel flag of each running download, by model name
    active_downloads: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn set_status(models: &Mutex<HashMap<String, ModelInfo>>, model_name: &str, status: ModelStatus) {
    if let Some(info) = lock(models).get_mut(model_name) {
        info.status = status;
    }
}

impl ModelManager {
    pub fn new(models_dir: PathBuf, shared_models_dir: Option<PathBuf>) -> Self {
        Self {
            models_dir,
            shared_models_dir,
            available_models: Arc::new(Mutex::new(HashMap::new())),
            active_downloads: Mutex::new(HashMap::new()),
        }
    }

    pub async fn init(&self) -> Result<()> {
        if !self.models_dir.exists() {
            fs::create_dir_all(&self.models_dir).await?;
        }
        self.scan_models().await
    }

    pub async fn scan_models(&self) -> Result<()> {
        for model_def in get_available_models() {
            self.refresh_model(&model_def).await?;
        }
        Ok(())
    }

    async fn refresh_model(&self, model_def: &ModelDef) -> Result<()> {
        let model_path = crate::model_storage::resolve_model_for_read(
            &self.models_dir,
            self.shared_models_dir.as_deref(),
            &model_def.gguf_file,
        )
        .map_err(anyhow::Error::msg)?;

        if lock(&self.active_downloads).contains_key(&model_def.name)
            && lock(&self.available_models).contains_key(&model_def.name)
        {
            return Ok(());
        }

        let status = match fs::metadata(&model_path).await {
            Ok(metadata) if model_def.is_complete_size(metadata.len()) => ModelStatus::Available,
            Ok(metadata) => {
                log::warn!(
                    "Model '{}' is incomplete or damaged: {} bytes, expected {}",
                    model_def.name,
                    metadata.len(),
                    model_def.size_bytes
                );
                ModelStatus::Corrupted {
                    file_size: metadata.len() / (1024 * 1024),
                    expected_min_size: model_def.size_mb(),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ModelStatus::NotDownloaded,
            Err(e) => {
                ModelStatus::Error { message: format!("Failed to read metadata: {}", e) }
            }
        };

        let owned_path = self.models_dir.join(&model_def.gguf_file);
        let has_partial_download = partial(&owned_path).exists() && !owned_path.exists();
        lock(&self.available_models).insert(
            model_def.name.clone(),
            ModelInfo {
                name: model_def.name.clone(),
                display_name: model_def.display_name.clone(),
                status,
                path: model_path,
                size_mb: model_def.size_mb(),
                context_size: model_def.context_size,
                description: model_def.description.clone(),
                gguf_file: model_def.gguf_file.clone(),
                has_partial_download,
            },
        );
        Ok(())
    }

    pub async fn list_models(&self) -> Vec<ModelInfo> {
        let models = lock(&self.available_models);
        get_available_models()
            .iter()
            .filter_map(|model| models.get(&model.name).cloned())
            .collect()
    }

    pub async fn get_model_info(&self, model_name: &str) -> Option<ModelInfo> {
        lock(&self.available_models).get(model_name).cloned()
    }

    pub async fn is_model_ready(&self, model_name: &str, refresh: bool) -> bool {
        if refresh && self.scan_models().await.is_err() {
            return false;
        }
        self.get_model_info(model_name).await.is_some_and(|i| i.status == ModelStatus::Available)
    }

    pub async fn download_model_detailed(
        &self,
        model_name: &str,
        progress_callback: Option<Box<dyn Fn(DownloadProgress) + Send>>,
    ) -> Result<()> {
        let model_def = get_model_by_name(model_name).ok_or_else(|| anyhow!("Unknown model: {}", model_name))?;
        self.download_model_from_definition(&model_def, progress_callback).await
    }

    async fn download_model_from_definition(
        &self,
        model_def: &ModelDef,
        progress_callback: Option<Box<dyn Fn(DownloadProgress) + Send>>,
    ) -> Result<()> {
        let model_name = model_def.name.as_str();
        let cancel = Arc::new(AtomicBool::new(false));
        {
            // Only the request that acquires the active entry may clean it up.
            let mut active = lock(&self.active_downloads);
            if active.contains_key(model_name) {
                return Err(anyhow!("Download already in progress"));
            }
            active.insert(model_name.to_string(), cancel.clone());
        }
        set_status(&self.available_models, model_name, ModelStatus::Downloading { progress: 0 });
        let result = self.download_model_file(model_def, &cancel, progress_callback).await;
        self.finish_download(model_def, &cancel, result).await
    }

    async fn download_model_file(
        &self,
        model_def: &ModelDef,
        cancel: &AtomicBool,
        progress_callback: Option<Box<dyn Fn(DownloadProgress) + Send>>,
    ) -> Result<()> {
        let model_name = model_def.name.as_str();
        let file_path = self.models_dir.join(&model_def.gguf_file);

        if let Ok(metadata) = fs::metadata(&file_path).await {
            if model_def.is_complete_size(metadata.len()) {
                if let Some(info) = lock(&self.available_models).get_mut(model_name) {
                    info.status = ModelStatus::Available;
                }
                if let Some(ref callback) = progress_callback {
                    callback(DownloadProgress::new(metadata.len(), metadata.len(), 0.0));
                }
                return Ok(());
            }
            // Earlier versions wrote partial downloads to the final name. Resume from
            // them. A file that is not a prefix of the model fails the digest check.
            fs::rename(&file_path, partial(&file_path))
                .await
                .context("Failed to resume the incomplete model file")?;
        }

        if !self.models_dir.exists() {
            fs::create_dir_all(&self.models_dir).await?;
        }

        let models = self.available_models.clone();
        let model_name = model_def.name.clone();
        let total = model_def.size_bytes;
        // The first report shows where a resumed download continues.
        let mut last_report: Option<(Instant, u64)> = None;
        let on_progress = move |downloaded: u64| {
            let speed_mbps = match last_report {
                Some((time, bytes)) => {
                    let elapsed = time.elapsed();
                    if elapsed < PROGRESS_INTERVAL && downloaded < total {
                        return;
                    }
                    downloaded.saturating_sub(bytes) as f64 / MIB / elapsed.as_secs_f64().max(0.001)
                }
                None => 0.0,
            };
            last_report = Some((Instant::now(), downloaded));
            let progress = DownloadProgress::new(downloaded, total, speed_mbps);
            set_status(
                &models,
                &model_name,
                ModelStatus::Downloading { progress: progress.percent },
            );
            if let Some(callback) = &progress_callback {
                callback(progress);
            }
        };

        fetch_verified_artifact(
            &model_def.download_url,
            &file_path,
            &Artifact {
                name: "The summary model",
                size: model_def.size_bytes,
                sha256: model_def.sha256,
            },
            cancel,
            Some(DOWNLOAD_DEADLINE),
            on_progress,
        )
        .await
        .map_err(anyhow::Error::msg)
    }

    // Every worker exit must leave a status that polling can read, even without an event.
    async fn finish_download(
        &self,
        model_def: &ModelDef,
        cancel: &AtomicBool,
        result: Result<()>,
    ) -> Result<()> {
        let model_name = model_def.name.as_str();
        lock(&self.active_downloads).remove(model_name);
        let refreshed = self.refresh_model(model_def).await;
        match result {
            Ok(()) => refreshed,
            Err(_) if cancel.load(Ordering::SeqCst) => {
                if let Err(e) = refreshed {
                    log::error!("Failed to refresh model {}: {}", model_name, e);
                    set_status(&self.available_models, model_name, ModelStatus::NotDownloaded);
                }
                Err(anyhow!("CANCELLED: Download cancelled by user"))
            }
            Err(error) => {
                if let Err(e) = refreshed {
                    log::error!("Failed to refresh model {}: {}", model_name, e);
                }
                set_status(
                    &self.available_models,
                    model_name,
                    ModelStatus::Error { message: error.to_string() },
                );
                Err(error)
            }
        }
    }

    pub async fn cancel_download(&self, model_name: &str) -> Result<()> {
        if let Some(cancel) = lock(&self.active_downloads).get(model_name) {
            cancel.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    pub async fn delete_model(&self, model_name: &str) -> Result<()> {
        let model_def = get_model_by_name(model_name).ok_or_else(|| anyhow!("Unknown model: {}", model_name))?;
        if lock(&self.active_downloads).contains_key(model_name) {
            return Err(anyhow!("The model is still downloading. Cancel the download first."));
        }
        let file_path = self.models_dir.join(&model_def.gguf_file);
        let part_path = partial(&file_path);
        // An owned partial download can exist next to a shared model.
        if !part_path.exists()
            && self
                .get_model_info(model_name)
                .await
                .is_some_and(|info| !info.path.starts_with(&self.models_dir))
        {
            return Err(anyhow!("Shared models are read-only and cannot be deleted"));
        }
        remove_if_present(&part_path).await?;
        remove_if_present(&file_path).await?;
        self.scan_models().await
    }

    #[cfg(test)]
    pub fn get_models_directory(&self) -> PathBuf {
        self.models_dir.clone()
    }
}

async fn remove_if_present(path: &Path) -> Result<()> {
    match tokio::fs::remove_file(path).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const MODEL: &str = "gemma3:1b";

    fn create_sparse(path: &Path, size: u64) {
        std::fs::File::create(path).unwrap().set_len(size).unwrap();
    }

    #[tokio::test]
    async fn an_almost_complete_file_is_not_available() {
        let dir = tempfile::tempdir().unwrap();
        let model = get_model_by_name(MODEL).unwrap();
        let path = dir.path().join(&model.gguf_file);
        create_sparse(&path, model.size_bytes / 100 * 95);
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        assert!(!manager.is_model_ready(MODEL, true).await);
        assert!(matches!(
            manager.get_model_info(MODEL).await.unwrap().status,
            ModelStatus::Corrupted { .. }
        ));
        create_sparse(&path, model.size_bytes);
        assert!(manager.is_model_ready(MODEL, true).await);
    }

    #[tokio::test]
    async fn failed_write_or_flush_leaves_a_pollable_error_without_an_event() {
        let dir = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        let name = "gemma3:1b";
        let model_def = get_model_by_name(name).unwrap();
        let file_path = dir.path().join("read-only-output");
        std::fs::write(&file_path, b"").unwrap();
        for fail_on_flush in [false, true] {
            let cancel = Arc::new(AtomicBool::new(false));
            lock(&manager.active_downloads).insert(name.to_string(), cancel.clone());
            manager.available_models.lock().unwrap().get_mut(name).unwrap().status =
                ModelStatus::Downloading { progress: 99 };
            let file = fs::File::open(&file_path).await.unwrap();
            let mut writer = tokio::io::BufWriter::with_capacity(if fail_on_flush { 8 } else { 1 }, file);
            // Tokio queues the first file write. The next write or flush reports its error.
            writer.write_all(b"GGUF").await.unwrap();
            let result = if fail_on_flush {
                writer.flush().await
            } else {
                writer.write_all(b"GGUF").await
            };
            assert!(result.is_err());
            assert!(manager.finish_download(&model_def, &cancel, result.map_err(Into::into)).await.is_err());
            assert!(!lock(&manager.active_downloads).contains_key(name));
            let model = manager.list_models().await.into_iter().find(|model| model.name == name).unwrap();
            assert!(matches!(model.status, ModelStatus::Error { .. }));
            let wire = serde_json::to_value(manager.list_models().await).unwrap();
            let status = &wire.as_array().unwrap().iter().find(|model| model["name"] == name).unwrap()["status"];
            assert_eq!(status["type"], "error");
            assert!(!status["Error"].as_str().unwrap().is_empty());
            serde_json::from_value::<ModelStatus>(status.clone()).unwrap();
        }
    }

    #[tokio::test]
    async fn failed_request_is_serializable_and_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        let mut model = get_model_by_name("gemma3:1b").unwrap();
        model.download_url = "://invalid".to_string();
        for _ in 0..2 {
            assert!(manager.download_model_from_definition(&model, None).await.is_err());
            assert!(lock(&manager.active_downloads).is_empty());
            let wire = serde_json::to_value(manager.list_models().await).unwrap();
            let entry = wire.as_array().unwrap().iter().find(|entry| entry["name"] == model.name).unwrap();
            assert_eq!(entry["status"]["type"], "error");
            assert!(entry["status"]["Error"].as_str().unwrap().contains("builder error"));
        }
    }

    #[tokio::test]
    async fn a_partial_file_from_an_earlier_version_is_resumed_and_verified() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 4096];
            let count = socket.read(&mut request).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef")
                .await
                .unwrap();
            String::from_utf8_lossy(&request[..count]).to_lowercase()
        });
        let dir = tempfile::tempdir().unwrap();
        let mut model = get_model_by_name(MODEL).unwrap();
        model.download_url = format!("http://{endpoint}/model");
        model.size_bytes = 6;
        model.sha256 = "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721"; // "abcdef"
        let path = dir.path().join(&model.gguf_file);
        std::fs::write(&path, b"abc").unwrap();

        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let seen = reports.clone();
        manager
            .download_model_from_definition(
                &model,
                Some(Box::new(move |progress: DownloadProgress| lock(&seen).push(progress.percent))),
            )
            .await
            .unwrap();
        assert!(server.await.unwrap().contains("range: bytes=3-"));
        assert_eq!(std::fs::read(&path).unwrap(), b"abcdef");
        assert!(!partial(&path).exists());
        assert_eq!(lock(&reports).last(), Some(&100));
        assert_eq!(manager.get_model_info(MODEL).await.unwrap().status, ModelStatus::Available);
    }

    #[tokio::test]
    async fn a_wrong_file_fails_verification_and_is_not_available() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert_ne!(socket.read(&mut request).await.unwrap(), 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef")
                .await
                .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let mut model = get_model_by_name(MODEL).unwrap();
        model.download_url = format!("http://{endpoint}/model");
        model.size_bytes = 6;
        model.sha256 = "0000000000000000000000000000000000000000000000000000000000000000";
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        let error = manager.download_model_from_definition(&model, None).await.unwrap_err();
        server.await.unwrap();
        assert!(error.to_string().contains("failed verification"));
        assert!(!manager.is_model_ready(MODEL, true).await);
        assert!(!partial(&dir.path().join(&model.gguf_file)).exists());
    }

    #[tokio::test]
    async fn cancellation_during_a_pending_chunk_remains_cancelled() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let (started, ready) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            socket.read(&mut request).await.unwrap();
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n").await.unwrap();
            started.send(()).unwrap();
            released.await.unwrap();
            let _ = socket.write_all(b"latechunk").await;
        });
        let dir = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        let mut model = get_model_by_name("gemma3:1b").unwrap();
        model.download_url = format!("http://{endpoint}/model");
        let download = manager.download_model_from_definition(&model, None);
        let cancel = async {
            ready.await.unwrap();
            manager.cancel_download(&model.name).await.unwrap();
            // A real chunk arrives after cancellation was requested.
            release.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(download, cancel);
        server.await.unwrap();
        assert!(result.unwrap_err().to_string().starts_with("CANCELLED:"));
        assert!(lock(&manager.active_downloads).is_empty());
        assert_eq!(manager.get_model_info(&model.name).await.unwrap().status, ModelStatus::NotDownloaded);
    }

    #[tokio::test]
    async fn delete_refuses_while_a_download_is_active() {
        let dir = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        lock(&manager.active_downloads).insert(MODEL.to_string(), cancel);
        let error = manager.delete_model(MODEL).await.unwrap_err();
        assert!(error.to_string().contains("still downloading"));
        assert!(lock(&manager.active_downloads).contains_key(MODEL));
        assert!(manager.get_model_info(MODEL).await.is_some());
    }

    #[tokio::test]
    async fn shared_model_discovery_prefers_owned_and_protects_shared_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let owned = dir.path().join("owned");
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let model_def = get_model_by_name("gemma3:1b").unwrap();
        let shared_model = shared.join(&model_def.gguf_file);
        let expected_size = model_def.size_bytes;
        std::fs::File::create(&shared_model)
            .unwrap()
            .set_len(expected_size)
            .unwrap();
        let manager = ModelManager::new(owned.clone(), Some(shared));
        manager.init().await.unwrap();

        let info = manager.get_model_info(&model_def.name).await.unwrap();
        assert_eq!(info.path, shared_model);
        assert_eq!(info.status, ModelStatus::Available);
        assert!(manager.is_model_ready(&model_def.name, true).await);
        assert!(manager
            .delete_model(&model_def.name)
            .await
            .unwrap_err()
            .to_string()
            .contains("read-only"));
        assert_eq!(manager.get_models_directory(), owned);

        let owned_model = owned.join(&model_def.gguf_file);
        std::fs::write(&owned_model, b"incomplete branch model").unwrap();
        manager.scan_models().await.unwrap();
        let info = manager.get_model_info(&model_def.name).await.unwrap();
        assert_eq!(info.path, owned_model);
        assert!(matches!(info.status, ModelStatus::Corrupted { .. }));
        manager.delete_model(&model_def.name).await.unwrap();
        assert!(!owned_model.exists());
        let info = manager.get_model_info(&model_def.name).await.unwrap();
        assert_eq!(info.path, shared_model);
        assert_eq!(info.status, ModelStatus::Available);
        assert_eq!(
            std::fs::metadata(&shared_model).unwrap().len(),
            expected_size
        );
    }

    #[tokio::test]
    async fn a_failed_download_exposes_its_partial_file() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert_ne!(socket.read(&mut request).await.unwrap(), 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc")
                .await
                .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        assert!(!manager.get_model_info(MODEL).await.unwrap().has_partial_download);
        let mut model = get_model_by_name(MODEL).unwrap();
        model.download_url = format!("http://{endpoint}/model");
        assert!(manager.download_model_from_definition(&model, None).await.is_err());
        server.await.unwrap();

        assert_eq!(std::fs::read(partial(&dir.path().join(&model.gguf_file))).unwrap(), b"abc");
        let wire = serde_json::to_value(manager.get_model_info(MODEL).await.unwrap()).unwrap();
        assert_eq!(wire["status"]["type"], "error");
        assert_eq!(wire["has_partial_download"], true);
    }

    #[tokio::test]
    async fn deleting_a_partial_download_removes_the_file_and_the_indicator() {
        let dir = tempfile::tempdir().unwrap();
        let part = partial(&dir.path().join(get_model_by_name(MODEL).unwrap().gguf_file));
        std::fs::write(&part, b"abc").unwrap();
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        assert!(manager.get_model_info(MODEL).await.unwrap().has_partial_download);

        manager.delete_model(MODEL).await.unwrap();
        assert!(!part.exists());
        let info = manager.get_model_info(MODEL).await.unwrap();
        assert_eq!(info.status, ModelStatus::NotDownloaded);
        assert!(!info.has_partial_download);
    }

    #[tokio::test]
    async fn deleting_a_partial_download_keeps_the_shared_model() {
        let dir = tempfile::tempdir().unwrap();
        let (owned, shared) = (dir.path().join("owned"), dir.path().join("shared"));
        std::fs::create_dir_all(&owned).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        let model = get_model_by_name(MODEL).unwrap();
        let shared_model = shared.join(&model.gguf_file);
        create_sparse(&shared_model, model.official_size_bytes.unwrap());
        let part = partial(&owned.join(&model.gguf_file));
        std::fs::write(&part, b"abc").unwrap();
        let manager = ModelManager::new(owned, Some(shared));
        manager.init().await.unwrap();
        let info = manager.get_model_info(MODEL).await.unwrap();
        assert_eq!(info.status, ModelStatus::Available);
        assert!(info.has_partial_download);

        manager.delete_model(MODEL).await.unwrap();
        assert!(!part.exists() && shared_model.exists());
        let info = manager.get_model_info(MODEL).await.unwrap();
        assert_eq!(info.status, ModelStatus::Available);
        assert!(!info.has_partial_download);
        assert!(manager.delete_model(MODEL).await.is_err());
        assert!(shared_model.exists());
    }

    #[tokio::test]
    async fn models_are_listed_best_first() {
        let dir = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        let listed: Vec<String> = manager
            .list_models()
            .await
            .into_iter()
            .map(|model| model.name)
            .collect();
        assert_eq!(listed, vec!["qwen3.5:4b", "qwen3.5:2b", "gemma3:4b", "gemma3:1b"]);
        let registered: Vec<String> = get_available_models()
            .into_iter()
            .map(|model| model.name)
            .collect();
        assert_eq!(listed, registered);
    }
}
