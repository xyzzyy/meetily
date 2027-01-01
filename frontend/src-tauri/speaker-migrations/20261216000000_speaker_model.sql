ALTER TABLE diarization_settings ADD COLUMN model TEXT NOT NULL DEFAULT 'wespeaker'
    CHECK (model IN ('wespeaker', 'pyannote', 'nemotronInt8', 'nemotronFp16'));
