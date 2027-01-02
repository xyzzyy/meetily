//! Ownership and cancellation of a running model download, shared by the
//! Whisper and Parakeet engines.

use anyhow::{anyhow, Result};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub(crate) const CANCEL_DOWNLOAD_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
/// A download fails if the server sends nothing for this long.
pub(crate) const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
#[error("Download cancelled by user")]
pub(crate) struct DownloadCancelled;

pub(crate) fn is_download_cancelled(error: &anyhow::Error) -> bool {
    error.downcast_ref::<DownloadCancelled>().is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CancelDownloadOutcome {
    Cancelled,
    Pending,
}

/// A model stays active until its worker has finished cleanup.
pub(crate) type ActiveDownloads = HashMap<String, Arc<ActiveDownload>>;

pub(crate) struct ActiveDownload {
    pub cancellation: CancellationToken,
    completion: watch::Sender<bool>,
}

impl ActiveDownload {
    /// Registers the only worker that may download this model.
    pub fn reserve(downloads: &mut ActiveDownloads, model_name: &str) -> Result<Arc<Self>> {
        if downloads.contains_key(model_name) {
            return Err(anyhow!("Download already in progress for model: {}", model_name));
        }
        let download = Arc::new(Self {
            cancellation: CancellationToken::new(),
            completion: watch::channel(false).0,
        });
        downloads.insert(model_name.to_string(), Arc::clone(&download));
        Ok(download)
    }

    /// Cancels while the caller holds the downloads lock, so a worker that
    /// commits its result under that lock cannot miss the request.
    pub fn cancel(downloads: &ActiveDownloads, model_name: &str) -> Option<Arc<Self>> {
        let download = downloads.get(model_name)?;
        download.cancellation.cancel();
        Some(Arc::clone(download))
    }

    pub fn complete(&self) {
        self.completion.send_replace(true);
    }

    pub async fn wait_for_cleanup(&self, limit: Duration) -> Result<CancelDownloadOutcome> {
        let mut completion = self.completion.subscribe();
        if !*completion.borrow() {
            match tokio::time::timeout(limit, completion.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    return Err(anyhow!(
                        "Download worker ended before completing cancellation cleanup"
                    ));
                }
                Err(_) => return Ok(CancelDownloadOutcome::Pending),
            }
        }
        Ok(CancelDownloadOutcome::Cancelled)
    }
}
