// database/repositories/speaker_profile.rs
//
// CRUD for persistent voice profiles (speaker identification).
// Embeddings are stored as f32 little-endian BLOBs.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Error as SqlxError, FromRow, SqlitePool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct SpeakerProfileRow {
    pub id: String,
    pub name: String,
    pub embedding: Vec<u8>,
    pub model_version: String,
    pub sample_count: i64,
    pub speech_seconds: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerProfile {
    pub id: String,
    pub name: String,
    #[serde(skip)]
    pub embedding: Vec<f32>,
    pub model_version: String,
    pub sample_count: i64,
    pub speech_seconds: f64,
}

pub fn embedding_to_blob(embedding: &[f32]) -> Vec<u8> {
    embedding.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub fn blob_to_embedding(blob: &[u8]) -> Vec<f32> {
    blob.chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

/// Blend a new voice sample into an existing voiceprint, weighting each by the
/// seconds of speech behind it, and re-normalize so cosine matching still works.
pub fn blend_embeddings(
    existing: &[f32],
    existing_seconds: f64,
    sample: &[f32],
    sample_seconds: f64,
) -> Vec<f32> {
    let existing_weight = existing_seconds.max(0.0) as f32;
    let sample_weight = sample_seconds.max(0.0) as f32;
    let mut blended: Vec<f32> = existing
        .iter()
        .zip(sample)
        .map(|(a, b)| a * existing_weight + b * sample_weight)
        .collect();
    let norm = blended.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        blended.iter_mut().for_each(|v| *v /= norm);
    }
    blended
}

/// Where a voice sample came from, so the same meeting speaker is never added
/// to a profile twice.
pub struct SampleSource<'a> {
    pub meeting_id: &'a str,
    pub speaker_id: &'a str,
}

/// One meeting speaker's contribution to a remembered voice.
#[derive(Debug, Clone, FromRow)]
pub struct ProfileSample {
    pub meeting_id: String,
    pub speaker_id: String,
    pub speech_seconds: f64,
    /// False for contributions that can't be separated from the blend.
    pub removable: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleRemoval {
    /// The voiceprint was rebuilt from the remaining samples.
    Recalculated,
    /// No samples remained, so the remembered voice was forgotten.
    Forgotten,
}

pub struct SpeakerProfilesRepository;

impl SpeakerProfilesRepository {
    pub async fn list(pool: &SqlitePool) -> Result<Vec<SpeakerProfile>, SqlxError> {
        let rows = sqlx::query_as::<_, SpeakerProfileRow>(
            "SELECT id, name, embedding, model_version, sample_count, speech_seconds
             FROM speaker_profiles ORDER BY name",
        )
        .fetch_all(pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| SpeakerProfile {
                id: r.id,
                name: r.name,
                embedding: blob_to_embedding(&r.embedding),
                model_version: r.model_version,
                sample_count: r.sample_count,
                speech_seconds: r.speech_seconds,
            })
            .collect())
    }

    /// Create a profile from one meeting speaker's voice and record that sample.
    pub async fn create_from_sample(
        pool: &SqlitePool,
        name: &str,
        embedding: &[f32],
        model_version: &str,
        sample_count: i64,
        speech_seconds: f64,
        source: SampleSource<'_>,
    ) -> Result<String, SqlxError> {
        let id = format!("speaker-{}", Uuid::new_v4());
        let now = Utc::now();
        let mut transaction = pool.begin().await?;
        sqlx::query(
            "INSERT INTO speaker_profiles (
                id, name, embedding, model_version, sample_count,
                speech_seconds, created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(name)
        .bind(embedding_to_blob(embedding))
        .bind(model_version)
        .bind(sample_count)
        .bind(speech_seconds)
        .bind(now)
        .bind(now)
        .execute(&mut *transaction)
        .await?;
        Self::record_sample(&mut transaction, &id, &source, embedding, sample_count, speech_seconds).await?;
        transaction.commit().await?;
        Ok(id)
    }

    /// Add one meeting speaker's voice to an existing profile.
    ///
    /// Returns `false` without changing anything if that speaker already
    /// contributed to the profile.
    pub async fn add_sample(
        pool: &SqlitePool,
        profile_id: &str,
        embedding: &[f32],
        model_version: &str,
        sample_count: i64,
        speech_seconds: f64,
        source: SampleSource<'_>,
    ) -> Result<bool, SqlxError> {
        let mut transaction = pool.begin().await?;
        let already_added: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM speaker_profile_samples
             WHERE profile_id = ? AND meeting_id = ? AND speaker_id = ?",
        )
        .bind(profile_id)
        .bind(source.meeting_id)
        .bind(source.speaker_id)
        .fetch_optional(&mut *transaction)
        .await?;
        if already_added.is_some() {
            return Ok(false);
        }
        let row = sqlx::query_as::<_, SpeakerProfileRow>(
            "SELECT id, name, embedding, model_version, sample_count, speech_seconds
             FROM speaker_profiles WHERE id = ?",
        )
        .bind(profile_id)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(SqlxError::RowNotFound)?;
        if row.model_version != model_version {
            return Err(SqlxError::Protocol(format!(
                "Remembered voice uses speaker model {}, but this sample uses {}",
                row.model_version, model_version
            )));
        }
        let blended = blend_embeddings(
            &blob_to_embedding(&row.embedding),
            row.speech_seconds,
            embedding,
            speech_seconds,
        );
        sqlx::query(
            "UPDATE speaker_profiles
             SET embedding = ?, sample_count = sample_count + ?,
                 speech_seconds = speech_seconds + ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(embedding_to_blob(&blended))
        .bind(sample_count)
        .bind(speech_seconds)
        .bind(Utc::now())
        .bind(profile_id)
        .execute(&mut *transaction)
        .await?;
        Self::record_sample(&mut transaction, profile_id, &source, embedding, sample_count, speech_seconds).await?;
        transaction.commit().await?;
        Ok(true)
    }

    async fn record_sample(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        profile_id: &str,
        source: &SampleSource<'_>,
        embedding: &[f32],
        sample_count: i64,
        speech_seconds: f64,
    ) -> Result<(), SqlxError> {
        sqlx::query(
            "INSERT INTO speaker_profile_samples (
                profile_id, meeting_id, speaker_id, embedding, sample_count, speech_seconds
             ) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(profile_id)
        .bind(source.meeting_id)
        .bind(source.speaker_id)
        .bind(embedding_to_blob(embedding))
        .bind(sample_count)
        .bind(speech_seconds)
        .execute(&mut **transaction)
        .await?;
        Ok(())
    }

    /// Keep sample ownership with the surviving meeting speaker after a merge.
    /// The profile already contains both contributions, so its totals and
    /// blended voiceprint must not change or be counted again.
    pub async fn merge_speaker_samples(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        meeting_id: &str,
        source_id: &str,
        target_id: &str,
    ) -> Result<(), SqlxError> {
        let sources: Vec<(String, Option<Vec<u8>>, i64, f64)> = sqlx::query_as(
            "SELECT profile_id, embedding, sample_count, speech_seconds
             FROM speaker_profile_samples WHERE meeting_id = ? AND speaker_id = ?",
        )
        .bind(meeting_id).bind(source_id).fetch_all(&mut **transaction).await?;
        for (profile_id, source_embedding, source_count, source_seconds) in sources {
            let target: Option<(Option<Vec<u8>>, i64, f64)> = sqlx::query_as(
                "SELECT embedding, sample_count, speech_seconds FROM speaker_profile_samples
                 WHERE profile_id = ? AND meeting_id = ? AND speaker_id = ?",
            )
            .bind(&profile_id).bind(meeting_id).bind(target_id)
            .fetch_optional(&mut **transaction).await?;
            if let Some((target_embedding, target_count, target_seconds)) = target {
                let embedding = match (source_embedding, target_embedding) {
                    (Some(source), Some(target)) => Some(embedding_to_blob(&blend_embeddings(
                        &blob_to_embedding(&target), target_seconds,
                        &blob_to_embedding(&source), source_seconds,
                    ))),
                    (Some(embedding), None) | (None, Some(embedding)) => Some(embedding),
                    (None, None) => None,
                };
                sqlx::query(
                    "UPDATE speaker_profile_samples SET embedding = ?, sample_count = ?, speech_seconds = ?
                     WHERE profile_id = ? AND meeting_id = ? AND speaker_id = ?",
                )
                .bind(embedding).bind(source_count + target_count).bind(source_seconds + target_seconds)
                .bind(&profile_id).bind(meeting_id).bind(target_id)
                .execute(&mut **transaction).await?;
                sqlx::query(
                    "DELETE FROM speaker_profile_samples WHERE profile_id = ? AND meeting_id = ? AND speaker_id = ?",
                )
                .bind(&profile_id).bind(meeting_id).bind(source_id)
                .execute(&mut **transaction).await?;
            } else {
                sqlx::query(
                    "UPDATE speaker_profile_samples SET speaker_id = ?
                     WHERE profile_id = ? AND meeting_id = ? AND speaker_id = ?",
                )
                .bind(target_id).bind(&profile_id).bind(meeting_id).bind(source_id)
                .execute(&mut **transaction).await?;
            }
        }
        Ok(())
    }

    /// The meeting speakers that contributed to a remembered voice, newest first.
    pub async fn list_samples(
        pool: &SqlitePool,
        profile_id: &str,
    ) -> Result<Vec<ProfileSample>, SqlxError> {
        sqlx::query_as::<_, ProfileSample>(
            "SELECT meeting_id, speaker_id, speech_seconds, embedding IS NOT NULL AS removable,
                    created_at
             FROM speaker_profile_samples WHERE profile_id = ?
             ORDER BY created_at DESC, meeting_id, speaker_id",
        )
        .bind(profile_id)
        .fetch_all(pool)
        .await
    }

    /// Remove one meeting speaker's contribution from a remembered voice and
    /// rebuild the blended voiceprint from the samples that remain.
    ///
    /// Removing the last sample with a voiceprint forgets the voice. The meeting
    /// speaker keeps its name but is no longer linked to the remembered voice.
    pub async fn remove_sample(
        pool: &SqlitePool,
        profile_id: &str,
        source: SampleSource<'_>,
    ) -> Result<SampleRemoval, SqlxError> {
        let mut transaction = pool.begin().await?;
        let removed = sqlx::query(
            "DELETE FROM speaker_profile_samples
             WHERE profile_id = ? AND meeting_id = ? AND speaker_id = ?",
        )
        .bind(profile_id)
        .bind(source.meeting_id)
        .bind(source.speaker_id)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if removed == 0 {
            return Err(SqlxError::RowNotFound);
        }
        for table in ["transcript_speakers", "speaker_segments"] {
            sqlx::query(&format!(
                "UPDATE {table} SET speaker_profile_id = NULL
                 WHERE speaker_profile_id = ? AND meeting_id = ? AND speaker_id = ?"
            ))
            .bind(profile_id)
            .bind(source.meeting_id)
            .bind(source.speaker_id)
            .execute(&mut *transaction)
            .await?;
        }

        let remaining: Vec<(Vec<u8>, i64, f64)> = sqlx::query_as(
            "SELECT embedding, sample_count, speech_seconds FROM speaker_profile_samples
             WHERE profile_id = ? AND embedding IS NOT NULL",
        )
        .bind(profile_id)
        .fetch_all(&mut *transaction)
        .await?;
        let outcome = if remaining.is_empty() {
            for statement in [
                "DELETE FROM speaker_profile_samples WHERE profile_id = ?",
                "UPDATE transcript_speakers SET speaker_profile_id = NULL WHERE speaker_profile_id = ?",
                "UPDATE speaker_segments SET speaker_profile_id = NULL WHERE speaker_profile_id = ?",
                "DELETE FROM speaker_profiles WHERE id = ?",
            ] {
                sqlx::query(statement).bind(profile_id).execute(&mut *transaction).await?;
            }
            SampleRemoval::Forgotten
        } else {
            let mut embedding: Vec<f32> = Vec::new();
            let mut seconds = 0.0;
            let mut samples = 0;
            for (blob, sample_count, sample_seconds) in &remaining {
                let sample = blob_to_embedding(blob);
                embedding = if embedding.is_empty() {
                    sample
                } else {
                    blend_embeddings(&embedding, seconds, &sample, *sample_seconds)
                };
                seconds += sample_seconds;
                samples += sample_count;
            }
            sqlx::query(
                "UPDATE speaker_profiles
                 SET embedding = ?, sample_count = ?, speech_seconds = ?, updated_at = ?
                 WHERE id = ?",
            )
            .bind(embedding_to_blob(&embedding))
            .bind(samples)
            .bind(seconds)
            .bind(Utc::now())
            .bind(profile_id)
            .execute(&mut *transaction)
            .await?;
            SampleRemoval::Recalculated
        };
        transaction.commit().await?;
        Ok(outcome)
    }

    /// Find a remembered voice by name, ignoring case (Unicode-aware) and surrounding spaces.
    /// If several share the name, the one with the most speech wins.
    pub async fn find_by_name(
        pool: &SqlitePool,
        name: &str,
    ) -> Result<Option<SpeakerProfile>, SqlxError> {
        let wanted = name.trim().to_lowercase();
        // Scan only lightweight (id, name) ordered by speech_seconds DESC so we skip
        // loading embedding BLOBs for non-matching rows while keeping Unicode case folding.
        let candidates: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, name FROM speaker_profiles ORDER BY speech_seconds DESC",
        )
        .fetch_all(pool)
        .await?;
        let Some((matched_id, _)) = candidates
            .into_iter()
            .find(|(_, candidate)| candidate.trim().to_lowercase() == wanted)
        else {
            return Ok(None);
        };
        let row = sqlx::query_as::<_, SpeakerProfileRow>(
            "SELECT id, name, embedding, model_version, sample_count, speech_seconds
             FROM speaker_profiles
             WHERE id = ?",
        )
        .bind(&matched_id)
        .fetch_optional(pool)
        .await?;
        Ok(row.map(|row| SpeakerProfile {
            id: row.id,
            name: row.name,
            embedding: blob_to_embedding(&row.embedding),
            model_version: row.model_version,
            sample_count: row.sample_count,
            speech_seconds: row.speech_seconds,
        }))
    }

    /// Merge remembered voices that share a name (ignoring case and spacing)
    /// and speaker model into one, blending their voiceprints by speech.
    ///
    /// Earlier builds created a new profile every time a voice was remembered,
    /// so the same person could appear several times. Transcript rows and
    /// sample records move to the surviving profile. Returns how many
    /// duplicate profiles were removed.
    pub async fn merge_duplicate_names(pool: &SqlitePool) -> Result<usize, SqlxError> {
        // Lightweight scan without embedding BLOBs using Rust Unicode case folding.
        let keys: Vec<(String, String)> =
            sqlx::query_as("SELECT name, model_version FROM speaker_profiles")
                .fetch_all(pool)
                .await?;
        let mut seen = std::collections::HashSet::with_capacity(keys.len());
        let has_duplicates = keys
            .into_iter()
            .any(|(name, model_version)| !seen.insert((name.trim().to_lowercase(), model_version)));
        if !has_duplicates {
            return Ok(0);
        }
        let mut groups = std::collections::BTreeMap::<(String, String), Vec<SpeakerProfile>>::new();
        for profile in Self::list(pool).await? {
            groups
                .entry((profile.name.trim().to_lowercase(), profile.model_version.clone()))
                .or_default()
                .push(profile);
        }
        let mut removed = 0;
        for (_, mut group) in groups.into_iter().filter(|(_, group)| group.len() > 1) {
            // Keep the profile with the most speech; ties keep the first listed.
            group.sort_by(|a, b| b.speech_seconds.total_cmp(&a.speech_seconds));
            let keep = group.remove(0);
            let mut embedding = keep.embedding.clone();
            let mut seconds = keep.speech_seconds;
            let mut samples = keep.sample_count;
            let mut transaction = pool.begin().await?;
            for duplicate in &group {
                embedding = blend_embeddings(&embedding, seconds, &duplicate.embedding, duplicate.speech_seconds);
                seconds += duplicate.speech_seconds;
                samples += duplicate.sample_count;
                for statement in [
                    "UPDATE OR IGNORE speaker_profile_samples SET profile_id = ? WHERE profile_id = ?",
                    "DELETE FROM speaker_profile_samples WHERE profile_id = ?2 AND ?1 IS NOT NULL",
                    "UPDATE transcript_speakers SET speaker_profile_id = ? WHERE speaker_profile_id = ?",
                    "UPDATE speaker_segments SET speaker_profile_id = ? WHERE speaker_profile_id = ?",
                ] {
                    sqlx::query(statement)
                        .bind(&keep.id)
                        .bind(&duplicate.id)
                        .execute(&mut *transaction)
                        .await?;
                }
                sqlx::query("DELETE FROM speaker_profiles WHERE id = ?")
                    .bind(&duplicate.id)
                    .execute(&mut *transaction)
                    .await?;
                removed += 1;
            }
            sqlx::query(
                "UPDATE speaker_profiles
                 SET embedding = ?, sample_count = ?, speech_seconds = ?, updated_at = ?
                 WHERE id = ?",
            )
            .bind(embedding_to_blob(&embedding))
            .bind(samples)
            .bind(seconds)
            .bind(Utc::now())
            .bind(&keep.id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
        }
        Ok(removed)
    }

    pub async fn rename(pool: &SqlitePool, id: &str, name: &str) -> Result<(), SqlxError> {
        let name = name.trim();
        let wanted = name.to_lowercase();
        // Check and write in one transaction so a concurrent edit cannot
        // introduce a duplicate between the name check and the update.
        let mut transaction = pool.begin().await?;
        let other_names: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM speaker_profiles WHERE id != ?",
        )
        .bind(id)
        .fetch_all(&mut *transaction)
        .await?;
        if other_names.iter().any(|other| other.trim().to_lowercase() == wanted) {
            return Err(SqlxError::Protocol(
                "A remembered voice already uses this name. Please choose a different name.".to_string(),
            ));
        }
        sqlx::query("UPDATE speaker_profiles SET name = ?, updated_at = ? WHERE id = ?")
            .bind(name)
            .bind(Utc::now())
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn delete(pool: &SqlitePool, id: &str) -> Result<(), SqlxError> {
        // Speakers keep their names but are no longer linked to the voice,
        // matching what removing a voice's last recording does.
        let mut transaction = pool.begin().await?;
        for statement in [
            "DELETE FROM speaker_profile_samples WHERE profile_id = ?",
            "UPDATE transcript_speakers SET speaker_profile_id = NULL WHERE speaker_profile_id = ?",
            "UPDATE speaker_segments SET speaker_profile_id = NULL WHERE speaker_profile_id = ?",
            "DELETE FROM speaker_profiles WHERE id = ?",
        ] {
            sqlx::query(statement).bind(id).execute(&mut *transaction).await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn get(pool: &SqlitePool, id: &str) -> Result<Option<SpeakerProfile>, SqlxError> {
        let row = sqlx::query_as::<_, SpeakerProfileRow>(
            "SELECT id, name, embedding, model_version, sample_count, speech_seconds
             FROM speaker_profiles WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;

        Ok(row.map(|row| SpeakerProfile {
            id: row.id,
            name: row.name,
            embedding: blob_to_embedding(&row.embedding),
            model_version: row.model_version,
            sample_count: row.sample_count,
            speech_seconds: row.speech_seconds,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_roundtrip_and_blending() {
        let embedding = vec![0.5f32, -1.25, 3.75, 0.0];
        assert_eq!(blob_to_embedding(&embedding_to_blob(&embedding)), embedding);
        let blended = blend_embeddings(&[1.0, 0.0], 30.0, &[0.0, 1.0], 10.0);
        let norm = blended.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
        assert!((blended[0] / blended[1] - 3.0).abs() < 1e-5);
    }

    #[tokio::test]
    async fn unicode_case_folding_matches_and_merges_speaker_profiles() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./speaker-migrations").run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO speaker_profiles (id, name, embedding, model_version, sample_count, speech_seconds)
             VALUES ('p1', 'Élodie', ?, 'v1', 2, 20.0), ('p2', 'élodie', ?, 'v1', 1, 10.0)",
        )
        .bind(embedding_to_blob(&[1.0, 0.0]))
        .bind(embedding_to_blob(&[0.0, 1.0]))
        .execute(&pool)
        .await
        .unwrap();

        let found = SpeakerProfilesRepository::find_by_name(&pool, "  élodie ")
            .await
            .unwrap()
            .expect("should match Unicode-cased profile");
        assert_eq!(found.id, "p1");
        assert_eq!(SpeakerProfilesRepository::merge_duplicate_names(&pool).await.unwrap(), 1);
    }
}
