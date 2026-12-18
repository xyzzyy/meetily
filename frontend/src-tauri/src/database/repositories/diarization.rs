use crate::database::models::DiarizationSetting;
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool};

pub struct DiarizationRepository;

/// Transcript windows loaded from the core database for this meeting.
/// Callers must not accept these values from an unverified client request.
#[derive(Debug, Clone)]
pub struct TranscriptCorrectionWindow {
    pub transcript_id: String,
    pub audio_start_time: Option<f64>,
    pub audio_end_time: Option<f64>,
    pub speaker_source: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingSpeaker {
    pub speaker_id: String,
    pub speaker_label: String,
    pub speaker_color: Option<String>,
    pub segment_count: i64,
    pub verified_segment_count: i64,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSpeakerMetadata {
    pub transcript_id: String,
    pub meeting_id: String,
    pub audio_start_time: Option<f64>,
    pub audio_end_time: Option<f64>,
    pub speaker_id: Option<String>,
    pub speaker_label: Option<String>,
    pub speaker_profile_id: Option<String>,
    pub speaker_source: Option<String>,
    pub speaker_color: Option<String>,
    pub is_overlap: i64,
    pub candidate_speaker_ids: Option<String>,
    pub diarization_status: String,
    pub diarization_method: Option<String>,
    pub diarization_confidence: Option<f64>,
}

impl DiarizationRepository {
    pub async fn get_settings(pool: &SqlitePool) -> Result<DiarizationSetting, sqlx::Error> {
        let existing = sqlx::query_as::<_, DiarizationSetting>(
            "SELECT * FROM diarization_settings WHERE id = '1'",
        )
        .fetch_optional(pool)
        .await?;

        if let Some(settings) = existing {
            return Ok(settings);
        }

        sqlx::query("INSERT INTO diarization_settings (id) VALUES ('1')")
            .execute(pool)
            .await?;

        sqlx::query_as::<_, DiarizationSetting>("SELECT * FROM diarization_settings WHERE id = '1'")
            .fetch_one(pool)
            .await
    }

    pub async fn save_settings(
        pool: &SqlitePool,
        enabled: bool,
        mode: &str,
        show_provisional_labels: bool,
        post_call_refinement_enabled: bool,
        overlap_handling: &str,
        speaker_review_enabled: bool,
        model: crate::database::models::SpeakerModel,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO diarization_settings (
                id, enabled, mode, show_provisional_labels,
                post_call_refinement_enabled, overlap_handling,
                speaker_review_enabled, model, updated_at
             )
             VALUES ('1', ?, ?, ?, ?, ?, ?, ?, CURRENT_TIMESTAMP)
             ON CONFLICT(id) DO UPDATE SET
                enabled = excluded.enabled,
                model = excluded.model,
                mode = excluded.mode,
                show_provisional_labels = excluded.show_provisional_labels,
                post_call_refinement_enabled = excluded.post_call_refinement_enabled,
                overlap_handling = excluded.overlap_handling,
                speaker_review_enabled = excluded.speaker_review_enabled,
                updated_at = CURRENT_TIMESTAMP",
        )
        .bind(enabled as i64)
        .bind(mode)
        .bind(show_provisional_labels as i64)
        .bind(post_call_refinement_enabled as i64)
        .bind(overlap_handling)
        .bind(speaker_review_enabled as i64)
        .bind(model)
        .execute(pool)
        .await?;

        Ok(())
    }

    pub async fn update_transcript_assignment<'e, E>(
        executor: E,
        transcript_id: &str,
        meeting_id: &str,
        audio_start_time: Option<f64>,
        audio_end_time: Option<f64>,
        assignment: &crate::diarization::types::SpeakerAssignment,
    ) -> Result<(), sqlx::Error>
    where
        E: sqlx::Executor<'e, Database = Sqlite>,
    {
        let diarization_status =
            diarization_status_to_database_value(assignment.diarization_status);

        sqlx::query(
            "INSERT INTO transcript_speakers (
                transcript_id, meeting_id, audio_start_time, audio_end_time,
                speaker_id, speaker_label, speaker_profile_id, speaker_source,
                speaker_color, is_overlap, candidate_speaker_ids,
                diarization_status, diarization_method, diarization_confidence,
                published, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, CURRENT_TIMESTAMP)
             ON CONFLICT(transcript_id) DO UPDATE SET
                meeting_id = excluded.meeting_id,
                audio_start_time = excluded.audio_start_time,
                audio_end_time = excluded.audio_end_time,
                speaker_id = excluded.speaker_id,
                speaker_label = excluded.speaker_label,
                speaker_profile_id = excluded.speaker_profile_id,
                speaker_source = excluded.speaker_source,
                speaker_color = excluded.speaker_color,
                is_overlap = excluded.is_overlap,
                candidate_speaker_ids = excluded.candidate_speaker_ids,
                diarization_status = excluded.diarization_status,
                diarization_method = excluded.diarization_method,
                diarization_confidence = excluded.diarization_confidence,
                published = 1,
                updated_at = CURRENT_TIMESTAMP",
        )
        .bind(transcript_id)
        .bind(meeting_id)
        .bind(audio_start_time)
        .bind(audio_end_time)
        .bind(&assignment.speaker_id)
        .bind(&assignment.speaker_label)
        .bind(&assignment.speaker_profile_id)
        .bind(&assignment.speaker_source)
        .bind(&assignment.speaker_color)
        .bind(assignment.is_overlap as i64)
        .bind(serde_json::to_string(&assignment.candidate_speaker_ids).ok())
        .bind(diarization_status)
        .bind(&assignment.diarization_method)
        .bind(assignment.diarization_confidence)
        .execute(executor)
        .await?;

        Ok(())
    }

    pub async fn get_meeting_speakers(
        pool: &SqlitePool,
        meeting_id: &str,
    ) -> Result<Vec<MeetingSpeaker>, sqlx::Error> {
        let mut speakers = sqlx::query_as::<_, MeetingSpeaker>(
            "SELECT
                speaker_id AS speaker_id,
                COALESCE(NULLIF(TRIM(MAX(speaker_label)), ''), speaker_id) AS speaker_label,
                MAX(speaker_color) AS speaker_color,
                COUNT(*) AS segment_count,
                SUM(CASE WHEN diarization_method = 'manual' THEN 1 ELSE 0 END) AS verified_segment_count
             FROM transcript_speakers
             WHERE meeting_id = ?
                AND published = 1
                AND is_overlap = 0
                AND speaker_id IS NOT NULL
                AND TRIM(speaker_id) <> ''
             GROUP BY speaker_id
             ORDER BY MIN(COALESCE(audio_start_time, 0)), speaker_id",
        )
        .bind(meeting_id)
        .fetch_all(pool)
        .await?;
        let choices: Vec<(String, String)> = sqlx::query_as(
            "SELECT speaker_id, color FROM meeting_speaker_colors WHERE meeting_id = ?",
        )
        .bind(meeting_id)
        .fetch_all(pool)
        .await?;
        crate::diarization::colors::apply_colors(&mut speakers, &choices.into_iter().collect());
        Ok(speakers)
    }

    pub async fn set_speaker_color(
        pool: &SqlitePool,
        meeting_id: &str,
        speaker_id: &str,
        color: &str,
    ) -> Result<u64, sqlx::Error> {
        Ok(sqlx::query(
            "INSERT INTO meeting_speaker_colors (meeting_id, speaker_id, color)
             SELECT ?, ?, ? WHERE EXISTS (
                 SELECT 1 FROM transcript_speakers
                 WHERE meeting_id = ? AND speaker_id = ? AND is_overlap = 0 AND published = 1
             ) ON CONFLICT(meeting_id, speaker_id) DO UPDATE SET color = excluded.color",
        )
        .bind(meeting_id)
        .bind(speaker_id)
        .bind(color)
        .bind(meeting_id)
        .bind(speaker_id)
        .execute(pool)
        .await?
        .rows_affected())
    }

    pub async fn rename_speaker(
        pool: &SqlitePool,
        meeting_id: &str,
        speaker_id: &str,
        speaker_label: &str,
    ) -> Result<u64, sqlx::Error> {
        let mut transaction = pool.begin().await?;

        let transcript_result = sqlx::query(
            "UPDATE transcript_speakers
             SET speaker_label = ?, diarization_method = 'manual',
                 updated_at = CURRENT_TIMESTAMP
             WHERE meeting_id = ? AND speaker_id = ? AND is_overlap = 0",
        )
        .bind(speaker_label)
        .bind(meeting_id)
        .bind(speaker_id)
        .execute(&mut *transaction)
        .await?;

        let segment_result = sqlx::query(
            "UPDATE speaker_segments
             SET speaker_label = ?, diarization_method = 'manual'
             WHERE meeting_id = ? AND speaker_id = ? AND is_overlap = 0",
        )
        .bind(speaker_label)
        .bind(meeting_id)
        .bind(speaker_id)
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            "UPDATE meeting_diarization_status
             SET updated_at = CURRENT_TIMESTAMP
             WHERE meeting_id = ?",
        )
        .bind(meeting_id)
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;

        Ok(transcript_result.rows_affected() + segment_result.rows_affected())
    }

    pub async fn merge_speakers(
        pool: &SqlitePool,
        meeting_id: &str,
        source_speaker_ids: &[String],
        target_speaker_id: &str,
        target_label: &str,
    ) -> Result<u64, sqlx::Error> {
        let mut transaction = pool.begin().await?;
        let target_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM transcript_speakers
             WHERE meeting_id = ? AND speaker_id = ? AND published = 1 AND is_overlap = 0)",
        )
        .bind(meeting_id).bind(target_speaker_id).fetch_one(&mut *transaction).await?;
        if !target_exists {
            return Err(sqlx::Error::RowNotFound);
        }
        let target_color: Option<String> = sqlx::query_scalar(
            "SELECT MAX(speaker_color) FROM transcript_speakers
             WHERE meeting_id = ? AND speaker_id = ? AND is_overlap = 0 AND published = 1",
        )
        .bind(meeting_id)
        .bind(target_speaker_id)
        .fetch_one(&mut *transaction)
        .await?;
        let mut updated = 0;
        for source_id in source_speaker_ids {
            if source_id == target_speaker_id {
                continue;
            }
            let changed = sqlx::query(
                "UPDATE transcript_speakers SET
                    speaker_id = ?, speaker_label = ?, speaker_profile_id = NULL,
                    speaker_color = ?, diarization_method = 'manual',
                    updated_at = CURRENT_TIMESTAMP
                 WHERE meeting_id = ? AND speaker_id = ? AND is_overlap = 0",
            )
            .bind(target_speaker_id)
            .bind(target_label)
            .bind(&target_color)
            .bind(meeting_id)
            .bind(source_id)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            updated += changed;
            if changed > 0 {
                super::speaker_profile::SpeakerProfilesRepository::merge_speaker_samples(
                    &mut transaction, meeting_id, source_id, target_speaker_id,
                ).await?;
            }

            sqlx::query(
                "UPDATE speaker_segments SET speaker_id = ?, speaker_label = ?,
                    diarization_method = 'manual'
                 WHERE meeting_id = ? AND speaker_id = ? AND is_overlap = 0",
            )
            .bind(target_speaker_id)
            .bind(target_label)
            .bind(meeting_id)
            .bind(source_id)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(updated)
    }

    pub async fn reassign_transcripts(
        pool: &SqlitePool,
        meeting_id: &str,
        transcript_windows: &[TranscriptCorrectionWindow],
        speaker_id: Option<&str>,
        speaker_label: Option<&str>,
        is_overlap: bool,
        candidate_speaker_ids: &[String],
    ) -> Result<u64, sqlx::Error> {
        let mut transaction = pool.begin().await?;
        let assigned_id = if is_overlap { None } else { speaker_id };
        let target_color: Option<String> = sqlx::query_scalar(
            "SELECT MAX(speaker_color) FROM transcript_speakers
             WHERE meeting_id = ? AND speaker_id = ? AND published = 1",
        )
        .bind(meeting_id)
        .bind(assigned_id)
        .fetch_one(&mut *transaction)
        .await?;
        let candidates = serde_json::to_string(if is_overlap {
            candidate_speaker_ids
        } else {
            &[]
        })
        .unwrap_or_else(|_| "[]".to_string());
        let mut updated = 0;
        for window in transcript_windows {
            // Corrections are the source of truth for voice enrollment. The original
            // speaker_segments remain analysis output and must not supply training audio.
            updated += sqlx::query(
                "INSERT INTO transcript_speakers (
                    transcript_id, meeting_id, audio_start_time, audio_end_time,
                    speaker_id, speaker_label, speaker_profile_id, speaker_source,
                    speaker_color, is_overlap, candidate_speaker_ids,
                    diarization_status, diarization_method, diarization_confidence,
                    published, updated_at
                 ) VALUES (?, ?, ?, ?, ?, ?, NULL, ?, ?, ?, ?, 'final', 'manual', 1.0,
                           1, CURRENT_TIMESTAMP)
                 ON CONFLICT(transcript_id) DO UPDATE SET
                    audio_start_time = excluded.audio_start_time,
                    audio_end_time = excluded.audio_end_time,
                    speaker_id = excluded.speaker_id,
                    speaker_label = excluded.speaker_label,
                    speaker_profile_id = NULL,
                    speaker_source = COALESCE(excluded.speaker_source,
                                              transcript_speakers.speaker_source),
                    speaker_color = excluded.speaker_color,
                    is_overlap = excluded.is_overlap,
                    candidate_speaker_ids = excluded.candidate_speaker_ids,
                    diarization_status = 'final', diarization_method = 'manual',
                    diarization_confidence = 1.0, published = 1,
                    updated_at = CURRENT_TIMESTAMP
                 WHERE transcript_speakers.meeting_id = excluded.meeting_id",
            )
            .bind(&window.transcript_id)
            .bind(meeting_id)
            .bind(window.audio_start_time)
            .bind(window.audio_end_time)
            .bind(assigned_id)
            .bind(if is_overlap {
                Some("Multiple speakers")
            } else {
                speaker_label
            })
            .bind(&window.speaker_source)
            .bind(&target_color)
            .bind(is_overlap as i64)
            .bind(&candidates)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
        }
        transaction.commit().await?;
        Ok(updated)
    }

    pub async fn get_transcript_metadata(
        pool: &SqlitePool,
        transcript_ids: &[String],
    ) -> Result<Vec<TranscriptSpeakerMetadata>, sqlx::Error> {
        if transcript_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut rows: Vec<TranscriptSpeakerMetadata> = Vec::with_capacity(transcript_ids.len());
        for chunk in transcript_ids.chunks(500) {
            let mut builder = sqlx::QueryBuilder::<Sqlite>::new(
                "SELECT transcript_id, meeting_id, audio_start_time, audio_end_time, \
                 speaker_id, speaker_label, speaker_profile_id, speaker_source, \
                 speaker_color, is_overlap, candidate_speaker_ids, diarization_status, \
                 diarization_method, diarization_confidence FROM transcript_speakers \
                 WHERE published = 1 AND transcript_id IN (",
            );
            let mut separated = builder.separated(", ");
            for id in chunk {
                separated.push_bind(id);
            }
            separated.push_unseparated(")");
            rows.extend(builder.build_query_as::<TranscriptSpeakerMetadata>().fetch_all(pool).await?);
        }
        let meetings: std::collections::BTreeSet<_> =
            rows.iter().map(|row| row.meeting_id.clone()).collect();
        for meeting_id in meetings {
            let colors: std::collections::HashMap<_, _> =
                Self::get_meeting_speakers(pool, &meeting_id)
                    .await?
                    .into_iter()
                    .map(|speaker| (speaker.speaker_id, speaker.speaker_color))
                    .collect();
            for row in rows.iter_mut().filter(|row| row.meeting_id == meeting_id) {
                if let Some(color) = row.speaker_id.as_ref().and_then(|id| colors.get(id)) {
                    row.speaker_color = color.clone();
                }
            }
        }
        Ok(rows)
    }

    pub async fn delete_meeting_data(
        pool: &SqlitePool,
        meeting_id: &str,
    ) -> Result<(), sqlx::Error> {
        let mut transaction = pool.begin().await?;
        for table in [
            "transcript_speakers",
            "meeting_speaker_colors",
            "speaker_segments",
            "meeting_diarization_status",
            "diarization_runs",
            "enhancement_publications",
            "enhancement_reviews",
        ] {
            let query = format!("DELETE FROM {table} WHERE meeting_id = ?");
            sqlx::query(&query)
                .bind(meeting_id)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await
    }
}

pub(crate) fn diarization_status_to_database_value(
    status: crate::diarization::types::DiarizationStatus,
) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "none".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn speaker_model_defaults_and_round_trips() {
        use crate::database::models::SpeakerModel;
        let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./speaker-migrations").run(&pool).await.unwrap();
        assert_eq!(DiarizationRepository::get_settings(&pool).await.unwrap().model, SpeakerModel::Wespeaker);
        for model in [SpeakerModel::NemotronInt8, SpeakerModel::NemotronFp16, SpeakerModel::Pyannote, SpeakerModel::Wespeaker] {
            DiarizationRepository::save_settings(&pool, true, "live_plus_post_call", true, true,
                "multiple_speakers", true, model).await.unwrap();
            let saved = DiarizationRepository::get_settings(&pool).await.unwrap();
            assert_eq!(saved.model, model);
            let raw: String = sqlx::query_scalar("SELECT model FROM diarization_settings").fetch_one(&pool).await.unwrap();
            assert_eq!(serde_json::to_value(model).unwrap(), raw);
        }
    }
}
