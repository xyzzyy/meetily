// Model manager for built-in AI models - handles downloads and lifecycle

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use super::models::{get_available_models, get_model_by_name, ModelDef};
use crate::http::{fetch_verified_artifact, partial, Artifact};

const MIB: f64 = 1024.0 * 1024.0;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);
/// Also bounds a slow stream that never stalls.
const DOWNLOAD_DEADLINE: Duration = Duration::from_secs(3600);

/// Detailed download progress info (MB-based with speed)
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub downloaded_mb: f64,
    pub total_mb: f64,
    /// Download speed in MB/s
    pub speed_mbps: f64,
    /// Percentage complete (0-100)
    pub percent: u8,
}

impl DownloadProgress {
    fn new(downloaded: u64, total: u64, speed_mbps: f64) -> Self {
        Self {
            downloaded_mb: downloaded as f64 / MIB,
            total_mb: total as f64 / MIB,
            speed_mbps,
            percent: (downloaded * 100).checked_div(total).unwrap_or(0).min(100) as u8,
        }
    }
}

pub type ProgressCallback = Box<dyn Fn(DownloadProgress) + Send>;

/// Model status in the system
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelStatus {
    NotDownloaded,

    /// Progress is a percentage (0-100)
    Downloading { progress: u8 },

    /// Model is downloaded and ready to use
    Available,

    /// Model file is incomplete or damaged (sizes in MB)
    Corrupted { file_size: u64, expected_min_size: u64 },

    Error { #[serde(rename = "Error")] message: String },
}

/// Model information for UI display
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    /// Model name (e.g., "gemma3:1b")
    pub name: String,
    pub display_name: String,
    pub status: ModelStatus,
    /// File that is read, or the download destination if there is none
    pub path: PathBuf,
    pub size_mb: u64,
    /// Context window size in tokens
    pub context_size: u32,
    pub description: String,
    pub gguf_file: String,
    /// Deletion would remove only an unfinished download, not a model file
    pub has_partial_download: bool,
}

pub struct ModelManager {
    models_dir: PathBuf,
    /// Used only for model reads
    shared_models_dir: Option<PathBuf>,
    models: Arc<Mutex<HashMap<String, ModelInfo>>>,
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
        log::info!(
            "Built-in AI ModelManager using directory: {}",
            models_dir.display()
        );
        Self {
            models_dir,
            shared_models_dir,
            models: Arc::new(Mutex::new(HashMap::new())),
            active_downloads: Mutex::new(HashMap::new()),
        }
    }

    /// Read the state of every model from disk. Running downloads keep their status.
    pub fn scan_models(&self) -> Result<()> {
        for model in get_available_models() {
            self.refresh_model(&model)?;
        }
        Ok(())
    }

    fn refresh_model(&self, model: &ModelDef) -> Result<()> {
        let path = crate::model_storage::resolve_model_for_read(
            &self.models_dir,
            self.shared_models_dir.as_deref(),
            &model.gguf_file,
        )
        .map_err(anyhow::Error::msg)?;
        let status = match std::fs::metadata(&path) {
            Ok(metadata) if model.is_complete_size(metadata.len()) => ModelStatus::Available,
            Ok(metadata) => {
                log::warn!(
                    "Model '{}' is incomplete or damaged: {} bytes, expected {}",
                    model.name,
                    metadata.len(),
                    model.size_bytes
                );
                ModelStatus::Corrupted {
                    file_size: metadata.len() / (1024 * 1024),
                    expected_min_size: model.size_mb(),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ModelStatus::NotDownloaded,
            Err(e) => {
                log::error!("Model '{}': Failed to read metadata: {}", model.name, e);
                ModelStatus::Error { message: format!("Failed to read metadata: {}", e) }
            }
        };

        let owned_path = self.models_dir.join(&model.gguf_file);
        let has_partial_download = partial(&owned_path).exists() && !owned_path.exists();

        // Lock order: active_downloads, then models.
        let active = lock(&self.active_downloads);
        let mut models = lock(&self.models);
        if active.contains_key(&model.name) && models.contains_key(&model.name) {
            return Ok(());
        }
        models.insert(
            model.name.clone(),
            ModelInfo {
                name: model.name.clone(),
                display_name: model.display_name.clone(),
                status,
                path,
                size_mb: model.size_mb(),
                context_size: model.context_size,
                description: model.description.clone(),
                gguf_file: model.gguf_file.clone(),
                has_partial_download,
            },
        );
        Ok(())
    }

    /// Get all models in registry order
    pub fn list_models(&self) -> Vec<ModelInfo> {
        let models = lock(&self.models);
        get_available_models()
            .iter()
            .filter_map(|model| models.get(&model.name).cloned())
            .collect()
    }

    pub fn get_model_info(&self, model_name: &str) -> Option<ModelInfo> {
        lock(&self.models).get(model_name).cloned()
    }

    /// Check if a model is ready to use
    /// If refresh=true, scans filesystem before checking (slower but accurate)
    pub fn is_model_ready(&self, model_name: &str, refresh: bool) -> bool {
        if refresh {
            if let Err(e) = self.scan_models() {
                log::error!("Failed to scan models: {}", e);
                return false;
            }
        }
        self.get_model_info(model_name)
            .is_some_and(|info| info.status == ModelStatus::Available)
    }

    pub async fn download_model(
        &self,
        model_name: &str,
        progress_callback: Option<ProgressCallback>,
    ) -> Result<()> {
        let model = get_model_by_name(model_name)
            .ok_or_else(|| anyhow!("Unknown model: {}", model_name))?;
        self.download_model_from_definition(&model, progress_callback).await
    }

    async fn download_model_from_definition(
        &self,
        model: &ModelDef,
        progress_callback: Option<ProgressCallback>,
    ) -> Result<()> {
        log::info!("Starting download for model: {}", model.name);
        let cancel = Arc::new(AtomicBool::new(false));
        {
            // Only the request that acquires the active entry may clean it up.
            let mut active = lock(&self.active_downloads);
            if active.contains_key(&model.name) {
                return Err(anyhow!("Download already in progress"));
            }
            active.insert(model.name.clone(), cancel.clone());
        }
        set_status(&self.models, &model.name, ModelStatus::Downloading { progress: 0 });

        let result = self.download_model_file(model, &cancel, progress_callback).await;
        self.finish_download(model, &cancel, result)
    }

    async fn download_model_file(
        &self,
        model: &ModelDef,
        cancel: &AtomicBool,
        progress_callback: Option<ProgressCallback>,
    ) -> Result<()> {
        let file_path = self.models_dir.join(&model.gguf_file);
        if let Ok(metadata) = tokio::fs::metadata(&file_path).await {
            if model.is_complete_size(metadata.len()) {
                log::info!("Model '{}' already exists, skipping download", model.name);
                return Ok(());
            }
            // Earlier versions wrote partial downloads to the final name. Resume from
            // them. A file that is not a prefix of the model fails the digest check.
            tokio::fs::rename(&file_path, partial(&file_path))
                .await
                .context("Failed to resume the incomplete model file")?;
        }

        let models = self.models.clone();
        let model_name = model.name.clone();
        let total = model.size_bytes;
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
            &model.download_url,
            &file_path,
            &Artifact {
                name: "The summary model",
                size: model.size_bytes,
                sha256: model.sha256,
            },
            cancel,
            Some(DOWNLOAD_DEADLINE),
            on_progress,
        )
        .await
        .map_err(anyhow::Error::msg)
    }

    // Every worker exit must leave a status that polling can read, even without an event.
    fn finish_download(
        &self,
        model: &ModelDef,
        cancel: &AtomicBool,
        result: Result<()>,
    ) -> Result<()> {
        lock(&self.active_downloads).remove(&model.name);
        // A cancelled or failed download can leave a partial file that the user may delete.
        let refreshed = self.refresh_model(model);
        match result {
            Ok(()) => {
                log::info!("Download completed for model: {}", model.name);
                refreshed
            }
            Err(_) if cancel.load(Ordering::SeqCst) => {
                log::info!("Download cancelled for model: {}", model.name);
                if let Err(e) = refreshed {
                    log::error!("Failed to refresh model {}: {}", model.name, e);
                    set_status(&self.models, &model.name, ModelStatus::NotDownloaded);
                }
                // The frontend uses this prefix to tell a cancellation from an error.
                Err(anyhow!("CANCELLED: Download cancelled by user"))
            }
            Err(error) => {
                log::error!("Download failed for model {}: {}", model.name, error);
                set_status(
                    &self.models,
                    &model.name,
                    ModelStatus::Error { message: error.to_string() },
                );
                Err(error)
            }
        }
    }

    /// Ask a running download to stop. Its worker sets the final status and reports the result.
    pub fn cancel_download(&self, model_name: &str) {
        log::info!("Cancelling download for model: {}", model_name);
        if let Some(cancel) = lock(&self.active_downloads).get(model_name) {
            cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Delete the owned model file and its partial download. Shared files are never removed.
    pub async fn delete_model(&self, model_name: &str) -> Result<()> {
        log::info!("Deleting model: {}", model_name);

        let model = get_model_by_name(model_name)
            .ok_or_else(|| anyhow!("Unknown model: {}", model_name))?;
        if lock(&self.active_downloads).contains_key(model_name) {
            return Err(anyhow!("The model is still downloading. Cancel the download first."));
        }
        let file_path = self.models_dir.join(&model.gguf_file);
        let part_path = partial(&file_path);
        // An owned partial download can exist next to a shared model.
        if !part_path.exists()
            && self
                .get_model_info(model_name)
                .is_some_and(|info| !info.path.starts_with(&self.models_dir))
        {
            return Err(anyhow!("Shared models are read-only and cannot be deleted"));
        }

        remove_if_present(&part_path).await?;
        remove_if_present(&file_path).await?;

        // The official app may still have a shared copy.
        self.refresh_model(&model)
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

    fn manager(dir: &Path) -> ModelManager {
        let manager = ModelManager::new(dir.to_path_buf(), None);
        manager.scan_models().unwrap();
        manager
    }

    fn create_sparse(path: &Path, size: u64) {
        std::fs::File::create(path).unwrap().set_len(size).unwrap();
    }

    #[test]
    fn models_are_listed_in_registry_order() {
        let dir = tempfile::tempdir().unwrap();
        let listed: Vec<String> =
            manager(dir.path()).list_models().into_iter().map(|model| model.name).collect();
        let registered: Vec<String> =
            get_available_models().into_iter().map(|model| model.name).collect();
        assert_eq!(listed, registered);
    }

    #[test]
    fn an_almost_complete_file_is_not_available() {
        let dir = tempfile::tempdir().unwrap();
        let model = get_model_by_name(MODEL).unwrap();
        let path = dir.path().join(&model.gguf_file);
        create_sparse(&path, model.size_bytes / 100 * 95);
        let manager = manager(dir.path());
        assert!(!manager.is_model_ready(MODEL, true));
        assert!(matches!(
            manager.get_model_info(MODEL).unwrap().status,
            ModelStatus::Corrupted { .. }
        ));
        create_sparse(&path, model.size_bytes);
        assert!(manager.is_model_ready(MODEL, true));
    }

    #[tokio::test]
    async fn failed_request_is_serializable_and_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(dir.path());
        let mut model = get_model_by_name(MODEL).unwrap();
        model.download_url = "://invalid".to_string();
        for _ in 0..2 {
            assert!(manager.download_model_from_definition(&model, None).await.is_err());
            assert!(lock(&manager.active_downloads).is_empty());
            let wire = serde_json::to_value(manager.get_model_info(MODEL).unwrap()).unwrap();
            assert_eq!(wire["status"]["type"], "error");
            assert!(!wire["status"]["Error"].as_str().unwrap().is_empty());
            serde_json::from_value::<ModelStatus>(wire["status"].clone()).unwrap();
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

        let manager = manager(dir.path());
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
        assert_eq!(manager.get_model_info(MODEL).unwrap().status, ModelStatus::Available);
    }

    #[tokio::test]
    async fn cancellation_during_a_pending_chunk_survives_other_requests() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let (started, ready) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert_ne!(socket.read(&mut request).await.unwrap(), 0);
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n").await.unwrap();
            started.send(()).unwrap();
            released.await.unwrap();
            // The client may close the connection first.
            let _ = socket.write_all(b"latechunk").await;
        });
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(dir.path());
        let mut model = get_model_by_name(MODEL).unwrap();
        model.download_url = format!("http://{endpoint}/model");
        let mut other = get_model_by_name("gemma3:4b").unwrap();
        other.download_url = "://invalid".to_string();
        let download = manager.download_model_from_definition(&model, None);
        let cancel = async {
            ready.await.unwrap();
            manager.cancel_download(MODEL);
            // Neither another download nor another cancel may undo the first cancel.
            assert!(manager.download_model_from_definition(&other, None).await.is_err());
            manager.cancel_download(&other.name);
            // A real chunk arrives after cancellation was requested.
            release.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(download, cancel);
        server.await.unwrap();
        assert!(result.unwrap_err().to_string().starts_with("CANCELLED:"));
        assert!(lock(&manager.active_downloads).is_empty());
        assert!(partial(&dir.path().join(&model.gguf_file)).exists());
        // The partial download is visible immediately and after a restart.
        for manager in [&manager, &self::manager(dir.path())] {
            let info = manager.get_model_info(MODEL).unwrap();
            assert_eq!(info.status, ModelStatus::NotDownloaded);
            assert!(info.has_partial_download);
        }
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
        let manager = manager(dir.path());
        assert!(!manager.get_model_info(MODEL).unwrap().has_partial_download);
        let mut model = get_model_by_name(MODEL).unwrap();
        model.download_url = format!("http://{endpoint}/model");
        assert!(manager.download_model_from_definition(&model, None).await.is_err());
        server.await.unwrap();

        assert_eq!(std::fs::read(partial(&dir.path().join(&model.gguf_file))).unwrap(), b"abc");
        let wire = serde_json::to_value(manager.get_model_info(MODEL).unwrap()).unwrap();
        assert_eq!(wire["status"]["type"], "error");
        assert_eq!(wire["has_partial_download"], true);
    }

    #[tokio::test]
    async fn deleting_a_partial_download_removes_the_file_and_the_indicator() {
        let dir = tempfile::tempdir().unwrap();
        let part = partial(&dir.path().join(get_model_by_name(MODEL).unwrap().gguf_file));
        std::fs::write(&part, b"abc").unwrap();
        let manager = manager(dir.path());
        assert!(manager.get_model_info(MODEL).unwrap().has_partial_download);

        manager.delete_model(MODEL).await.unwrap();
        assert!(!part.exists());
        let info = manager.get_model_info(MODEL).unwrap();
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
        manager.scan_models().unwrap();
        let info = manager.get_model_info(MODEL).unwrap();
        assert_eq!(info.status, ModelStatus::Available);
        assert!(info.has_partial_download);

        manager.delete_model(MODEL).await.unwrap();
        assert!(!part.exists() && shared_model.exists());
        let info = manager.get_model_info(MODEL).unwrap();
        assert_eq!(info.status, ModelStatus::Available);
        assert!(!info.has_partial_download);
        assert!(manager.delete_model(MODEL).await.is_err());
        assert!(shared_model.exists());
    }

    #[tokio::test]
    async fn shared_model_discovery_prefers_owned_and_protects_shared_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let owned = dir.path().join("owned");
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&owned).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        let model = get_model_by_name(MODEL).unwrap();
        let shared_model = shared.join(&model.gguf_file);
        create_sparse(&shared_model, model.official_size_bytes.unwrap());
        let manager = ModelManager::new(owned.clone(), Some(shared));
        manager.scan_models().unwrap();

        let info = manager.get_model_info(MODEL).unwrap();
        assert_eq!(info.path, shared_model);
        assert_eq!(info.status, ModelStatus::Available);
        assert!(manager
            .delete_model(MODEL)
            .await
            .unwrap_err()
            .to_string()
            .contains("read-only"));

        let owned_model = owned.join(&model.gguf_file);
        std::fs::write(&owned_model, b"incomplete branch model").unwrap();
        manager.scan_models().unwrap();
        let info = manager.get_model_info(MODEL).unwrap();
        assert_eq!(info.path, owned_model);
        assert!(matches!(info.status, ModelStatus::Corrupted { .. }));

        // Deleting the owned copy makes the shared one usable again.
        manager.delete_model(MODEL).await.unwrap();
        assert!(!owned_model.exists());
        let info = manager.get_model_info(MODEL).unwrap();
        assert_eq!(info.path, shared_model);
        assert_eq!(info.status, ModelStatus::Available);
    }
}
