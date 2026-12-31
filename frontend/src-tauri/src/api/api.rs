use log::{debug as log_debug, error as log_error, info as log_info, warn as log_warn};
use crate::audio::recording_saver::TranscriptSegment as RecordedSegment;
use crate::utils::url_origin_for_log;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tauri::{AppHandle, Runtime};
use tauri_plugin_store::StoreExt;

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

// Hardcoded server URL
const APP_SERVER_URL: &str = "http://localhost:5167";

#[derive(Debug, Serialize, Deserialize)]
pub struct ApiResponse<T> {
    pub success: bool,
    pub data: Option<T>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Meeting {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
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
pub struct ProfileRequest {
    pub email: String,
    pub license_key: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SaveProfileRequest {
    pub id: String,
    pub email: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UpdateProfileRequest {
    pub email: String,
    pub license_key: String,
    pub company: String,
    pub position: String,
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
pub struct SaveModelConfigRequest {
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
pub struct GetApiKeyRequest {
    pub provider: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TranscriptConfig {
    pub provider: String,
    pub model: String,
    #[serde(rename = "apiKey")]
    pub api_key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SaveTranscriptConfigRequest {
    pub provider: String,
    pub model: String,
    #[serde(rename = "apiKey")]
    pub api_key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeleteMeetingRequest {
    pub meeting_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MeetingDetails {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub transcripts: Vec<MeetingTranscript>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MeetingTranscript {
    pub id: String,
    pub text: String,
    pub timestamp: String,
    // Recording-relative timestamps for audio-transcript synchronization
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

fn apply_speaker_metadata(
    transcripts: &mut [MeetingTranscript],
    metadata: Vec<crate::database::repositories::diarization::TranscriptSpeakerMetadata>,
) {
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

#[derive(Debug, Default, Serialize, Deserialize)]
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

impl From<RecordedSegment> for TranscriptSegment {
    fn from(segment: RecordedSegment) -> Self {
        Self {
            id: segment.id,
            text: segment.text,
            timestamp: segment.display_time,
            audio_start_time: Some(segment.audio_start_time),
            audio_end_time: Some(segment.audio_end_time),
            duration: Some(segment.duration),
            speaker_id: segment.speaker_id,
            speaker_label: segment.speaker_label,
            speaker_profile_id: segment.speaker_profile_id,
            speaker_source: segment.speaker_source,
            speaker_color: segment.speaker_color,
            is_overlap: segment.is_overlap,
            candidate_speaker_ids: segment.candidate_speaker_ids,
            diarization_status: segment.diarization_status,
            diarization_method: segment.diarization_method,
            diarization_confidence: segment.diarization_confidence.map(f64::from),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: Option<String>,
    pub email: String,
    pub license_key: String,
    pub company: Option<String>,
    pub position: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub is_licensed: bool,
}

// Helper function to get auth token from store (optional)
#[allow(dead_code)]
async fn get_auth_token<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    let store = match app.store("store.json") {
        Ok(store) => store,
        Err(_) => return None,
    };

    match store.get("authToken") {
        Some(token) if token.as_str().is_some() => {
            log_info!("Auth token loaded from store");
            token.as_str().map(str::to_owned)
        }
        Some(_) => {
            log_warn!("Auth token in store is not a string");
            None
        }
        None => {
            log_warn!("No auth token found in store");
            None
        }
    }
}

// Helper function to get server address - now hardcoded
async fn get_server_address<R: Runtime>(_app: &AppHandle<R>) -> Result<String, String> {
    log_info!(
        "Using configured API origin={}",
        url_origin_for_log(APP_SERVER_URL)
    );
    Ok(APP_SERVER_URL.to_string())
}

// Generic API call function with optional authentication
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
async fn make_api_request<R: Runtime, T: for<'de> Deserialize<'de>>(
    app: &AppHandle<R>,
    endpoint: &str,
    method: &str,
    body: Option<&str>,
    additional_headers: Option<HashMap<String, String>>,
    auth_token: Option<String>,
) -> Result<T, String> {
    let client = reqwest::Client::new();
    let server_url = get_server_address(app).await?;
    let url = format!("{}{}", server_url, endpoint);
    let origin = url_origin_for_log(&url);
    log_info!(
        "API request started; method={}, route={}, origin={}",
        method,
        endpoint.split('?').next().unwrap_or(endpoint),
        origin
    );

    let mut request = match method.to_uppercase().as_str() {
        "GET" => client.get(&url),
        "POST" => client.post(&url),
        "PUT" => client.put(&url),
        "DELETE" => client.delete(&url),
        _ => return Err(format!("Unsupported HTTP method: {}", method)),
    };

    if let Some(token) = auth_token {
        request = request.header("Authorization", format!("Bearer {}", token));
    } else {
        log_warn!("API request has no authorization token");
    }

    request = request.header("Content-Type", "application/json");
    if let Some(headers) = additional_headers {
        for (key, value) in headers {
            request = request.header(&key, &value);
        }
    }
    if let Some(body_str) = body {
        request = request.body(body_str.to_string());
    }

    let response = request.send().await.map_err(|error| {
        log_error!(
            "API request failed; method={}, route={}, origin={}, error_class={}",
            method,
            endpoint.split('?').next().unwrap_or(endpoint),
            origin,
            reqwest_error_class(&error)
        );
        format!("Request failed: {}", error)
    })?;
    let status = response.status();

    if !status.is_success() {
        let error_text = response
            .text()
            .await
            .unwrap_or_else(|_| "Unknown error".to_string());
        log_error!(
            "API response failed; method={}, route={}, origin={}, status={}, response_bytes={}",
            method,
            endpoint.split('?').next().unwrap_or(endpoint),
            origin,
            status,
            error_text.len()
        );
        return Err(format!("HTTP {}: {}", status, error_text));
    }

    let response_text = response.text().await.map_err(|error| {
        log_error!(
            "API response read failed; method={}, route={}, origin={}, error_class={}",
            method,
            endpoint.split('?').next().unwrap_or(endpoint),
            origin,
            reqwest_error_class(&error)
        );
        format!("Failed to read response: {}", error)
    })?;
    log_info!(
        "API response received; method={}, route={}, origin={}, status={}, response_bytes={}",
        method,
        endpoint.split('?').next().unwrap_or(endpoint),
        origin,
        status,
        response_text.len()
    );

    serde_json::from_str(&response_text).map_err(|error| {
        log_error!(
            "API response parse failed; method={}, route={}, origin={}, status={}, error_class=json",
            method,
            endpoint.split('?').next().unwrap_or(endpoint),
            origin,
            status
        );
        format!("Failed to parse JSON: {}", error)
    })
}

// API Commands for Tauri

#[tauri::command]
pub async fn api_get_meetings<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    auth_token: Option<String>,
) -> Result<Vec<Meeting>, String> {
    log_info!(
        "api_get_meetings called with auth_token(native) : {}",
        auth_token.is_some()
    );
    let pool = state.db_manager.pool();
    let meetings: Result<Vec<MeetingModel>, sqlx::Error> =
        MeetingsRepository::get_meetings(pool).await;

    match meetings {
        Ok(meeting_models) => {
            log_info!("Successfully got {} meetings", meeting_models.len());

            let result: Vec<Meeting> = meeting_models
                .into_iter()
                .map(|m| Meeting {
                    id: m.id,
                    title: m.title,
                })
                .collect();
            Ok(result)
        }
        Err(e) => {
            log_error!("Error getting meetings: {}", e);
            Err(e.to_string())
        }
    }
}

#[tauri::command]
pub async fn api_search_transcripts<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    query: String,
    auth_token: Option<String>,
) -> Result<Vec<TranscriptSearchResult>, String> {
    log_info!(
        "Transcript search requested; query_chars={}, auth_present={}",
        query.chars().count(),
        auth_token.is_some()
    );

    let pool = state.db_manager.pool();

    match TranscriptsRepository::search_transcripts(pool, &query).await {
        Ok(results) => {
            log_info!(
                "Search completed successfully with {} results.",
                results.len()
            );
            Ok(results)
        }
        Err(e) => {
            log_error!("Transcript search failed");
            Err(format!("Failed to search transcripts: {}", e))
        }
    }
}

#[tauri::command]
pub async fn api_get_profile<R: Runtime>(
    app: AppHandle<R>,
    email: String,
    license_key: String,
    auth_token: Option<String>,
) -> Result<Profile, String> {
    log_info!("Profile lookup requested; auth_present={}", auth_token.is_some());

    let profile_request = ProfileRequest { email, license_key };
    let body = serde_json::to_string(&profile_request).map_err(|e| e.to_string())?;

    make_api_request::<R, Profile>(&app, "/get-profile", "POST", Some(&body), None, auth_token)
        .await
}

#[tauri::command]
pub async fn api_save_profile<R: Runtime>(
    app: AppHandle<R>,
    id: String,
    email: String,
    auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    log_info!("Profile save requested; auth_present={}", auth_token.is_some());

    let save_request = SaveProfileRequest { id, email };
    let body = serde_json::to_string(&save_request).map_err(|e| e.to_string())?;

    make_api_request::<R, serde_json::Value>(
        &app,
        "/save-profile",
        "POST",
        Some(&body),
        None,
        auth_token,
    )
    .await
}

#[tauri::command]
pub async fn api_update_profile<R: Runtime>(
    app: AppHandle<R>,
    email: String,
    license_key: String,
    company: String,
    position: String,
    auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    log_info!("Profile update requested; auth_present={}", auth_token.is_some());

    let update_request = UpdateProfileRequest {
        email,
        license_key,
        company,
        position,
    };
    let body = serde_json::to_string(&update_request).map_err(|e| e.to_string())?;

    make_api_request::<R, serde_json::Value>(
        &app,
        "/update-profile",
        "POST",
        Some(&body),
        None,
        auth_token,
    )
    .await
}

#[tauri::command]
pub async fn api_get_model_config<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    _auth_token: Option<String>,
) -> Result<Option<ModelConfig>, String> {
    log_info!("api_get_model_config called (native)");
    let pool = state.db_manager.pool();

    match SettingsRepository::get_model_config(pool).await {
        Ok(Some(config)) => {
            log_info!(
                "Model config loaded; provider={}, model={}, whisper_model={}, endpoint_configured={}",
                config.provider,
                config.model,
                config.whisper_model,
                config.ollama_endpoint.is_some()
            );
            match SettingsRepository::get_api_key(pool, &config.provider).await {
                Ok(api_key) => {
                    log_info!("Successfully retrieved model config and API key.");
                    Ok(Some(ModelConfig {
                        provider: config.provider,
                        model: config.model,
                        whisper_model: config.whisper_model,
                        api_key,
                        ollama_endpoint: config.ollama_endpoint,
                    }))
                }
                Err(e) => {
                    log_error!(
                        "Failed to get API key for provider {}: {}",
                        &config.provider,
                        e
                    );
                    Err(e.to_string())
                }
            }
        }
        Ok(None) => {
            log_warn!("⚠️ No model config found in database - database may be empty or settings table not initialized");
            Ok(None)
        }
        Err(e) => {
            log_error!("❌ Failed to get model config from database: {}", e);
            Err(e.to_string())
        }
    }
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
    log_info!(
        "Model config save requested; provider={}, model={}, whisper_model={}, endpoint_configured={}",
        provider,
        model,
        whisper_model,
        ollama_endpoint.is_some()
    );
    let pool = state.db_manager.pool();

    if let Err(e) = SettingsRepository::save_model_config(
        pool,
        &provider,
        &model,
        &whisper_model,
        ollama_endpoint.as_deref(),
    )
    .await
    {
        log_error!("❌ Failed to save model config to database: {}", e);
        return Err(e.to_string());
    }

    // Skip API key saving for custom-openai provider (it uses customOpenAIConfig JSON instead)
    if let Some(key) = api_key {
        if !key.is_empty() && provider != "custom-openai" {
            log_info!("🔑 API key provided, saving...");
            if let Err(e) = SettingsRepository::save_api_key(pool, &provider, &key).await {
                log_error!("❌ Failed to save API key: {}", e);
                return Err(e.to_string());
            }
        }
    }

    // Trigger graceful shutdown of built-in AI sidecar if it's running
    // This ensures that if the user switched models/providers, the old one is cleaned up
    // The shutdown happens in the background, so it won't block the UI
    if let Err(e) = crate::summary::summary_engine::client::shutdown_sidecar_gracefully().await {
        log_warn!("Failed to initiate graceful sidecar shutdown: {}", e);
    }

    log_info!("✅ Successfully saved model configuration to database");
    Ok(
        serde_json::json!({ "status": "success", "message": "Model configuration saved successfully" }),
    )
}

#[tauri::command]
pub async fn api_get_api_key<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    provider: String,
    _auth_token: Option<String>,
) -> Result<String, String> {
    log_info!(
        "api_get_api_key called (native) for provider '{}'",
        &provider
    );
    match SettingsRepository::get_api_key(&state.db_manager.pool(), &provider).await {
        Ok(key) => {
            log_info!(
                "Successfully retrieved API key for provider '{}'.",
                &provider
            );
            Ok(key.unwrap_or_default())
        }
        Err(e) => {
            log_error!("Failed to get API key for provider '{}': {}", &provider, e);
            Err(e.to_string())
        }
    }
}

#[tauri::command]
pub async fn api_get_transcript_config<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    _auth_token: Option<String>,
) -> Result<Option<TranscriptConfig>, String> {
    log_info!("api_get_transcript_config called (native)");
    let pool = state.db_manager.pool();

    match SettingsRepository::get_transcript_config(pool).await {
        Ok(Some(config)) => {
            log_info!(
                "Found transcript config: provider={}, model={}",
                &config.provider,
                &config.model
            );
            match SettingsRepository::get_transcript_api_key(pool, &config.provider).await {
                Ok(api_key) => {
                    log_info!("Successfully retrieved transcript config and API key.");
                    Ok(Some(TranscriptConfig {
                        provider: config.provider,
                        model: config.model,
                        api_key,
                    }))
                }
                Err(e) => {
                    log_error!(
                        "Failed to get transcript API key for provider {}: {}",
                        &config.provider,
                        e
                    );
                    Err(e.to_string())
                }
            }
        }
        Ok(None) => {
            log_info!("No transcript model has been selected.");
            Ok(None)
        }
        Err(e) => {
            log_error!("Failed to get transcript config: {}", e);
            Err(e.to_string())
        }
    }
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
    log_info!(
        "Transcript config save requested; provider={}, model={}",
        provider,
        model
    );
    if provider.trim().is_empty() || model.trim().is_empty() {
        return Err("Select a transcription provider and model before saving.".to_string());
    }
    let pool = state.db_manager.pool();

    if let Err(e) = SettingsRepository::save_transcript_config(pool, &provider, &model).await {
        log_error!("Failed to save transcript config: {}", e);
        return Err(e.to_string());
    }

    if let Some(key) = api_key {
        if !key.is_empty() {
            log_info!("API key provided, saving for transcript provider...");
            if let Err(e) = SettingsRepository::save_transcript_api_key(pool, &provider, &key).await
            {
                log_error!("Failed to save transcript API key: {}", e);
                return Err(e.to_string());
            }
        }
    }

    log_info!("Successfully saved transcript configuration.");
    Ok(
        serde_json::json!({ "status": "success", "message": "Transcript configuration saved successfully" }),
    )
}

#[tauri::command]
pub async fn api_get_transcript_api_key<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    provider: String,
    _auth_token: Option<String>,
) -> Result<String, String> {
    log_info!(
        "api_get_transcript_api_key called (native) for provider '{}'",
        &provider
    );
    match SettingsRepository::get_transcript_api_key(&state.db_manager.pool(), &provider).await {
        Ok(key) => {
            log_info!(
                "Successfully retrieved transcript API key for provider '{}'.",
                &provider
            );
            Ok(key.unwrap_or_default())
        }
        Err(e) => {
            log_error!(
                "Failed to get transcript API key for provider '{}': {}",
                &provider,
                e
            );
            Err(e.to_string())
        }
    }
}

#[tauri::command]
pub async fn api_delete_api_key<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    provider: String,
    _auth_token: Option<String>,
) -> Result<(), String> {
    log_info!(
        "log_api_delete_api_key called (native) for provider '{}'",
        &provider
    );
    match SettingsRepository::delete_api_key(&state.db_manager.pool(), &provider).await {
        Ok(_) => {
            log_info!("Successfully deleted API key for provider '{}'.", &provider);
            Ok(())
        }
        Err(e) => {
            log_error!(
                "Failed to delete API key for provider '{}': {}",
                &provider,
                e
            );
            Err(e.to_string())
        }
    }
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
    auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    log_info!(
        "api_delete_meeting called for meeting_id(native): {}, auth_token: {}",
        meeting_id,
        auth_token.is_some()
    );

    let pool = state.db_manager.pool();

    match delete_meeting_and_cleanup(pool, state.speaker_store.pool(), &meeting_id).await {
        Ok(true) => {
            log_info!("Successfully deleted meeting {}", meeting_id);
            Ok(serde_json::json!({
                "status": "success",
                "message": "Meeting deleted successfully"
            }))
        }
        Ok(false) => {
            log_warn!("Meeting not found or already deleted: {}", meeting_id);
            Err(format!(
                "Meeting not found or could not be deleted: {}",
                meeting_id
            ))
        }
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
    auth_token: Option<String>,
) -> Result<MeetingDetails, String> {
    log_info!(
        "api_get_meeting called(native) for meeting_id: {}, auth_token: {}",
        meeting_id,
        auth_token.is_some()
    );

    let pool = state.db_manager.pool();

    match MeetingsRepository::get_meeting(pool, &meeting_id).await {
        Ok(Some(mut meeting)) => {
            let ids = meeting
                .transcripts
                .iter()
                .map(|transcript| transcript.id.clone())
                .collect::<Vec<_>>();
            let metadata = crate::database::repositories::diarization::DiarizationRepository::get_transcript_metadata(
                state.speaker_store.pool(),
                &ids,
            )
            .await
            .map_err(|error| format!("Failed to retrieve speaker metadata: {error}"))?;
            apply_speaker_metadata(&mut meeting.transcripts, metadata);
            log_info!("Successfully retrieved meeting {}", meeting_id);
            Ok(meeting)
        }
        Ok(None) => {
            log_warn!("Meeting not found: {}", meeting_id);
            Err(format!("Meeting not found: {}", meeting_id))
        }
        Err(e) => {
            log_error!("Error retrieving meeting {}: {}", meeting_id, e);
            Err(format!("Failed to retrieve meeting: {}", e))
        }
    }
}

/// Get meeting metadata without transcripts (for pagination)
#[tauri::command]
pub async fn api_get_meeting_metadata<R: Runtime>(
    _app: AppHandle<R>,
    meeting_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<MeetingMetadata, String> {
    log_info!(
        "api_get_meeting_metadata called for meeting_id: {}",
        meeting_id
    );

    let pool = state.db_manager.pool();

    match MeetingsRepository::get_meeting_metadata(pool, &meeting_id).await {
        Ok(Some(meeting)) => {
            log_info!("Successfully retrieved meeting metadata {}", meeting_id);
            Ok(MeetingMetadata {
                id: meeting.id,
                title: meeting.title,
                created_at: meeting.created_at.0.to_rfc3339(),
                updated_at: meeting.updated_at.0.to_rfc3339(),
                folder_path: meeting.folder_path,
            })
        }
        Ok(None) => {
            log_warn!("Meeting not found: {}", meeting_id);
            Err(format!("Meeting not found: {}", meeting_id))
        }
        Err(e) => {
            log_error!("Error retrieving meeting metadata {}: {}", meeting_id, e);
            Err(format!("Failed to retrieve meeting metadata: {}", e))
        }
    }
}

/// Get paginated transcripts for a meeting
#[tauri::command]
pub async fn api_get_meeting_transcripts<R: Runtime>(
    _app: AppHandle<R>,
    meeting_id: String,
    limit: i64,
    offset: i64,
    state: tauri::State<'_, AppState>,
) -> Result<PaginatedTranscriptsResponse, String> {
    log_info!(
        "api_get_meeting_transcripts called for meeting_id: {}, limit: {}, offset: {}",
        meeting_id,
        limit,
        offset
    );

    let pool = state.db_manager.pool();

    match MeetingsRepository::get_meeting_transcripts_paginated(pool, &meeting_id, limit, offset)
        .await
    {
        Ok((transcripts, total_count)) => {
            log_info!(
                "Successfully retrieved {} transcripts for meeting {} (total: {})",
                transcripts.len(),
                meeting_id,
                total_count
            );

            // Convert Transcript to MeetingTranscript
            let mut meeting_transcripts = transcripts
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

            let ids = meeting_transcripts
                .iter()
                .map(|transcript| transcript.id.clone())
                .collect::<Vec<_>>();
            let metadata = crate::database::repositories::diarization::DiarizationRepository::get_transcript_metadata(
                state.speaker_store.pool(),
                &ids,
            )
            .await
            .map_err(|error| format!("Failed to retrieve speaker metadata: {error}"))?;
            apply_speaker_metadata(&mut meeting_transcripts, metadata);

            let has_more = (offset + meeting_transcripts.len() as i64) < total_count;

            Ok(PaginatedTranscriptsResponse {
                transcripts: meeting_transcripts,
                total_count,
                has_more,
            })
        }
        Err(e) => {
            log_error!(
                "Error retrieving transcripts for meeting {}: {}",
                meeting_id,
                e
            );
            Err(format!("Failed to retrieve transcripts: {}", e))
        }
    }
}

#[tauri::command]
pub async fn api_save_meeting_title<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    title: String,
    auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    log_info!(
        "api_save_meeting_title called for meeting_id: {}, auth_token: {}",
        meeting_id,
        auth_token.is_some()
    );
    let pool = state.db_manager.pool();
    match MeetingsRepository::update_meeting_title(pool, &meeting_id, &title).await {
        Ok(true) => {
            log_info!("Successfully saved meeting title");
            Ok(serde_json::json!({"message": "Meeting title saved successfully"}))
        }
        Ok(false) => {
            log_error!("No meeting found with id {}", meeting_id);
            Err(format!("No meeting found with id {}", meeting_id))
        }
        Err(e) => {
            log_error!("Failed to update meeting {}", e);
            Err(format!("Failed to update meeting: {}", e))
        }
    }
}

#[tauri::command]
pub async fn api_save_transcript<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    meeting_title: String,
    transcripts: Vec<serde_json::Value>,
    folder_path: Option<String>,
    auth_token: Option<String>,
) -> Result<serde_json::Value, String> {
    log_info!(
        "Transcript save requested; transcript_count={}, folder_configured={}, auth_present={}",
        transcripts.len(),
        folder_path.is_some(),
        auth_token.is_some()
    );

    // Convert serde_json::Value to TranscriptSegment
    let transcripts_to_save: Vec<TranscriptSegment> = transcripts
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            log_error!("Failed to parse transcript segments: {}", e);
            format!(
                "Invalid transcript data format: {}. Please check the data structure.",
                e
            )
        })?;

    save_meeting(
        state.db_manager.pool(),
        state.speaker_store.pool(),
        &meeting_id,
        &meeting_title,
        &transcripts_to_save,
        folder_path,
    )
    .await
    .map_err(|e| {
        log_error!("Transcript save failed");
        format!("Failed to save transcript: {}", e)
    })?;
    Ok(serde_json::json!({
        "status": "success",
        "message": "Transcript saved successfully",
        "meeting_id": meeting_id
    }))
}

/// Save a meeting under its recording's ID. A second save of the same
/// recording, such as a later manual recovery, changes nothing.
async fn save_meeting(
    core_pool: &sqlx::SqlitePool,
    feature_pool: &sqlx::SqlitePool,
    meeting_id: &str,
    title: &str,
    transcripts: &[TranscriptSegment],
    folder_path: Option<String>,
) -> Result<(), sqlx::Error> {
    let created =
        TranscriptsRepository::save_transcript(core_pool, meeting_id, title, transcripts, folder_path)
            .await?;
    if !created {
        return Ok(());
    }
    // Speaker metadata is a feature-layer hook after the upstream core
    // transaction commits. A feature-store error never rolls back or
    // duplicates the successfully saved meeting.
    if let Err(error) =
        persist_committed_speaker_metadata(feature_pool, core_pool, meeting_id, transcripts).await
    {
        log_error!(
            "Meeting {} was saved, but provisional speaker metadata was not: {}",
            meeting_id,
            error
        );
    }
    log_info!("Saved meeting {}", meeting_id);
    Ok(())
}

/// Save the meeting of a recording that just stopped.
pub(crate) async fn save_recorded_meeting<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    title: &str,
    mut segments: Vec<RecordedSegment>,
    folder_path: Option<String>,
) -> Result<(), String> {
    use tauri::Manager;
    let state = app
        .try_state::<AppState>()
        .ok_or("The database is not ready")?;
    segments.sort_by(|a, b| {
        a.audio_start_time
            .total_cmp(&b.audio_start_time)
            .then(a.sequence_id.cmp(&b.sequence_id))
    });
    let transcripts: Vec<TranscriptSegment> = segments.into_iter().map(Into::into).collect();
    save_meeting(
        state.db_manager.pool(),
        state.speaker_store.pool(),
        meeting_id,
        title,
        &transcripts,
        folder_path,
    )
    .await
    .map_err(|error| error.to_string())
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

/// Opens the meeting's recording folder in the system file explorer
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

// Simple test command to check backend connectivity
#[tauri::command]
pub async fn test_backend_connection<R: Runtime>(
    app: AppHandle<R>,
    auth_token: Option<String>,
) -> Result<String, String> {
    log_debug!("Testing backend connection...");

    let client = reqwest::Client::new();
    let server_url = get_server_address(&app).await?;

    log_debug!("Testing connection to origin={}", url_origin_for_log(&server_url));

    let mut request = client.get(&format!("{}/docs", server_url));

    if let Some(token) = auth_token {
        request = request.header("Authorization", format!("Bearer {}", token));
    }

    match request.send().await {
        Ok(response) => {
            let status = response.status();
            log_debug!("Backend responded with status: {}", status);
            Ok(format!("Backend is reachable. Status: {}", status))
        }
        Err(e) => {
            log_debug!(
                "Backend connection failed; error_class={}",
                reqwest_error_class(&e)
            );
            Err(format!("Failed to connect to backend: {}", e))
        }
    }
}

#[tauri::command]
pub async fn debug_backend_connection<R: Runtime>(app: AppHandle<R>) -> Result<String, String> {
    log_debug!("=== DEBUG: Testing backend connection ===");

    // Test 1: Check server address from store
    let server_url = match get_server_address(&app).await {
        Ok(url) => {
            log_debug!("Configured backend origin={}", url_origin_for_log(&url));
            url
        }
        Err(e) => {
            log_error!("Failed to resolve configured backend origin");
            return Err(format!("Failed to get server URL: {}", e));
        }
    };

    // Test 2: Make a simple HTTP request to the backend
    let client = reqwest::Client::new();
    let test_url = format!("{}/docs", server_url); // Try the docs endpoint which should be public

    log_debug!("Testing connection to origin={}", url_origin_for_log(&test_url));

    match client.get(&test_url).send().await {
        Ok(response) => {
            let status = response.status();
            log_debug!("✓ Backend responded with status: {}", status);
            Ok(format!(
                "Backend connection successful! Status: {}, URL: {}",
                status, server_url
            ))
        }
        Err(e) => {
            log_error!(
                "Backend connection failed; error_class={}",
                reqwest_error_class(&e)
            );
            Err(format!("Backend connection failed: {}", e))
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

// ===== CUSTOM OPENAI API COMMANDS =====

/// Saves the custom OpenAI configuration
/// This configuration is stored as JSON and includes endpoint, apiKey, model, and optional parameters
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
    // Endpoints are not logged: a URL can carry a user name, password or token.
    log_info!("Custom OpenAI config save requested; model={}", model);

    // Validate required fields
    if endpoint.trim().is_empty() {
        return Err("Endpoint URL is required".to_string());
    }
    if model.trim().is_empty() {
        return Err("Model name is required".to_string());
    }

    // Validate endpoint URL format
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        return Err("Endpoint must start with http:// or https://".to_string());
    }

    // Validate optional numeric parameters
    if let Some(temp) = temperature {
        if !(0.0..=2.0).contains(&temp) {
            return Err("Temperature must be between 0.0 and 2.0".to_string());
        }
    }
    if let Some(top) = top_p {
        if !(0.0..=1.0).contains(&top) {
            return Err("Top P must be between 0.0 and 1.0".to_string());
        }
    }
    if let Some(tokens) = max_tokens {
        if tokens < 1 {
            return Err("Max tokens must be at least 1".to_string());
        }
    }

    let config = CustomOpenAIConfig {
        endpoint: endpoint.trim().to_string(),
        api_key: api_key.filter(|k| !k.trim().is_empty()),
        model: model.trim().to_string(),
        max_tokens,
        temperature,
        top_p,
    };

    let pool = state.db_manager.pool();

    match SettingsRepository::save_custom_openai_config(pool, &config).await {
        Ok(()) => {
            log_info!("Custom OpenAI config saved");
            Ok(serde_json::json!({
                "status": "success",
                "message": "Custom OpenAI configuration saved successfully"
            }))
        }
        Err(e) => {
            log_error!("Failed to save custom OpenAI config");
            Err(format!("Failed to save custom OpenAI configuration: {}", e))
        }
    }
}

/// Gets the custom OpenAI configuration
#[tauri::command]
pub async fn api_get_custom_openai_config<R: Runtime>(
    _app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
) -> Result<Option<CustomOpenAIConfig>, String> {
    log_info!("api_get_custom_openai_config called");

    let pool = state.db_manager.pool();

    match SettingsRepository::get_custom_openai_config(pool).await {
        Ok(config) => {
            if let Some(config) = &config {
                log_info!("Custom OpenAI config loaded; model={}", config.model);
            } else {
                log_info!("No custom OpenAI config found");
            }
            Ok(config)
        }
        Err(e) => {
            log_error!("❌ Failed to get custom OpenAI config: {}", e);
            Err(format!("Failed to get custom OpenAI configuration: {}", e))
        }
    }
}

/// Tests the connection to a custom OpenAI-compatible endpoint
/// Makes a minimal request to verify the endpoint is reachable and responds correctly
#[tauri::command]
pub async fn api_test_custom_openai_connection<R: Runtime>(
    _app: AppHandle<R>,
    endpoint: String,
    api_key: Option<String>,
    model: String,
) -> Result<serde_json::Value, String> {
    test_custom_openai_connection(endpoint, api_key, model).await
}

async fn test_custom_openai_connection(
    endpoint: String,
    api_key: Option<String>,
    model: String,
) -> Result<serde_json::Value, String> {
    log_info!("Custom OpenAI connection test requested; model={}", model);

    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        return Err("Endpoint must start with http:// or https://".to_string());
    }

    let url = format!("{}/chat/completions", endpoint.trim_end_matches('/'));
    let test_request = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": "Hi"}],
        "max_tokens": 5
    });
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| {
            format!(
                "Failed to create HTTP client: {}",
                crate::http_error::request_error(&e)
            )
        })?;
    let mut request = client
        .post(&url)
        .header("Content-Type", "application/json")
        .json(&test_request);

    if let Some(key) = api_key.filter(|key| !key.trim().is_empty()) {
        request = request.header("Authorization", format!("Bearer {}", key));
    }

    match request.send().await {
        Ok(response) => {
            let status = response.status();
            let response_text = response.text().await.unwrap_or_default();
            log_info!(
                "Custom OpenAI connection response; status={}, response_bytes={}",
                status,
                response_text.len()
            );

            if status.is_success() {
                match serde_json::from_str::<serde_json::Value>(&response_text) {
                    Ok(json)
                        if json
                            .get("choices")
                            .and_then(serde_json::Value::as_array)
                            .and_then(|choices| choices.first())
                            .and_then(|choice| choice.get("message"))
                            .and_then(|message| {
                                message
                                    .get("content")
                                    .or_else(|| message.get("reasoning_content"))
                            })
                            .is_some() =>
                    {
                        log_info!("Custom OpenAI connection validated; status={}", status);
                        Ok(serde_json::json!({
                            "status": "success",
                            "message": "Connection successful and response validated",
                            "http_status": status.as_u16()
                        }))
                    }
                    Ok(_) => {
                        log_warn!("Custom OpenAI response is not compatible; status={}", status);
                        Err("Endpoint is reachable but doesn't appear to be OpenAI-compatible. Response is missing 'choices' array or 'message.content' / 'message.reasoning_content' field.".to_string())
                    }
                    Err(_) => {
                        log_warn!("Custom OpenAI response is invalid JSON; status={}", status);
                        Err("Endpoint is reachable but returned invalid JSON.".to_string())
                    }
                }
            } else {
                let message = crate::http_error::status_error(status);
                log_warn!("Custom OpenAI connection test failed: {}", message);
                Err(message)
            }
        }
        Err(error) => {
            let message = crate::http_error::request_error(&error);
            log_error!(
                "Custom OpenAI connection test failed; error_class={}: {}",
                reqwest_error_class(&error),
                message
            );
            Err(message.to_string())
        }
    }
}

#[cfg(test)]
mod connection_privacy_tests {
    use super::*;
    use crate::http_error::test_support::{assert_private, closed_endpoint, respond_once};
    use std::sync::{Mutex, Once};

    struct CapturedLogs;
    static LOGS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static LOGGER: CapturedLogs = CapturedLogs;
    static INITIALIZE: Once = Once::new();

    impl log::Log for CapturedLogs {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.target() == "app_lib::api::api"
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                LOGS.lock().unwrap().push(record.args().to_string());
            }
        }
        fn flush(&self) {}
    }

    #[tokio::test]
    async fn failed_connection_tests_keep_credentials_out_of_results_and_logs() {
        INITIALIZE.call_once(|| {
            log::set_logger(&LOGGER).unwrap();
            log::set_max_level(log::LevelFilter::Info);
        });
        let error = test_custom_openai_connection(
            closed_endpoint(),
            Some("review-header-secret".into()),
            "model".into(),
        )
        .await
        .unwrap_err();
        assert_private(&error);
        for (status, body) in [
            (
                "401 Unauthorized",
                "review-password review-query-secret review-header-secret",
            ),
            ("200 OK", "invalid JSON review-header-secret"),
            ("200 OK", r#"{"unexpected":"review-header-secret"}"#),
        ] {
            let (endpoint, server) = respond_once(status, body).await;
            let error = test_custom_openai_connection(
                endpoint,
                Some("review-header-secret".into()),
                "model".into(),
            )
            .await
            .unwrap_err();
            server.await.unwrap();
            assert_private(&error);
            if status.starts_with("401") {
                assert!(error.contains("HTTP 401"));
            }
        }
        let logs = LOGS.lock().unwrap().join("\n");
        assert!(
            logs.contains("connection test failed"),
            "the real error log must be captured"
        );
        assert_private(&logs);
    }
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

#[cfg(test)]
mod recorded_meeting_tests {
    use super::*;

    async fn pool(migrator: sqlx::migrate::Migrator) -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        migrator.run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn a_later_recovery_keeps_the_saved_meeting_and_its_speaker_edits() {
        let core = pool(sqlx::migrate!("./migrations")).await;
        let feature = pool(sqlx::migrate!("./speaker-migrations")).await;
        let segments: Vec<TranscriptSegment> = vec![RecordedSegment {
            text: "Hello".into(),
            speaker_id: Some("speaker-1".into()),
            speaker_label: Some("Alice".into()),
            diarization_status: Some("provisional".into()),
            ..Default::default()
        }
        .into()];
        let save = || save_meeting(&core, &feature, "meeting-a", "Meeting", &segments, None);

        save().await.unwrap();
        let updated = sqlx::query("UPDATE transcript_speakers SET speaker_label = 'Renamed'")
            .execute(&feature)
            .await
            .unwrap();
        assert_eq!(updated.rows_affected(), 1, "the first save stores speaker metadata");

        save().await.unwrap();
        let labels: Vec<String> = sqlx::query_scalar("SELECT speaker_label FROM transcript_speakers")
            .fetch_all(&feature)
            .await
            .unwrap();
        assert_eq!(labels, ["Renamed"]);
    }
}
