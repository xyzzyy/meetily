use super::types::{DiarizationStatus, SpeakerAssignment, SpeakerSegment, TranscriptWindow};

pub fn assign_speaker_to_transcript(
    transcript: &TranscriptWindow,
    segments: &[SpeakerSegment],
    min_overlap_ratio: f64,
    method: &str,
) -> SpeakerAssignment {
    let Some(transcript_start) = transcript.audio_start_time else {
        return SpeakerAssignment::unknown(
            DiarizationStatus::NeedsReview,
            Some(method.to_string()),
        );
    };
    let Some(transcript_end) = transcript.audio_end_time else {
        return SpeakerAssignment::unknown(
            DiarizationStatus::NeedsReview,
            Some(method.to_string()),
        );
    };

    let transcript_duration = (transcript_end - transcript_start).max(0.0);
    if transcript_duration == 0.0 {
        return SpeakerAssignment::unknown(
            DiarizationStatus::NeedsReview,
            Some(method.to_string()),
        );
    }

    let min_overlap_ratio = normalize_min_overlap_ratio(min_overlap_ratio);
    let mut best_overlap_segment: Option<(&SpeakerSegment, f64)> = None;
    let mut best_speaker_segment: Option<(&SpeakerSegment, f64)> = None;

    for segment in segments {
        let overlap_start = transcript_start.max(segment.start_time);
        let overlap_end = transcript_end.min(segment.end_time);
        let overlap = (overlap_end - overlap_start).max(0.0);
        if overlap <= 0.0 {
            continue;
        }

        let ratio = overlap / transcript_duration;
        if ratio < min_overlap_ratio {
            continue;
        }

        if segment.is_overlap {
            match best_overlap_segment {
                Some((_, best_overlap)) if best_overlap >= overlap => {}
                _ => best_overlap_segment = Some((segment, overlap)),
            }
        } else {
            match best_speaker_segment {
                Some((_, best_overlap)) if best_overlap >= overlap => {}
                _ => best_speaker_segment = Some((segment, overlap)),
            }
        }
    }

    if let Some((segment, _)) = best_overlap_segment {
        let mut assignment = SpeakerAssignment::overlap(
            segment.confidence.unwrap_or(0.0),
            segment.diarization_status,
            method.to_string(),
        );
        assignment.speaker_source = Some(segment.source.clone());
        assignment.candidate_speaker_ids = segment.candidate_speaker_ids.clone();
        return assignment;
    }

    let Some((segment, _)) = best_speaker_segment else {
        return SpeakerAssignment::unknown(
            DiarizationStatus::NeedsReview,
            Some(method.to_string()),
        );
    };

    SpeakerAssignment {
        speaker_id: segment.speaker_id.clone(),
        speaker_label: segment
            .speaker_label
            .clone()
            .or_else(|| Some("Unknown speaker".to_string())),
        speaker_profile_id: segment.speaker_profile_id.clone(),
        speaker_source: Some(segment.source.clone()),
        speaker_color: None,
        is_overlap: false,
        candidate_speaker_ids: segment.candidate_speaker_ids.clone(),
        diarization_status: segment.diarization_status,
        diarization_method: Some(method.to_string()),
        diarization_confidence: segment.confidence,
    }
}

fn normalize_min_overlap_ratio(ratio: f64) -> f64 {
    if ratio.is_nan() {
        1.0
    } else {
        ratio.clamp(0.0, 1.0)
    }
}
