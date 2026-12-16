-- Add missing indexes on high-traffic speaker and diarization queries.
CREATE INDEX IF NOT EXISTS idx_transcript_speakers_meeting_speaker
    ON transcript_speakers(meeting_id, speaker_id);

CREATE INDEX IF NOT EXISTS idx_transcript_speakers_profile
    ON transcript_speakers(speaker_profile_id);

CREATE INDEX IF NOT EXISTS idx_speaker_segments_meeting_speaker
    ON speaker_segments(meeting_id, speaker_id);

CREATE INDEX IF NOT EXISTS idx_speaker_segments_profile
    ON speaker_segments(speaker_profile_id);

CREATE INDEX IF NOT EXISTS idx_speaker_profile_samples_meeting_speaker
    ON speaker_profile_samples(meeting_id, speaker_id);
