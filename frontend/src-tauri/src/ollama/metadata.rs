use crate::http_error::request_error;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelMetadata {
    pub name: String,
    pub context_size: usize,
    pub parameter_count: String,
    pub family: String,
}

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
    #[serde(default)]
    parameter_size: String,
}

struct CacheEntry {
    metadata: ModelMetadata,
    fetched_at: Instant,
}

pub struct ModelMetadataCache {
    cache: Arc<RwLock<HashMap<String, CacheEntry>>>,
    ttl: Duration,
}

impl ModelMetadataCache {
    pub fn new(ttl: Duration) -> Self {
        Self { cache: Arc::new(RwLock::new(HashMap::new())), ttl }
    }

    pub async fn get_or_fetch(&self, model_name: &str, endpoint: Option<&str>) -> Result<ModelMetadata, String> {
        let cache_key = format!("{}::{}", model_name, endpoint.unwrap_or("default"));
        if let Some(entry) = self.cache.read().await.get(&cache_key) {
            if entry.fetched_at.elapsed() < self.ttl {
                return Ok(entry.metadata.clone());
            }
        }
        let metadata = fetch_model_info(model_name, endpoint).await?;
        self.cache.write().await.insert(
            cache_key,
            CacheEntry { metadata: metadata.clone(), fetched_at: Instant::now() },
        );
        Ok(metadata)
    }
}

const DEFAULT_CONTEXT_SIZES: &[(&str, usize)] = &[
    ("llama", 4096),
    ("mistral", 8192),
    ("phi", 2048),
    ("qwen", 8192),
    ("gemma", 8192),
    ("codellama", 16384),
    ("deepseek", 16384),
    ("neural-chat", 4096),
];

const ULTIMATE_FALLBACK: usize = 4000;

async fn fetch_model_info(model_name: &str, endpoint: Option<&str>) -> Result<ModelMetadata, String> {
    let base_url = endpoint.unwrap_or("http://localhost:11434");
    let response = reqwest::Client::new()
        .post(format!("{}/api/show", base_url))
        .json(&serde_json::json!({ "name": model_name, "verbose": true }))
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
        return Ok(get_fallback_metadata(model_name));
    }

    let show_response: OllamaShowResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse API response: {}", request_error(&e)))?;

    let mut context_size = extract_context_from_model_info(&show_response.model_info, &show_response.details.family);
    if context_size == ULTIMATE_FALLBACK {
        context_size = parse_num_ctx_from_modelfile(&show_response.modelfile);
    }
    if context_size == ULTIMATE_FALLBACK {
        let family = if show_response.details.family.is_empty() { model_name } else { &show_response.details.family };
        let family_lower = family.to_lowercase();
        if let Some((_, size)) = DEFAULT_CONTEXT_SIZES.iter().find(|(fam, _)| family_lower.contains(fam)) {
            context_size = *size;
        }
    }

    Ok(ModelMetadata {
        name: model_name.to_string(),
        context_size,
        parameter_count: show_response.details.parameter_size,
        family: show_response.details.family,
    })
}

fn extract_context_from_model_info(model_info: &HashMap<String, serde_json::Value>, family: &str) -> usize {
    let prefixed = [format!("{}.context_length", family), format!("{}.context_size", family)];
    let result = prefixed
        .iter()
        .map(String::as_str)
        .chain(["context_length", "context_size"])
        .find_map(|key| model_info.get(key)?.as_u64())
        .map(|ctx| ctx as usize)
        .unwrap_or(ULTIMATE_FALLBACK);
    result
}

fn parse_num_ctx_from_modelfile(modelfile: &str) -> usize {
    static RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"PARAMETER\s+num_ctx\s+(\d+)").expect("Invalid regex pattern"));
    RE.captures(modelfile)
        .and_then(|caps| caps.get(1)?.as_str().parse::<usize>().ok())
        .unwrap_or(ULTIMATE_FALLBACK)
}

fn get_fallback_metadata(model_name: &str) -> ModelMetadata {
    let model_lower = model_name.to_lowercase();
    let context_size = DEFAULT_CONTEXT_SIZES
        .iter()
        .find(|(family, _)| model_lower.contains(family))
        .map(|(_, size)| *size)
        .unwrap_or(ULTIMATE_FALLBACK);
    let family = model_name
        .split(':')
        .next()
        .or_else(|| model_name.split('-').next())
        .unwrap_or("unknown")
        .to_string();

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

    #[test]
    fn test_parse_num_ctx_standard() {
        let modelfile = "FROM /path/to/model\nPARAMETER num_ctx 8192\nPARAMETER temperature 0.7";
        assert_eq!(parse_num_ctx_from_modelfile(modelfile), 8192);
    }

    #[test]
    fn test_parse_num_ctx_with_spaces() {
        let modelfile = "PARAMETER   num_ctx   16384";
        assert_eq!(parse_num_ctx_from_modelfile(modelfile), 16384);
    }

    #[test]
    fn test_parse_num_ctx_missing() {
        let modelfile = "PARAMETER temperature 0.7\nPARAMETER top_p 0.9";
        assert_eq!(parse_num_ctx_from_modelfile(modelfile), ULTIMATE_FALLBACK);
    }

    #[test]
    fn test_parse_num_ctx_multiple_params() {
        let modelfile = "PARAMETER temperature 0.7\nPARAMETER num_ctx 32768\nPARAMETER top_k 40";
        assert_eq!(parse_num_ctx_from_modelfile(modelfile), 32768);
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
