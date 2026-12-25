use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct MeetingModel {
    pub id: String,
    pub title: String,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    pub folder_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::Type)]
#[sqlx(transparent)]
pub struct DateTimeUtc(pub DateTime<Utc>);

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct Transcript {
    pub id: String,
    pub meeting_id: String,
    pub transcript: String,
    pub timestamp: String,
    pub summary: Option<String>,
    pub action_items: Option<String>,
    pub key_points: Option<String>,
    // Recording-relative timestamps for audio-transcript synchronization
    pub audio_start_time: Option<f64>,
    pub audio_end_time: Option<f64>,
    pub duration: Option<f64>,
}

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct SummaryProcess {
    pub meeting_id: String,
    pub status: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub error: Option<String>,
    pub result: Option<String>, // JSON
    pub start_time: Option<chrono::DateTime<chrono::Utc>>,
    pub end_time: Option<chrono::DateTime<chrono::Utc>>,
    pub metadata: Option<String>, // JSON
}

// API keys are read by column name in SettingsRepository, so they stay out of
// these rows.
#[derive(Debug, Clone, FromRow)]
pub struct Setting {
    pub provider: String,
    pub model: String,
    #[sqlx(rename = "whisperModel")]
    pub whisper_model: String,
    #[sqlx(rename = "ollamaEndpoint")]
    pub ollama_endpoint: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TranscriptSetting {
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase", type_name = "TEXT")]
pub enum SpeakerModel {
    #[default]
    Wespeaker,
    Pyannote,
    NemotronInt8,
    NemotronFp16,
}

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct DiarizationSetting {
    pub model: SpeakerModel,
    pub enabled: i64,
    pub mode: String,
    pub show_provisional_labels: i64,
    pub post_call_refinement_enabled: i64,
}
