use std::process::Command;
use std::sync::Arc;
use std::collections::HashSet;
use serde::{Deserialize, Serialize};
use tauri::{command, AppHandle, Emitter, Runtime};
use tokio::time::{timeout, Duration, sleep};
use tokio::sync::RwLock;
use futures_util::StreamExt;
use once_cell::sync::Lazy;
use crate::ollama::metadata::ModelMetadataCache;
use crate::http_error::{request_error, status_error};

// Global set to track models currently being downloaded
static DOWNLOADING_MODELS: Lazy<Arc<RwLock<HashSet<String>>>> = Lazy::new(|| {
    Arc::new(RwLock::new(HashSet::new()))
});

/// A pull has no total time limit, because a large model on a slow link can take
/// hours. It fails only when the server sends nothing for this long.
const PULL_STALL_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(300)
};
const PULL_STALLED_MESSAGE: &str = "The model download stalled. Check the Ollama server and try again.";

// Global cache for model metadata (5 minute TTL)
static METADATA_CACHE: Lazy<ModelMetadataCache> = Lazy::new(|| {
    ModelMetadataCache::new(Duration::from_secs(300))
});

// Error categorization for better error handling and user feedback
#[derive(Debug)]
pub enum OllamaError {
    Timeout,
    NetworkError(String),
    InvalidEndpoint(String),
    ServerError(String),
    NoModelsFound,
    ParseError(String),
}

impl std::fmt::Display for OllamaError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            OllamaError::Timeout => write!(f, "Request timed out after 5 seconds. Please check if the Ollama server is running."),
            OllamaError::NetworkError(msg) => write!(f, "Network error: {}. Please check your connection and endpoint URL.", msg),
            OllamaError::InvalidEndpoint(msg) => write!(f, "Invalid endpoint: {}. Please check the URL format.", msg),
            OllamaError::ServerError(msg) => write!(f, "Ollama server error: {}", msg),
            OllamaError::NoModelsFound => write!(f, "No models found on the Ollama server. Please pull models using 'ollama pull <model>'."),
            OllamaError::ParseError(msg) => write!(f, "Failed to parse server response: {}", msg),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OllamaModel {
    pub name: String,
    pub id: String,
    pub size: String,
    pub modified: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct OllamaApiResponse {
    models: Vec<OllamaApiModel>,
}

#[derive(Debug, Serialize, Deserialize)]
struct OllamaApiModel {
    name: String,
    model: String,
    modified_at: String,
    size: i64,
}

// Helper function to check if endpoint is localhost
fn is_localhost_endpoint(endpoint: Option<&str>) -> bool {
    match endpoint {
        None | Some("") => true,
        Some(url) => {
            url.contains("localhost") ||
            url.contains("127.0.0.1") ||
            url.contains("::1")
        }
    }
}

// Helper function to validate endpoint URL format
fn validate_endpoint_url(url: &str) -> Result<(), OllamaError> {
    if url.is_empty() {
        return Ok(()); // Empty is valid (uses default)
    }

    // Check if URL starts with http:// or https://
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(OllamaError::InvalidEndpoint(
            "URL must start with http:// or https://".to_string()
        ));
    }

    Ok(())
}

#[command]
pub async fn get_ollama_models(endpoint: Option<String>) -> Result<Vec<OllamaModel>, String> {
    // Validate endpoint format if provided
    if let Some(ref ep) = endpoint {
        if let Err(e) = validate_endpoint_url(ep) {
            return Err(e.to_string());
        }
    }

    // Add timeout wrapper (5 seconds max)
    match timeout(
        Duration::from_secs(5),
        get_models_via_http_with_retry(endpoint.as_deref())
    ).await {
        Ok(Ok(models)) => {
            if models.is_empty() {
                Err(OllamaError::NoModelsFound.to_string())
            } else {
                Ok(models)
            }
        }
        Ok(Err(http_err)) => {
            // Only fallback to CLI if endpoint is localhost/empty
            if is_localhost_endpoint(endpoint.as_deref()) {
                get_models_via_cli().map_err(|cli_err| {
                    format!("{}\n\nAlso tried CLI: {}", http_err, cli_err)
                })
            } else {
                Err(http_err)
            }
        }
        Err(_) => Err(OllamaError::Timeout.to_string()),
    }
}

// HTTP request with retry logic and exponential backoff
async fn get_models_via_http_with_retry(endpoint: Option<&str>) -> Result<Vec<OllamaModel>, String> {
    const MAX_RETRIES: u32 = 2;
    const INITIAL_BACKOFF_MS: u64 = 300;

    let mut last_error = String::new();

    for attempt in 0..=MAX_RETRIES {
        match get_models_via_http_async(endpoint).await {
            Ok(models) => return Ok(models),
            Err(e) => {
                last_error = e.clone();

                // Don't retry on certain errors
                if e.contains("Invalid endpoint") || e.contains("404") {
                    return Err(e);
                }

                // If not the last attempt, wait with exponential backoff
                if attempt < MAX_RETRIES {
                    let backoff_duration = INITIAL_BACKOFF_MS * 2_u64.pow(attempt);
                    sleep(Duration::from_millis(backoff_duration)).await;
                }
            }
        }
    }

    Err(format!("Failed after {} retries: {}", MAX_RETRIES, last_error))
}

async fn get_models_via_http_async(endpoint: Option<&str>) -> Result<Vec<OllamaModel>, String> {
    let base_url = endpoint.unwrap_or("http://localhost:11434");
    let url = format!("{}/api/tags", base_url);

    let response = crate::http::api_client()
        .get(&url)
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map_err(|e| OllamaError::NetworkError(request_error(&e).to_string()).to_string())?;

    if !response.status().is_success() {
        return Err(OllamaError::ServerError(status_error(response.status())).to_string());
    }

    let api_response: OllamaApiResponse = response
        .json()
        .await
        .map_err(|e| OllamaError::ParseError(request_error(&e).to_string()).to_string())?;

    Ok(api_response
        .models
        .into_iter()
        .map(|m| OllamaModel {
            name: m.name,
            id: m.model,
            size: format_size(m.size),
            modified: m.modified_at,
        })
        .collect())
}

fn get_models_via_cli() -> Result<Vec<OllamaModel>, String> {
    let output = Command::new("ollama")
        .arg("list")
        .output()
        .map_err(|e| {
            OllamaError::NetworkError(
                format!("Ollama CLI not found or not in PATH: {}", e)
            ).to_string()
        })?;

    if !output.status.success() {
        return Err(OllamaError::ServerError(
            "The Ollama CLI could not list models. Check the server status.".to_string()
        ).to_string());
    }

    let output_str = String::from_utf8_lossy(&output.stdout);
    let mut models = Vec::new();

    // Skip the header line
    for line in output_str.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 {
            models.push(OllamaModel {
                name: parts[0].to_string(),
                id: parts[1].to_string(),
                size: format!("{} {}", parts[2], parts[3]),
                modified: parts[4..].join(" "),
            });
        }
    }

    if models.is_empty() {
        return Err(OllamaError::NoModelsFound.to_string());
    }

    Ok(models)
}

fn format_size(size: i64) -> String {
    if size < 1024 {
        format!("{} B", size)
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else if size < 1024 * 1024 * 1024 {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", size as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub status: String,
    pub completed: u64,
    pub total: u64,
}

// The notice checks the same server as the active pull, after the worker stops.
#[command]
pub async fn get_ollama_download_status(
    model_name: String,
    endpoint: Option<String>,
) -> Result<String, String> {
    if DOWNLOADING_MODELS.read().await.contains(&model_name) {
        return Ok("downloading".into());
    }
    let models = match get_ollama_models(endpoint).await {
        Ok(models) => models,
        Err(error) => {
            // No worker remains to make progress, including when the server is offline.
            log::warn!("Could not verify the stopped Ollama download: {}", error);
            return Ok("error".into());
        }
    };
    let canonical = |name: &str| {
        if name.rsplit('/').next().unwrap_or(name).contains(':') {
            name.to_string()
        } else {
            format!("{}:latest", name)
        }
    };
    Ok(if models.iter().any(|model| canonical(&model.name) == canonical(&model_name)) {
        "completed"
    } else {
        "error"
    }.into())
}

#[command]
pub async fn pull_ollama_model<R: Runtime>(
    app_handle: AppHandle<R>,
    model_name: String,
    endpoint: Option<String>,
) -> Result<(), String> {
    if !DOWNLOADING_MODELS.write().await.insert(model_name.clone()) {
        return Err(format!("Model {} is already being downloaded", model_name));
    }

    let result = pull_ollama_model_inner(&app_handle, &model_name, endpoint.as_deref()).await;
    DOWNLOADING_MODELS.write().await.remove(&model_name);
    match result {
        Ok(()) => {
            let _ = app_handle.emit(
                "ollama-model-download-complete",
                serde_json::json!({ "endpoint": endpoint, "modelName": model_name }),
            );
            Ok(())
        }
        Err((event_error, return_error)) => {
            let _ = app_handle.emit(
                "ollama-model-download-error",
                serde_json::json!({ "endpoint": endpoint, "modelName": model_name, "error": event_error }),
            );
            Err(return_error)
        }
    }
}

async fn pull_ollama_model_inner<R: Runtime>(
    app_handle: &AppHandle<R>,
    model_name: &str,
    endpoint: Option<&str>,
) -> Result<(), (String, String)> {
    let base_url = endpoint.unwrap_or("http://localhost:11434");
    let stalled = || (PULL_STALLED_MESSAGE.to_string(), PULL_STALLED_MESSAGE.to_string());
    let request = crate::http::download_client()
        .post(format!("{}/api/pull", base_url))
        .json(&serde_json::json!({ "name": model_name, "stream": true }))
        .send();
    let response = timeout(PULL_STALL_TIMEOUT, request)
        .await
        .map_err(|_| stalled())?
        .map_err(|error| {
            let msg = if error.is_connect() {
                request_error(&error).to_string()
            } else {
                format!("Failed to download model: {}", request_error(&error))
            };
            (msg.clone(), msg)
        })?;

    if !response.status().is_success() {
        let status = response.status();
        let error_message = status_error(status);
        return Err((error_message.clone(), format!("Failed to pull model: {error_message}")));
    }

    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let mut last_progress = 0u8;

    while let Some(chunk) = timeout(PULL_STALL_TIMEOUT, stream.next())
        .await
        .map_err(|_| stalled())?
    {
        let chunk = chunk.map_err(|e| {
            let msg = format!("Failed to read stream: {}", request_error(&e));
            (msg.clone(), msg)
        })?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));

        while let Some(newline_pos) = buffer.find('\n') {
            let line = buffer[..newline_pos].trim().to_string();
            buffer.drain(..=newline_pos);
            if line.is_empty() {
                continue;
            }
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&line) {
                if let (Some(completed), Some(total)) = (
                    json.get("completed").and_then(|v| v.as_u64()),
                    json.get("total").and_then(|v| v.as_u64()),
                ) {
                    if total > 0 {
                        let progress = ((completed as f64 / total as f64) * 100.0) as u8;
                        if progress != last_progress && (progress.saturating_sub(last_progress) >= 1 || progress == 100) {
                            let _ = app_handle.emit(
                                "ollama-model-download-progress",
                                serde_json::json!({ "endpoint": endpoint, "modelName": model_name, "progress": progress }),
                            );
                            last_progress = progress;
                        }
                    }
                }
                if json.get("error").and_then(|v| v.as_str()).is_some() {
                    let msg = "Ollama reported a model download error. Check the model name and server status.".to_string();
                    return Err((msg.clone(), msg));
                }
            }
        }
    }
    Ok(())
}

#[command]
pub async fn delete_ollama_model(model_name: String, endpoint: Option<String>) -> Result<(), String> {
    let base_url = endpoint.as_deref().unwrap_or("http://localhost:11434");
    let response = crate::http::api_client()
        .delete(format!("{}/api/delete", base_url))
        .json(&serde_json::json!({ "name": model_name }))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                format!("Delete request timed out for model: {}", model_name)
            } else if e.is_connect() {
                request_error(&e).to_string()
            } else {
                format!("Failed to delete model: {}", request_error(&e))
            }
        })?;

    if !response.status().is_success() {
        return Err(format!("Failed to delete model: {}", status_error(response.status())));
    }
    Ok(())
}

#[command]
pub async fn get_ollama_model_context(model_name: String, endpoint: Option<String>) -> Result<usize, String> {
    match METADATA_CACHE.get_or_fetch(&model_name, endpoint.as_deref()).await {
        Ok(metadata) => Ok(metadata.context_size),
        Err(e) => {
            log::warn!("Failed to fetch context for {}: {}. Returning default 4000", model_name, e);
            Ok(4000)
        }
    }
}

#[cfg(test)]
mod stall_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn a_pull_that_stops_sending_data_fails_as_stalled() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert_ne!(socket.read(&mut request).await.unwrap(), 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"status\":\"pulling\"}\n")
                .await
                .unwrap();
            // Keep the connection open and send nothing more.
            tokio::time::sleep(Duration::from_secs(2)).await;
        });
        let app = tauri::test::mock_app();

        let result = pull_ollama_model_inner(app.handle(), "model", Some(&endpoint)).await;

        server.abort();
        let (message, _) = result.unwrap_err();
        assert!(message.contains("stalled"), "{message}");
    }
}

#[cfg(test)]
mod download_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn failed_request_clears_worker_state_emits_error_and_permits_retry() {
        let app = tauri::test::mock_app();
        let errors = Arc::new(AtomicUsize::new(0));
        let observed = errors.clone();
        tauri::Listener::listen(&app, "ollama-model-download-error", move |_| {
            observed.fetch_add(1, Ordering::Relaxed);
        });
        let model = "failed-request-regression".to_string();
        // An invalid URL fails in send() without a network service or model transfer.
        let endpoint = Some("://invalid".to_string());
        for _ in 0..2 {
            let error = pull_ollama_model(app.handle().clone(), model.clone(), endpoint.clone()).await.unwrap_err();
            assert!(error.contains("Failed to download model"), "{error}");
            assert!(!DOWNLOADING_MODELS.read().await.contains(&model));
        }
        assert_eq!(errors.load(Ordering::Relaxed), 2);
        assert_eq!(get_ollama_download_status(model, endpoint).await.unwrap(), "error");
    }
}

#[cfg(test)]
mod privacy_tests {
    use super::*;
    use crate::http_error::test_support::{assert_private, closed_endpoint, respond_once};

    #[tokio::test]
    async fn connection_errors_do_not_expose_endpoint_credentials() {
        let endpoint = closed_endpoint();
        let error = get_models_via_http_async(Some(&endpoint))
            .await
            .unwrap_err();
        assert!(error.contains("Cannot connect"));
        assert_private(&error);
        let error = delete_ollama_model("model".into(), Some(endpoint))
            .await
            .unwrap_err();
        assert_private(&error);
    }

    #[tokio::test]
    async fn model_response_decode_errors_do_not_echo_server_text() {
        let (endpoint, server) =
            respond_once("200 OK", r#"{"models":"review-header-secret"}"#).await;
        let error = get_models_via_http_async(Some(&endpoint))
            .await
            .unwrap_err();
        server.await.unwrap();
        assert!(error.contains("decoded"));
        assert_private(&error);
    }

    #[tokio::test]
    async fn delete_errors_keep_the_status_without_echoing_response_credentials() {
        let (endpoint, server) = respond_once(
            "401 Unauthorized",
            "review-password review-query-secret review-header-secret",
        )
        .await;
        let error = delete_ollama_model("model".into(), Some(endpoint))
            .await
            .unwrap_err();
        server.await.unwrap();
        assert!(error.contains("HTTP 401"));
        assert_private(&error);
    }

    #[tokio::test]
    async fn credential_endpoints_still_reach_the_server() {
        let body =
            r#"{"models":[{"name":"model","model":"model","modified_at":"now","size":1000}]}"#;
        let (endpoint, server) = respond_once("200 OK", body).await;
        let models = get_models_via_http_async(Some(&endpoint)).await.unwrap();
        let request = server.await.unwrap();
        assert_eq!(models[0].name, "model");
        assert!(String::from_utf8_lossy(&request).contains("review-query-secret"));
    }
}
