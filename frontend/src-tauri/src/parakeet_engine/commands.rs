use crate::parakeet_engine::parakeet_engine::{is_download_cancelled, CancelDownloadOutcome};
use crate::parakeet_engine::{
    DownloadProgress, ModelInfo, ModelStatus, ParakeetEngine, QuantizationType,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{command, AppHandle, Emitter, Manager, Runtime};

pub static PARAKEET_ENGINE: Mutex<Option<Arc<ParakeetEngine>>> = Mutex::new(None);
static MODELS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static SHARED_MODELS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn set_models_directory<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let models_dir = crate::model_storage::owned_models_root(app)?;
    *SHARED_MODELS_DIR.lock().unwrap() =
        crate::model_storage::official_models_root(app)?.map(|dir| dir.join("parakeet"));
    log::info!("Parakeet models directory set to: {}", models_dir.display());
    *MODELS_DIR.lock().unwrap() = Some(models_dir);
    Ok(())
}

fn get_models_directory() -> Option<PathBuf> {
    MODELS_DIR.lock().unwrap().clone()
}

fn engine() -> Result<Arc<ParakeetEngine>, String> {
    PARAKEET_ENGINE
        .lock()
        .unwrap()
        .as_ref()
        .cloned()
        .ok_or_else(|| "Parakeet engine not initialized".to_string())
}

#[command]
pub async fn parakeet_init() -> Result<(), String> {
    let mut guard = PARAKEET_ENGINE.lock().unwrap();
    if guard.is_some() {
        return Ok(());
    }
    let engine = ParakeetEngine::new_with_models_dir(get_models_directory())
        .map_err(|e| format!("Failed to initialize Parakeet engine: {}", e))?
        .with_shared_models_dir(SHARED_MODELS_DIR.lock().unwrap().clone());
    *guard = Some(Arc::new(engine));
    Ok(())
}

#[command]
pub async fn parakeet_get_available_models() -> Result<Vec<ModelInfo>, String> {
    engine()?
        .discover_models()
        .await
        .map_err(|e| format!("Failed to discover Parakeet models: {}", e))
}

#[command]
pub async fn parakeet_load_model<R: Runtime>(
    app_handle: AppHandle<R>,
    model_name: String,
) -> Result<(), String> {
    let engine = engine()?;
    let _ = app_handle.emit(
        "parakeet-model-loading-started",
        serde_json::json!({ "modelName": model_name }),
    );
    let result = engine
        .load_model(&model_name)
        .await
        .map_err(|e| format!("Failed to load Parakeet model: {}", e));
    match &result {
        Ok(()) => {
            let _ = app_handle.emit(
                "parakeet-model-loading-completed",
                serde_json::json!({ "modelName": model_name }),
            );
        }
        Err(error) => {
            let _ = app_handle.emit(
                "parakeet-model-loading-failed",
                serde_json::json!({ "modelName": model_name, "error": error }),
            );
        }
    }
    result
}

#[command]
pub async fn parakeet_get_current_model() -> Result<Option<String>, String> {
    Ok(engine()?.get_current_model().await)
}

#[command]
pub async fn parakeet_is_model_loaded() -> Result<bool, String> {
    Ok(engine()?.is_model_loaded().await)
}

#[command]
pub async fn parakeet_has_available_models() -> Result<bool, String> {
    let Ok(engine) = engine() else {
        return Ok(false);
    };
    let models = engine
        .discover_models()
        .await
        .map_err(|e| format!("Failed to discover Parakeet models: {}", e))?;
    Ok(models.iter().any(|m| matches!(m.status, ModelStatus::Available)))
}

async fn ensure_parakeet_model_ready(preferred_model: Option<String>) -> Result<String, String> {
    let engine = engine()?;
    if engine.is_model_loaded().await {
        if let Some(current) = engine.get_current_model().await {
            return Ok(current);
        }
    }
    let models = engine
        .discover_models()
        .await
        .map_err(|e| format!("Failed to discover Parakeet models: {}", e))?;
    let available: Vec<_> = models
        .iter()
        .filter(|m| matches!(m.status, ModelStatus::Available))
        .collect();
    if available.is_empty() {
        return Err(
            "No Parakeet models are available. Please download a model to enable fast transcription."
                .to_string(),
        );
    }
    let model_name = preferred_model
        .filter(|pref| available.iter().any(|m| m.name == *pref))
        .unwrap_or_else(|| {
            available
                .iter()
                .find(|m| m.quantization == QuantizationType::Int8)
                .or_else(|| available.first())
                .unwrap()
                .name
                .clone()
        });
    engine
        .load_model(&model_name)
        .await
        .map_err(|e| format!("Failed to load Parakeet model {}: {}", model_name, e))?;
    Ok(model_name)
}

#[command]
pub async fn parakeet_validate_model_ready() -> Result<String, String> {
    ensure_parakeet_model_ready(None).await
}

pub async fn parakeet_validate_model_ready_with_config<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<String, String> {
    let preferred = crate::api::api::api_get_transcript_config(app.clone(), app.state(), None)
        .await
        .ok()
        .flatten()
        .filter(|c| c.provider == "parakeet" && !c.model.is_empty())
        .map(|c| c.model);
    ensure_parakeet_model_ready(preferred).await
}

#[command]
pub async fn parakeet_transcribe_audio(audio_data: Vec<f32>) -> Result<String, String> {
    engine()?
        .transcribe_audio(audio_data)
        .await
        .map_err(|e| format!("Parakeet transcription failed: {}", e))
}

#[command]
pub async fn parakeet_get_models_directory() -> Result<String, String> {
    Ok(engine()?.get_models_directory().await.to_string_lossy().to_string())
}

#[command]
pub async fn parakeet_download_model<R: Runtime>(
    app_handle: AppHandle<R>,
    model_name: String,
) -> Result<(), String> {
    let engine = engine()?;
    let cb_app = app_handle.clone();
    let cb_name = model_name.clone();
    let progress_callback = Box::new(move |progress: DownloadProgress| {
        let _ = cb_app.emit(
            "parakeet-model-download-progress",
            serde_json::json!({
                "modelName": cb_name,
                "progress": progress.percent,
                "downloaded_bytes": progress.downloaded_bytes,
                "total_bytes": progress.total_bytes,
                "downloaded_mb": progress.downloaded_mb,
                "total_mb": progress.total_mb,
                "speed_mbps": progress.speed_mbps,
                "status": "downloading"
            }),
        );
    });

    if let Err(e) = engine.discover_models().await {
        log::warn!("Failed to discover models before download: {}", e);
    }

    match engine.download_model_detailed(&model_name, Some(progress_callback)).await {
        Ok(()) => {
            let _ = app_handle.emit(
                "parakeet-model-download-complete",
                serde_json::json!({ "modelName": model_name }),
            );
            crate::tray::update_tray_menu(&app_handle);
            Ok(())
        }
        Err(error) if is_download_cancelled(&error) => {
            let _ = app_handle.emit(
                "parakeet-model-download-progress",
                serde_json::json!({ "modelName": model_name, "progress": 0, "status": "cancelled" }),
            );
            Ok(())
        }
        Err(error) => {
            let _ = app_handle.emit(
                "parakeet-model-download-error",
                serde_json::json!({ "modelName": model_name, "error": error.to_string() }),
            );
            Err(format!("Failed to download Parakeet model: {}", error))
        }
    }
}

#[command]
pub async fn parakeet_cancel_download(model_name: String) -> Result<CancelDownloadOutcome, String> {
    engine()?
        .cancel_download(&model_name)
        .await
        .map_err(|error| format!("Failed to cancel Parakeet download: {}", error))
}

#[command]
pub async fn parakeet_retry_download<R: Runtime>(
    app_handle: AppHandle<R>,
    model_name: String,
) -> Result<(), String> {
    let _ = engine()?;
    parakeet_download_model(app_handle, model_name).await
}

#[command]
pub async fn parakeet_delete_corrupted_model(model_name: String) -> Result<String, String> {
    engine()?
        .delete_model(&model_name)
        .await
        .map_err(|e| format!("Failed to delete Parakeet model: {}", e))
}

#[command]
pub async fn open_parakeet_models_folder() -> Result<(), String> {
    let models_dir = get_models_directory()
        .ok_or_else(|| "Parakeet models directory not initialized".to_string())?
        .join("parakeet");
    crate::utils::open_folder_in_file_manager(&models_dir, true)?;
    Ok(())
}
