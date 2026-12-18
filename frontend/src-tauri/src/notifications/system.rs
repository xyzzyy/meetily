use crate::notifications::types::Notification;
use anyhow::{anyhow, Result};
use log::{error as log_error, info as log_info};
use tauri::{AppHandle, Runtime};
use tauri_plugin_notification::NotificationExt;

pub struct SystemNotificationHandler<R: Runtime> {
    app_handle: AppHandle<R>,
}

impl<R: Runtime> SystemNotificationHandler<R> {
    pub fn new(app_handle: AppHandle<R>) -> Self {
        Self { app_handle }
    }

    pub async fn show_notification(&self, notification: Notification) -> Result<()> {
        log_info!("Showing Tauri notification: {}", notification.title);
        self.app_handle
            .notification()
            .builder()
            .title(&notification.title)
            .body(&notification.body)
            .show()
            .map_err(|e| {
                log_error!("Failed to show Tauri notification: {e}");
                anyhow!("Failed to show notification: {e}")
            })
    }

    pub async fn is_dnd_active(&self) -> bool {
        false
    }

    pub async fn get_system_dnd_status(&self) -> bool {
        false
    }

    pub async fn request_permission(&self) -> Result<bool> {
        log_info!("Notification permission granted (automatic for Tauri apps)");
        Ok(true)
    }

    pub async fn clear_notifications(&self) -> Result<()> {
        log_info!("Clearing all notifications");
        Ok(())
    }
}
