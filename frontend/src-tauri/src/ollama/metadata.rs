use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use serde::{Deserialize, Serialize};
use reqwest::Client;
use regex::Regex;
use once_cell::sync::Lazy;
use crate::http_error::request_error;

/// Model metadata containing context size and other details
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelMetadata {
    pub name: String,
    pub context_size: usize,
    pub parameter_count: String,
    pub family: String,
}

/// Response structure from Ollama /api/show endpoint
#[derive(Debug, Deserialize)]
struct OllamaShowResponse {
    modelfile: String,
    #[serde(default)]
    details: ModelDetails,
    #[serde(default)]
    model_info: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Deserialize, Default)]
struct ModelDetails {
    #[serde(default)]
    family: String,
    #[serde(default)]
    parameter_size: String,
}

/// Cache entry with timestamp for TTL management
struct CacheEntry {
    metadata: ModelMetadata,
    fetched_at: Instant,
}

/// Thread-safe cache for model metadata with TTL
pub struct ModelMetadataCache {
    cache: Arc<RwLock<HashMap<String, CacheEntry>>>,
    ttl: Duration,
}

impl ModelMetadataCache {
    /// Create a new metadata cache with the specified TTL
    pub fn new(ttl: Duration) -> Self {
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            ttl,
        }
    }

    /// Get metadata from cache or fetch from API
    ///
    /// # Arguments
    /// * `model_name` - Name of the model (e.g., "llama3.2:1b")
    /// * `endpoint` - Optional custom Ollama endpoint
    ///
    /// # Returns
    /// ModelMetadata on success, error message on failure
    pub async fn get_or_fetch(
        &self,
        model_name: &str,
        endpoint: Option<&str>,
    ) -> Result<ModelMetadata, String> {
        let cache_key = format!("{}::{}", model_name, super::base_url(endpoint));

        // Check cache first
        {
            let cache = self.cache.read().await;
            if let Some(entry) = cache.get(&cache_key) {
                // Check if entry is still valid (within TTL)
                if entry.fetched_at.elapsed() < self.ttl {
                    log::debug!("Cache hit for model {}: context_size={}",
                    model_name,
                    entry.metadata.context_size);
                    return Ok(entry.metadata.clone());
                }
            }
        }

        // Cache miss or expired - fetch from API
        log::info!("Fetching metadata for model: {}", model_name);
        let metadata = fetch_model_info(model_name, endpoint).await?;

        // Store in cache
        {
            let mut cache = self.cache.write().await;
            cache.insert(
                cache_key,
                CacheEntry {
                    metadata: metadata.clone(),
                    fetched_at: Instant::now(),
                },
            );
        }

        Ok(metadata)
    }

    /// Clear all cached entries (useful for testing or manual refresh)
    #[allow(dead_code)]
    pub async fn clear(&self) {
        let mut cache = self.cache.write().await;
        cache.clear();
        log::info!("Model metadata cache cleared");
    }
}

/// Default context sizes for common model families (fallback when API fails)
/// The first match wins, so a name that contains another one comes before it.
const DEFAULT_CONTEXT_SIZES: &[(&str, usize)] = &[
    ("codellama", 16384),
    ("llama", 4096),
    ("mistral", 8192),
    ("phi", 2048),
    ("qwen", 8192),
    ("gemma", 8192),
    ("deepseek", 16384),
    ("neural-chat", 4096),
];

/// Ultimate fallback context size when model family is unknown
pub(crate) const ULTIMATE_FALLBACK: usize = 4096;

/// Largest window to request for a model without its own `num_ctx`. Models report the
/// size they were trained with (often 128k), which needs more memory than most computers have.
const MAX_UNCONFIGURED_CONTEXT: usize = 16384;

/// Fetch model information from Ollama API
///
/// # Arguments
/// * `model_name` - Name of the model
/// * `endpoint` - Optional custom Ollama endpoint
///
/// # Returns
/// ModelMetadata on success, error string on failure
async fn fetch_model_info(
    model_name: &str,
    endpoint: Option<&str>,
) -> Result<ModelMetadata, String> {
    let client = Client::new();
    let url = format!("{}/api/show", super::base_url(endpoint));

    let payload = serde_json::json!({
        "name": model_name,
        "verbose": true
    });

    let response = client
        .post(&url)
        .json(&payload)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                format!("Request timed out while fetching metadata for {}", model_name)
            } else if e.is_connect() {
                request_error(&e).to_string()
            } else {
                format!("Network error: {}", request_error(&e))
            }
        })?;

    if !response.status().is_success() {
        // Try fallback based on model name
        return Ok(get_fallback_metadata(model_name));
    }

    let show_response: OllamaShowResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse API response: {}", request_error(&e)))?;

    let family = if show_response.details.family.is_empty() {
        model_name
    } else {
        &show_response.details.family
    };
    let context_size = context_limit(
        parse_num_ctx_from_modelfile(&show_response.modelfile),
        extract_context_from_model_info(&show_response.model_info, &show_response.details.family),
        family,
    );

    Ok(ModelMetadata {
        name: model_name.to_string(),
        context_size,
        parameter_count: show_response.details.parameter_size,
        family: show_response.details.family,
    })
}

/// `configured` is the `num_ctx` the user set in the Modelfile. `trained` is the most the model supports.
fn context_limit(configured: Option<usize>, trained: Option<usize>, family: &str) -> usize {
    match (configured, trained) {
        (Some(configured), Some(trained)) => configured.min(trained),
        (Some(configured), None) => configured,
        (None, Some(trained)) => trained.min(MAX_UNCONFIGURED_CONTEXT),
        (None, None) => family_context_size(family),
    }
}

/// Extract context size from model_info (verbose mode)
///
/// # Arguments
/// * `model_info` - The model_info HashMap from /api/show with verbose=true
/// * `family` - The model family name
///
/// # Returns
/// Context size in tokens, or None if not found
fn extract_context_from_model_info(
    model_info: &std::collections::HashMap<String, serde_json::Value>,
    family: &str,
) -> Option<usize> {
    // Try to find context_length key with family prefix
    // Examples: "gemma3.context_length", "llama.context_length", etc.
    [
        format!("{}.context_length", family),
        format!("{}.context_size", family),
        "context_length".to_string(),
        "context_size".to_string(),
    ]
    .iter()
    .find_map(|key| model_info.get(key)?.as_u64())
    .filter(|context| *context > 0)
    .map(|context| context as usize)
}

/// Parse num_ctx parameter from Ollama modelfile
///
/// # Arguments
/// * `modelfile` - The modelfile string from /api/show response
///
/// # Returns
/// Context size in tokens, or None if not found
fn parse_num_ctx_from_modelfile(modelfile: &str) -> Option<usize> {
    // Regex to match: PARAMETER num_ctx <number>
    static RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"PARAMETER\s+num_ctx\s+(\d+)").expect("Invalid regex pattern")
    });

    RE.captures(modelfile)?
        .get(1)?
        .as_str()
        .parse::<usize>()
        .ok()
        .filter(|context| *context > 0)
}

fn family_context_size(model_or_family: &str) -> usize {
    let name = model_or_family.to_lowercase();
    DEFAULT_CONTEXT_SIZES
        .iter()
        .find(|(family, _)| name.contains(family))
        .map_or(ULTIMATE_FALLBACK, |(_, size)| *size)
}

/// Get fallback metadata based on model name pattern matching
///
/// # Arguments
/// * `model_name` - Name of the model
///
/// # Returns
/// ModelMetadata with estimated context size
fn get_fallback_metadata(model_name: &str) -> ModelMetadata {
    let context_size = family_context_size(model_name);

    // Extract family name from model name (first part before colon or hyphen)
    let family = model_name
        .split(':')
        .next()
        .or_else(|| model_name.split('-').next())
        .unwrap_or("unknown")
        .to_string();

    log::warn!("Using fallback metadata for {}: context_size={}",
    model_name,
    context_size);

    ModelMetadata {
        name: model_name.to_string(),
        context_size,
        parameter_count: "unknown".to_string(),
        family,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn metadata_errors_do_not_expose_endpoint_or_response_credentials() {
        use crate::http_error::test_support::{assert_private, closed_endpoint, respond_once};
        let error = fetch_model_info("model", Some(&closed_endpoint()))
            .await
            .unwrap_err();
        assert_private(&error);
        let (endpoint, server) = respond_once(
            "200 OK",
            r#"{"modelfile":"", "details":"review-header-secret"}"#,
        )
        .await;
        let error = fetch_model_info("model", Some(&endpoint))
            .await
            .unwrap_err();
        server.await.unwrap();
        assert!(error.contains("decoded"));
        assert_private(&error);
    }

    #[tokio::test]
    async fn configured_num_ctx_wins_over_the_trained_context() {
        use crate::http_error::test_support::respond_once;
        let (endpoint, server) = respond_once(
            "200 OK",
            r#"{"modelfile":"PARAMETER num_ctx 8192","details":{"family":"llama"},"model_info":{"llama.context_length":131072}}"#,
        )
        .await;
        let metadata = fetch_model_info("model", Some(&endpoint)).await.unwrap();
        server.await.unwrap();
        assert_eq!(metadata.context_size, 8192);
    }

    #[tokio::test]
    async fn unconfigured_context_is_capped_at_a_practical_size() {
        use crate::http_error::test_support::respond_once;
        let (endpoint, server) = respond_once(
            "200 OK",
            r#"{"modelfile":"","details":{"family":"llama"},"model_info":{"llama.context_length":131072}}"#,
        )
        .await;
        let metadata = fetch_model_info("model", Some(&endpoint)).await.unwrap();
        server.await.unwrap();
        assert_eq!(metadata.context_size, 16384);
    }

    #[tokio::test]
    async fn trailing_slash_endpoint_requests_the_show_path_once() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 4096];
            let count = stream.read(&mut buffer).await.unwrap();
            let request = String::from_utf8_lossy(&buffer[..count]).to_string();
            let body = r#"{"modelfile":"","details":{},"model_info":{}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            request
        });

        let endpoint = format!("http://{address}/");
        fetch_model_info("model", Some(&endpoint)).await.unwrap();
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /api/show HTTP/1.1"), "{request}");
    }

    #[test]
    fn test_parse_num_ctx_standard() {
        let modelfile = "FROM /path/to/model\nPARAMETER num_ctx 8192\nPARAMETER temperature 0.7";
        assert_eq!(parse_num_ctx_from_modelfile(modelfile), Some(8192));
    }

    #[test]
    fn test_parse_num_ctx_with_spaces() {
        let modelfile = "PARAMETER   num_ctx   16384";
        assert_eq!(parse_num_ctx_from_modelfile(modelfile), Some(16384));
    }

    #[test]
    fn test_parse_num_ctx_missing() {
        let modelfile = "PARAMETER temperature 0.7\nPARAMETER top_p 0.9";
        assert_eq!(parse_num_ctx_from_modelfile(modelfile), None);
    }

    #[test]
    fn test_parse_num_ctx_multiple_params() {
        let modelfile = "PARAMETER temperature 0.7\nPARAMETER num_ctx 32768\nPARAMETER top_k 40";
        assert_eq!(parse_num_ctx_from_modelfile(modelfile), Some(32768));
    }

    #[test]
    fn trained_context_never_overrides_the_configured_one() {
        assert_eq!(context_limit(Some(4096), Some(131072), "llama"), 4096);
        assert_eq!(context_limit(Some(65536), Some(131072), "llama"), 65536);
        assert_eq!(context_limit(Some(65536), Some(8192), "llama"), 8192);
        assert_eq!(context_limit(None, Some(131072), "llama"), MAX_UNCONFIGURED_CONTEXT);
        assert_eq!(context_limit(None, Some(8192), "llama"), 8192);
        assert_eq!(context_limit(None, None, "qwen3"), 8192);
    }

    #[test]
    fn family_sizes_are_matched_by_name() {
        for (model, expected) in [
            ("llama3.2:1b", 4096),
            ("mistral:7b", 8192),
            ("phi4:latest", 2048),
            ("codellama:7b", 16384),
            ("unknown-model:latest", ULTIMATE_FALLBACK),
        ] {
            assert_eq!(family_context_size(model), expected, "{model}");
        }
    }

    #[test]
    fn test_fallback_metadata_llama() {
        let metadata = get_fallback_metadata("llama3.2:1b");
        assert_eq!(metadata.context_size, 4096);
        assert_eq!(metadata.name, "llama3.2:1b");
    }

    #[test]
    fn test_fallback_metadata_mistral() {
        let metadata = get_fallback_metadata("mistral:7b");
        assert_eq!(metadata.context_size, 8192);
    }

    #[test]
    fn test_fallback_metadata_unknown() {
        let metadata = get_fallback_metadata("unknown-model:latest");
        assert_eq!(metadata.context_size, ULTIMATE_FALLBACK);
    }

    #[test]
    fn test_fallback_metadata_phi() {
        let metadata = get_fallback_metadata("phi4:latest");
        assert_eq!(metadata.context_size, 2048);
    }
}
