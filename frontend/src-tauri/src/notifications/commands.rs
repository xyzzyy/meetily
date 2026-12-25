use crate::notifications::{manager::NotificationManager, settings::NotificationSettings};

use log::{error, warn};
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime, State, Wry};
use tokio::sync::RwLock;

/// Shared notification manager. It is `None` until the startup task has created it.
pub type NotificationManagerState<R> = Arc<RwLock<Option<NotificationManager<R>>>>;

/// Get notification settings
#[tauri::command]
pub async fn get_notification_settings(
    manager_state: State<'_, NotificationManagerState<Wry>>
) -> Result<NotificationSettings, String> {
    let manager_lock = manager_state.read().await;
    if let Some(manager) = manager_lock.as_ref() {
        Ok(manager.get_settings().await)
    } else {
        Err("Notification manager not initialized".to_string())
    }
}

/// Set notification settings
#[tauri::command]
pub async fn set_notification_settings(
    settings: NotificationSettings,
    manager_state: State<'_, NotificationManagerState<Wry>>
) -> Result<(), String> {
    let manager_lock = manager_state.read().await;
    if let Some(manager) = manager_lock.as_ref() {
        manager.update_settings(settings).await
            .map_err(|e| format!("Failed to update settings: {}", e))
    } else {
        Err("Notification manager not initialized".to_string())
    }
}

/// Failures are only logged: a notification must not fail the recording command.
pub async fn show_recording_started_notification<R: Runtime>(
    app: &AppHandle<R>,
    meeting_name: Option<String>,
) {
    let manager_state = app.state::<NotificationManagerState<R>>();
    let manager_lock = manager_state.read().await;
    let Some(manager) = manager_lock.as_ref() else {
        warn!("Notification skipped; type=recording_started, manager is not ready");
        return;
    };
    if let Err(e) = manager.show_recording_started(meeting_name).await {
        error!("Failed to show recording started notification: {e}");
    }
}

/// Failures are only logged: a notification must not fail the recording command.
pub async fn show_recording_stopped_notification<R: Runtime>(app: &AppHandle<R>) {
    let manager_state = app.state::<NotificationManagerState<R>>();
    let manager_lock = manager_state.read().await;
    let Some(manager) = manager_lock.as_ref() else {
        warn!("Notification skipped; type=recording_stopped, manager is not ready");
        return;
    };
    if let Err(e) = manager.show_recording_stopped().await {
        error!("Failed to show recording stopped notification: {e}");
    }
}
