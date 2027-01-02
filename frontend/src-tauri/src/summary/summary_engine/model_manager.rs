// Model manager for built-in AI models - handles downloads and lifecycle
// Follows the same pattern as whisper_engine/whisper_engine.rs for consistency

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::fs::{self, OpenOptions};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::RwLock;
use tokio::time::timeout;

use super::models::{get_available_models, get_model_by_name, ModelDef};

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
            downloaded_mb: downloaded as f64 / (1024.0 * 1024.0),
            total_mb: total as f64 / (1024.0 * 1024.0),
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
    /// True when the resolved file is outside Branch-owned model storage.
    #[serde(default)]
    pub is_shared: bool,

    /// Size in MB
    pub size_mb: u64,

    /// Context window size in tokens
    pub context_size: u32,

    /// Description
    pub description: String,

    /// GGUF filename on disk
    pub gguf_file: String,
}

// ============================================================================
// Model Manager
// ============================================================================

pub struct ModelManager {
    /// Directory where models are stored
    models_dir: PathBuf,
    shared_models_dir: Option<PathBuf>,

    /// Currently available models with their status
    available_models: RwLock<HashMap<String, ModelInfo>>,

    /// Active downloads (model names)
    active_downloads: RwLock<HashSet<String>>,

    /// Cancellation flag for current download
    cancel_download_flag: RwLock<Option<String>>,
}

impl ModelManager {
    pub fn new(models_dir: PathBuf, shared_models_dir: Option<PathBuf>) -> Self {
        Self {
            models_dir,
            shared_models_dir,
            available_models: Default::default(),
            active_downloads: Default::default(),
            cancel_download_flag: Default::default(),
        }
    }

    pub async fn init(&self) -> Result<()> {
        if !self.models_dir.exists() {
            fs::create_dir_all(&self.models_dir).await?;
        }
        self.scan_models().await
    }

    pub async fn scan_models(&self) -> Result<()> {
        let mut models_map = HashMap::new();
        for model_def in get_available_models() {
            let model_path = crate::model_storage::resolve_model_for_read(
                &self.models_dir,
                self.shared_models_dir.as_deref(),
                &model_def.gguf_file,
            )
            .map_err(anyhow::Error::msg)?;

            if self.active_downloads.read().await.contains(&model_def.name) {
                if let Some(info) = self.available_models.read().await.get(&model_def.name).cloned() {
                    models_map.insert(model_def.name.clone(), info);
                    continue;
                }
            }

            let status = if model_path.exists() {
                match fs::metadata(&model_path).await {
                    Ok(metadata) => {
                        let file_size_mb = metadata.len() / (1024 * 1024);
                        let expected_min = (model_def.size_mb as f64 * 0.9) as u64;
                        let expected_max = (model_def.size_mb as f64 * 1.1) as u64;
                        if file_size_mb >= expected_min && file_size_mb <= expected_max {
                            ModelStatus::Available
                        } else {
                            ModelStatus::Corrupted { file_size: file_size_mb, expected_min_size: expected_min }
                        }
                    }
                    Err(e) => ModelStatus::Error { message: format!("Failed to read metadata: {}", e) },
                }
            } else {
                ModelStatus::NotDownloaded
            };

            models_map.insert(
                model_def.name.clone(),
                ModelInfo {
                    name: model_def.name,
                    display_name: model_def.display_name,
                    status,
                    is_shared: !model_path.starts_with(&self.models_dir),
                    path: model_path,
                    size_mb: model_def.size_mb,
                    context_size: model_def.context_size,
                    description: model_def.description,
                    gguf_file: model_def.gguf_file,
                },
            );
        }
        *self.available_models.write().await = models_map;
        Ok(())
    }

    pub async fn list_models(&self) -> Vec<ModelInfo> {
        self.available_models.read().await.values().cloned().collect()
    }

    pub async fn get_model_info(&self, model_name: &str) -> Option<ModelInfo> {
        self.available_models.read().await.get(model_name).cloned()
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
        if !self.active_downloads.write().await.insert(model_name.to_string()) {
            return Err(anyhow!("Download already in progress"));
        }
        *self.cancel_download_flag.write().await = None;
        if let Some(info) = self.available_models.write().await.get_mut(model_name) {
            info.status = ModelStatus::Downloading { progress: 0 };
        }
        let result = self.download_model_file(model_def, progress_callback).await;
        self.finish_download(model_name, result).await
    }

    async fn download_model_file(
        &self,
        model_def: &ModelDef,
        progress_callback: Option<Box<dyn Fn(DownloadProgress) + Send>>,
    ) -> Result<()> {
        let model_name = model_def.name.as_str();
        let file_path = self.models_dir.join(&model_def.gguf_file);

        if let Ok(metadata) = fs::metadata(&file_path).await {
            let file_size_mb = metadata.len() / (1024 * 1024);
            let expected_min = (model_def.size_mb as f64 * 0.9) as u64;
            let expected_max = (model_def.size_mb as f64 * 1.1) as u64;
            if file_size_mb >= expected_min && file_size_mb <= expected_max {
                if let Some(info) = self.available_models.write().await.get_mut(model_name) {
                    info.status = ModelStatus::Available;
                }
                if let Some(ref callback) = progress_callback {
                    callback(DownloadProgress::new(metadata.len(), metadata.len(), 0.0));
                }
                return Ok(());
            } else if file_size_mb > expected_max {
                let _ = fs::remove_file(&file_path).await;
            }
        }

        if !self.models_dir.exists() {
            fs::create_dir_all(&self.models_dir).await?;
        }
        let existing_size = fs::metadata(&file_path).await.map(|m| m.len()).unwrap_or(0);
        let mut request = model_download_request(&model_def.download_url)?;
        if existing_size > 0 {
            request = request.header("Range", format!("bytes={}-", existing_size));
        }

        let response = request
            .send()
            .await
            .map_err(|e| anyhow!("Failed to start download: {}", e))?;

        let (total_size, resuming) = if response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            (existing_size + response.content_length().unwrap_or(0), true)
        } else if response.status().is_success() {
            (response.content_length().unwrap_or(0), false)
        } else {
            return Err(anyhow!("Download failed with status: {}", response.status()));
        };

        let file = if resuming {
            OpenOptions::new().write(true).append(true).open(&file_path).await
                .map_err(|e| anyhow!("Failed to open file for append: {}", e))?
        } else {
            fs::File::create(&file_path).await.map_err(|e| anyhow!("Failed to create file: {}", e))?
        };
        let mut writer = BufWriter::with_capacity(8 * 1024 * 1024, file);
        let mut downloaded = if resuming { existing_size } else { 0 };
        if let Some(ref callback) = progress_callback {
            callback(DownloadProgress::new(downloaded, total_size, 0.0));
        }

        let mut last_progress_percent = if total_size > 0 { ((downloaded as f64 / total_size as f64) * 100.0) as u8 } else { 0 };
        let mut last_report_time = std::time::Instant::now();
        let mut bytes_since_last_report: u64 = 0;
        let download_start_time = std::time::Instant::now();
        let start_downloaded = downloaded;

        use futures_util::StreamExt;
        let mut stream = response.bytes_stream();
        loop {
            if self.cancel_download_flag.read().await.as_deref() == Some(model_name) {
                let _ = writer.flush().await;
                return Err(anyhow!("CANCELLED: Download cancelled by user"));
            }
            let next_result = timeout(Duration::from_secs(30), stream.next()).await;
            if self.cancel_download_flag.read().await.as_deref() == Some(model_name) {
                let _ = writer.flush().await;
                return Err(anyhow!("CANCELLED: Download cancelled by user"));
            }
            let chunk = match next_result {
                Err(_) => {
                    let _ = writer.flush().await;
                    return Err(anyhow!("Download timeout - No data received for 30 seconds"));
                }
                Ok(None) => break,
                Ok(Some(Ok(c))) => c,
                Ok(Some(Err(e))) => {
                    let _ = writer.flush().await;
                    let label = if e.is_timeout() {
                        "Connection timeout - Check your internet"
                    } else if e.is_connect() {
                        "Connection failed - Check your internet"
                    } else if e.is_body() {
                        "Stream interrupted - Network unstable"
                    } else {
                        "Download error"
                    };
                    return Err(anyhow!("{}: {}", label, e));
                }
            };
            writer.write_all(&chunk).await.map_err(|error| anyhow!("Error writing to file: {}", error))?;
            downloaded += chunk.len() as u64;
            bytes_since_last_report += chunk.len() as u64;

            let progress_percent = if total_size > 0 { ((downloaded as f64 / total_size as f64) * 100.0).min(100.0) as u8 } else { 0 };
            let elapsed = last_report_time.elapsed();
            let is_complete = downloaded >= total_size;
            if progress_percent > last_progress_percent || is_complete || elapsed.as_millis() >= 500 {
                let speed_mbps = if elapsed.as_secs_f64() > 0.0 {
                    (bytes_since_last_report as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64()
                } else {
                    let total_elapsed = download_start_time.elapsed().as_secs_f64();
                    if total_elapsed > 0.0 { ((downloaded - start_downloaded) as f64 / (1024.0 * 1024.0)) / total_elapsed } else { 0.0 }
                };
                if let Some(info) = self.available_models.write().await.get_mut(model_name) {
                    info.status = ModelStatus::Downloading { progress: if is_complete { 100 } else { progress_percent } };
                }
                if let Some(ref callback) = progress_callback {
                    callback(DownloadProgress::new(downloaded, total_size, speed_mbps));
                }
                last_progress_percent = progress_percent;
                last_report_time = std::time::Instant::now();
                bytes_since_last_report = 0;
            }
        }

        writer.flush().await.map_err(|error| anyhow!("Error writing to file: {}", error))?;
        drop(writer);
        if let Some(info) = self.available_models.write().await.get_mut(model_name) {
            info.status = ModelStatus::Downloading { progress: 100 };
        }
        if let Some(ref callback) = progress_callback {
            callback(DownloadProgress::new(total_size, total_size, 0.0));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;

        if let Err(e) = self.validate_gguf_file(&file_path).await {
            let _ = fs::remove_file(&file_path).await;
            return Err(anyhow!("File validation failed: {}", e));
        }
        if let Some(info) = self.available_models.write().await.get_mut(model_name) {
            info.status = ModelStatus::Available;
            info.path = file_path;
            info.is_shared = false;
        }
        Ok(())
    }

    async fn finish_download(&self, model_name: &str, result: Result<()>) -> Result<()> {
        let result = if result.is_err() && self.cancel_download_flag.read().await.as_deref() == Some(model_name) {
            Err(anyhow!("CANCELLED: Download cancelled by user"))
        } else {
            result
        };
        if let Err(error) = &result {
            let owned_path = get_model_by_name(model_name)
                .map(|def| self.models_dir.join(def.gguf_file))
                .filter(|path| path.exists());
            if let Some(model) = self.available_models.write().await.get_mut(model_name) {
                if let Some(path) = owned_path {
                    model.path = path;
                    model.is_shared = false;
                }
                model.status = if error.to_string().starts_with("CANCELLED:") {
                    ModelStatus::NotDownloaded
                } else {
                    ModelStatus::Error { message: error.to_string() }
                };
            }
        }
        self.active_downloads.write().await.remove(model_name);
        result
    }

    async fn validate_gguf_file(&self, path: &PathBuf) -> Result<()> {
        use tokio::io::AsyncReadExt;
        let mut file = fs::File::open(path).await?;
        let mut magic = [0u8; 4];
        file.read_exact(&mut magic).await?;
        if matches!(&magic, b"GGUF" | b"ggjt" | b"ggla" | b"ggml") {
            Ok(())
        } else {
            Err(anyhow!("Invalid model file: magic number {:?} doesn't match GGUF/GGML", magic))
        }
    }

    pub async fn cancel_download(&self, model_name: &str) -> Result<()> {
        *self.cancel_download_flag.write().await = Some(model_name.to_string());
        Ok(())
    }

    pub async fn delete_model(&self, model_name: &str) -> Result<()> {
        let model_def = get_model_by_name(model_name).ok_or_else(|| anyhow!("Unknown model: {}", model_name))?;
        if let Some(info) = self.get_model_info(model_name).await {
            if !info.path.starts_with(&self.models_dir) {
                return Err(anyhow!("Shared models are read-only and cannot be deleted"));
            }
        }
        let file_path = self.models_dir.join(&model_def.gguf_file);
        if file_path.exists() {
            fs::remove_file(&file_path).await?;
        }
        if let Some(info) = self.available_models.write().await.get_mut(model_name) {
            info.status = ModelStatus::NotDownloaded;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn get_models_directory(&self) -> PathBuf {
        self.models_dir.clone()
    }
}

// The overall deadline also bounds a slow stream that never hits the idle timeout.
fn model_download_request(url: &str) -> Result<reqwest::RequestBuilder> {
    let client = reqwest::Client::builder()
        .tcp_nodelay(true)
        .pool_max_idle_per_host(1)
        .connect_timeout(Duration::from_secs(30))
        .build()?;
    Ok(client.get(url).timeout(Duration::from_secs(3600)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumed_download_keeps_the_total_deadline() {
        let request = model_download_request("https://example.invalid/model")
            .unwrap()
            .header("Range", "bytes=4096-")
            .build()
            .unwrap();
        assert_eq!(request.timeout().copied(), Some(Duration::from_secs(3600)));
    }

    #[tokio::test]
    async fn failed_write_or_flush_leaves_a_pollable_error_without_an_event() {
        let dir = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        let name = "gemma3:1b";
        let file_path = dir.path().join("read-only-output");
        std::fs::write(&file_path, b"").unwrap();
        for fail_on_flush in [false, true] {
            manager.active_downloads.write().await.insert(name.to_string());
            manager.available_models.write().await.get_mut(name).unwrap().status =
                ModelStatus::Downloading { progress: 99 };
            let file = fs::File::open(&file_path).await.unwrap();
            let mut writer = BufWriter::with_capacity(if fail_on_flush { 8 } else { 1 }, file);
            // Tokio queues the first file write. The next write or flush reports its error.
            writer.write_all(b"GGUF").await.unwrap();
            let result = if fail_on_flush {
                writer.flush().await
            } else {
                writer.write_all(b"GGUF").await
            };
            assert!(result.is_err());
            assert!(manager.finish_download(name, result.map_err(Into::into)).await.is_err());
            assert!(!manager.active_downloads.read().await.contains(name));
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
            let error = manager.download_model_from_definition(&model, None).await.unwrap_err();
            assert!(error.to_string().contains("Failed to start download"));
            assert!(!manager.active_downloads.read().await.contains(&model.name));
            let wire = serde_json::to_value(manager.list_models().await).unwrap();
            let entry = wire.as_array().unwrap().iter().find(|entry| entry["name"] == model.name).unwrap();
            assert_eq!(entry["status"]["type"], "error");
            assert!(entry["status"]["Error"].as_str().unwrap().contains("Failed to start download"));
        }
    }

    #[tokio::test]
    async fn cancellation_during_a_pending_chunk_remains_cancelled() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            socket.read(&mut request).await.unwrap();
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n").await.unwrap();
            released.await.unwrap();
            socket.write_all(b"latechunk").await.unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(dir.path().to_path_buf(), None);
        manager.init().await.unwrap();
        let mut model = get_model_by_name("gemma3:1b").unwrap();
        model.download_url = format!("http://{endpoint}/model");
        let (started, ready) = tokio::sync::oneshot::channel();
        let started = std::sync::Mutex::new(Some(started));
        let progress = Box::new(move |_: DownloadProgress| {
            if let Some(started) = started.lock().unwrap().take() { let _ = started.send(()); }
        });
        let download = manager.download_model_from_definition(&model, Some(progress));
        let cancel = async {
            ready.await.unwrap();
            manager.cancel_download(&model.name).await.unwrap();
            // A real chunk arrives after cancellation was requested.
            release.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(download, cancel);
        server.await.unwrap();
        assert!(result.unwrap_err().to_string().starts_with("CANCELLED:"));
        assert!(!manager.active_downloads.read().await.contains(&model.name));
        assert_eq!(manager.get_model_info(&model.name).await.unwrap().status, ModelStatus::NotDownloaded);
    }

    #[tokio::test]
    async fn shared_model_discovery_prefers_owned_and_protects_shared_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let owned = dir.path().join("owned");
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let model_def = get_model_by_name("gemma3:1b").unwrap();
        let shared_model = shared.join(&model_def.gguf_file);
        let expected_size = model_def.size_mb * 1024 * 1024;
        std::fs::File::create(&shared_model)
            .unwrap()
            .set_len(expected_size)
            .unwrap();
        let manager = ModelManager::new(owned.clone(), Some(shared));
        manager.init().await.unwrap();

        let info = manager.get_model_info(&model_def.name).await.unwrap();
        assert_eq!(info.path, shared_model);
        assert!(info.is_shared);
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
        assert!(!info.is_shared);
        assert!(matches!(info.status, ModelStatus::Corrupted { .. }));
        manager.delete_model(&model_def.name).await.unwrap();
        assert!(!owned_model.exists());
        assert_eq!(
            std::fs::metadata(&shared_model).unwrap().len(),
            expected_size
        );
    }

    #[tokio::test]
    async fn interrupted_retry_of_damaged_official_model_switches_to_branch_storage() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            socket.read(&mut request).await.unwrap();
            // Send an incomplete chunked body so reqwest reports a stream error
            // after writing partial data to the Branch file.
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\npartial\r\n")
                .await
                .unwrap();
            drop(socket);
        });
        let dir = tempfile::tempdir().unwrap();
        let owned = dir.path().join("owned");
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let mut model_def = get_model_by_name("gemma3:1b").unwrap();
        model_def.download_url = format!("http://{endpoint}/model");
        let shared_model = shared.join(&model_def.gguf_file);
        std::fs::write(&shared_model, b"bad").unwrap();

        let manager = ModelManager::new(owned.clone(), Some(shared));
        manager.init().await.unwrap();
        let info = manager.get_model_info(&model_def.name).await.unwrap();
        assert!(info.is_shared);
        assert!(matches!(info.status, ModelStatus::Corrupted { .. }));

        let result = manager.download_model_from_definition(&model_def, None).await;
        server.await.unwrap();
        assert!(result.is_err());

        let owned_model = owned.join(&model_def.gguf_file);
        assert_eq!(std::fs::read(&owned_model).unwrap(), b"partial");
        let info = manager.get_model_info(&model_def.name).await.unwrap();
        assert!(!info.is_shared);
        assert_eq!(info.path, owned_model);
        assert!(matches!(info.status, ModelStatus::Error { .. }));

        manager.delete_model(&model_def.name).await.unwrap();
        assert!(!owned_model.exists());
        assert_eq!(std::fs::read(&shared_model).unwrap(), b"bad");
    }
}
