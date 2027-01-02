// Tauri commands for built-in AI model management
// Exposes model download, status, and management functionality to frontend

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tokio::sync::Mutex;

use super::model_manager::{DownloadProgress, ModelInfo, ModelManager};

const QWEN35_4B_RECOMMENDED_RAM_GB: u64 = 14;

fn recommend_summary_model(system_ram_gb: u64) -> &'static str {
    if system_ram_gb >= QWEN35_4B_RECOMMENDED_RAM_GB {
        "qwen3.5:4b"
    } else {
        "qwen3.5:2b"
    }
}

pub(crate) fn get_recommended_summary_model_for_current_system() -> Result<&'static str, String> {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    let system_ram_gb = system.total_memory() / (1024 * 1024 * 1024);
    let recommended = recommend_summary_model(system_ram_gb);

    log::info!(
        "Recommended summary model for {} GB RAM: {}",
        system_ram_gb,
        recommended
    );
    Ok(recommended)
}

/// Global model manager instance
pub struct ModelManagerState(pub Arc<Mutex<Option<Arc<ModelManager>>>>);

/// Return the shared model manager, creating it on first use.
async fn model_manager<R: Runtime>(app: &AppHandle<R>) -> Result<Arc<ModelManager>, String> {
    let state: State<ModelManagerState> = app.state();
    // The lock is held during creation. A second manager would lose track of
    // downloads that the first one runs.
    let mut slot = state.0.lock().await;
    if let Some(manager) = slot.as_ref() {
        return Ok(manager.clone());
    }

    let models_dir = crate::model_storage::owned_models_root(app)?.join("summary");
    let shared_models_dir =
        crate::model_storage::official_models_root(app)?.map(|dir| dir.join("summary"));
    let manager = Arc::new(ModelManager::new(models_dir, shared_models_dir));
    manager
        .scan_models()
        .map_err(|e| format!("Failed to initialize model manager: {}", e))?;
    *slot = Some(manager.clone());
    Ok(manager)
}

pub async fn init_model_manager_at_startup<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    model_manager(app).await.map(|_| ())
}

/// List all available built-in AI models with their status
#[tauri::command]
pub async fn builtin_ai_list_models<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Vec<ModelInfo>, String> {
    Ok(model_manager(&app).await?.list_models())
}

/// Download a built-in AI model with progress updates
#[tauri::command]
pub async fn builtin_ai_download_model<R: Runtime>(
    app: AppHandle<R>,
    model_name: String,
) -> Result<(), String> {
    let manager = model_manager(&app).await?;
    // IMPORTANT: Only emit "downloading" status here, never "completed"
    // Completion event is emitted AFTER download task fully finishes (validation, etc.)
    let app_clone = app.clone();
    let model_name_clone = model_name.clone();
    let progress_callback = Box::new(move |progress: DownloadProgress| {
        let _ = app_clone.emit(
            "builtin-ai-download-progress",
            serde_json::json!({
                "model": model_name_clone,
                "progress": progress.percent,
                "downloaded_mb": progress.downloaded_mb,
                "total_mb": progress.total_mb,
                "speed_mbps": progress.speed_mbps,
                "status": "downloading"
            }),
        );
    });

    match manager
        .download_model(&model_name, Some(progress_callback))
        .await
    {
        Ok(_) => {
            // Download task completed successfully (validation passed, status set to Available)
            let _ = app.emit(
                "builtin-ai-download-progress",
                serde_json::json!({
                    "model": model_name,
                    "progress": 100,
                    "downloaded_mb": 0,  // Not used by completion handler
                    "total_mb": 0,       // Not used by completion handler
                    "speed_mbps": 0,     // Not used by completion handler
                    "status": "completed"
                }),
            );
            Ok(())
        },
        Err(e) => {
            let error_msg = e.to_string();

            // Only the stopped worker can publish a terminal result.
            let cancelled = error_msg.starts_with("CANCELLED:");
            let _ = app.emit(
                "builtin-ai-download-progress",
                serde_json::json!({
                    "model": model_name,
                    "progress": 0,
                    "status": if cancelled { "cancelled" } else { "error" },
                    "error": if cancelled { None } else { Some(&error_msg) }
                }),
            );
            Err(error_msg)
        }
    }
}

/// Cancel an ongoing model download
#[tauri::command]
pub async fn builtin_ai_cancel_download<R: Runtime>(
    app: AppHandle<R>,
    model_name: String,
) -> Result<(), String> {
    model_manager(&app).await?.cancel_download(&model_name);
    Ok(())
}

/// Delete a model file or its partial download
#[tauri::command]
pub async fn builtin_ai_delete_model<R: Runtime>(
    app: AppHandle<R>,
    model_name: String,
) -> Result<(), String> {
    model_manager(&app)
        .await?
        .delete_model(&model_name)
        .await
        .map_err(|e| e.to_string())
}

/// Check if a model is ready to use
#[tauri::command]
pub async fn builtin_ai_is_model_ready<R: Runtime>(
    app: AppHandle<R>,
    model_name: String,
    refresh: Option<bool>,
) -> Result<bool, String> {
    let refresh_scan = refresh.unwrap_or(false);
    let ready = model_manager(&app)
        .await?
        .is_model_ready(&model_name, refresh_scan);

    log::info!(
        "Model '{}' ready check (refresh={}): {}",
        model_name,
        refresh_scan,
        ready
    );

    Ok(ready)
}

/// Get recommended summary model based on system RAM.
#[tauri::command]
pub async fn builtin_ai_get_recommended_model() -> Result<String, String> {
    get_recommended_summary_model_for_current_system().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommended_summary_model_changes_at_the_effective_16gb_floor() {
        for (ram_gb, model) in [(13, "qwen3.5:2b"), (14, "qwen3.5:4b")] {
            assert_eq!(recommend_summary_model(ram_gb), model);
            assert!(super::super::models::get_model_by_name(model).is_some());
        }
    }
}
