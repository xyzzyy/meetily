use super::model::{
    artifact_url, decoder_relative_path, encoder_relative_path, model_spec, ArtifactSpec,
    DownloadProgress, ModelInfo, ModelStatus, ENCODER, MODELS, MODEL_DIR,
};
use super::sidecar::FunAsrSidecar;
use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};
use std::time::Instant;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

/// A download fails if no data arrives for this long (same as Parakeet).
const DOWNLOAD_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub type ProgressCallback = Arc<dyn Fn(DownloadProgress) + Send + Sync>;

struct ActiveDownload {
    token: CancellationToken,
    progress: Arc<AtomicU8>,
}

fn partial_path(path: &Path) -> PathBuf {
    path.with_extension("gguf.part")
}

pub struct FunAsrEngine {
    owned_models_root: PathBuf,
    official_models_root: Option<PathBuf>,
    download_base_url: Option<String>,
    current_model: RwLock<Option<String>>,
    sidecar: Mutex<Option<FunAsrSidecar>>,
    model_lifecycle_lock: Mutex<()>,
    cancellation_tokens: Mutex<HashMap<String, ActiveDownload>>,
    encoder_download_lock: Mutex<()>,
    decoder_download_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl FunAsrEngine {
    pub fn new(owned_models_root: PathBuf, official_models_root: Option<PathBuf>) -> Result<Self> {
        std::fs::create_dir_all(owned_models_root.join(MODEL_DIR).join("decoders"))?;
        Ok(Self {
            owned_models_root,
            official_models_root,
            download_base_url: None,
            current_model: RwLock::new(None),
            sidecar: Mutex::new(None),
            model_lifecycle_lock: Mutex::new(()),
            cancellation_tokens: Mutex::new(HashMap::new()),
            encoder_download_lock: Mutex::new(()),
            decoder_download_locks: Mutex::new(HashMap::new()),
        })
    }

    /// A separate inference session shares model files, not model state or a helper.
    pub(crate) fn new_session(&self) -> Result<Self> {
        Self::new(
            self.owned_models_root.clone(),
            self.official_models_root.clone(),
        )
    }

    pub async fn load_selected_model(&self, model_id: &str) -> Result<()> {
        self.load_model(model_id).await.map_err(|error| anyhow!(
            "Could not load selected FUN-ASR model '{model_id}': {error}. Download this model or select another model in Settings."
        ))
    }

    fn download_url(&self, artifact: ArtifactSpec) -> String {
        self.download_base_url
            .as_ref()
            .map(|base| format!("{}/{}", base.trim_end_matches('/'), artifact.filename))
            .unwrap_or_else(|| artifact_url(artifact))
    }

    pub fn owned_directory(&self) -> PathBuf {
        self.owned_models_root.join(MODEL_DIR)
    }

    fn resolve_for_read(&self, relative: &Path) -> PathBuf {
        let owned = self.owned_models_root.join(relative);
        if owned.is_file() {
            return owned;
        }
        if let Some(official) = &self.official_models_root {
            let candidate = official.join(relative);
            if candidate.is_file() {
                return candidate;
            }
        }
        owned
    }

    fn encoder_path(&self) -> PathBuf {
        self.resolve_for_read(&encoder_relative_path())
    }

    fn decoder_path(&self, model_id: &str) -> Result<PathBuf> {
        let spec =
            model_spec(model_id).ok_or_else(|| anyhow!("Unknown FUN-ASR model: {model_id}"))?;
        Ok(self.resolve_for_read(&decoder_relative_path(spec)))
    }

    /// A completed branch encoder can outlive its last decoder if deletion
    /// overlaps another download. Keep it reachable for cleanup, but never
    /// treat an official encoder or one needed by a decoder as an orphan.
    fn has_orphaned_encoder_files(&self) -> bool {
        self.owned_models_root
            .join(encoder_relative_path())
            .is_file()
            && !MODELS.iter().any(|spec| {
                self.resolve_for_read(&decoder_relative_path(spec))
                    .is_file()
                    || partial_path(&self.owned_models_root.join(decoder_relative_path(spec)))
                        .is_file()
            })
    }

    pub async fn discover_models(&self) -> Vec<ModelInfo> {
        let encoder_ready = validate_artifact(&self.encoder_path(), ENCODER, false)
            .await
            .is_ok();
        let active: HashMap<String, u8> = self
            .cancellation_tokens
            .lock()
            .await
            .iter()
            .map(|(name, download)| (name.clone(), download.progress.load(Ordering::Relaxed)))
            .collect();
        let encoder_partial =
            partial_path(&self.owned_models_root.join(encoder_relative_path())).is_file();
        let has_orphaned_encoder = active.is_empty()
            && self.get_current_model().await.is_none()
            && self.has_orphaned_encoder_files();
        let mut models = Vec::with_capacity(MODELS.len());
        for spec in MODELS {
            let decoder_path = self.resolve_for_read(&decoder_relative_path(spec));
            let decoder_ready = validate_artifact(&decoder_path, spec.decoder, false)
                .await
                .is_ok();
            models.push(ModelInfo {
                name: spec.id.to_string(),
                display_name: spec.display_name.to_string(),
                path: decoder_path,
                encoder_available: encoder_ready,
                has_orphaned_encoder,
                has_partial_download: encoder_partial
                    || partial_path(&self.owned_models_root.join(decoder_relative_path(spec)))
                        .is_file(),
                size_mb: (ENCODER.size + spec.decoder.size) / 1_000_000,
                decoder_size_mb: spec.decoder.size / 1_000_000,
                encoder_size_mb: ENCODER.size / 1_000_000,
                description: spec.description.to_string(),
                recommended: spec.id == super::model::DEFAULT_FUNASR_MODEL,
                status: if let Some(progress) = active.get(spec.id) {
                    ModelStatus::Downloading {
                        progress: *progress,
                    }
                } else if encoder_ready && decoder_ready {
                    ModelStatus::Available
                } else {
                    ModelStatus::Missing
                },
            });
        }
        models
    }

    pub async fn validate_model(&self, model_id: &str) -> Result<(PathBuf, PathBuf)> {
        let spec =
            model_spec(model_id).ok_or_else(|| anyhow!("Unknown FUN-ASR model: {model_id}"))?;
        let encoder = self.encoder_path();
        let decoder = self.decoder_path(model_id)?;
        // Downloads verify the full SHA-256 before a file is installed. Loading
        // checks size and GGUF header only: re-hashing about 950 MB on every
        // recording start and Enhance run took seconds each time, and the
        // Whisper and Parakeet engines don't re-hash on load either.
        validate_artifact(&encoder, ENCODER, false)
            .await
            .context("FUN-ASR encoder validation failed")?;
        validate_artifact(&decoder, spec.decoder, false)
            .await
            .with_context(|| format!("FUN-ASR decoder validation failed for {model_id}"))?;
        Ok((encoder, decoder))
    }

    pub async fn load_model(&self, model_id: &str) -> Result<()> {
        let _lifecycle_guard = self.model_lifecycle_lock.lock().await;
        let already_selected = self.current_model.read().await.as_deref() == Some(model_id);
        if already_selected && self.sidecar.lock().await.is_some() {
            return Ok(());
        }

        let (encoder, decoder) = self.validate_model(model_id).await?;
        self.unload_model_inner().await;
        let sidecar = FunAsrSidecar::spawn(&encoder, &decoder).await?;
        *self.sidecar.lock().await = Some(sidecar);
        *self.current_model.write().await = Some(model_id.to_string());
        Ok(())
    }

    pub async fn unload_model(&self) -> bool {
        let _lifecycle_guard = self.model_lifecycle_lock.lock().await;
        self.unload_model_inner().await
    }

    async fn unload_model_inner(&self) -> bool {
        let mut sidecar = self.sidecar.lock().await;
        let had_model = sidecar.is_some();
        if let Some(process) = sidecar.as_mut() {
            process.shutdown().await;
        }
        *sidecar = None;
        *self.current_model.write().await = None;
        had_model
    }

    pub async fn is_model_loaded(&self) -> bool {
        self.sidecar.lock().await.is_some()
    }

    pub async fn get_current_model(&self) -> Option<String> {
        self.current_model.read().await.clone()
    }

    pub async fn transcribe(&self, audio: Vec<f32>, language: &str) -> Result<String> {
        let model_id = self
            .get_current_model()
            .await
            .ok_or_else(|| anyhow!("No FUN-ASR model is loaded"))?;

        let first_attempt = {
            let mut sidecar = self.sidecar.lock().await;
            let process = sidecar
                .as_mut()
                .ok_or_else(|| anyhow!("FUN-ASR helper is not running"))?;
            process.transcribe(language, &audio).await
        };
        let first_error = match first_attempt {
            Ok(text) => return Ok(text),
            Err(error) => error,
        };
        if first_error.response_received {
            // The helper may have processed this request, so don't retry it.
            // If its reply stream is out of step, every later request would
            // misread leftover bytes, so restart the helper for the next one.
            if !first_error.stream_in_sync {
                log::warn!(
                    "FUN-ASR helper reply stream is out of step; restarting it: {first_error}"
                );
                self.unload_model().await;
                if let Err(error) = self.load_model(&model_id).await {
                    log::error!("Failed to restart the FUN-ASR helper: {error}");
                }
            }
            return Err(anyhow!(first_error));
        }
        log::warn!(
            "FUN-ASR helper ended before responding; restarting once before retry: {}",
            first_error
        );
        self.unload_model().await;
        self.load_model(&model_id).await?;
        let mut sidecar = self.sidecar.lock().await;
        sidecar
            .as_mut()
            .ok_or_else(|| anyhow!("FUN-ASR helper restart failed"))?
            .transcribe(language, &audio)
            .await
            .with_context(|| format!("FUN-ASR retry failed after: {first_error}"))
    }

    pub async fn download_model(
        &self,
        model_id: &str,
        progress: Option<ProgressCallback>,
    ) -> Result<()> {
        let spec =
            *model_spec(model_id).ok_or_else(|| anyhow!("Unknown FUN-ASR model: {model_id}"))?;
        let token = CancellationToken::new();
        let latest_progress = Arc::new(AtomicU8::new(0));
        let callback_progress = latest_progress.clone();
        let callback: ProgressCallback = Arc::new(move |update| {
            callback_progress.store(update.percent, Ordering::Relaxed);
            if let Some(callback) = &progress {
                callback(update);
            }
        });
        {
            let mut tokens = self.cancellation_tokens.lock().await;
            if tokens.contains_key(model_id) {
                return Err(anyhow!(
                    "A download for FUN-ASR model '{model_id}' is already in progress"
                ));
            }
            tokens.insert(
                model_id.to_string(),
                ActiveDownload {
                    token: token.clone(),
                    progress: latest_progress,
                },
            );
        }

        let decoder_lock = {
            let mut locks = self.decoder_download_locks.lock().await;
            locks
                .entry(model_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _decoder_guard = decoder_lock.lock().await;

        let encoder_owned = self.owned_models_root.join(encoder_relative_path());
        let decoder_owned = self.owned_models_root.join(decoder_relative_path(&spec));
        let encoder_missing = validate_artifact(&self.encoder_path(), ENCODER, false)
            .await
            .is_err();
        let decoder_missing = validate_artifact(&self.decoder_path(model_id)?, spec.decoder, false)
            .await
            .is_err();
        let total_bytes = if encoder_missing { ENCODER.size } else { 0 }
            + if decoder_missing {
                spec.decoder.size
            } else {
                0
            };
        let started = Instant::now();
        let downloaded = Arc::new(std::sync::atomic::AtomicU64::new(0));

        let result = async {
            if token.is_cancelled() {
                return Err(anyhow!("FUN-ASR model download cancelled"));
            }
            // Download encoder and decoder concurrently when both are missing.
            let enc_fut = async {
                if encoder_missing {
                    let _encoder_guard = self.encoder_download_lock.lock().await;
                    if token.is_cancelled() {
                        return Err(anyhow!("FUN-ASR model download cancelled"));
                    }
                    if validate_artifact(&self.encoder_path(), ENCODER, false)
                        .await
                        .is_err()
                    {
                        self.download_artifact(
                            model_id,
                            "encoder",
                            ENCODER,
                            &encoder_owned,
                            &token,
                            total_bytes,
                            downloaded.clone(),
                            started,
                            Some(callback.clone()),
                        )
                        .await?;
                    } else {
                        downloaded.fetch_add(ENCODER.size, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Ok::<(), anyhow::Error>(())
            };
            let dec_fut = async {
                if decoder_missing {
                    if token.is_cancelled() {
                        return Err(anyhow!("FUN-ASR model download cancelled"));
                    }
                    self.download_artifact(
                        model_id,
                        "decoder",
                        spec.decoder,
                        &decoder_owned,
                        &token,
                        total_bytes,
                        downloaded.clone(),
                        started,
                        Some(callback.clone()),
                    )
                    .await?;
                }
                Ok::<(), anyhow::Error>(())
            };
            tokio::try_join!(enc_fut, dec_fut)?;
            Ok(())
        }
        .await;

        self.cancellation_tokens.lock().await.remove(model_id);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_artifact(
        &self,
        model_id: &str,
        phase: &str,
        artifact: ArtifactSpec,
        destination: &Path,
        token: &CancellationToken,
        total_bytes: u64,
        downloaded_before: Arc<std::sync::atomic::AtomicU64>,
        started: Instant,
        progress: Option<ProgressCallback>,
    ) -> Result<()> {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).await?;
        }
        if destination.is_file() {
            // A download reaches this path only when the owned artifact failed
            // validation. Remove it before the final atomic rename so Windows
            // never has to replace an existing destination.
            fs::remove_file(destination).await?;
        }
        let part = partial_path(destination);
        let mut resume_at = fs::metadata(&part)
            .await
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        if resume_at > artifact.size {
            fs::remove_file(&part).await?;
            resume_at = 0;
        }
        if resume_at == artifact.size {
            match validate_artifact(&part, artifact, true).await {
                Ok(()) => {
                    fs::rename(&part, destination).await?;
                    return Ok(());
                }
                Err(_) => {
                    fs::remove_file(&part).await?;
                    resume_at = 0;
                }
            }
        }

        let client = crate::http::download_client();
        let mut request = client.get(self.download_url(artifact));
        if resume_at > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={resume_at}-"));
        }
        // A server can accept the connection without ever sending headers.
        // Bound that wait too, and let Cancel stop it before any body arrives.
        let response = tokio::select! {
            biased;
            _ = token.cancelled() => return Err(anyhow!("FUN-ASR model download cancelled")),
            response = tokio::time::timeout(DOWNLOAD_STALL_TIMEOUT, request.send()) => {
                response.map_err(|_| anyhow!(
                    "FUN-ASR model download stalled: no response headers for {} seconds",
                    DOWNLOAD_STALL_TIMEOUT.as_secs()
                ))??.error_for_status()?
            },
        };
        let resumed = response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        if resume_at > 0 && !resumed {
            resume_at = 0;
        }
        downloaded_before.fetch_add(resume_at, std::sync::atomic::Ordering::Relaxed);

        let raw_file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(resumed)
            .truncate(!resumed)
            .open(&part)
            .await?;
        let mut file = tokio::io::BufWriter::with_capacity(
            crate::http::DOWNLOAD_WRITE_BUFFER,
            raw_file,
        );
        // Hash inline on fresh downloads to skip re-reading ~1 GB from disk afterward.
        let mut inline_hasher = (!resumed).then(Sha256::new);
        let mut last_percent: u8 = u8::MAX;
        let mut last_report = Instant::now();
        let mut stream = response.bytes_stream();
        loop {
            let chunk = tokio::select! {
                _ = token.cancelled() => return Err(anyhow!("FUN-ASR model download cancelled")),
                next = tokio::time::timeout(DOWNLOAD_STALL_TIMEOUT, stream.next()) => match next {
                    Ok(Some(chunk)) => chunk?,
                    Ok(None) => break,
                    Err(_) => return Err(anyhow!(
                        "FUN-ASR model download stalled: no data for {} seconds",
                        DOWNLOAD_STALL_TIMEOUT.as_secs()
                    )),
                },
            };
            file.write_all(&chunk).await?;
            if let Some(hasher) = inline_hasher.as_mut() {
                hasher.update(&chunk);
            }
            let total = downloaded_before
                .fetch_add(chunk.len() as u64, std::sync::atomic::Ordering::Relaxed)
                + chunk.len() as u64;
            let pct = if total_bytes == 0 {
                100
            } else {
                ((total.min(total_bytes) * 100) / total_bytes) as u8
            };
            if let Some(callback) = &progress {
                if pct != last_percent
                    || last_report.elapsed() >= std::time::Duration::from_millis(250)
                    || total >= total_bytes
                {
                    last_percent = pct;
                    last_report = Instant::now();
                    let elapsed = started.elapsed().as_secs_f64().max(0.001);
                    callback(DownloadProgress {
                        model_name: model_id.to_string(),
                        phase: phase.to_string(),
                        downloaded_bytes: total.min(total_bytes),
                        total_bytes,
                        downloaded_mb: total.min(total_bytes) as f64 / 1_048_576.0,
                        total_mb: total_bytes as f64 / 1_048_576.0,
                        speed_mbps: total as f64 / 1_048_576.0 / elapsed,
                        percent: pct,
                    });
                }
            }
        }
        file.flush().await?;
        drop(file);
        if let Some(hasher) = inline_hasher {
            // Fast 4-byte header + size validation (skips re-reading ~1 GB from disk).
            validate_artifact(&part, artifact, false).await?;
            let digest = format!("{:x}", hasher.finalize());
            if digest != artifact.sha256 {
                return Err(anyhow!(
                    "Checksum mismatch for {}: got {digest}, expected {}",
                    artifact.filename,
                    artifact.sha256
                ));
            }
        } else {
            validate_artifact(&part, artifact, true).await?;
        }
        fs::rename(&part, destination).await?;
        Ok(())
    }

    pub async fn cancel_download(&self, model_id: &str) -> bool {
        if let Some(download) = self.cancellation_tokens.lock().await.get(model_id) {
            download.token.cancel();
            true
        } else {
            false
        }
    }

    pub async fn delete_model(&self, model_id: &str) -> Result<()> {
        let spec =
            model_spec(model_id).ok_or_else(|| anyhow!("Unknown FUN-ASR model: {model_id}"))?;
        if self.cancellation_tokens.lock().await.contains_key(model_id) {
            return Err(anyhow!(
                "Cancel the download and wait for it to stop before deleting its files."
            ));
        }
        let decoder_lock = {
            let mut locks = self.decoder_download_locks.lock().await;
            locks
                .entry(model_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _decoder_guard = decoder_lock.lock().await;
        if self.cancellation_tokens.lock().await.contains_key(model_id) {
            return Err(anyhow!(
                "Cancel the download and wait for it to stop before deleting its files."
            ));
        }
        // All deletion paths are branch-owned, including partial artifacts.
        let decoder = self.owned_models_root.join(decoder_relative_path(spec));
        let decoder_partial = partial_path(&decoder);
        let encoder = self.owned_models_root.join(encoder_relative_path());
        let encoder_partial = partial_path(&encoder);
        let encoder_only_cleanup =
            !decoder.is_file() && !decoder_partial.is_file() && !encoder_partial.is_file();
        if encoder_only_cleanup {
            // Recheck under both locks before removing an encoder-only orphan.
            // A new download must not register until cleanup has finished.
            if self.has_orphaned_encoder_files() {
                let _encoder_guard = self.encoder_download_lock.try_lock().map_err(|_| {
                    anyhow!("The shared encoder is in use. Try cleanup after the download stops.")
                })?;
                let downloads = self.cancellation_tokens.lock().await;
                let _lifecycle_guard = self.model_lifecycle_lock.try_lock().map_err(|_| {
                    anyhow!("The shared encoder is in use. Try cleanup after the model stops.")
                })?;
                if !downloads.is_empty()
                    || self.current_model.read().await.is_some()
                    || !self.has_orphaned_encoder_files()
                {
                    return Err(anyhow!("The shared encoder is in use. Try cleanup after the model or download stops."));
                }
                fs::remove_file(&encoder).await?;
                return Ok(());
            }

            let official_decoder = self
                .official_models_root
                .as_ref()
                .map(|root| root.join(decoder_relative_path(spec)));
            if official_decoder.as_ref().is_some_and(|path| path.is_file()) {
                return Err(anyhow!(
                    "{} is provided by the official Meetily installation and cannot be deleted from this app.",
                    spec.display_name
                ));
            }
            return Err(anyhow!(
                "{} is not installed in this app's model folder.",
                spec.display_name
            ));
        }
        if self.current_model.read().await.as_deref() == Some(model_id) {
            self.unload_model().await;
        }
        for file in [&decoder, &decoder_partial] {
            if file.is_file() {
                fs::remove_file(file).await?;
            }
        }
        // A different model can be downloading the shared encoder. Leave it
        // alone rather than wait for that transfer to finish.
        let Ok(_encoder_guard) = self.encoder_download_lock.try_lock() else {
            return Ok(());
        };
        let any_owned_decoder = MODELS.iter().any(|candidate| {
            let path = self
                .owned_models_root
                .join(decoder_relative_path(candidate));
            path.is_file() || partial_path(&path).is_file()
        });
        // Hold the registration lock until removal finishes. A new download
        // must see the resulting file state when it decides what to fetch.
        let downloads = self.cancellation_tokens.lock().await;
        if !any_owned_decoder && downloads.is_empty() {
            for file in [&encoder, &encoder_partial] {
                if file.is_file() {
                    fs::remove_file(file).await?;
                }
            }
        }
        Ok(())
    }
}

async fn validate_artifact(path: &Path, spec: ArtifactSpec, hash: bool) -> Result<()> {
    let metadata = fs::metadata(path)
        .await
        .with_context(|| format!("Missing model file {}", path.display()))?;
    if metadata.len() != spec.size {
        return Err(anyhow!(
            "Invalid size for {}: expected {}, got {}",
            path.display(),
            spec.size,
            metadata.len()
        ));
    }
    let mut file = fs::File::open(path).await?;
    let mut magic = [0u8; 4];
    tokio::io::AsyncReadExt::read_exact(&mut file, &mut magic).await?;
    if &magic != b"GGUF" {
        return Err(anyhow!("{} is not a GGUF model", path.display()));
    }
    drop(file);
    if hash {
        let path = path.to_path_buf();
        let hash_path = path.clone();
        let actual = tokio::task::spawn_blocking(move || -> Result<String> {
            let mut file = std::fs::File::open(&hash_path)?;
            let mut hasher = Sha256::new();
            std::io::copy(&mut file, &mut hasher)?;
            Ok(format!("{:x}", hasher.finalize()))
        })
        .await??;
        if actual != spec.sha256 {
            return Err(anyhow!(
                "Checksum mismatch for {}: expected {}, got {}",
                path.display(),
                spec.sha256,
                actual
            ));
        }
    }
    Ok(())
}
