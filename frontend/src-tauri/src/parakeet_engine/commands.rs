use crate::parakeet_engine::{DownloadProgress, ModelInfo, ModelStatus, ParakeetEngine};
use crate::whisper_engine::download::{is_download_cancelled, CancelDownloadOutcome};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{command, AppHandle, Emitter, Manager, Runtime};

// Global parakeet engine
pub static PARAKEET_ENGINE: Mutex<Option<Arc<ParakeetEngine>>> = Mutex::new(None);

// Global models directory path (set during app initialization)
static MODELS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static SHARED_MODELS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Initialize the models directory path using app_data_dir
/// This should be called during app setup before parakeet_init
pub fn set_models_directory<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let models_dir = crate::model_storage::owned_models_root(app)?;
    let shared_models_dir = crate::model_storage::official_models_root(app)?;
    *SHARED_MODELS_DIR.lock().unwrap() = shared_models_dir.map(|dir| dir.join("parakeet"));

    log::info!("Parakeet models directory set to: {}", models_dir.display());

    let mut guard = MODELS_DIR.lock().unwrap();
    *guard = Some(models_dir);
    Ok(())
}

#[command]
pub async fn parakeet_init() -> Result<(), String> {
    let mut guard = PARAKEET_ENGINE.lock().unwrap();
    if guard.is_some() {
        return Ok(());
    }

    let models_dir = MODELS_DIR.lock().unwrap().clone();
    let engine = ParakeetEngine::new_with_models_dir(models_dir)
        .map_err(|e| format!("Failed to initialize Parakeet engine: {}", e))?
        .with_shared_models_dir(SHARED_MODELS_DIR.lock().unwrap().clone());
    *guard = Some(Arc::new(engine));
    Ok(())
}

fn engine() -> Result<Arc<ParakeetEngine>, String> {
    PARAKEET_ENGINE
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "Parakeet engine not initialized".to_string())
}

#[command]
pub async fn parakeet_get_available_models() -> Result<Vec<ModelInfo>, String> {
    engine()?
        .discover_models()
        .await
        .map_err(|e| format!("Failed to discover Parakeet models: {}", e))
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
    Ok(models
        .iter()
        .any(|model| matches!(model.status, ModelStatus::Available)))
}

/// Load the model selected in Settings before a recording starts.
pub async fn parakeet_validate_model_ready_with_config<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<String, String> {
    let engine = engine()?;
    let configured = crate::api::api::api_get_transcript_config(app.clone(), app.state(), None)
        .await
        .map_err(|e| format!("Could not load transcription settings: {e}. Select a transcription model in Settings and try again."))?
        .filter(|config| config.provider == "parakeet" && !config.model.is_empty())
        .map(|config| config.model);
    engine
        .load_configured_model(configured.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[command]
pub async fn parakeet_download_model<R: Runtime>(
    app_handle: AppHandle<R>,
    model_name: String,
) -> Result<(), String> {
    let engine = engine()?;
    let app_handle_clone = app_handle.clone();
    let model_name_clone = model_name.clone();

    let progress_callback = Box::new(move |progress: DownloadProgress| {
        if let Err(e) = app_handle_clone.emit(
            "parakeet-model-download-progress",
            serde_json::json!({
                "modelName": model_name_clone,
                "progress": progress.percent,
                "downloaded_bytes": progress.downloaded_bytes,
                "total_bytes": progress.total_bytes,
                "downloaded_mb": progress.downloaded_mb,
                "total_mb": progress.total_mb,
                "speed_mbps": progress.speed_mbps,
                "status": "downloading"
            }),
        ) {
            log::error!("Failed to emit parakeet download progress event: {}", e);
        }
    });

    // The download needs the model list that discovery fills.
    if let Err(e) = engine.discover_models().await {
        log::warn!("Failed to discover models before download: {}", e);
    }

    let result = engine
        .download_model_detailed(&model_name, Some(progress_callback))
        .await;

    match result {
        Ok(()) => {
            if let Err(e) = app_handle.emit(
                "parakeet-model-download-complete",
                serde_json::json!({
                    "modelName": model_name
                }),
            ) {
                log::error!("Failed to emit parakeet download complete event: {}", e);
            }

            // Update tray menu to reflect model is now available
            log::info!("Parakeet model download complete - updating tray menu");
            crate::tray::update_tray_menu(&app_handle);

            Ok(())
        }
        Err(error) if is_download_cancelled(&error) => {
            if let Err(emit_error) = app_handle.emit(
                "parakeet-model-download-progress",
                serde_json::json!({
                    "modelName": model_name,
                    "progress": 0,
                    "status": "cancelled"
                }),
            ) {
                log::error!(
                    "Failed to emit Parakeet cancellation event: {}",
                    emit_error
                );
            }
            log::info!("Parakeet download cancelled: {}", model_name);
            Ok(())
        }
        Err(error) => {
            if let Err(emit_error) = app_handle.emit(
                "parakeet-model-download-error",
                serde_json::json!({
                    "modelName": model_name,
                    "error": error.to_string()
                }),
            ) {
                log::error!("Failed to emit parakeet download error event: {}", emit_error);
            }
            Err(format!("Failed to download Parakeet model: {}", error))
        }
    }
}

#[command]
pub async fn parakeet_cancel_download(
    model_name: String,
) -> Result<CancelDownloadOutcome, String> {
    engine()?
        .cancel_download(&model_name)
        .await
        .map_err(|error| format!("Failed to cancel Parakeet download: {}", error))
}

/// The onboarding screens still use this name for a retry.
#[command]
pub async fn parakeet_retry_download<R: Runtime>(
    app_handle: AppHandle<R>,
    model_name: String,
) -> Result<(), String> {
    parakeet_download_model(app_handle, model_name).await
}

#[command]
pub async fn parakeet_delete_corrupted_model(model_name: String) -> Result<String, String> {
    engine()?
        .delete_model(&model_name)
        .await
        .map_err(|e| format!("Failed to delete Parakeet model: {}", e))
}
