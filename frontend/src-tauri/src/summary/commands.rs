use crate::database::models::SummaryProcess;
use crate::database::repositories::{
    meeting::MeetingsRepository,
    summary::SummaryProcessesRepository, transcript_chunk::TranscriptChunksRepository,
};
use crate::state::AppState;
use crate::summary::metadata::{
    read_detected_summary_language_from_metadata, read_summary_language_from_metadata,
    resolve_meeting_folder, write_detected_summary_language_to_metadata,
    write_summary_language_to_metadata,
};
use crate::summary::language_detection::{
    detect_summary_language, SummaryLanguageDetection,
};
use crate::summary::processor::{clean_llm_markdown_detailed, contains_reasoning_marker};
use crate::summary::service::SummaryService;
use log::{error as log_error, info as log_info, warn as log_warn};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use tauri::{AppHandle, Runtime};


static SUMMARY_START_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));
static LAST_SUMMARY_START: LazyLock<Mutex<Option<DateTime<Utc>>>> =
    LazyLock::new(|| Mutex::new(None));
fn next_summary_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let mut last = LAST_SUMMARY_START
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let next = match *last {
        Some(previous) if now <= previous => previous + Duration::nanoseconds(1),
        _ => now,
    };
    *last = Some(next);
    next
}
#[derive(Debug, Serialize, Deserialize)]
pub struct SummaryResponse {
    pub status: String,
    #[serde(rename = "meetingName")]
    pub meeting_name: Option<String>,
    pub meeting_id: String,
    pub start: Option<String>,
    pub end: Option<String>,
    pub data: Option<serde_json::Value>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProcessTranscriptResponse {
    pub message: String,
    pub process_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SummaryLanguageStorage {
    Metadata,
    LocalFallback,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MeetingSummaryLanguagePreference {
    pub language: Option<String>,
    pub storage: SummaryLanguageStorage,
}

impl MeetingSummaryLanguagePreference {
    fn metadata(language: Option<String>) -> Self {
        Self {
            language,
            storage: SummaryLanguageStorage::Metadata,
        }
    }

    fn local_fallback() -> Self {
        Self {
            language: None,
            storage: SummaryLanguageStorage::LocalFallback,
        }
    }
}

/// Saves a meeting summary
///
/// Expected format: { "markdown": "...", "summary_json": [...BlockNote blocks...] }
#[tauri::command]
pub async fn api_save_meeting_summary(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    summary: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !summary_is_renderable(&summary) {
        return Err("Summary contains no visible content or model reasoning markers and was not saved.".into());
    }
    let pool = state.db_manager.pool();

    match SummaryProcessesRepository::update_meeting_summary(pool, &meeting_id, &summary).await {
        Ok(true) => {
            log_info!("Summary saved successfully for meeting_id: {}", meeting_id);
            Ok(serde_json::json!({
                "message": "Meeting summary saved successfully"
            }))
        }
        Ok(false) => {
            log_warn!(
                "Meeting not found or invalid JSON for meeting_id: {}",
                meeting_id
            );
            Err("Meeting not found or can't convert the json".into())
        }
        Err(e) => {
            log_error!("Failed to save meeting summary for {}: {}", meeting_id, e);
            Err(e.to_string())
        }
    }
}

async fn read_language_preference(
    pool: &SqlitePool,
    meeting_id: &str,
    read: fn(&Path) -> anyhow::Result<Option<String>>,
) -> Result<MeetingSummaryLanguagePreference, String> {
    match resolve_meeting_folder(pool, meeting_id).await? {
        Some(folder) => read(&folder)
            .map(MeetingSummaryLanguagePreference::metadata)
            .map_err(|e| e.to_string()),
        None => Ok(MeetingSummaryLanguagePreference::local_fallback()),
    }
}

async fn save_language_preference(
    pool: &SqlitePool,
    meeting_id: &str,
    language: Option<&str>,
    write: fn(&Path, Option<&str>) -> anyhow::Result<()>,
    read: fn(&Path) -> anyhow::Result<Option<String>>,
) -> Result<MeetingSummaryLanguagePreference, String> {
    if let Some(folder) = resolve_meeting_folder(pool, meeting_id).await? {
        write(&folder, language).map_err(|e| e.to_string())?;
    }
    read_language_preference(pool, meeting_id, read).await
}

/// Gets the per-meeting summary language override from metadata.json.
#[tauri::command]
pub async fn api_get_meeting_summary_language(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<MeetingSummaryLanguagePreference, String> {
    read_language_preference(
        state.db_manager.pool(),
        &meeting_id,
        read_summary_language_from_metadata,
    )
    .await
}

/// Saves or clears the per-meeting summary language override in metadata.json.
#[tauri::command]
pub async fn api_save_meeting_summary_language(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    summary_language: Option<String>,
) -> Result<MeetingSummaryLanguagePreference, String> {
    save_language_preference(
        state.db_manager.pool(),
        &meeting_id,
        summary_language.as_deref(),
        write_summary_language_to_metadata,
        read_summary_language_from_metadata,
    )
    .await
}

/// Gets the cached Auto-detected summary language from metadata.json.
#[tauri::command]
pub async fn api_get_meeting_detected_summary_language(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<MeetingSummaryLanguagePreference, String> {
    read_language_preference(
        state.db_manager.pool(),
        &meeting_id,
        read_detected_summary_language_from_metadata,
    )
    .await
}

/// Saves or clears the cached Auto-detected summary language in metadata.json.
#[tauri::command]
pub async fn api_save_meeting_detected_summary_language(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    detected_summary_language: Option<String>,
) -> Result<MeetingSummaryLanguagePreference, String> {
    save_language_preference(
        state.db_manager.pool(),
        &meeting_id,
        detected_summary_language.as_deref(),
        write_detected_summary_language_to_metadata,
        read_detected_summary_language_from_metadata,
    )
    .await
}

/// Detects the dominant supported summary language from transcript segments.
#[tauri::command]
pub async fn api_detect_transcript_summary_language(
    transcript_texts: Vec<String>,
) -> Result<SummaryLanguageDetection, String> {
    Ok(detect_summary_language(&transcript_texts))
}

fn blocknote_has_visible_text(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(blocknote_has_visible_text),
        serde_json::Value::Object(object) => {
            object
                .get("text")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
                || object
                    .get("content")
                    .is_some_and(blocknote_has_visible_text)
                || object
                    .get("children")
                    .is_some_and(blocknote_has_visible_text)
        }
        _ => false,
    }
}

fn legacy_section_has_visible_text(value: &serde_json::Value) -> bool {
    value
        .get("blocks")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|blocks| {
            blocks.iter().any(|block| {
                block
                    .get("content")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|content| !content.trim().is_empty())
            })
        })
}

fn summary_contains_reasoning_marker(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(summary_contains_reasoning_marker),
        serde_json::Value::Object(object) => object.iter().any(|(key, value)| match key.as_str() {
            "markdown" | "text" | "content" => value
                .as_str()
                .is_some_and(contains_reasoning_marker)
                || value.is_array() && summary_contains_reasoning_marker(value),
            "summary_json" | "children" => summary_contains_reasoning_marker(value),
            _ => false,
        }),
        _ => false,
    }
}

fn summary_is_renderable(value: &serde_json::Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if summary_contains_reasoning_marker(value) {
        return false;
    }
    if let Some(markdown) = object.get("markdown") {
        return markdown
            .as_str()
            .is_some_and(|markdown| !clean_llm_markdown_detailed(markdown).markdown.is_empty());
    }
    if let Some(blocks) = object.get("summary_json") {
        return blocknote_has_visible_text(blocks);
    }
    object
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "MeetingName" | "_section_order"))
        .any(|(_, value)| legacy_section_has_visible_text(value))
}

fn sanitize_markdown_value(value: Option<&mut serde_json::Value>) -> bool {
    let Some(serde_json::Value::String(markdown)) = value else {
        return false;
    };
    let cleaned = clean_llm_markdown_detailed(markdown);
    let reasoning_stripped = cleaned.reasoning_stripped;
    *markdown = cleaned.markdown;
    reasoning_stripped
}

fn redact_flagged_reasoning(mut result: serde_json::Value) -> serde_json::Value {
    let Some(object) = result.as_object_mut() else {
        return result;
    };
    let mut reasoning_stripped = object
        .get("reasoning_stripped")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    if reasoning_stripped {
        object.remove("reasoning");
    }
    reasoning_stripped |= sanitize_markdown_value(object.get_mut("markdown"));
    if let Some(cache) = object
        .get_mut("english_cache")
        .and_then(serde_json::Value::as_object_mut)
    {
        reasoning_stripped |= sanitize_markdown_value(cache.get_mut("markdown"));
    }
    if reasoning_stripped {
        object.insert("reasoning_stripped".to_string(), serde_json::Value::Bool(true));
    }
    result
}

/// Loads the summary row. A pending run that this process is not running was cut off,
/// for example by an app exit, so it is marked as failed first.
async fn load_summary_process(
    pool: &SqlitePool,
    meeting_id: &str,
) -> Result<Option<SummaryProcess>, sqlx::Error> {
    let process = SummaryProcessesRepository::get_summary_data(pool, meeting_id).await?;
    let Some(started_at) = process
        .as_ref()
        .filter(|process| process.status.eq_ignore_ascii_case("pending"))
        .and_then(|process| process.start_time)
        .filter(|started_at| !SummaryService::is_active(meeting_id, *started_at))
    else {
        return Ok(process);
    };

    // A run that is just starting holds this lock until it is registered.
    let _start_guard = SUMMARY_START_LOCK.lock().await;
    if SummaryService::is_active(meeting_id, started_at) {
        return Ok(process);
    }
    if SummaryProcessesRepository::update_process_failed(
        pool,
        meeting_id,
        started_at,
        "Summary generation was interrupted. Generate the summary again.",
    )
    .await?
    {
        log_warn!("Marked interrupted summary as failed for meeting_id: {}", meeting_id);
    }
    SummaryProcessesRepository::get_summary_data(pool, meeting_id).await
}

/// Gets summary status and parsed result data
#[tauri::command]
pub async fn api_get_summary(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<SummaryResponse, String> {
    let pool = state.db_manager.pool();
    let process = load_summary_process(pool, &meeting_id).await.map_err(|e| {
        log_error!("Error retrieving summary for {}: {}", meeting_id, e);
        format!("Failed to retrieve summary: {}", e)
    })?;

    let meeting_name = match MeetingsRepository::get_meeting_metadata(pool, &meeting_id).await {
        Ok(Some(meeting)) => Some(meeting.title),
        Ok(None) => {
            log_warn!("Meeting not found for meeting_id: {}", meeting_id);
            None
        }
        Err(e) => {
            log_error!("Failed to fetch meeting title: {}", e);
            None
        }
    };

    let Some(process) = process else {
        return Ok(SummaryResponse {
            status: "idle".to_string(),
            meeting_name,
            meeting_id,
            start: None,
            end: None,
            data: None,
            error: None,
        });
    };

    let mut status = process.status.to_lowercase();
    let mut error = process.error;

    // Parse result data if it exists (regardless of status) so restored
    // summaries remain available after cancellation or failure.
    let mut data = process.result.and_then(|result| {
        serde_json::from_str::<serde_json::Value>(&result)
            .map(redact_flagged_reasoning)
            .map_err(|e| log_error!("Failed to parse summary result JSON: {}", e))
            .ok()
    });
    if status == "completed" && !data.as_ref().is_some_and(summary_is_renderable) {
        status = "error".to_string();
        error = Some(
            "Stored summary data is missing or invalid. Generate the summary again.".to_string(),
        );
        data = None;
    }

    Ok(SummaryResponse {
        status,
        meeting_name,
        meeting_id,
        start: process
            .start_time
            .map(|time| time.to_rfc3339_opts(SecondsFormat::Nanos, true)),
        end: process.end_time.map(|time| time.to_rfc3339()),
        data,
        error,
    })
}

/// Spawns a background task that generates the summary and returns its process_id
#[tauri::command]
pub async fn api_process_transcript<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    text: String,
    model: String,
    model_name: String,
    meeting_id: String,
    custom_prompt: Option<String>,
    template_id: String,
    summary_language: Option<String>,
) -> Result<ProcessTranscriptResponse, String> {
    log_info!(
        "api_process_transcript called for meeting_id: {}, model: {}",
        &meeting_id,
        &model
    );

    let pool = state.db_manager.pool().clone();
    let custom_prompt = custom_prompt.unwrap_or_default();

    // Normalise empty / whitespace-only to None so "" and null behave identically
    let summary_language = summary_language.and_then(|s| {
        let t = s.trim();
        if t.is_empty() { None } else { Some(t.to_string()) }
    });

    // ponytail: summary starts are rare; use per-meeting locks only if start contention is measured.
    let _start_guard = SUMMARY_START_LOCK.lock().await;
    let started_at = next_summary_start(Utc::now());
    SummaryProcessesRepository::create_or_reset_process(&pool, &meeting_id, started_at)
        .await
        .map_err(|e| format!("Failed to initialize process: {}", e))?;

    if let Err(error) = TranscriptChunksRepository::save_transcript_data(
        &pool,
        &meeting_id,
        &text,
        &model,
        &model_name,
        40000,
        1000,
    )
    .await
    {
        let message = format!("Failed to save transcript data: {}", error);
        let _ = SummaryProcessesRepository::update_process_failed(
            &pool,
            &meeting_id,
            started_at,
            &message,
        )
        .await;
        return Err(message);
    }

    let cancellation_token =
        SummaryService::register_cancellation_token(&meeting_id, started_at);
    tauri::async_runtime::spawn(async move {
        SummaryService::process_transcript_background(
            app,
            pool,
            meeting_id,
            started_at,
            cancellation_token,
            text,
            model,
            model_name,
            custom_prompt,
            template_id,
            summary_language,
        )
        .await;
    });

    Ok(ProcessTranscriptResponse {
        message: "Summary generation started".to_string(),
        process_id: started_at.to_rfc3339_opts(SecondsFormat::Nanos, true),
    })
}

#[tauri::command]
pub async fn api_cancel_summary(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    process_id: String,
) -> Result<serde_json::Value, String> {
    let started_at = DateTime::parse_from_rfc3339(&process_id)
        .map_err(|_| "Invalid summary process ID".to_string())?
        .with_timezone(&Utc);
    let cancellation_requested = SummaryService::cancel_summary(&meeting_id, started_at);
    // Without an active run the row can still be pending, from a run the app exit cut off.
    let cancelled = SummaryProcessesRepository::update_process_cancelled(
        state.db_manager.pool(),
        &meeting_id,
        started_at,
    )
    .await
    .map_err(|error| {
        log_error!("Failed to update cancellation status for {}: {}", meeting_id, error);
        format!("Failed to update cancellation status: {}", error)
    })?;

    Ok(serde_json::json!({
        "cancelled": cancelled,
        "message": if cancelled {
            "Summary generation cancelled successfully"
        } else if cancellation_requested {
            "Summary generation was already terminal"
        } else {
            "No active summary generation to cancel"
        },
        "meeting_id": meeting_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_only_flagged_historical_reasoning() {
        assert_eq!(
            redact_flagged_reasoning(json!({
                "reasoning_stripped": true,

                "reasoning": "private",
                "markdown": "visible",
            })),
            json!({"reasoning_stripped": true, "markdown": "visible"})
        );
        assert_eq!(
            redact_flagged_reasoning(json!({"reasoning": "custom", "markdown": "visible"})),
            json!({"reasoning": "custom", "markdown": "visible"})
        );
    }

    #[test]
    fn summary_start_tokens_are_monotonic_with_identical_clock_inputs() {
        let first = next_summary_start(Utc::now());
        assert_eq!(
            next_summary_start(first),
            first + Duration::nanoseconds(1)
        );
    }

    #[tokio::test]
    async fn only_a_pending_summary_that_is_not_running_is_marked_failed() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "CREATE TABLE summary_processes (
                meeting_id TEXT PRIMARY KEY,
                status TEXT NOT NULL,
                created_at TEXT,
                updated_at TEXT,
                error TEXT,
                result TEXT,
                start_time TEXT,
                end_time TEXT,
                metadata TEXT,
                result_backup TEXT,
                result_backup_timestamp TEXT
            )",
        )
        .execute(&pool)
        .await
        .unwrap();

        let started_at = Utc::now();
        let running = format!("running-{}", uuid::Uuid::new_v4());
        let interrupted = format!("interrupted-{}", uuid::Uuid::new_v4());
        for meeting_id in [&running, &interrupted] {
            SummaryProcessesRepository::create_or_reset_process(&pool, meeting_id, started_at)
                .await
                .unwrap();
        }
        let _token = SummaryService::register_cancellation_token(&running, started_at);

        let process = load_summary_process(&pool, &running).await.unwrap().unwrap();
        assert_eq!(process.status, "PENDING");
        let process = load_summary_process(&pool, &interrupted).await.unwrap().unwrap();
        assert_eq!(process.status, "failed");
        assert!(process.error.unwrap().contains("interrupted"));
    }

    #[test]
    fn summary_validation_rejects_blank_and_reasoning_content() {
        assert!(!summary_is_renderable(&json!({"markdown": "   "})));
        assert!(!summary_is_renderable(&json!({"markdown": "```\r\n```"})));
        assert!(!summary_is_renderable(&json!({
            "summary_json": [{"content": [{"type": "text", "text": "<think>private</think>"}]}]
        })));
        assert!(summary_is_renderable(&json!({
            "summary_json": [{"content": [{"type": "text", "text": "Visible"}]}]
        })));
    }

    #[test]
    fn response_redaction_strips_closed_markdown_envelopes() {
        let redacted = redact_flagged_reasoning(json!({
            "markdown": "Visible\n<think>private</think>\nTail"
        }));
        assert_eq!(redacted["markdown"], "Visible\n\nTail");
        assert_eq!(redacted["reasoning_stripped"], true);
    }
}
