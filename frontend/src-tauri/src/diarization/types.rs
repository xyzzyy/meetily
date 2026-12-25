use serde::{Deserialize, Serialize};

pub fn should_show_live_labels(enabled: bool, mode: &str, show_labels: bool) -> bool {
    enabled && mode == "live_plus_post_call" && show_labels
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiarizationStatus {
    None,
    Provisional,
    Final,
    FallbackToLive,
    Failed,
    NeedsReview,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
}
