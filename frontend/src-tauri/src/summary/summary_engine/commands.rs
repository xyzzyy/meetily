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

// ============================================================================
// Global State
// ============================================================================

pub struct ModelManagerState(pub Arc<Mutex<Option<Arc<ModelManager>>>>);

async fn get_or_create_manager<F, Fut>(
    slot: &Mutex<Option<Arc<ModelManager>>>,
    create: F,
) -> Result<Arc<ModelManager>, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<ModelManager, String>>,
{
    // The lock is held during creation. A second manager would lose track of
    // downloads that the first one runs.
    let mut slot = slot.lock().await;
    if let Some(manager) = slot.as_ref() {
        return Ok(manager.clone());
    }
    let manager = Arc::new(create().await?);
    *slot = Some(manager.clone());
    Ok(manager)
}

async fn create_manager<R: Runtime>(app: &AppHandle<R>) -> Result<ModelManager, String> {
    let models_dir = crate::model_storage::owned_models_root(app)?.join("summary");
    let shared_models_dir = crate::model_storage::official_models_root(app)?
        .map(|dir| dir.join("summary"));
    let manager = ModelManager::new(models_dir, shared_models_dir);
    manager.init().await.map_err(|e| e.to_string())?;
    Ok(manager)
}

async fn ensure_manager<R: Runtime>(
    app: &AppHandle<R>,
    state: &State<'_, ModelManagerState>,
) -> Result<Arc<ModelManager>, String> {
    get_or_create_manager(&state.0, || create_manager(app))
        .await
        .map_err(|e| format!("Failed to initialize model manager: {}", e))
}

async fn require_manager(state: &State<'_, ModelManagerState>) -> Result<Arc<ModelManager>, String> {
    state
        .0
        .lock()
        .await
        .as_ref()
        .cloned()
        .ok_or_else(|| "Model manager not initialized".to_string())
}

pub async fn init_model_manager<R: Runtime>(app: &AppHandle<R>) -> anyhow::Result<()> {
    let state: State<ModelManagerState> = app.state();
    ensure_manager(app, &state).await.map_err(anyhow::Error::msg)?;
    log::info!("Built-in AI model manager initialized");
    Ok(())
}

#[tauri::command]
pub async fn builtin_ai_list_models<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, ModelManagerState>,
) -> Result<Vec<ModelInfo>, String> {
    Ok(ensure_manager(&app, &state).await?.list_models().await)
}

#[tauri::command]
pub async fn builtin_ai_download_model<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, ModelManagerState>,
    model_name: String,
) -> Result<(), String> {
    let manager = ensure_manager(&app, &state).await?;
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

    match manager.download_model_detailed(&model_name, Some(progress_callback)).await {
        Ok(_) => {
            let _ = app.emit(
                "builtin-ai-download-progress",
                serde_json::json!({
                    "model": model_name,
                    "progress": 100,
                    "downloaded_mb": 0,
                    "total_mb": 0,
                    "speed_mbps": 0,
                    "status": "completed"
                }),
            );
            Ok(())
        }
        Err(e) => {
            let error_msg = e.to_string();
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

#[tauri::command]
pub async fn builtin_ai_cancel_download(
    state: State<'_, ModelManagerState>,
    model_name: String,
) -> Result<(), String> {
    require_manager(&state)
        .await?
        .cancel_download(&model_name)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn builtin_ai_delete_model(
    state: State<'_, ModelManagerState>,
    model_name: String,
) -> Result<(), String> {
    require_manager(&state)
        .await?
        .delete_model(&model_name)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn builtin_ai_is_model_ready<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, ModelManagerState>,
    model_name: String,
    refresh: Option<bool>,
) -> Result<bool, String> {
    let manager = ensure_manager(&app, &state).await?;
    Ok(manager.is_model_ready(&model_name, refresh.unwrap_or(false)).await)
}

pub async fn init_model_manager_at_startup<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    init_model_manager(app)
        .await
        .map_err(|e| format!("Failed to initialize ModelManager: {}", e))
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
    fn recommended_summary_model_uses_qwen2b_below_effective_16gb_floor() {
        assert_eq!(recommend_summary_model(13), "qwen3.5:2b");
    }

    #[test]
    fn recommended_summary_model_uses_qwen4b_at_effective_16gb_floor() {
        assert_eq!(recommend_summary_model(14), "qwen3.5:4b");
    }

    #[tokio::test]
    async fn concurrent_requests_create_one_model_manager() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        async fn make_manager(
            dir: &std::path::Path,
            created: &AtomicUsize,
        ) -> Result<ModelManager, String> {
            created.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(ModelManager::new(dir.to_path_buf(), None))
        }

        let slot = Mutex::new(None);
        let created = AtomicUsize::new(0);
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = tokio::join!(
            get_or_create_manager(&slot, || make_manager(dir.path(), &created)),
            get_or_create_manager(&slot, || make_manager(dir.path(), &created))
        );
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(created.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(&first, &second));
        assert!(Arc::ptr_eq(&first, slot.lock().await.as_ref().unwrap()));
    }
}
