use serde::{Deserialize, Serialize};
use anyhow::{anyhow, Result};
use log::info;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationSettings {
    /// Enable recording lifecycle notifications (start/stop/pause/resume)
    pub recording_notifications: bool,

    /// Enable time-based meeting reminders
    pub time_based_reminders: bool,

    /// Enable meeting reminders based on calendar events
    pub meeting_reminders: bool,

    /// Respect system Do Not Disturb settings
    pub respect_do_not_disturb: bool,

    /// Enable notification sounds
    pub notification_sound: bool,

    /// System notification permission has been granted
    pub system_permission_granted: bool,

    /// User has completed the initial notification setup
    pub consent_given: bool,

    /// Manual DND mode (user-controlled)
    pub manual_dnd_mode: bool,

    /// Notification preferences for different types
    pub notification_preferences: NotificationPreferences,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationPreferences {
    /// Show recording started notifications
    pub show_recording_started: bool,

    /// Show recording stopped notifications
    pub show_recording_stopped: bool,

    /// Show recording paused notifications
    pub show_recording_paused: bool,

    /// Show recording resumed notifications
    pub show_recording_resumed: bool,

    /// Show transcription complete notifications
    pub show_transcription_complete: bool,

    /// Show meeting reminder notifications
    pub show_meeting_reminders: bool,

    /// Show system error notifications
    pub show_system_errors: bool,

    /// Minutes before meeting to show reminder (0 = disabled)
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
            meeting_reminder_minutes: vec![15, 5], // 15 minutes and 5 minutes before
        }
    }
}

/// The settings file. Official Meetily uses the same file, so keep every field
/// in it, including those that this app does not read.
pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn open() -> Result<Self> {
        let folder = dirs::config_dir()
            .ok_or_else(|| anyhow!("Could not find config directory"))?
            .join("meetily");
        std::fs::create_dir_all(&folder)?;
        Ok(Self {
            path: folder.join("notifications.json"),
        })
    }

    pub async fn load(&self) -> Result<NotificationSettings> {
        if !self.path.exists() {
            info!("No notification settings file found, using defaults");
            return Ok(NotificationSettings::default());
        }
        let content = tokio::fs::read_to_string(&self.path).await?;
        Ok(serde_json::from_str(&content)?)
    }

    pub async fn save(&self, settings: &NotificationSettings) -> Result<()> {
        let content = serde_json::to_string_pretty(settings)?;
        tokio::fs::write(&self.path, content).await?;
        info!("Saved notification settings to disk");
        Ok(())
    }
}
