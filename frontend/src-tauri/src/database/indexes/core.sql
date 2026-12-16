-- Add missing indexes on high-traffic transcript and meeting queries.
CREATE INDEX IF NOT EXISTS idx_transcripts_meeting_start
    ON transcripts(meeting_id, audio_start_time, id);

CREATE INDEX IF NOT EXISTS idx_meetings_created_at
    ON meetings(created_at DESC);
