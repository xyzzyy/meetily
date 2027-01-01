use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use serde::Deserialize;
use reqwest::Client;
use regex::Regex;
use once_cell::sync::Lazy;
use crate::http_error::request_error;

/// Response structure from Ollama /api/show endpoint
#[derive(Debug, Deserialize)]
struct OllamaShowResponse {
    modelfile: String,
    #[serde(default)]
    details: ModelDetails,
    #[serde(default)]
    model_info: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Deserialize, Default)]
struct ModelDetails {
    #[serde(default)]
    family: String,
}

struct CacheEntry {
    context_limit: usize,
    fetched_at: Instant,
}

/// Cache of the largest context window (in tokens) a summary may request per model.
pub struct ModelMetadataCache {
    cache: RwLock<HashMap<String, CacheEntry>>,
    ttl: Duration,
}

impl ModelMetadataCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            cache: RwLock::new(HashMap::new()),
            ttl,
        }
    }

    /// Get the context limit from the cache or from the Ollama server.
    pub async fn get_or_fetch(
        &self,
        model_name: &str,
        endpoint: Option<&str>,
    ) -> Result<usize, String> {
        let cache_key = format!("{}::{}", model_name, super::base_url(endpoint));

        if let Some(entry) = self.cache.read().await.get(&cache_key) {
            if entry.fetched_at.elapsed() < self.ttl {
                return Ok(entry.context_limit);
            }
        }

        log::info!("Fetching metadata for model: {}", model_name);
        let context_limit = fetch_context_limit(model_name, endpoint).await?;
        self.cache.write().await.insert(
            cache_key,
            CacheEntry {
                context_limit,
                fetched_at: Instant::now(),
            },
        );
        Ok(context_limit)
    }
}

/// Default context sizes for common model families (fallback when the server reports none).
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

/// Context size when nothing else is known about the model.
pub(crate) const ULTIMATE_FALLBACK: usize = 4096;

/// Largest window to request for a model without its own `num_ctx`. Models report the
/// size they were trained with (often 128k), which needs more memory than most computers have.
const MAX_UNCONFIGURED_CONTEXT: usize = 16384;

async fn fetch_context_limit(model_name: &str, endpoint: Option<&str>) -> Result<usize, String> {
    let payload = serde_json::json!({
        "name": model_name,
        "verbose": true
    });

    let response = Client::new()
        .post(format!("{}/api/show", super::base_url(endpoint)))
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
        let context_limit = family_context_size(model_name);
        log::warn!(
            "Ollama reported no metadata for {}; assuming a context of {} tokens",
            model_name,
            context_limit
        );
        return Ok(context_limit);
    }

    let show_response: OllamaShowResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse API response: {}", request_error(&e)))?;

    let family = &show_response.details.family;
    Ok(context_limit(
        parse_num_ctx_from_modelfile(&show_response.modelfile),
        extract_context_from_model_info(&show_response.model_info, family),
        if family.is_empty() { model_name } else { family },
    ))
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

fn extract_context_from_model_info(
    model_info: &HashMap<String, serde_json::Value>,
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

fn parse_num_ctx_from_modelfile(modelfile: &str) -> Option<usize> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn metadata_errors_do_not_expose_endpoint_or_response_credentials() {
        use crate::http_error::test_support::{assert_private, closed_endpoint, respond_once};
        let error = fetch_context_limit("model", Some(&closed_endpoint()))
            .await
            .unwrap_err();
        assert_private(&error);
        let (endpoint, server) = respond_once(
            "200 OK",
            r#"{"modelfile":"", "details":"review-header-secret"}"#,
        )
        .await;
        let error = fetch_context_limit("model", Some(&endpoint))
            .await
            .unwrap_err();
        server.await.unwrap();
        assert!(error.contains("decoded"));
        assert_private(&error);
    }

    #[test]
    fn num_ctx_is_read_from_the_modelfile() {
        for (modelfile, expected) in [
            ("FROM /path/to/model\nPARAMETER num_ctx 8192\nPARAMETER temperature 0.7", Some(8192)),
            ("PARAMETER   num_ctx   16384", Some(16384)),
            ("PARAMETER temperature 0.7\nPARAMETER num_ctx 32768\nPARAMETER top_k 40", Some(32768)),
            ("PARAMETER temperature 0.7\nPARAMETER top_p 0.9", None),
            ("PARAMETER num_ctx 0", None),
        ] {
            assert_eq!(parse_num_ctx_from_modelfile(modelfile), expected, "{modelfile}");
        }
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
    fn trained_context_never_overrides_the_configured_one() {
        assert_eq!(context_limit(Some(4096), Some(131072), "llama"), 4096);
        assert_eq!(context_limit(Some(65536), Some(131072), "llama"), 65536);
        assert_eq!(context_limit(Some(65536), Some(8192), "llama"), 8192);
        assert_eq!(context_limit(None, Some(131072), "llama"), MAX_UNCONFIGURED_CONTEXT);
        assert_eq!(context_limit(None, Some(8192), "llama"), 8192);
        assert_eq!(context_limit(None, None, "qwen3"), 8192);
    }
}
