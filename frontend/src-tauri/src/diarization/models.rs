// diarization/models.rs
//
// Model location and download for speaker identification.
// Mirrors the parakeet_engine download pattern: stream from a stable URL
// into <app_data>/models/diarization/, .tmp + rename for atomicity,
// progress emitted as Tauri events.

use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};
use tauri::{AppHandle, Emitter, Runtime};

type VerifiedModelStamp = (PathBuf, u64, Option<SystemTime>);
static VERIFIED_MODEL_CACHE: OnceLock<Mutex<Option<VerifiedModelStamp>>> = OnceLock::new();

fn verified_model_cache() -> &'static Mutex<Option<VerifiedModelStamp>> {
    VERIFIED_MODEL_CACHE.get_or_init(|| Mutex::new(None))
}

/// WeSpeaker CAM++ speaker-embedding model (Apache-2.0, exported to ONNX by
/// the sherpa-onnx project). ~28 MB. Input: fbank [1, T, 80]; output: [1, 512].
/// NOTE: "recongition" is the canonical (misspelled) sherpa-onnx release tag.
pub const EMBEDDING_MODEL_FILENAME: &str = "wespeaker_en_voxceleb_CAM++.onnx";
pub const EMBEDDING_MODEL_URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/wespeaker_en_voxceleb_CAM%2B%2B.onnx";
pub const EMBEDDING_MODEL_SIZE: u64 = 29_281_675;
pub const EMBEDDING_MODEL_SHA256: &str =
    "00eddc01af58afef93d870df1138e41711619b4b7c1c505b48106ee003daa833";
// The December 2026 re-export keeps the same embeddings. Accept installed copies.
const ORIGINAL_MODEL_SHA256: &str =
    "c46fad10b5f81e1aa4a60c162714208577093655076c5450f8c469e522ec54ef";
const ORIGINAL_MODEL_SIZE: u64 = 29_292_684;
// Include the feature recipe: voiceprints made before PCM16 scaling cannot be
// compared safely with corrected embeddings, even though the model is unchanged.
pub const EMBEDDING_MODEL_VERSION: &str = "wespeaker-campp-voxceleb-2023-pcm16-v2";

/// Branch-owned diarization model directory. Downloads and deletions use this.
pub fn models_dir<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    Ok(crate::model_storage::owned_models_root(app)?.join("diarization"))
}

/// Resolve the embedding model for reading, falling back to the official
/// installation's copy. The returned path must never be used for mutations.
pub fn embedding_model_path<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    let owned_root = crate::model_storage::owned_models_root(app)?;
    let shared_root = crate::model_storage::official_models_root(app)?;
    crate::model_storage::resolve_model_for_read(
        &owned_root,
        shared_root.as_deref(),
        std::path::Path::new("diarization").join(EMBEDDING_MODEL_FILENAME),
    )
}

pub fn is_embedding_model_present<R: Runtime>(app: &AppHandle<R>) -> bool {
    embedding_model_path(app)
        .ok()
        .map(|p| validate_model_file(&p).is_ok())
        .unwrap_or(false)
}

pub fn validate_model_file(path: &std::path::Path) -> Result<(), String> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("Failed to read diarization model: {error}"))?;
    if !metadata.is_file() {
        return Err("Diarization model path is not a file".to_string());
    }
    let len = metadata.len();
    let expected_hash = match len {
        EMBEDDING_MODEL_SIZE => EMBEDDING_MODEL_SHA256,
        ORIGINAL_MODEL_SIZE => ORIGINAL_MODEL_SHA256,
        size => return Err(format!("Unexpected speaker model size ({size} bytes)")),
    };
    let modified = metadata.modified().ok();
    if let Ok(guard) = verified_model_cache().lock() {
        if let Some((cached_path, cached_len, cached_modified)) = guard.as_ref() {
            if cached_path == path && *cached_len == len && *cached_modified == modified {
                return Ok(());
            }
        }
    }
    let bytes = std::fs::read(path)
        .map_err(|error| format!("Failed to read diarization model: {error}"))?;
    if bytes.len() as u64 != len {
        return Err("Diarization model changed while it was being checked".to_string());
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if digest != expected_hash {
        return Err("Diarization model checksum mismatch".to_string());
    }
    if let Ok(mut guard) = verified_model_cache().lock() {
        *guard = Some((path.to_path_buf(), len, modified));
    }
    Ok(())
}

/// Download the embedding model, emitting `diarization-model-download-progress`
/// events with { downloaded_bytes, total_bytes, percent }.
pub async fn download_embedding_model<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let dir = models_dir(app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create models dir: {}", e))?;

    let final_path = dir.join(EMBEDDING_MODEL_FILENAME);
    if is_embedding_model_present(app) {
        log::info!(
            "Diarization embedding model already present at {}",
            final_path.display()
        );
        return Ok(());
    }
    let tmp_path = dir.join(format!("{}.tmp", EMBEDDING_MODEL_FILENAME));

    log::info!(
        "Downloading diarization embedding model from {}",
        EMBEDDING_MODEL_URL
    );
    let client = crate::http::download_client();
    let response = tokio::time::timeout(
        Duration::from_secs(30),
        client.get(EMBEDDING_MODEL_URL).send(),
    )
    .await
    .map_err(|_| "Download timed out waiting for response headers".to_string())?
    .map_err(|e| format!("Download request failed: {}", e))?;

    if !response.status().is_success() {
        return Err(format!("Download failed with HTTP {}", response.status()));
    }

    let total_bytes = response.content_length().unwrap_or(0);
    let mut downloaded: u64 = 0;
    let mut last_emitted_percent: i64 = -1;
    let mut hasher = Sha256::new();

    let raw_file = tokio::fs::File::create(&tmp_path)
        .await
        .map_err(|e| format!("Failed to create temp file: {}", e))?;
    let mut file = tokio::io::BufWriter::with_capacity(
        crate::http::DOWNLOAD_WRITE_BUFFER,
        raw_file,
    );

    let mut stream = response.bytes_stream();
    loop {
        let chunk = match tokio::time::timeout(std::time::Duration::from_secs(30), stream.next()).await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                drop(file);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err("Download stalled: no data received for 30 seconds".to_string());
            }
        };
        let chunk = chunk.map_err(|e| format!("Download stream error: {}", e))?;
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk)
            .await
            .map_err(|e| format!("Failed to write model file: {}", e))?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;

        let percent = if total_bytes > 0 {
            (downloaded * 100 / total_bytes) as i64
        } else {
            0
        };
        if percent != last_emitted_percent {
            last_emitted_percent = percent;
            let _ = app.emit(
                "diarization-model-download-progress",
                serde_json::json!({
                    "downloaded_bytes": downloaded,
                    "total_bytes": total_bytes,
                    "percent": percent,
                }),
            );
        }
    }
    tokio::io::AsyncWriteExt::flush(&mut file)
        .await
        .map_err(|e| format!("Failed to flush model file: {}", e))?;
    drop(file);

    let digest = format!("{:x}", hasher.finalize());
    if downloaded != EMBEDDING_MODEL_SIZE {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "Diarization model size mismatch: expected {EMBEDDING_MODEL_SIZE}, got {downloaded}"
        ));
    }
    if digest != EMBEDDING_MODEL_SHA256 {
        let _ = std::fs::remove_file(&tmp_path);
        return Err("Diarization model checksum mismatch".to_string());
    }

    std::fs::rename(&tmp_path, &final_path)
        .map_err(|e| format!("Failed to finalize model file: {}", e))?;

    log::info!(
        "Diarization embedding model downloaded to {} ({} bytes)",
        final_path.display(),
        downloaded
    );
    Ok(())
}

pub fn delete_embedding_model<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    // Only the branch-owned copy is deleted; a shared official copy is read-only.
    let path = models_dir(app)?.join(EMBEDDING_MODEL_FILENAME);
    if path.exists() {
        std::fs::remove_file(&path)
            .map_err(|error| format!("Failed to delete diarization model: {error}"))?;
    }
    let temporary_path = path.with_extension("onnx.tmp");
    if temporary_path.exists() {
        let _ = std::fs::remove_file(temporary_path);
    }
    Ok(())
}
