use crate::api::{TranscriptSearchResult, TranscriptSegment};
use chrono::Utc;
use futures_util::TryStreamExt;
use sqlx::{Connection, Error as SqlxError, SqlitePool};
use log::{error, info};
use uuid::Uuid;

pub struct TranscriptsRepository;

impl TranscriptsRepository {
    /// Saves a meeting and its transcript segments in one transaction.
    /// Returns false, and changes nothing, when the meeting already exists.
    pub async fn save_transcript(
        pool: &SqlitePool,
        meeting_id: &str,
        meeting_title: &str,
        transcripts: &[TranscriptSegment],
        folder_path: Option<String>,
    ) -> Result<bool, SqlxError> {
        let mut conn = pool.acquire().await?;
        let mut transaction = conn.begin().await?;

        let now = Utc::now();

        // 1. Create the new meeting
        let result = sqlx::query(
            "INSERT INTO meetings (id, title, created_at, updated_at, folder_path) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(id) DO NOTHING",
        )
        .bind(meeting_id)
        .bind(meeting_title)
        .bind(now)
        .bind(now)
        .bind(&folder_path)
        .execute(&mut *transaction)
        .await;

        match result {
            Err(e) => {
                error!("Failed to create meeting with id: {}", meeting_id);
                transaction.rollback().await?;
                return Err(e);
            }
            Ok(inserted) if inserted.rows_affected() == 0 => {
                info!("Meeting {} is already saved", meeting_id);
                transaction.rollback().await?;
                return Ok(false);
            }
            Ok(_) => {}
        }

        info!("Successfully created meeting with id: {}", meeting_id);

        // 2. Save each transcript segment with audio timing fields
        for segment in transcripts {
            let transcript_id = format!("transcript-{}", Uuid::new_v4());
            let result = sqlx::query(
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&transcript_id)
            .bind(meeting_id)
            .bind(&segment.text)
            .bind(&segment.timestamp)
            .bind(segment.audio_start_time)
            .bind(segment.audio_end_time)
            .bind(segment.duration)
            .execute(&mut *transaction)
            .await;

            if let Err(e) = result {
                error!("Failed to save transcript segment for meeting {}", meeting_id);
                transaction.rollback().await?;
                return Err(e);
            }
        }

        info!(
            "Successfully saved {} transcript segments for meeting {}",
            transcripts.len(),
            meeting_id
        );

        // Commit the transaction
        transaction.commit().await?;

        Ok(true)
    }

    /// Searches for a query string within the transcripts.
    /// It returns a list of matching transcripts with context.
    pub async fn search_transcripts(
        pool: &SqlitePool,
        query: &str,
    ) -> Result<Vec<TranscriptSearchResult>, SqlxError> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let folded_query: String = query.chars().flat_map(fold_case).collect();

        // SQLite only folds ASCII letters. It can preselect rows for an ASCII
        // query; any other query is matched below.
        let mut rows = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT m.id, m.title, t.transcript, t.timestamp
             FROM meetings m
             JOIN transcripts t ON m.id = t.meeting_id
             WHERE ? OR instr(LOWER(t.transcript), ?) > 0",
        )
        .bind(!folded_query.is_ascii())
        .bind(&folded_query)
        .fetch(pool);

        let mut results = Vec::new();
        while let Some((id, title, transcript, timestamp)) = rows.try_next().await? {
            if let Some(match_context) = Self::get_match_context(&transcript, &folded_query) {
                results.push(TranscriptSearchResult {
                    id,
                    title,
                    match_context,
                    timestamp,
                });
            }
        }
        Ok(results)
    }

    /// The text around the first match of a case-folded query, or None without one.
    fn get_match_context(transcript: &str, folded_query: &str) -> Option<String> {
        const CONTEXT_BYTES: usize = 100;

        let (match_start, match_end) = find_case_insensitive(transcript, folded_query)?;
        let start_index =
            floor_char_boundary(transcript, match_start.saturating_sub(CONTEXT_BYTES));
        let end_index =
            ceil_char_boundary(transcript, (match_end + CONTEXT_BYTES).min(transcript.len()));

        let mut context = String::new();
        if start_index > 0 {
            context.push_str("...");
        }
        context.push_str(&transcript[start_index..end_index]);
        if end_index < transcript.len() {
            context.push_str("...");
        }
        Some(context)
    }
}

/// Lowercase one character for matching. `str::to_lowercase` picks a different
/// sigma at the end of a Greek word, so both forms fold to the same letter here.
fn fold_case(character: char) -> impl Iterator<Item = char> {
    character
        .to_lowercase()
        .map(|lower| if lower == 'ς' { 'σ' } else { lower })
}

/// Byte range of the first match of `folded_query` in `text`, ignoring case.
/// Searching the original text keeps the offsets valid where lowercasing changes
/// a character's length (for example the Turkish capital dotted I).
fn find_case_insensitive(text: &str, folded_query: &str) -> Option<(usize, usize)> {
    text.char_indices().find_map(|(start, _)| {
        let mut wanted = folded_query.chars().peekable();
        for (offset, character) in text[start..].char_indices() {
            if wanted.peek().is_none() {
                return Some((start, start + offset));
            }
            if fold_case(character).any(|folded| wanted.next() != Some(folded)) {
                return None;
            }
        }
        wanted.peek().is_none().then_some((start, text.len()))
    })
}

/// Largest character boundary at or below `index`.
fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Smallest character boundary at or above `index`.
fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[test]
    fn match_context_never_splits_accented_text() {
        let words = ["la reunión", "planificación", "del año", "próximo", "cuánto", "también", "equipo"];
        for prefix in 0..60 {
            let mut before = String::new();
            let mut word = prefix;
            while before.len() < 150 + prefix {
                before.push_str(words[word % words.len()]);
                before.push(' ');
                word += 3;
            }
            let after = "y luego revisamos también el próximo año con el equipo completo ".repeat(3);
            let text = format!("{before}presupuesto {after}");
            let context = TranscriptsRepository::get_match_context(&text, "presupuesto").unwrap();
            assert!(context.contains("presupuesto"), "prefix {prefix}: {context}");
        }
    }

    #[test]
    fn match_context_is_case_insensitive_and_keeps_surrounding_text() {
        let context = TranscriptsRepository::get_match_context("Hola, el PRESUPUESTO es claro.", "presupuesto");
        assert_eq!(context.as_deref(), Some("Hola, el PRESUPUESTO es claro."));
    }

    #[test]
    fn match_context_handles_characters_whose_lowercase_is_longer() {
        // The dotted capital I lowercases to two characters, shifting byte offsets.
        let text = format!("{} budget review {}", "İ".repeat(80), "x".repeat(150));
        let context = TranscriptsRepository::get_match_context(&text, "budget").unwrap();
        assert!(context.contains("budget"));
    }

    #[test]
    fn text_without_the_query_has_no_match_context() {
        assert_eq!(TranscriptsRepository::get_match_context(&"é".repeat(300), "zzz"), None);
        // The text ends part way through the query.
        assert_eq!(TranscriptsRepository::get_match_context("bud", "budget"), None);
    }

    #[tokio::test]
    async fn search_ignores_case_in_every_script_and_treats_wildcards_as_text() {
        let pool = migrated_test_pool().await;
        for text in [
            "Éric prendra la parole",
            "Встреча в Москве",
            "Ο ΟΔΥΣΣΕΥΣ μίλησε",
            "Growth was 100% this year",
            "Growth was 1000 units",
            "Rename user_id today",
            "Rename userXid today",
            "ERIC speaks next",
        ] {
            let segment = TranscriptSegment {
                id: String::new(),
                text: text.to_string(),
                timestamp: "00:01".to_string(),
                audio_start_time: None,
                audio_end_time: None,
                duration: None,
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
            };
            TranscriptsRepository::save_transcript(&pool, text, text, &[segment], None).await.unwrap();
        }
        for (query, expected) in [
            ("éric", "Éric prendra la parole"),
            ("ÉRIC", "Éric prendra la parole"),
            ("eric", "ERIC speaks next"),
            ("МОСКВЕ", "Встреча в Москве"),
            ("οδυσσευς", "Ο ΟΔΥΣΣΕΥΣ μίλησε"),
            ("ΟΔΥΣΣΕΥΣ", "Ο ΟΔΥΣΣΕΥΣ μίλησε"),
            ("100%", "Growth was 100% this year"),
            ("user_id", "Rename user_id today"),
        ] {
            let results = TranscriptsRepository::search_transcripts(&pool, query).await.unwrap();
            let titles: Vec<_> = results.iter().map(|result| result.title.as_str()).collect();
            assert_eq!(titles, [expected], "query {query}");
        }
    }

    async fn migrated_test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("test database should open");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("migrations should run");
        pool
    }

    #[tokio::test]
    async fn saves_only_upstream_transcript_fields() {
        let pool = migrated_test_pool().await;

        let segment = TranscriptSegment {
            id: "live-segment-1".to_string(),
            text: "Hello from Alice".to_string(),
            timestamp: "00:01".to_string(),
            audio_start_time: Some(1.0),
            audio_end_time: Some(2.5),
            duration: Some(1.5),
            speaker_id: Some("speaker-1".to_string()),
            speaker_label: Some("Alice".to_string()),
            speaker_profile_id: None,
            speaker_source: Some("system".to_string()),
            speaker_color: Some("#3b82f6".to_string()),
            is_overlap: Some(false),
            candidate_speaker_ids: Some(Vec::new()),
            diarization_status: Some("provisional".to_string()),
            diarization_method: Some("wespeaker_live".to_string()),
            diarization_confidence: Some(0.9),
        };

        let meeting_id = "meeting-a";
        TranscriptsRepository::save_transcript(
            &pool,
            meeting_id,
            "Save regression test",
            &[segment],
            Some("/tmp/meeting".to_string()),
        )
        .await
        .expect("meeting and transcript should save atomically");

        let saved: (String, Option<f64>, Option<f64>, Option<f64>) = sqlx::query_as(
            "SELECT transcript, audio_start_time, audio_end_time, duration
             FROM transcripts WHERE meeting_id = ?",
        )
        .bind(meeting_id)
        .fetch_one(&pool)
        .await
        .expect("saved transcript should be readable");
        assert_eq!(saved, ("Hello from Alice".to_string(), Some(1.0), Some(2.5), Some(1.5)));

        let custom_columns: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('transcripts')
             WHERE name IN ('speaker_id', 'speaker_label', 'diarization_status')",
        )
        .fetch_one(&pool)
        .await
        .expect("schema should be inspectable");
        assert_eq!(custom_columns, 0);
    }

    #[tokio::test]
    async fn saves_meeting_without_transcript_rows() {
        let pool = migrated_test_pool().await;
        let meeting_id = "meeting-a";
        TranscriptsRepository::save_transcript(
            &pool,
            meeting_id,
            "Empty meeting",
            &[],
            None,
        )
        .await
        .expect("empty meeting should still save");

        let meeting_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings WHERE id = ?")
            .bind(&meeting_id)
            .fetch_one(&pool)
            .await
            .expect("meeting count should be readable");
        let transcript_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM transcripts WHERE meeting_id = ?")
                .bind(&meeting_id)
                .fetch_one(&pool)
                .await
                .expect("transcript count should be readable");
        assert_eq!((meeting_count, transcript_count), (1, 0));
    }

    #[tokio::test]
    async fn a_second_save_of_a_meeting_changes_nothing() {
        let pool = migrated_test_pool().await;
        let segment = |text: &str| TranscriptSegment {
            id: text.into(),
            text: text.into(),
            timestamp: "00:01".into(),
            ..Default::default()
        };
        let save = |title: &'static str, segments: Vec<TranscriptSegment>| {
            let pool = pool.clone();
            async move {
                TranscriptsRepository::save_transcript(&pool, "meeting-a", title, &segments, None)
                    .await
                    .unwrap()
            }
        };
        assert!(save("First", vec![segment("first")]).await);
        assert!(!save("Second", vec![segment("first"), segment("late")]).await);

        let title: String = sqlx::query_scalar("SELECT title FROM meetings")
            .fetch_one(&pool)
            .await
            .unwrap();
        let texts: Vec<String> = sqlx::query_scalar("SELECT transcript FROM transcripts")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!((title.as_str(), texts), ("First", vec!["first".to_string()]));
    }

    #[tokio::test]
    async fn rolls_back_meeting_when_a_transcript_insert_fails() {
        let pool = migrated_test_pool().await;
        sqlx::query(
            "CREATE TRIGGER reject_transcript BEFORE INSERT ON transcripts
             BEGIN SELECT RAISE(ABORT, 'forced transcript failure'); END",
        )
        .execute(&pool)
        .await
        .expect("failure trigger should be created");

        let segment = TranscriptSegment {
            id: "live-segment-1".to_string(),
            text: "This insert must fail".to_string(),
            timestamp: "00:01".to_string(),
            audio_start_time: Some(1.0),
            audio_end_time: Some(2.0),
            duration: Some(1.0),
            speaker_id: None,
            speaker_label: None,
            speaker_profile_id: None,
            speaker_source: None,
            speaker_color: None,
            is_overlap: Some(false),
            candidate_speaker_ids: None,
            diarization_status: None,
            diarization_method: None,
            diarization_confidence: None,
        };

        TranscriptsRepository::save_transcript(&pool, "meeting-a", "Rollback meeting", &[segment], None)
            .await
            .expect_err("forced transcript failure should abort the transaction");
        let meeting_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&pool)
            .await
            .expect("meeting count should be readable");
        assert_eq!(meeting_count, 0);
    }
}
