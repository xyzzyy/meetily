use crate::config::WHISPER_MODEL_CATALOG;
use crate::whisper_engine::{
    is_download_cancelled, CancelDownloadOutcome, ModelInfo, ModelStatus, WhisperEngine,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{command, AppHandle, Emitter, Manager, Runtime};

pub static WHISPER_ENGINE: Mutex<Option<Arc<WhisperEngine>>> = Mutex::new(None);
static MODELS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static SHARED_MODELS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn set_models_directory<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let models_dir = crate::model_storage::owned_models_root(app)?;
    *SHARED_MODELS_DIR.lock().unwrap() = crate::model_storage::official_models_root(app)?;
    log::info!("Models directory set to: {}", models_dir.display());
    *MODELS_DIR.lock().unwrap() = Some(models_dir);
    Ok(())
}

fn get_models_directory() -> Option<PathBuf> {
    MODELS_DIR.lock().unwrap().clone()
}

fn engine() -> Result<Arc<WhisperEngine>, String> {
    WHISPER_ENGINE
        .lock()
        .unwrap()
        .as_ref()
        .cloned()
        .ok_or_else(|| "Whisper engine not initialized".to_string())
}

#[command]
pub async fn whisper_init() -> Result<(), String> {
    let mut guard = WHISPER_ENGINE.lock().unwrap();
    if guard.is_some() {
        return Ok(());
    }
    let engine = WhisperEngine::new_with_models_dir(get_models_directory())
        .map_err(|e| format!("Failed to initialize whisper engine: {}", e))?
        .with_shared_models_dir(SHARED_MODELS_DIR.lock().unwrap().clone());
    *guard = Some(Arc::new(engine));
    Ok(())
}

#[command]
pub async fn whisper_get_available_models() -> Result<Vec<ModelInfo>, String> {
    if let Ok(engine) = engine() {
        engine
            .discover_models()
            .await
            .map_err(|e| format!("Failed to discover models: {}", e))
    } else {
        discover_models_standalone()
    }
}

fn discover_models_standalone() -> Result<Vec<ModelInfo>, String> {
    let whisper_dir =
        get_models_directory().ok_or_else(|| "Models directory not initialized".to_string())?;
    let shared = SHARED_MODELS_DIR.lock().unwrap().clone();
    let mut models = Vec::with_capacity(WHISPER_MODEL_CATALOG.len());

    for &(name, filename, size_mb, accuracy, speed, description) in WHISPER_MODEL_CATALOG {
        let model_path =
            crate::model_storage::resolve_model_for_read(&whisper_dir, shared.as_deref(), filename)?;
        let status = std::fs::metadata(&model_path)
            .ok()
            .filter(|m| m.len() / (1024 * 1024) >= 1)
            .map_or(ModelStatus::Missing, |_| ModelStatus::Available);

        models.push(ModelInfo {
            name: name.to_string(),
            path: model_path,
            size_mb,
            status,
            accuracy: accuracy.to_string(),
            speed: speed.to_string(),
            description: description.to_string(),
        });
    }
    Ok(models)
}

#[command]
pub async fn whisper_load_model(
    app_handle: tauri::AppHandle,
    model_name: String,
) -> Result<(), String> {
    let engine = engine()?;
    let _ = app_handle.emit("model-loading-started", serde_json::json!({ "modelName": model_name }));
    let result = engine
        .load_model(&model_name)
        .await
        .map_err(|e| format!("Failed to load model: {}", e));
    match &result {
        Ok(()) => {
            let _ = app_handle.emit("model-loading-completed", serde_json::json!({ "modelName": model_name }));
        }
        Err(error) => {
            let _ = app_handle.emit("model-loading-failed", serde_json::json!({ "modelName": model_name, "error": error }));
        }
    }
    result
}

#[command]
pub async fn whisper_get_current_model() -> Result<Option<String>, String> {
    Ok(engine()?.get_current_model().await)
}

#[command]
pub async fn whisper_is_model_loaded() -> Result<bool, String> {
    Ok(engine()?.is_model_loaded().await)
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
    Ok(models.iter().any(|m| matches!(m.status, ModelStatus::Available)))
}

async fn ensure_whisper_model_ready(configured: Option<String>) -> Result<String, String> {
    engine()?
        .load_configured_model(configured.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[command]
pub async fn whisper_validate_model_ready() -> Result<String, String> {
    ensure_whisper_model_ready(None).await
}

fn configured_whisper_model(
    config: Result<Option<crate::api::api::TranscriptConfig>, String>,
) -> Result<Option<String>, String> {
    let config = config.map_err(|e| {
        format!(
            "Could not load transcription settings: {e}. Select a transcription model in Settings and try again."
        )
    })?;
    Ok(config
        .filter(|config| config.provider == "localWhisper" && !config.model.is_empty())
        .map(|config| config.model))
}

pub async fn whisper_validate_model_ready_with_config<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<String, String> {
    let engine = engine()?;
    let configured = configured_whisper_model(
        crate::api::api::api_get_transcript_config(app.clone(), app.state(), None).await,
    )?;
    engine
        .load_configured_model(configured.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[command]
pub async fn whisper_transcribe_audio(audio_data: Vec<f32>) -> Result<String, String> {
    let language = crate::get_language_preference_internal();
    engine()?
        .transcribe_audio(audio_data, language)
        .await
        .map_err(|e| format!("Transcription failed: {}", e))
}

#[command]
pub async fn whisper_get_models_directory() -> Result<String, String> {
    Ok(engine()?.get_models_directory().await.to_string_lossy().to_string())
}

#[command]
pub async fn whisper_download_model(
    app_handle: tauri::AppHandle,
    model_name: String,
) -> Result<(), String> {
    let engine = engine()?;
    let cb_app = app_handle.clone();
    let cb_name = model_name.clone();
    let progress_callback = Box::new(move |progress: u8| {
        let _ = cb_app.emit(
            "model-download-progress",
            serde_json::json!({ "modelName": cb_name, "progress": progress }),
        );
    });

    match engine.download_model(&model_name, Some(progress_callback)).await {
        Ok(()) => {
            let _ = app_handle.emit("model-download-complete", serde_json::json!({ "modelName": model_name }));
            Ok(())
        }
        Err(e) if is_download_cancelled(&e) => {
            let _ = app_handle.emit("model-download-cancelled", serde_json::json!({ "modelName": model_name }));
            Ok(())
        }
        Err(e) => {
            let _ = app_handle.emit("model-download-error", serde_json::json!({ "modelName": model_name, "error": e.to_string() }));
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

#[command]
pub async fn open_models_folder() -> Result<(), String> {
    let models_dir =
        get_models_directory().ok_or_else(|| "Models directory not initialized".to_string())?;
    crate::utils::open_folder_in_file_manager(&models_dir, true)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::configured_whisper_model;
    use crate::api::api::TranscriptConfig;

    fn config(provider: &str, model: &str) -> TranscriptConfig {
        TranscriptConfig {
            provider: provider.to_string(),
            model: model.to_string(),
            api_key: None,
        }
    }

    #[test]
    fn settings_errors_are_not_treated_as_no_selection() {
        let error = configured_whisper_model(Err("database is locked".to_string())).unwrap_err();
        assert!(error.contains("database is locked"));
        assert!(error.contains("Could not load transcription settings"));
    }

    #[test]
    fn configured_model_is_used_only_for_whisper() {
        assert_eq!(
            configured_whisper_model(Ok(Some(config("localWhisper", "tiny")))).unwrap(),
            Some("tiny".to_string())
        );
        assert_eq!(
            configured_whisper_model(Ok(Some(config("parakeet", "tiny")))).unwrap(),
            None
        );
        assert_eq!(configured_whisper_model(Ok(None)).unwrap(), None);
    }
}
