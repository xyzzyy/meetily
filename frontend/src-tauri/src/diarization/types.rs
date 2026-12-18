use serde::{Deserialize, Serialize};

pub fn should_show_live_labels(enabled: bool, mode: &str, show_labels: bool) -> bool {
    enabled && mode == "live_plus_post_call" && show_labels
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiarizationStatus {
    #[default]
    None,
    Provisional,
    Final,
    FallbackToLive,
    Failed,
    NeedsReview,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerSegment {
    pub meeting_id: String,
    pub source: String,
    pub start_time: f64,
    pub end_time: f64,
    pub speaker_id: Option<String>,
    pub speaker_label: Option<String>,
    #[serde(default)]
    pub speaker_profile_id: Option<String>,
    #[serde(default)]
    pub candidate_speaker_ids: Vec<String>,
    pub confidence: Option<f64>,
    pub is_overlap: bool,
    pub diarization_status: DiarizationStatus,
    pub diarization_method: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptWindow {
    pub transcript_id: String,
    pub audio_start_time: Option<f64>,
    pub audio_end_time: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeakerAssignment {
    pub speaker_id: Option<String>,
    pub speaker_label: Option<String>,
    pub speaker_profile_id: Option<String>,
    pub speaker_source: Option<String>,
    pub speaker_color: Option<String>,
    pub is_overlap: bool,
    pub candidate_speaker_ids: Vec<String>,
    pub diarization_status: DiarizationStatus,
    pub diarization_method: Option<String>,
    pub diarization_confidence: Option<f64>,
}

impl SpeakerAssignment {
    pub fn unknown(status: DiarizationStatus, method: Option<impl Into<String>>) -> Self {
        Self {
            speaker_label: Some("Unknown speaker".to_string()),
            diarization_status: status,
            diarization_method: method.map(Into::into),
            ..Self::default()
        }
    }

    pub fn overlap(confidence: f64, status: DiarizationStatus, method: impl Into<String>) -> Self {
        Self {
            speaker_label: Some("Multiple speakers".to_string()),
            speaker_color: Some("#f97316".to_string()),
            is_overlap: true,
            diarization_status: status,
            diarization_method: Some(method.into()),
            diarization_confidence: Some(confidence),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_labels_require_all_three_settings() {
        assert!(should_show_live_labels(true, "live_plus_post_call", true));
        assert!(!should_show_live_labels(false, "live_plus_post_call", true));
        assert!(!should_show_live_labels(true, "post_call_only", true));
        assert!(!should_show_live_labels(true, "off", true));
        assert!(!should_show_live_labels(true, "live_plus_post_call", false));
    }

    #[test]
    fn diarization_status_serializes_as_snake_case() {
        let json = serde_json::to_string(&DiarizationStatus::FallbackToLive).unwrap();
        assert_eq!(json, "\"fallback_to_live\"");
    }

    #[test]
    fn overlap_assignment_uses_multiple_speakers_label() {
        let assignment =
            SpeakerAssignment::overlap(0.91, DiarizationStatus::Provisional, "fluid_audio_online");

        assert_eq!(assignment.speaker_id, None);
        assert_eq!(
            assignment.speaker_label.as_deref(),
            Some("Multiple speakers")
        );
        assert!(assignment.is_overlap);
        assert_eq!(
            assignment.diarization_status,
            DiarizationStatus::Provisional
        );
        assert_eq!(
            assignment.diarization_method.as_deref(),
            Some("fluid_audio_online")
        );
    }

    #[test]
    fn overlap_assignment_preserves_confidence() {
        let assignment =
            SpeakerAssignment::overlap(0.91, DiarizationStatus::Provisional, "fluid_audio_online");

        assert_eq!(assignment.diarization_confidence, Some(0.91));
    }

    #[test]
    fn unknown_assignment_accepts_string_method() {
        let assignment =
            SpeakerAssignment::unknown(DiarizationStatus::NeedsReview, Some("unit_test"));

        assert_eq!(assignment.diarization_method, Some("unit_test".to_string()));
    }

    #[test]
    fn unknown_assignment_accepts_no_method() {
        let assignment = SpeakerAssignment::unknown(DiarizationStatus::NeedsReview, None::<String>);

        assert_eq!(assignment.diarization_method, None);
    }
}
