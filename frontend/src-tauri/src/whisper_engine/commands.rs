use crate::whisper_engine::download::{is_download_cancelled, CancelDownloadOutcome};
use crate::whisper_engine::{ModelInfo, ModelStatus, WhisperEngine};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{command, AppHandle, Emitter, Manager, Runtime};

// Global whisper engine
pub static WHISPER_ENGINE: Mutex<Option<Arc<WhisperEngine>>> = Mutex::new(None);

// Global models directory path (set during app initialization)
static MODELS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static SHARED_MODELS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Initialize the models directory path using app_data_dir
/// This should be called during app setup before whisper_init
pub fn set_models_directory<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let models_dir = crate::model_storage::owned_models_root(app)?;
    let shared_models_dir = crate::model_storage::official_models_root(app)?;
    *SHARED_MODELS_DIR.lock().unwrap() = shared_models_dir;

    log::info!("Models directory set to: {}", models_dir.display());

    let mut guard = MODELS_DIR.lock().unwrap();
    *guard = Some(models_dir);
    Ok(())
}

/// Get the configured models directory
fn get_models_directory() -> Option<PathBuf> {
    MODELS_DIR.lock().unwrap().clone()
}

#[command]
pub async fn whisper_init() -> Result<(), String> {
    let mut guard = WHISPER_ENGINE.lock().unwrap();
    if guard.is_some() {
        return Ok(());
    }

    let models_dir = get_models_directory();
    let engine = WhisperEngine::new_with_models_dir(models_dir)
        .map_err(|e| format!("Failed to initialize whisper engine: {}", e))?
        .with_shared_models_dir(SHARED_MODELS_DIR.lock().unwrap().clone());
    *guard = Some(Arc::new(engine));
    Ok(())
}

fn engine() -> Result<Arc<WhisperEngine>, String> {
    WHISPER_ENGINE
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "Whisper engine not initialized".to_string())
}

#[command]
pub async fn whisper_get_available_models() -> Result<Vec<ModelInfo>, String> {
    // Settings can ask before the startup task has created the engine.
    whisper_init().await?;
    engine()?
        .discover_models()
        .await
        .map_err(|e| format!("Failed to discover models: {}", e))
}

#[command]
pub async fn whisper_has_available_models() -> Result<bool, String> {
    let Ok(engine) = engine() else {
        return Ok(false);
    };
    let models = engine
        .discover_models()
        .await
        .map_err(|e| format!("Failed to discover models: {}", e))?;
    Ok(models
        .iter()
        .any(|model| matches!(model.status, ModelStatus::Available)))
}

/// Load the model selected in Settings before a recording starts.
pub async fn whisper_validate_model_ready_with_config<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<String, String> {
    let engine = engine()?;
    let configured = crate::api::api::api_get_transcript_config(app.clone(), app.state(), None)
        .await
        .map_err(|e| format!("Could not load transcription settings: {e}. Select a transcription model in Settings and try again."))?
        .filter(|config| config.provider == "localWhisper" && !config.model.is_empty())
        .map(|config| config.model);
    engine
        .load_configured_model(configured.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[command]
pub async fn whisper_get_models_directory() -> Result<String, String> {
    let path = engine()?.get_models_directory().await;
    Ok(path.to_string_lossy().to_string())
}

#[command]
pub async fn whisper_download_model(
    app_handle: tauri::AppHandle,
    model_name: String,
) -> Result<(), String> {
    let engine = engine()?;
    let app_handle_clone = app_handle.clone();
    let model_name_clone = model_name.clone();

    let progress_callback = Box::new(move |progress: u8| {
        log::info!("Download progress for {}: {}%", model_name_clone, progress);

        if let Err(e) = app_handle_clone.emit(
            "model-download-progress",
            serde_json::json!({
                "modelName": model_name_clone,
                "progress": progress
            }),
        ) {
            log::error!("Failed to emit download progress event: {}", e);
        }
    });

    let result = engine
        .download_model(&model_name, Some(progress_callback))
        .await;

    match result {
        Ok(()) => {
            if let Err(e) = app_handle.emit(
                "model-download-complete",
                serde_json::json!({
                    "modelName": model_name
                }),
            ) {
                log::error!("Failed to emit download complete event: {}", e);
            }
            Ok(())
        }
        Err(e) if is_download_cancelled(&e) => {
            // The worker confirms cancellation after file cleanup has finished.
            let _ = app_handle.emit(
                "model-download-cancelled",
                serde_json::json!({"modelName": model_name}),
            );
            log::info!("Download cancelled for {}", model_name);
            Ok(())
        }
        Err(e) => {
            if let Err(emit_e) = app_handle.emit(
                "model-download-error",
                serde_json::json!({
                    "modelName": model_name,
                    "error": e.to_string()
                }),
            ) {
                log::error!("Failed to emit download error event: {}", emit_e);
            }
            Err(format!("Failed to download model: {}", e))
        }
    }
}

#[command]
pub async fn whisper_cancel_download(model_name: String) -> Result<CancelDownloadOutcome, String> {
    engine()?
        .cancel_download(&model_name)
        .await
        .map_err(|e| format!("Failed to cancel download: {}", e))
}

#[command]
pub async fn whisper_delete_corrupted_model(model_name: String) -> Result<String, String> {
    engine()?
        .delete_model(&model_name)
        .await
        .map_err(|e| format!("Failed to delete model: {}", e))
}

/// Open the models folder in the system file explorer
#[command]
pub async fn open_models_folder() -> Result<(), String> {
    let models_dir = get_models_directory()
        .ok_or_else(|| "Models directory not initialized".to_string())?;
    std::fs::create_dir_all(&models_dir)
        .map_err(|e| format!("Failed to create directory: {}", e))?;
    open::that_detached(&models_dir).map_err(|e| format!("Failed to open folder: {}", e))
}
