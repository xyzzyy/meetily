//! Times the Rust app's store queries: `meetily-store-baseline DATABASE SEARCH`.
//! The "shipped" SQL and result work are copied from `database/repositories/`. The "same query"
//! cases send the SQL that `blood/store/store.blood` sends, so they compare the two databases.
use chrono::{DateTime, Utc};
use sqlx::{FromRow, SqlitePool};
use std::hint::black_box;
use std::time::Instant;

const SAMPLES: usize = 100;

#[derive(FromRow)]
#[allow(dead_code)]
struct Meeting { id: String, title: String, created_at: DateTime<Utc>, updated_at: DateTime<Utc>, folder_path: Option<String> }

#[derive(FromRow)]
#[allow(dead_code)]
struct Transcript {
    id: String, meeting_id: String, transcript: String, timestamp: String,
    summary: Option<String>, action_items: Option<String>, key_points: Option<String>,
    audio_start_time: Option<f64>, audio_end_time: Option<f64>, duration: Option<f64>,
}

fn get_match_context(transcript: &str, query: &str) -> String {
    let transcript_lower = transcript.to_lowercase();
    let query_lower = query.to_lowercase();
    match transcript_lower.find(&query_lower) {
        Some(match_index) => {
            let start_index = match_index.saturating_sub(100);
            let end_index = (match_index + query.len() + 100).min(transcript.len());
            let mut context = String::new();
            if start_index > 0 { context.push_str("..."); }
            context.push_str(&transcript[start_index..end_index]);
            if end_index < transcript.len() { context.push_str("..."); }
            context
        }
        None => transcript.chars().take(200).collect(),
    }
}

macro_rules! times {
    ($name:expr, $work:expr) => {{
        let mut all = Vec::new();
        for _ in 0..SAMPLES {
            let start = Instant::now();
            black_box($work);
            all.push(start.elapsed().as_micros());
        }
        all.sort();
        println!("{}: median {} us, p95 {} us", $name, all[SAMPLES / 2], all[SAMPLES * 95 / 100]);
    }};
}

#[tokio::main]
async fn main() -> Result<(), sqlx::Error> {
    let args: Vec<String> = std::env::args().collect();
    let pool = SqlitePool::connect(&args[1]).await?;
    let words = args[2].as_str();
    let (id,): (String,) = sqlx::query_as("SELECT id FROM meetings ORDER BY created_at DESC LIMIT 1").fetch_one(&pool).await?;

    times!("list meetings, shipped", sqlx::query_as::<_, Meeting>("SELECT * FROM meetings ORDER BY created_at DESC").fetch_all(&pool).await?);
    times!("list meetings, same query", sqlx::query_as::<_, (String, String, String)>("SELECT id, title, created_at FROM meetings ORDER BY created_at DESC").fetch_all(&pool).await?);
    times!("load transcript, shipped", {
        let total: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM transcripts WHERE meeting_id = ?").bind(&id).fetch_one(&pool).await?;
        let lines = sqlx::query_as::<_, Transcript>("SELECT * FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time ASC LIMIT ? OFFSET ?")
            .bind(&id).bind(total.0).bind(0i64).fetch_all(&pool).await?;
        (total, lines)
    });
    times!("load transcript, same query", sqlx::query_as::<_, (String, Option<f64>, Option<f64>)>(
        "SELECT transcript, audio_start_time, audio_end_time FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time, rowid").bind(&id).fetch_all(&pool).await?);
    times!("search transcripts, shipped", sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT m.id, m.title, t.transcript, t.timestamp FROM meetings m JOIN transcripts t ON m.id = t.meeting_id WHERE LOWER(t.transcript) LIKE ?")
        .bind(format!("%{}%", words.to_lowercase())).fetch_all(&pool).await?
        .into_iter().map(|(id, title, transcript, at)| (id, title, get_match_context(&transcript, words), at)).collect::<Vec<_>>());
    times!("search transcripts, same query", sqlx::query_as::<_, (String, String)>(
        "SELECT meeting_id, transcript FROM transcripts WHERE instr(lower(transcript), ?) > 0 ORDER BY audio_start_time, rowid").bind(words.to_lowercase()).fetch_all(&pool).await?);
    Ok(())
}
