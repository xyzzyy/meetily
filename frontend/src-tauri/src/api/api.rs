use log::{error as log_error, info as log_info, warn as log_warn};
use crate::utils::url_origin_for_log;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tauri::{AppHandle, Runtime};

use crate::{
    database::{
        models::MeetingModel,
        repositories::{
            meeting::MeetingsRepository, setting::SettingsRepository,
            transcript::TranscriptsRepository,
        },
    },
    state::AppState,
    summary::CustomOpenAIConfig,
};

#[derive(Debug, Serialize, Deserialize)]
pub struct Meeting {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TranscriptSearchResult {
    pub id: String,
    pub title: String,
    #[serde(rename = "matchContext")]
    pub match_context: String,
    pub timestamp: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ModelConfig {
    pub provider: String,
    pub model: String,
    #[serde(rename = "whisperModel")]
    pub whisper_model: String,
    #[serde(rename = "apiKey")]
    pub api_key: Option<String>,
    #[serde(rename = "ollamaEndpoint")]
    pub ollama_endpoint: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TranscriptConfig {
    pub provider: String,
    pub model: String,
    #[serde(rename = "apiKey")]
    pub api_key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MeetingDetails {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub transcripts: Vec<MeetingTranscript>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct MeetingTranscript {
    pub id: String,
    pub text: String,
    pub timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_start_time: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_end_time: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    pub speaker_id: Option<String>,
    pub speaker_label: Option<String>,
    pub speaker_profile_id: Option<String>,
    pub speaker_source: Option<String>,
    pub speaker_color: Option<String>,
    pub is_overlap: Option<bool>,
    pub candidate_speaker_ids: Option<Vec<String>>,
    pub diarization_status: Option<String>,
    pub diarization_method: Option<String>,
    pub diarization_confidence: Option<f64>,
}

impl From<crate::database::models::Transcript> for MeetingTranscript {
    fn from(row: crate::database::models::Transcript) -> Self {
        Self {
            id: row.id,
            text: row.transcript,
            timestamp: row.timestamp,
            audio_start_time: row.audio_start_time,
            audio_end_time: row.audio_end_time,
            duration: row.duration,
            ..Self::default()
        }
    }
}

async fn enrich_with_speaker_metadata(
    speaker_pool: &sqlx::SqlitePool,
    transcripts: &mut [MeetingTranscript],
) -> Result<(), String> {
    let ids: Vec<_> = transcripts.iter().map(|t| t.id.clone()).collect();
    let metadata = crate::database::repositories::diarization::DiarizationRepository::get_transcript_metadata(
        speaker_pool,
        &ids,
    )
    .await
    .map_err(|error| format!("Failed to retrieve speaker metadata: {error}"))?;
    let by_id: HashMap<_, _> = metadata
        .into_iter()
        .map(|item| (item.transcript_id.clone(), item))
        .collect();
    for transcript in transcripts {
        let Some(item) = by_id.get(&transcript.id) else {
            continue;
        };
        transcript.speaker_id = item.speaker_id.clone();
        transcript.speaker_label = item.speaker_label.clone();
        transcript.speaker_profile_id = item.speaker_profile_id.clone();
        transcript.speaker_source = item.speaker_source.clone();
        transcript.speaker_color = item.speaker_color.clone();
        transcript.is_overlap = Some(item.is_overlap != 0);
        transcript.candidate_speaker_ids = item
            .candidate_speaker_ids
            .as_ref()
            .and_then(|value| serde_json::from_str(value).ok());
        transcript.diarization_status = Some(item.diarization_status.clone());
        transcript.diarization_method = item.diarization_method.clone();
        transcript.diarization_confidence = item.diarization_confidence;
    }
    Ok(())
}

/// Meeting metadata without transcripts (for pagination)
#[derive(Debug, Serialize, Deserialize)]
pub struct MeetingMetadata {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_path: Option<String>,
}

/// Paginated transcripts response with total count
#[derive(Debug, Serialize, Deserialize)]
pub struct PaginatedTranscriptsResponse {
    pub transcripts: Vec<MeetingTranscript>,
    pub total_count: i64,
    pub has_more: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SaveMeetingTitleRequest {
    pub meeting_id: String,
    pub title: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SaveMeetingSummaryRequest {
    pub meeting_id: String,
    pub summary: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SaveTranscriptRequest {
    pub meeting_title: String,
    pub transcripts: Vec<TranscriptSegment>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub id: String,
    pub text: String,
    pub timestamp: String,
    // NEW: Recording-relative timestamps for playback synchronization
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_start_time: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_end_time: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    pub speaker_id: Option<String>,
    pub speaker_label: Option<String>,
    pub speaker_profile_id: Option<String>,
    pub speaker_source: Option<String>,
    pub speaker_color: Option<String>,
    pub is_overlap: Option<bool>,
    pub candidate_speaker_ids: Option<Vec<String>>,
    pub diarization_status: Option<String>,
    pub diarization_method: Option<String>,
    pub diarization_confidence: Option<f64>,
}

fn reqwest_error_class(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_status() {
        "status"
    } else if error.is_decode() {
        "decode"
    } else {
        "request"
    }
}

// API Commands for Tauri

#[tauri::command]
pub async fn api_get_meetings<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    _auth_token: Option<String>,
) -> Result<Vec<Meeting>, String> {
    let meeting_models = MeetingsRepository::get_meetings(state.db_manager.pool())
        .await
        .map_err(|e| {
            log_error!("Error getting meetings: {}", e);
            e.to_string()
        })?;
    Ok(meeting_models
        .into_iter()
        .map(|m| Meeting { id: m.id, title: m.title })
        .collect())
}

#[tauri::command]
pub async fn api_search_transcripts<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    query: String,
    _auth_token: Option<String>,
) -> Result<Vec<TranscriptSearchResult>, String> {
    TranscriptsRepository::search_transcripts(state.db_manager.pool(), &query)
        .await
        .map_err(|e| format!("Failed to search transcripts: {}", e))
}

#[tauri::command]
pub async fn api_get_model_config<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    _auth_token: Option<String>,
) -> Result<Option<ModelConfig>, String> {
    let pool = state.db_manager.pool();
    let Some(config) = SettingsRepository::get_model_config(pool)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let api_key = SettingsRepository::get_api_key(pool, &config.provider)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(ModelConfig {
        provider: config.provider,
        model: config.model,
        whisper_model: config.whisper_model,
        api_key,
        ollama_endpoint: config.ollama_endpoint,
    }))
}

#[tauri::command]
pub async fn api_save_model_config<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    provider: String,
    model: String,
    whisper_model: String,
    api_key: Option<String>,
    ollama_endpoint: Option<String>,
    _auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    let pool = state.db_manager.pool();
    SettingsRepository::save_model_config(
        pool,
        &provider,
        &model,
        &whisper_model,
        ollama_endpoint.as_deref(),
    )
    .await
    .map_err(|e| e.to_string())?;

    if let Some(key) = api_key.filter(|k| !k.is_empty() && provider != "custom-openai") {
        SettingsRepository::save_api_key(pool, &provider, &key)
            .await
            .map_err(|e| e.to_string())?;
    }

    if let Err(e) = crate::summary::summary_engine::client::shutdown_sidecar_gracefully().await {
        log_warn!("Failed to initiate graceful sidecar shutdown: {}", e);
    }

    Ok(serde_json::json!({ "status": "success", "message": "Model configuration saved successfully" }))
}

#[tauri::command]
pub async fn api_get_api_key<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    provider: String,
    _auth_token: Option<String>,
) -> Result<String, String> {
    SettingsRepository::get_api_key(state.db_manager.pool(), &provider)
        .await
        .map(|k| k.unwrap_or_default())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_get_transcript_config<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    _auth_token: Option<String>,
) -> Result<Option<TranscriptConfig>, String> {
    let pool = state.db_manager.pool();
    let Some(config) = SettingsRepository::get_transcript_config(pool)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let api_key = SettingsRepository::get_transcript_api_key(pool, &config.provider)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(TranscriptConfig {
        provider: config.provider,
        model: config.model,
        api_key,
    }))
}

#[tauri::command]
pub async fn api_save_transcript_config<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    provider: String,
    model: String,
    api_key: Option<String>,
    _auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    if provider.trim().is_empty() || model.trim().is_empty() {
        return Err("Select a transcription provider and model before saving.".to_string());
    }
    let pool = state.db_manager.pool();
    SettingsRepository::save_transcript_config(pool, &provider, &model)
        .await
        .map_err(|e| e.to_string())?;

    if let Some(key) = api_key.filter(|k| !k.is_empty()) {
        SettingsRepository::save_transcript_api_key(pool, &provider, &key)
            .await
            .map_err(|e| e.to_string())?;
    }

    Ok(serde_json::json!({ "status": "success", "message": "Transcript configuration saved successfully" }))
}

#[tauri::command]
pub async fn api_get_transcript_api_key<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    provider: String,
    _auth_token: Option<String>,
) -> Result<String, String> {
    SettingsRepository::get_transcript_api_key(state.db_manager.pool(), &provider)
        .await
        .map(|k| k.unwrap_or_default())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_delete_api_key<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    provider: String,
    _auth_token: Option<String>,
) -> Result<(), String> {
    SettingsRepository::delete_api_key(state.db_manager.pool(), &provider)
        .await
        .map_err(|e| e.to_string())
}

async fn delete_meeting_and_cleanup(
    core_pool: &sqlx::SqlitePool,
    speaker_pool: &sqlx::SqlitePool,
    meeting_id: &str,
) -> Result<bool, sqlx::Error> {
    let _meeting = crate::diarization::operations::try_meeting_edit(meeting_id)
        .map_err(sqlx::Error::Protocol)?;
    let deleted = MeetingsRepository::delete_meeting(core_pool, meeting_id).await?;
    if deleted {
        if let Err(error) =
            crate::database::repositories::diarization::DiarizationRepository::delete_meeting_data(
                speaker_pool,
                meeting_id,
            )
            .await
        {
            // The core deletion has committed. Report success so the UI removes
            // the meeting, even when the separate feature store cannot be cleaned.
            log_warn!(
                "Meeting {} was deleted, but speaker metadata cleanup failed: {}",
                meeting_id,
                error
            );
        }
    }
    Ok(deleted)
}

#[tauri::command]
pub async fn api_delete_meeting<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    _auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    match delete_meeting_and_cleanup(state.db_manager.pool(), state.speaker_store.pool(), &meeting_id).await {
        Ok(true) => Ok(serde_json::json!({ "status": "success", "message": "Meeting deleted successfully" })),
        Ok(false) => Err(format!("Meeting not found or could not be deleted: {}", meeting_id)),
        Err(e) => {
            log_error!("Error deleting meeting {}: {}", meeting_id, e);
            Err(format!("Failed to delete meeting: {}", e))
        }
    }
}

#[tauri::command]
pub async fn api_get_meeting<R: Runtime>(
    _app: AppHandle<R>,
    meeting_id: String,
    state: tauri::State<'_, AppState>,
    _auth_token: Option<String>,
) -> Result<MeetingDetails, String> {
    let mut meeting = MeetingsRepository::get_meeting(state.db_manager.pool(), &meeting_id)
        .await
        .map_err(|e| {
            log_error!("Error retrieving meeting {}: {}", meeting_id, e);
            format!("Failed to retrieve meeting: {}", e)
        })?
        .ok_or_else(|| format!("Meeting not found: {}", meeting_id))?;
    enrich_with_speaker_metadata(state.speaker_store.pool(), &mut meeting.transcripts).await?;
    Ok(meeting)
}

#[tauri::command]
pub async fn api_get_meeting_metadata<R: Runtime>(
    _app: AppHandle<R>,
    meeting_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<MeetingMetadata, String> {
    let meeting = MeetingsRepository::get_meeting_metadata(state.db_manager.pool(), &meeting_id)
        .await
        .map_err(|e| format!("Failed to retrieve meeting metadata: {}", e))?
        .ok_or_else(|| format!("Meeting not found: {}", meeting_id))?;
    Ok(MeetingMetadata {
        id: meeting.id,
        title: meeting.title,
        created_at: meeting.created_at.0.to_rfc3339(),
        updated_at: meeting.updated_at.0.to_rfc3339(),
        folder_path: meeting.folder_path,
    })
}

#[tauri::command]
pub async fn api_get_meeting_transcripts<R: Runtime>(
    _app: AppHandle<R>,
    meeting_id: String,
    limit: i64,
    offset: i64,
    state: tauri::State<'_, AppState>,
) -> Result<PaginatedTranscriptsResponse, String> {
    let (transcripts, total_count) =
        MeetingsRepository::get_meeting_transcripts_paginated(state.db_manager.pool(), &meeting_id, limit, offset)
            .await
            .map_err(|e| format!("Failed to retrieve transcripts: {}", e))?;

    let mut meeting_transcripts: Vec<_> = transcripts.into_iter().map(MeetingTranscript::from).collect();
    enrich_with_speaker_metadata(state.speaker_store.pool(), &mut meeting_transcripts).await?;
    let has_more = (offset + meeting_transcripts.len() as i64) < total_count;
    Ok(PaginatedTranscriptsResponse { transcripts: meeting_transcripts, total_count, has_more })
}

#[tauri::command]
pub async fn api_save_meeting_title<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    title: String,
    _auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    let updated = MeetingsRepository::update_meeting_title(state.db_manager.pool(), &meeting_id, &title)
        .await
        .map_err(|e| format!("Failed to update meeting: {}", e))?;
    if !updated {
        return Err(format!("No meeting found with id {}", meeting_id));
    }
    Ok(serde_json::json!({"message": "Meeting title saved successfully"}))
}

#[tauri::command]
pub async fn api_save_transcript<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    meeting_title: String,
    transcripts: Vec<serde_json::Value>,
    folder_path: Option<String>,
    _auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    let transcripts_to_save: Vec<TranscriptSegment> = transcripts
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Invalid transcript data format: {}. Please check the data structure.", e))?;

    let pool = state.db_manager.pool();
    let meeting_id = TranscriptsRepository::save_transcript(pool, &meeting_title, &transcripts_to_save, folder_path)
        .await
        .map_err(|e| format!("Failed to save transcript: {}", e))?;

    // Speaker metadata is a feature-layer hook after the core transaction commits.
    if let Err(error) = persist_committed_speaker_metadata(state.speaker_store.pool(), pool, &meeting_id, &transcripts_to_save).await {
        log_error!("Meeting {} was saved, but provisional speaker metadata was not: {}", meeting_id, error);
    }
    Ok(serde_json::json!({
        "status": "success",
        "message": "Transcript saved successfully",
        "meeting_id": meeting_id
    }))
}

async fn persist_committed_speaker_metadata(
    feature_pool: &sqlx::SqlitePool,
    core_pool: &sqlx::SqlitePool,
    meeting_id: &str,
    source: &[TranscriptSegment],
) -> Result<(), sqlx::Error> {
    let committed: Vec<(String, Option<f64>, Option<f64>)> = sqlx::query_as(
        "SELECT id, audio_start_time, audio_end_time FROM transcripts
         WHERE meeting_id = ? ORDER BY rowid",
    )
    .bind(meeting_id)
    .fetch_all(core_pool)
    .await?;
    let mut transaction = feature_pool.begin().await?;
    for ((id, start, end), segment) in committed.into_iter().zip(source) {
        if segment.speaker_id.is_none()
            && segment.speaker_label.is_none()
            && segment.diarization_status.is_none()
        {
            continue;
        }
        let status = match segment.diarization_status.as_deref() {
            Some("provisional") => crate::diarization::types::DiarizationStatus::Provisional,
            Some("final") => crate::diarization::types::DiarizationStatus::Final,
            Some("fallback_to_live") => crate::diarization::types::DiarizationStatus::FallbackToLive,
            Some("failed") => crate::diarization::types::DiarizationStatus::Failed,
            Some("needs_review") => crate::diarization::types::DiarizationStatus::NeedsReview,
            _ => crate::diarization::types::DiarizationStatus::None,
        };
        let assignment = crate::diarization::types::SpeakerAssignment {
            speaker_id: segment.speaker_id.clone(),
            speaker_label: segment.speaker_label.clone(),
            speaker_profile_id: segment.speaker_profile_id.clone(),
            speaker_source: segment.speaker_source.clone(),
            speaker_color: segment.speaker_color.clone(),
            is_overlap: segment.is_overlap.unwrap_or(false),
            candidate_speaker_ids: segment.candidate_speaker_ids.clone().unwrap_or_default(),
            diarization_status: status,
            diarization_method: segment.diarization_method.clone(),
            diarization_confidence: segment.diarization_confidence,
        };
        crate::database::repositories::diarization::DiarizationRepository::update_transcript_assignment(
            &mut *transaction, &id, meeting_id, start, end, &assignment,
        )
        .await?;
    }
    transaction.commit().await
}

#[tauri::command]
pub async fn open_meeting_folder<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<(), String> {
    log_info!("open_meeting_folder called for meeting_id: {}", meeting_id);

    let pool = state.db_manager.pool();

    // Get meeting with folder_path
    let meeting: Option<MeetingModel> = sqlx::query_as(
        "SELECT id, title, created_at, updated_at, folder_path FROM meetings WHERE id = ?",
    )
    .bind(&meeting_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("Database error: {}", e))?;

    match meeting {
        Some(m) => {
            if let Some(folder_path) = m.folder_path {
                log_info!("Opening meeting folder; meeting_id={}", meeting_id);

                // Verify folder exists
                let path = std::path::Path::new(&folder_path);
                if !path.exists() {
                    log_warn!("Meeting folder path does not exist; meeting_id={}", meeting_id);
                    return Err(format!("Recording folder not found: {}", folder_path));
                }

                // Open folder based on OS
                #[cfg(target_os = "macos")]
                {
                    std::process::Command::new("open")
                        .arg(&folder_path)
                        .spawn()
                        .map_err(|e| format!("Failed to open folder: {}", e))?;
                }

                #[cfg(target_os = "windows")]
                {
                    std::process::Command::new("explorer")
                        .arg(&folder_path)
                        .spawn()
                        .map_err(|e| format!("Failed to open folder: {}", e))?;
                }

                #[cfg(target_os = "linux")]
                {
                    std::process::Command::new("xdg-open")
                        .arg(&folder_path)
                        .spawn()
                        .map_err(|e| format!("Failed to open folder: {}", e))?;
                }

                log_info!("Meeting folder opened; meeting_id={}", meeting_id);
                Ok(())
            } else {
                log_warn!("Meeting {} has no folder_path set", meeting_id);
                Err("Recording folder path not available for this meeting".to_string())
            }
        }
        None => {
            log_warn!("Meeting not found: {}", meeting_id);
            Err("Meeting not found".to_string())
        }
    }
}

fn parse_external_url(raw: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(raw).map_err(|_| "Invalid external URL".to_string())?;
    if url.scheme() != "https" || url.host_str().is_none() {
        return Err("Only HTTPS external URLs are allowed".to_string());
    }
    Ok(url)
}

#[tauri::command]
pub async fn open_external_url(url: String) -> Result<(), String> {
    let url = parse_external_url(&url)?;
    // Desktop launchers can wait for a browser; never run them on an async worker.
    tauri::async_runtime::spawn_blocking(move || {
        // This feature uses ShellExecute on Windows, not cmd /C start.
        #[cfg(windows)]
        let result = open::that_detached(url.as_str());
        #[cfg(not(windows))]
        let result = open::that(url.as_str());
        result.map_err(|error| format!("Failed to open URL: {error}"))
    })
    .await
    .map_err(|error| format!("Failed to open URL: {error}"))?
}

#[tauri::command]
pub async fn api_save_custom_openai_config<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    endpoint: String,
    api_key: Option<String>,
    model: String,
    max_tokens: Option<i32>,
    temperature: Option<f32>,
    top_p: Option<f32>,
) -> Result<serde_json::Value, String> {
    if endpoint.trim().is_empty() {
        return Err("Endpoint URL is required".to_string());
    }
    if model.trim().is_empty() {
        return Err("Model name is required".to_string());
    }
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        return Err("Endpoint must start with http:// or https://".to_string());
    }
    if temperature.is_some_and(|t| !(0.0..=2.0).contains(&t)) {
        return Err("Temperature must be between 0.0 and 2.0".to_string());
    }
    if top_p.is_some_and(|p| !(0.0..=1.0).contains(&p)) {
        return Err("Top P must be between 0.0 and 1.0".to_string());
    }
    if max_tokens.is_some_and(|m| m < 1) {
        return Err("Max tokens must be at least 1".to_string());
    }

    let config = CustomOpenAIConfig {
        endpoint: endpoint.trim().to_string(),
        api_key: api_key.filter(|k| !k.trim().is_empty()),
        model: model.trim().to_string(),
        max_tokens,
        temperature,
        top_p,
    };
    SettingsRepository::save_custom_openai_config(state.db_manager.pool(), &config)
        .await
        .map_err(|e| format!("Failed to save custom OpenAI configuration: {}", e))?;
    Ok(serde_json::json!({ "status": "success", "message": "Custom OpenAI configuration saved successfully" }))
}

#[tauri::command]
pub async fn api_get_custom_openai_config<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
) -> Result<Option<CustomOpenAIConfig>, String> {
    SettingsRepository::get_custom_openai_config(state.db_manager.pool())
        .await
        .map_err(|e| format!("Failed to get custom OpenAI configuration: {}", e))
}

#[tauri::command]
pub async fn api_test_custom_openai_connection<R: Runtime>(
    _app: AppHandle<R>,
    endpoint: String,
    api_key: Option<String>,
    model: String,
) -> Result<serde_json::Value, String> {
    let endpoint_origin = url_origin_for_log(&endpoint);
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        return Err("Endpoint must start with http:// or https://".to_string());
    }

    let url = format!("{}/chat/completions", endpoint.trim_end_matches('/'));
    let test_request = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": "Hi"}],
        "max_tokens": 5
    });
    let mut request = reqwest::Client::new()
        .post(&url)
        .timeout(std::time::Duration::from_secs(30))
        .header("Content-Type", "application/json")
        .json(&test_request);
    if let Some(key) = api_key.filter(|key| !key.trim().is_empty()) {
        request = request.header("Authorization", format!("Bearer {}", key));
    }

    let response = request.send().await.map_err(|error| {
        log_error!("Custom OpenAI connection failed; endpoint_origin={}, error_class={}", endpoint_origin, reqwest_error_class(&error));
        if error.is_timeout() {
            "Connection timed out. Please check the endpoint URL.".to_string()
        } else if error.is_connect() {
            "Could not connect to endpoint. Please verify the URL is correct and the server is running.".to_string()
        } else {
            format!("Connection failed: {}", error)
        }
    })?;

    let status = response.status();
    let response_text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("Connection failed with status {}: {}", status, response_text));
    }
    let json: serde_json::Value = serde_json::from_str(&response_text)
        .map_err(|error| format!("Endpoint is reachable but returned invalid JSON: {}. Response: {}", error, response_text))?;
    let valid = json
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content").or_else(|| message.get("reasoning_content")))
        .is_some();
    if !valid {
        return Err("Endpoint is reachable but doesn't appear to be OpenAI-compatible. Response is missing 'choices' array or 'message.content' / 'message.reasoning_content' field.".to_string());
    }
    Ok(serde_json::json!({
        "status": "success",
        "message": "Connection successful and response validated",
        "http_status": status.as_u16()
    }))
}

#[cfg(test)]
mod meeting_deletion_tests {
    use super::*;

    #[tokio::test]
    async fn meeting_deletion_is_blocked_until_speaker_processing_finishes() {
        let core = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1)
            .connect("sqlite::memory:").await.unwrap();
        let feature = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1)
            .connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&core).await.unwrap();
        sqlx::migrate!("./speaker-migrations").run(&feature).await.unwrap();
        let id = "delete-during-speaker-processing";
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES (?, 'Test', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
            .bind(id).execute(&core).await.unwrap();
        let processing = crate::diarization::operations::try_meeting_edit(id).unwrap();
        let error = delete_meeting_and_cleanup(&core, &feature, id).await.unwrap_err();
        assert!(error.to_string().contains("in progress"));
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM meetings WHERE id = ?)")
            .bind(id).fetch_one(&core).await.unwrap();
        assert!(exists);
        // The active run can finish its final write before deletion is retried.
        sqlx::query("INSERT INTO meeting_diarization_status (meeting_id, current_status) VALUES (?, 'completed')")
            .bind(id).execute(&feature).await.unwrap();
        drop(processing);
        assert!(delete_meeting_and_cleanup(&core, &feature, id).await.unwrap());
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meeting_diarization_status WHERE meeting_id = ?")
            .bind(id).fetch_one(&feature).await.unwrap();
        assert_eq!(remaining, 0);
    }

    #[tokio::test]
    async fn committed_deletion_succeeds_when_speaker_cleanup_fails() {
        let core = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let feature = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE meetings (id TEXT PRIMARY KEY);
            CREATE TABLE transcripts (meeting_id TEXT);
            CREATE TABLE transcript_chunks (meeting_id TEXT);
            CREATE TABLE summary_processes (meeting_id TEXT);
            INSERT INTO meetings VALUES ('meeting'), ('other');
            INSERT INTO transcripts VALUES ('meeting'), ('other');",
        )
        .execute(&core)
        .await
        .unwrap();
        // The empty feature database forces cleanup to fail after core commit.
        assert!(delete_meeting_and_cleanup(&core, &feature, "meeting")
            .await
            .unwrap());
        let remaining: Vec<String> = sqlx::query_scalar("SELECT id FROM meetings")
            .fetch_all(&core)
            .await
            .unwrap();
        assert_eq!(remaining, vec!["other"]);
        let transcripts: Vec<String> = sqlx::query_scalar("SELECT meeting_id FROM transcripts")
            .fetch_all(&core)
            .await
            .unwrap();
        assert_eq!(transcripts, vec!["other"]);
        assert!(!delete_meeting_and_cleanup(&core, &feature, "meeting")
            .await
            .unwrap());
    }
}


#[cfg(test)]
mod external_url_tests {
    use super::parse_external_url;

    #[test]
    fn external_url_preserves_https_query_parameters_and_escapes() {
        let raw = "https://example.invalid/path?a=1&b=2&literal=%25PATH%25#section";
        let url = parse_external_url(raw).unwrap();
        assert_eq!(url.as_str(), raw);
        assert_eq!(url.query_pairs().collect::<Vec<_>>(), [
            ("a".into(), "1".into()),
            ("b".into(), "2".into()),
            ("literal".into(), "%PATH%".into()),
        ]);
    }

    #[test]
    fn external_url_rejects_invalid_urls_and_non_https_schemes() {
        for raw in [
            "", "not a URL", "/relative", "//example.invalid", "https://",
            "http://example.invalid", "javascript:alert(1)", "data:text/html,test",
            "file:///C:/Windows/System32/cmd.exe", "mailto:test@example.invalid",
        ] {
            assert!(parse_external_url(raw).is_err(), "accepted {raw:?}");
        }
    }
}
