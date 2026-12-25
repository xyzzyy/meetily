use crate::notifications::settings::{NotificationSettings, SettingsStore};
use anyhow::Result;
use log::{info, warn};
use tauri::{AppHandle, Runtime};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::RwLock;

/// Shows notifications that the user has enabled.
pub struct NotificationManager<R: Runtime> {
    app_handle: AppHandle<R>,
    store: SettingsStore,
    settings: RwLock<NotificationSettings>,
}

impl<R: Runtime> NotificationManager<R> {
    pub async fn new(app_handle: AppHandle<R>) -> Result<Self> {
        let store = SettingsStore::open()?;
        let settings = store.load().await.unwrap_or_else(|e| {
            warn!("Could not load notification settings, using defaults: {e}");
            NotificationSettings::default()
        });

        Ok(Self {
            app_handle,
            store,
            settings: RwLock::new(settings),
        })
    }

    pub async fn show_recording_started(&self, meeting_name: Option<String>) -> Result<()> {
        let enabled = self.settings.read().await.notification_preferences.show_recording_started;
        let body = match meeting_name {
            Some(name) => format!("Recording started for meeting: {name}"),
            None => "Recording has started. Please inform others in the meeting that you are recording.".to_string(),
        };
        self.show("recording_started", enabled, &body)
    }

    pub async fn show_recording_stopped(&self) -> Result<()> {
        let enabled = self.settings.read().await.notification_preferences.show_recording_stopped;
        self.show("recording_stopped", enabled, "Recording has been stopped and saved")
    }

    /// `kind` is for the log. The body can hold a meeting name, so it is not logged.
    fn show(&self, kind: &str, enabled: bool, body: &str) -> Result<()> {
        if enabled {
            self.app_handle
                .notification()
                .builder()
                .title("Meetily")
                .body(body)
                .show()?;
        }
        info!("Notification handled; type={kind}, enabled={enabled}");
        Ok(())
    }

    pub async fn get_settings(&self) -> NotificationSettings {
        self.settings.read().await.clone()
    }

    pub async fn update_settings(&self, new_settings: NotificationSettings) -> Result<()> {
        self.store.save(&new_settings).await?;
        *self.settings.write().await = new_settings;
        Ok(())
    }
}
