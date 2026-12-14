use crate::notifications::{
    manager::NotificationManager,
    settings::{ConsentManager, NotificationSettings},
    types::Notification,
};
use anyhow::Result;
use log::{error as log_error, info as log_info};
use std::sync::Arc;
use tauri::{AppHandle, Runtime, State, Wry};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::RwLock;

pub type NotificationManagerState<R> = Arc<RwLock<Option<NotificationManager<R>>>>;

const NOT_INITIALIZED: &str = "Notification manager not initialized";

macro_rules! with_manager {
    ($state:expr, |$m:ident| $body:expr) => {{
        let lock = $state.read().await;
        match lock.as_ref() {
            Some($m) => $body,
            None => Err(NOT_INITIALIZED.to_string()),
        }
    }};
}

async fn show_fallback_notification<R: Runtime>(
    app_handle: &AppHandle<R>,
    kind: &str,
    enabled: impl FnOnce(&NotificationSettings) -> bool,
    body: String,
) -> Result<()> {
    let settings = ConsentManager::new(app_handle.clone())?
        .load_settings()
        .await
        .unwrap_or_default();
    if !enabled(&settings) {
        log_info!("Notification skipped; type={kind}, enabled=false");
        return Ok(());
    }
    log_info!("Notification fallback; type={kind}, outcome=attempting");
    app_handle
        .notification()
        .builder()
        .title("Meetily")
        .body(body)
        .show()
        .map(|_| log_info!("Notification fallback; type={kind}, outcome=shown"))
        .map_err(|e| {
            log_error!("Notification fallback; type={kind}, outcome=failed");
            anyhow::anyhow!("Failed to show notification: {e}")
        })
}

pub async fn initialize_notification_manager<R: Runtime>(
    app_handle: AppHandle<R>,
) -> Result<NotificationManager<R>> {
    log_info!("Initializing notification manager...");
    let manager = NotificationManager::new(app_handle).await?;
    manager.initialize().await?;
    log_info!("Notification manager initialized successfully");
    Ok(manager)
}

#[tauri::command]
pub async fn get_notification_settings(
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<NotificationSettings, String> {
    with_manager!(manager_state, |m| Ok(m.get_settings().await))
}

#[tauri::command]
pub async fn set_notification_settings(
    settings: NotificationSettings,
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<(), String> {
    with_manager!(manager_state, |m| {
        m.update_settings(settings)
            .await
            .map_err(|e| format!("Failed to update settings: {e}"))
    })
}

#[tauri::command]
pub async fn request_notification_permission(
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<bool, String> {
    with_manager!(manager_state, |m| {
        m.request_permission()
            .await
            .map_err(|e| format!("Failed to request permission: {e}"))
    })
}

#[tauri::command]
pub async fn show_notification(
    notification: Notification,
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<(), String> {
    log_info!(
        "Notification requested; type={}, outcome=attempting",
        notification.notification_type.log_label()
    );
    with_manager!(manager_state, |m| {
        m.show_notification(notification)
            .await
            .map_err(|e| format!("Failed to show notification: {e}"))
    })
}

#[tauri::command]
pub async fn show_test_notification(
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<(), String> {
    with_manager!(manager_state, |m| {
        m.show_test_notification()
            .await
            .map_err(|e| format!("Failed to show test notification: {e}"))
    })
}

#[tauri::command]
pub async fn is_dnd_active(
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<bool, String> {
    with_manager!(manager_state, |m| Ok(m.is_dnd_active().await))
}

#[tauri::command]
pub async fn get_system_dnd_status(
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<bool, String> {
    with_manager!(manager_state, |m| Ok(m.get_system_dnd_status().await))
}

#[tauri::command]
pub async fn set_manual_dnd(
    enabled: bool,
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<(), String> {
    with_manager!(manager_state, |m| {
        m.set_manual_dnd(enabled)
            .await
            .map_err(|e| format!("Failed to set manual DND: {e}"))
    })
}

#[tauri::command]
pub async fn set_notification_consent(
    consent: bool,
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<(), String> {
    with_manager!(manager_state, |m| {
        m.set_consent(consent)
            .await
            .map_err(|e| format!("Failed to set consent: {e}"))
    })
}

#[tauri::command]
pub async fn clear_notifications(
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<(), String> {
    with_manager!(manager_state, |m| {
        m.clear_notifications()
            .await
            .map_err(|e| format!("Failed to clear notifications: {e}"))
    })
}

#[tauri::command]
pub async fn is_notification_system_ready(
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<bool, String> {
    let lock = manager_state.read().await;
    Ok(match lock.as_ref() {
        Some(manager) => manager.is_ready().await,
        None => false,
    })
}

#[tauri::command]
pub async fn initialize_notification_manager_manual(
    app: AppHandle<Wry>,
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<(), String> {
    if manager_state.read().await.is_some() {
        return Ok(());
    }
    let manager = initialize_notification_manager(app).await.map_err(|e| {
        log_error!("Failed to initialize notification manager manually: {e}");
        format!("Failed to initialize notification manager: {e}")
    })?;
    *manager_state.write().await = Some(manager);
    Ok(())
}

#[tauri::command]
pub async fn test_notification_with_auto_consent(
    app: AppHandle<Wry>,
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<(), String> {
    if manager_state.read().await.is_none() {
        initialize_notification_manager_manual(app, manager_state.clone())
            .await
            .map_err(|e| format!("Failed to initialize manager: {e}"))?;
    }
    with_manager!(manager_state, |m| {
        let _ = m.set_consent(true).await;
        let _ = m.request_permission().await;
        m.show_test_notification()
            .await
            .map_err(|e| format!("Failed to show test notification: {e}"))
    })
}

#[tauri::command]
pub async fn get_notification_stats(
    manager_state: State<'_, NotificationManagerState<Wry>>,
) -> Result<serde_json::Value, String> {
    with_manager!(manager_state, |m| {
        serde_json::to_value(m.get_stats().await)
            .map_err(|e| format!("Failed to serialize stats: {e}"))
    })
}

pub async fn show_recording_started_notification<R: Runtime>(
    app_handle: &AppHandle<R>,
    manager_state: &NotificationManagerState<R>,
    meeting_name: Option<String>,
) -> Result<()> {
    log_info!("Notification attempt; type=recording_started");
    if let Some(manager) = manager_state.read().await.as_ref() {
        return manager.show_recording_started(meeting_name).await;
    }

    match initialize_notification_manager(app_handle.clone()).await {
        Ok(manager) => {
            *manager_state.write().await = Some(manager);
            if let Some(manager) = manager_state.read().await.as_ref() {
                manager.show_recording_started(meeting_name).await
            } else {
                Ok(())
            }
        }
        Err(_) => {
            log_error!("Notification initialization failed; type=recording_started");
            let body = match meeting_name {
                Some(name) => format!("Recording started for meeting: {name}"),
                None => "Recording has started. Please inform others in the meeting that you are recording.".to_string(),
            };
            show_fallback_notification(
                app_handle,
                "recording_started",
                |s| s.notification_preferences.show_recording_started,
                body,
            )
            .await
        }
    }
}

pub async fn show_recording_stopped_notification<R: Runtime>(
    app_handle: &AppHandle<R>,
    manager_state: &NotificationManagerState<R>,
) -> Result<()> {
    if let Some(manager) = manager_state.read().await.as_ref() {
        return manager.show_recording_stopped().await;
    }
    show_fallback_notification(
        app_handle,
        "recording_stopped",
        |s| s.notification_preferences.show_recording_stopped,
        "Recording has stopped".to_string(),
    )
    .await
}

pub async fn show_recording_paused_notification(
    manager_state: &NotificationManagerState<Wry>,
) -> Result<()> {
    if let Some(manager) = manager_state.read().await.as_ref() {
        manager.show_recording_paused().await
    } else {
        Ok(())
    }
}

pub async fn show_recording_resumed_notification(
    manager_state: &NotificationManagerState<Wry>,
) -> Result<()> {
    if let Some(manager) = manager_state.read().await.as_ref() {
        manager.show_recording_resumed().await
    } else {
        Ok(())
    }
}

pub async fn show_transcription_complete_notification(
    manager_state: &NotificationManagerState<Wry>,
    file_path: Option<String>,
) -> Result<()> {
    if let Some(manager) = manager_state.read().await.as_ref() {
        manager.show_transcription_complete(file_path).await
    } else {
        Ok(())
    }
}

pub async fn show_system_error_notification(
    manager_state: &NotificationManagerState<Wry>,
    error: String,
) -> Result<()> {
    if let Some(manager) = manager_state.read().await.as_ref() {
        manager.show_system_error(error).await
    } else {
        Ok(())
    }
}
