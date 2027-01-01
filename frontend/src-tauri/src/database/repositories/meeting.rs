use crate::api::{MeetingDetails, MeetingTranscript};
use crate::database::models::{MeetingModel, Transcript};
use chrono::Utc;
use log::{error, info};
use sqlx::{Error as SqlxError, SqliteConnection, SqlitePool};

pub struct MeetingsRepository;

fn validate_id(meeting_id: &str) -> Result<(), SqlxError> {
    if meeting_id.trim().is_empty() {
        return Err(SqlxError::Protocol("meeting_id cannot be empty".into()));
    }
    Ok(())
}

impl MeetingsRepository {
    pub async fn get_meetings(pool: &SqlitePool) -> Result<Vec<MeetingModel>, sqlx::Error> {
        let meetings =
            sqlx::query_as::<_, MeetingModel>("SELECT * FROM meetings ORDER BY created_at DESC")
                .fetch_all(pool)
                .await?;
        Ok(meetings)
    }

    pub async fn delete_meeting(pool: &SqlitePool, meeting_id: &str) -> Result<bool, SqlxError> {
        validate_id(meeting_id)?;

        let mut transaction = pool.begin().await?;

        match delete_meeting_with_transaction(&mut transaction, meeting_id).await {
            Ok(success) => {
                if success {
                    transaction.commit().await?;
                    info!(
                        "Successfully deleted meeting {} and all associated data",
                        meeting_id
                    );
                    Ok(true)
                } else {
                    transaction.rollback().await?;
                    Ok(false)
                }
            }
            Err(e) => {
                let _ = transaction.rollback().await;
                error!("Failed to delete meeting {}: {}", meeting_id, e);
                Err(e)
            }
        }
    }

    pub async fn get_meeting(
        pool: &SqlitePool,
        meeting_id: &str,
    ) -> Result<Option<MeetingDetails>, SqlxError> {
        validate_id(meeting_id)?;

        let mut transaction = pool.begin().await?;

        // Get meeting details
        let meeting: Option<MeetingModel> = sqlx::query_as(
            "SELECT id, title, created_at, updated_at, folder_path FROM meetings WHERE id = ?",
        )
        .bind(meeting_id)
        .fetch_optional(&mut *transaction)
        .await?;

        let Some(meeting) = meeting else {
            transaction.rollback().await?;
            return Err(SqlxError::RowNotFound);
        };
        let transcripts =
            sqlx::query_as::<_, Transcript>("SELECT * FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time, rowid")
                .bind(meeting_id)
                .fetch_all(&mut *transaction)
                .await?;
        transaction.commit().await?;

        let meeting_transcripts = transcripts
            .into_iter()
            .map(|t| MeetingTranscript {
                id: t.id,
                text: t.transcript,
                timestamp: t.timestamp,
                audio_start_time: t.audio_start_time,
                audio_end_time: t.audio_end_time,
                duration: t.duration,
                speaker_id: None,
                speaker_label: None,
                speaker_profile_id: None,
                speaker_source: None,
                speaker_color: None,
                is_overlap: None,
                candidate_speaker_ids: None,
                diarization_status: None,
                diarization_method: None,
                diarization_confidence: None,
            })
            .collect::<Vec<_>>();

        Ok(Some(MeetingDetails {
            id: meeting.id,
            title: meeting.title,
            created_at: meeting.created_at.0.to_rfc3339(),
            updated_at: meeting.updated_at.0.to_rfc3339(),
            transcripts: meeting_transcripts,
        }))
    }

    /// Get meeting metadata without transcripts (for pagination)
    pub async fn get_meeting_metadata(
        pool: &SqlitePool,
        meeting_id: &str,
    ) -> Result<Option<MeetingModel>, SqlxError> {
        validate_id(meeting_id)?;

        let meeting: Option<MeetingModel> = sqlx::query_as(
            "SELECT id, title, created_at, updated_at, folder_path FROM meetings WHERE id = ?",
        )
        .bind(meeting_id)
        .fetch_optional(pool)
        .await?;

        Ok(meeting)
    }

    /// Get meeting transcripts with pagination support
    pub async fn get_meeting_transcripts_paginated(
        pool: &SqlitePool,
        meeting_id: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Transcript>, i64), SqlxError> {
        validate_id(meeting_id)?;

        // Get total count of transcripts for this meeting
        let total: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM transcripts WHERE meeting_id = ?")
            .bind(meeting_id)
            .fetch_one(pool)
            .await?;

        // Get paginated transcripts ordered by audio_start_time
        let transcripts = sqlx::query_as::<_, Transcript>(
            "SELECT * FROM transcripts
             WHERE meeting_id = ?
             ORDER BY audio_start_time, rowid
             LIMIT ? OFFSET ?",
        )
        .bind(meeting_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;

        Ok((transcripts, total.0))
    }

    pub async fn update_meeting_title(
        pool: &SqlitePool,
        meeting_id: &str,
        new_title: &str,
    ) -> Result<bool, SqlxError> {
        validate_id(meeting_id)?;

        let result = sqlx::query("UPDATE meetings SET title = ?, updated_at = ? WHERE id = ?")
            .bind(new_title)
            .bind(Utc::now().naive_utc())
            .bind(meeting_id)
            .execute(pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub(super) async fn replace_default_title(
        conn: &mut SqliteConnection,
        meeting_id: &str,
        new_title: &str,
    ) -> Result<(), SqlxError> {
        // Summary completion already holds the SQLite write lock. Check the
        // current title here so a rename during generation takes precedence.
        let title: Option<String> = sqlx::query_scalar("SELECT title FROM meetings WHERE id = ?")
            .bind(meeting_id)
            .fetch_optional(&mut *conn)
            .await?;
        let Some(title) = title else {
            return Ok(());
        };
        // There is no title origin flag. A manual title in either exact
        // recording timestamp format is indistinguishable from a default.
        let is_default = ["Meeting %d_%m_%y_%H_%M_%S", "Meeting %Y-%m-%d_%H-%M-%S"]
            .iter()
            .any(|format| {
                chrono::NaiveDateTime::parse_from_str(&title, format)
                    .is_ok_and(|date| date.format(format).to_string() == title)
            });
        if !is_default {
            return Ok(());
        }

        sqlx::query("UPDATE meetings SET title = ?, updated_at = ? WHERE id = ?")
            .bind(new_title)
            .bind(Utc::now())
            .bind(meeting_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }
}

async fn delete_meeting_with_transaction(
    transaction: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<bool, SqlxError> {
    // Check if meeting exists
    let meeting_exists: Option<(i64,)> = sqlx::query_as("SELECT 1 FROM meetings WHERE id = ?")
        .bind(meeting_id)
        .fetch_optional(&mut *transaction)
        .await?;

    if meeting_exists.is_none() {
        error!("Meeting {} not found for deletion", meeting_id);
        return Ok(false);
    }

    for query in [
        "DELETE FROM transcript_chunks WHERE meeting_id = ?",
        "DELETE FROM summary_processes WHERE meeting_id = ?",
        "DELETE FROM transcripts WHERE meeting_id = ?",
    ] {
        sqlx::query(query)
            .bind(meeting_id)
            .execute(&mut *transaction)
            .await?;
    }

    let result = sqlx::query("DELETE FROM meetings WHERE id = ?")
        .bind(meeting_id)
        .execute(&mut *transaction)
        .await?;

    Ok(result.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rows_without_audio_times_keep_their_saved_order() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('m1', 'Old', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')")
            .execute(&pool)
            .await
            .unwrap();
        // IDs sort in the opposite order to how the rows were saved.
        for (id, text) in [("c", "first"), ("b", "second"), ("a", "third")] {
            sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp) VALUES (?, 'm1', ?, '09:00')")
                .bind(id)
                .bind(text)
                .execute(&pool)
                .await
                .unwrap();
        }

        let (page, total) =
            MeetingsRepository::get_meeting_transcripts_paginated(&pool, "m1", 2, 0).await.unwrap();
        assert_eq!(total, 3);
        assert_eq!(page.iter().map(|row| row.transcript.as_str()).collect::<Vec<_>>(), ["first", "second"]);
        let meeting = MeetingsRepository::get_meeting(&pool, "m1").await.unwrap().unwrap();
        assert_eq!(
            meeting.transcripts.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
            ["first", "second", "third"]
        );

        assert!(MeetingsRepository::get_meeting(&pool, "missing").await.is_err());
        assert!(!MeetingsRepository::delete_meeting(&pool, "missing").await.unwrap());
        assert!(MeetingsRepository::delete_meeting(&pool, "m1").await.unwrap());
        assert!(MeetingsRepository::get_meetings(&pool).await.unwrap().is_empty());
    }
}
