use crate::notifications::{
    settings::{validate_settings, ConsentManager, NotificationSettings},
    system::SystemNotificationHandler,
    types::{Notification, NotificationPriority, NotificationType},
};
use anyhow::Result;
use log::{error as log_error, info as log_info, warn as log_warn};
use std::sync::Arc;
use tauri::{AppHandle, Runtime};
use tokio::sync::RwLock;

pub struct NotificationManager<R: Runtime> {
    system_handler: Arc<SystemNotificationHandler<R>>,
    consent_manager: Arc<ConsentManager<R>>,
    settings: Arc<RwLock<NotificationSettings>>,
    initialized: Arc<RwLock<bool>>,
}

impl<R: Runtime> NotificationManager<R> {
    pub async fn new(app_handle: AppHandle<R>) -> Result<Self> {
        let system_handler = Arc::new(SystemNotificationHandler::new(app_handle.clone()));
        let consent_manager = Arc::new(ConsentManager::new(app_handle)?);
        let settings = consent_manager
            .get_settings_with_migration()
            .await
            .unwrap_or_default();

        log_info!("NotificationManager created successfully");
        Ok(Self {
            system_handler,
            consent_manager,
            settings: Arc::new(RwLock::new(settings)),
            initialized: Arc::new(RwLock::new(false)),
        })
    }

    pub async fn initialize(&self) -> Result<()> {
        let mut initialized = self.initialized.write().await;
        if *initialized {
            return Ok(());
        }
        log_info!("Initializing notification system...");
        if !self.consent_manager.has_consent().await {
            log_info!("First launch detected, notification consent will be requested by UI");
        }
        if !self.consent_manager.has_system_permission().await {
            match self.system_handler.request_permission().await {
                Ok(granted) => {
                    self.consent_manager.set_system_permission(granted).await?;
                    if granted {
                        log_info!("System notification permission granted");
                    } else {
                        log_warn!("System notification permission was not granted");
                    }
                }
                Err(e) => log_error!("Failed to request notification permission: {e}"),
            }
        }
        *initialized = true;
        log_info!("Notification system initialized successfully");
        Ok(())
    }

    pub async fn show_notification(&self, notification: Notification) -> Result<()> {
        if !*self.initialized.read().await {
            self.initialize().await?;
        }
        let label = notification.notification_type.log_label();
        if !self.should_show_notification(&notification).await {
            log_info!("Notification skipped; type={label}, enabled=false");
            return Ok(());
        }
        log_info!("Notification showing; type={label}, enabled=true");
        self.system_handler.show_notification(notification).await
    }

    pub async fn show_recording_started(&self, meeting_name: Option<String>) -> Result<()> {
        self.show_notification(Notification::recording_started(meeting_name)).await
    }

    pub async fn show_recording_stopped(&self) -> Result<()> {
        self.show_notification(Notification::recording_stopped()).await
    }

    pub async fn show_recording_paused(&self) -> Result<()> {
        self.show_notification(Notification::recording_paused()).await
    }

    pub async fn show_recording_resumed(&self) -> Result<()> {
        self.show_notification(Notification::recording_resumed()).await
    }

    pub async fn show_transcription_complete(&self, file_path: Option<String>) -> Result<()> {
        self.show_notification(Notification::transcription_complete(file_path)).await
    }

    pub async fn show_system_error(&self, error: String) -> Result<()> {
        self.show_notification(Notification::system_error(error)).await
    }

    pub async fn show_test_notification(&self) -> Result<()> {
        self.system_handler
            .show_notification(Notification::test_notification())
            .await
    }

    pub async fn get_settings(&self) -> NotificationSettings {
        self.settings.read().await.clone()
    }

    pub async fn update_settings(&self, new_settings: NotificationSettings) -> Result<()> {
        validate_settings(&new_settings)?;
        self.consent_manager.save_settings(&new_settings).await?;
        *self.settings.write().await = new_settings;
        log_info!("Notification settings updated successfully");
        Ok(())
    }

    pub async fn is_dnd_active(&self) -> bool {
        let settings = self.settings.read().await;
        if settings.manual_dnd_mode {
            return true;
        }
        if settings.respect_do_not_disturb {
            drop(settings);
            self.system_handler.is_dnd_active().await
        } else {
            false
        }
    }

    pub async fn get_system_dnd_status(&self) -> bool {
        self.system_handler.get_system_dnd_status().await
    }

    pub async fn set_manual_dnd(&self, enabled: bool) -> Result<()> {
        self.consent_manager.set_dnd_mode(enabled).await?;
        self.settings.write().await.manual_dnd_mode = enabled;
        log_info!("Manual DND mode set to: {enabled}");
        Ok(())
    }

    pub async fn request_permission(&self) -> Result<bool> {
        let granted = self.system_handler.request_permission().await?;
        self.consent_manager.set_system_permission(granted).await?;
        self.settings.write().await.system_permission_granted = granted;
        Ok(granted)
    }

    pub async fn set_consent(&self, consent: bool) -> Result<()> {
        self.consent_manager.set_consent(consent).await?;
        self.settings.write().await.consent_given = consent;
        log_info!("User consent set to: {consent}");
        Ok(())
    }

    async fn should_show_notification(&self, notification: &Notification) -> bool {
        let (allowed, check_dnd) = {
            let s = self.settings.read().await;
            if !s.consent_given || !s.system_permission_granted {
                return false;
            }
            let p = &s.notification_preferences;
            let enabled = match &notification.notification_type {
                NotificationType::RecordingStarted => p.show_recording_started,
                NotificationType::RecordingStopped => p.show_recording_stopped,
                NotificationType::RecordingPaused => p.show_recording_paused,
                NotificationType::RecordingResumed => p.show_recording_resumed,
                NotificationType::TranscriptionComplete => p.show_transcription_complete,
                NotificationType::MeetingReminder(_) => p.show_meeting_reminders,
                NotificationType::SystemError(_) => p.show_system_errors,
                NotificationType::Test => true,
            };
            (enabled, !matches!(notification.priority, NotificationPriority::Critical))
        };
        if !allowed {
            return false;
        }
        !check_dnd || !self.is_dnd_active().await
    }

    pub async fn clear_notifications(&self) -> Result<()> {
        self.system_handler.clear_notifications().await
    }

    pub async fn is_ready(&self) -> bool {
        *self.initialized.read().await
    }

    pub async fn get_stats(&self) -> NotificationStats {
        let settings = self.settings.read().await.clone();
        NotificationStats {
            consent_given: settings.consent_given,
            system_permission_granted: settings.system_permission_granted,
            manual_dnd_active: settings.manual_dnd_mode,
            system_dnd_active: self.get_system_dnd_status().await,
            recording_notifications_enabled: settings.notification_preferences.show_recording_started,
            meeting_reminders_enabled: settings.notification_preferences.show_meeting_reminders,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct NotificationStats {
    pub consent_given: bool,
    pub system_permission_granted: bool,
    pub manual_dnd_active: bool,
    pub system_dnd_active: bool,
    pub recording_notifications_enabled: bool,
    pub meeting_reminders_enabled: bool,
}
