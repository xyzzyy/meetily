use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notification {
    pub id: Option<String>,
    pub title: String,
    pub body: String,
    pub notification_type: NotificationType,
    pub priority: NotificationPriority,
    pub timeout: NotificationTimeout,
    pub icon: Option<String>,
    pub sound: bool,
    pub actions: Vec<NotificationAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NotificationType {
    RecordingStarted,
    RecordingStopped,
    RecordingPaused,
    RecordingResumed,
    TranscriptionComplete,
    MeetingReminder(u64),
    SystemError(String),
    Test,
}

impl NotificationType {
    pub fn log_label(&self) -> &'static str {
        match self {
            Self::RecordingStarted => "recording_started",
            Self::RecordingStopped => "recording_stopped",
            Self::RecordingPaused => "recording_paused",
            Self::RecordingResumed => "recording_resumed",
            Self::TranscriptionComplete => "transcription_complete",
            Self::MeetingReminder(_) => "meeting_reminder",
            Self::SystemError(_) => "system_error",
            Self::Test => "test",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum NotificationPriority {
    Low,
    #[default]
    Normal,
    High,
    Critical,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum NotificationTimeout {
    Never,
    Seconds(u64),
    #[default]
    Default,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationAction {
    pub id: String,
    pub title: String,
    pub action_type: NotificationActionType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NotificationActionType {
    Button,
    Reply,
}

impl Notification {
    pub fn new(title: impl Into<String>, body: impl Into<String>, notification_type: NotificationType) -> Self {
        Self {
            id: None,
            title: title.into(),
            body: body.into(),
            notification_type,
            priority: NotificationPriority::Normal,
            timeout: NotificationTimeout::Default,
            icon: None,
            sound: true,
            actions: vec![],
        }
    }

    pub fn with_priority(mut self, priority: NotificationPriority) -> Self {
        self.priority = priority;
        self
    }

    pub fn with_timeout(mut self, timeout: NotificationTimeout) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn recording_started(meeting_name: Option<String>) -> Self {
        let body = match meeting_name {
            Some(name) => format!("Recording started for meeting: {name}"),
            None => "Recording has started. Please inform others in the meeting that you are recording.".to_string(),
        };
        Self::new("Meetily", body, NotificationType::RecordingStarted)
            .with_priority(NotificationPriority::High)
            .with_timeout(NotificationTimeout::Seconds(5))
    }

    pub fn recording_stopped() -> Self {
        Self::new("Meetily", "Recording has been stopped and saved", NotificationType::RecordingStopped)
            .with_timeout(NotificationTimeout::Seconds(3))
    }

    pub fn recording_paused() -> Self {
        Self::new("Meetily", "Recording has been paused", NotificationType::RecordingPaused)
            .with_timeout(NotificationTimeout::Seconds(3))
    }

    pub fn recording_resumed() -> Self {
        Self::new("Meetily", "Recording has been resumed", NotificationType::RecordingResumed)
            .with_timeout(NotificationTimeout::Seconds(3))
    }

    pub fn transcription_complete(file_path: Option<String>) -> Self {
        let body = match file_path {
            Some(path) => format!("Transcription completed and saved to: {path}"),
            None => "Transcription has been completed".to_string(),
        };
        Self::new("Meetily", body, NotificationType::TranscriptionComplete)
            .with_timeout(NotificationTimeout::Seconds(5))
    }

    pub fn system_error(error: impl Into<String>) -> Self {
        let error_string = error.into();
        Self::new("Meetily Error", error_string.clone(), NotificationType::SystemError(error_string))
            .with_priority(NotificationPriority::Critical)
            .with_timeout(NotificationTimeout::Never)
    }

    pub fn test_notification() -> Self {
        Self::new(
            "Meetily",
            "This is a test notification to verify the system is working correctly",
            NotificationType::Test,
        )
        .with_timeout(NotificationTimeout::Seconds(5))
    }
}

#[cfg(test)]
mod tests {
    use super::NotificationType;

    #[test]
    fn system_error_log_label_omits_payload() {
        assert_eq!(
            NotificationType::SystemError("SYSTEM_ERROR_SECRET".into()).log_label(),
            "system_error"
        );
    }
}
