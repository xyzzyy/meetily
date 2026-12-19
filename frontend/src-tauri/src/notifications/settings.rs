use anyhow::{anyhow, Result};
use log::info as log_info;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tauri::{AppHandle, Runtime};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationSettings {
    pub recording_notifications: bool,
    pub time_based_reminders: bool,
    pub meeting_reminders: bool,
    pub respect_do_not_disturb: bool,
    pub notification_sound: bool,
    pub system_permission_granted: bool,
    pub consent_given: bool,
    pub manual_dnd_mode: bool,
    pub notification_preferences: NotificationPreferences,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationPreferences {
    pub show_recording_started: bool,
    pub show_recording_stopped: bool,
    pub show_recording_paused: bool,
    pub show_recording_resumed: bool,
    pub show_transcription_complete: bool,
    pub show_meeting_reminders: bool,
    pub show_system_errors: bool,
    pub meeting_reminder_minutes: Vec<u64>,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            recording_notifications: true,
            time_based_reminders: true,
            meeting_reminders: true,
            respect_do_not_disturb: true,
            notification_sound: true,
            system_permission_granted: false,
            consent_given: false,
            manual_dnd_mode: false,
            notification_preferences: NotificationPreferences::default(),
        }
    }
}

impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            show_recording_started: false,
            show_recording_stopped: false,
            show_recording_paused: true,
            show_recording_resumed: true,
            show_transcription_complete: true,
            show_meeting_reminders: true,
            show_system_errors: true,
            meeting_reminder_minutes: vec![15, 5],
        }
    }
}

pub struct ConsentManager<R: Runtime> {
    _app_handle: AppHandle<R>,
    settings_path: PathBuf,
}

impl<R: Runtime> ConsentManager<R> {
    pub fn new(app_handle: AppHandle<R>) -> Result<Self> {
        let mut path = dirs::config_dir().ok_or_else(|| anyhow!("Could not find config directory"))?;
        path.push("meetily");
        path.push("notifications.json");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(Self { _app_handle: app_handle, settings_path: path })
    }

    pub async fn load_settings(&self) -> Result<NotificationSettings> {
        if !self.settings_path.exists() {
            return Ok(NotificationSettings::default());
        }
        let content = tokio::fs::read_to_string(&self.settings_path).await?;
        Ok(serde_json::from_str(&content)?)
    }

    pub async fn save_settings(&self, settings: &NotificationSettings) -> Result<()> {
        tokio::fs::write(&self.settings_path, serde_json::to_string_pretty(settings)?).await?;
        log_info!("Saved notification settings to disk");
        Ok(())
    }

    async fn modify(&self, f: impl FnOnce(&mut NotificationSettings)) -> Result<()> {
        let mut settings = self.load_settings().await.unwrap_or_default();
        f(&mut settings);
        self.save_settings(&settings).await
    }

    pub async fn has_consent(&self) -> bool {
        self.load_settings().await.map(|s| s.consent_given).unwrap_or(false)
    }

    pub async fn has_system_permission(&self) -> bool {
        self.load_settings().await.map(|s| s.system_permission_granted).unwrap_or(false)
    }

    pub async fn set_consent(&self, consent: bool) -> Result<()> {
        self.modify(|s| s.consent_given = consent).await
    }

    pub async fn set_system_permission(&self, granted: bool) -> Result<()> {
        self.modify(|s| s.system_permission_granted = granted).await
    }

    pub async fn set_dnd_mode(&self, enabled: bool) -> Result<()> {
        self.modify(|s| s.manual_dnd_mode = enabled).await
    }

    pub async fn get_settings_with_migration(&self) -> Result<NotificationSettings> {
        let settings = self.load_settings().await.unwrap_or_default();
        self.save_settings(&settings).await?;
        Ok(settings)
    }
}

pub fn get_default_settings() -> NotificationSettings {
    NotificationSettings::default()
}

pub fn validate_settings(settings: &NotificationSettings) -> Result<()> {
    if settings.notification_preferences.meeting_reminder_minutes.iter().any(|&m| m > 1440) {
        return Err(anyhow!("Meeting reminder cannot be more than 24 hours (1440 minutes)"));
    }
    Ok(())
}
