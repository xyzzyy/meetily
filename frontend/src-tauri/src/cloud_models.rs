//! Model lists from the OpenAI, Anthropic and Groq APIs.
//!
//! Every failure is an error. The settings dialog then shows its own built-in
//! list, so a rejected API key never looks like a successful fetch.

use reqwest::RequestBuilder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudModel {
    pub id: String,
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<CloudModel>,
}

struct CacheEntry {
    key_hash: [u8; 32],
    models: Vec<CloudModel>,
    fetched_at: Instant,
}

/// The last list per provider. It is valid only for the API key that fetched it.
static CACHE: Mutex<BTreeMap<&'static str, CacheEntry>> = Mutex::new(BTreeMap::new());

async fn fetch_models(
    provider: &'static str,
    url: &str,
    api_key: Option<String>,
    authorize: impl FnOnce(RequestBuilder, &str) -> RequestBuilder,
    is_chat_model: impl Fn(&str) -> bool,
) -> Result<Vec<CloudModel>, String> {
    let api_key = api_key.unwrap_or_default();
    let api_key = api_key.trim();
    if api_key.is_empty() {
        return Err(format!("Enter an API key to load the {provider} models."));
    }

    let key_hash: [u8; 32] = Sha256::digest(api_key).into();
    if let Some(entry) = CACHE.lock().unwrap().get(provider) {
        if entry.key_hash == key_hash && entry.fetched_at.elapsed() < CACHE_TTL {
            return Ok(entry.models.clone());
        }
    }

    let request_error = |error: reqwest::Error| {
        let message = crate::http_error::request_error(&error);
        log::warn!("Could not load the {provider} models: {message}");
        message.to_string()
    };
    let request = reqwest::Client::new()
        .get(url)
        .timeout(Duration::from_secs(5));
    let response = authorize(request, api_key)
        .send()
        .await
        .map_err(request_error)?;
    if !response.status().is_success() {
        let message = crate::http_error::status_error(response.status());
        log::warn!("Could not load the {provider} models: {message}");
        return Err(message);
    }

    let list: ModelList = response.json().await.map_err(request_error)?;
    let models: Vec<CloudModel> = list
        .data
        .into_iter()
        .filter(|model| is_chat_model(&model.id.to_lowercase()))
        .collect();
    CACHE.lock().unwrap().insert(
        provider,
        CacheEntry {
            key_hash,
            models: models.clone(),
            fetched_at: Instant::now(),
        },
    );
    Ok(models)
}

fn is_openai_chat_model(id: &str) -> bool {
    let family = id.split('-').next().unwrap_or_default();
    matches!(family, "gpt" | "chatgpt" | "o1" | "o3" | "o4")
        && ![
            "audio",
            "embedding",
            "image",
            "instruct",
            "realtime",
            "transcribe",
            "tts",
        ]
        .iter()
        .any(|kind| id.contains(kind))
}

fn is_groq_chat_model(id: &str) -> bool {
    !["whisper", "embed", "guard", "tool-use"]
        .iter()
        .any(|kind| id.contains(kind))
}

#[tauri::command]
pub async fn get_openai_models(api_key: Option<String>) -> Result<Vec<CloudModel>, String> {
    fetch_models(
        "OpenAI",
        "https://api.openai.com/v1/models",
        api_key,
        |request, key| request.bearer_auth(key),
        is_openai_chat_model,
    )
    .await
}

#[tauri::command]
pub async fn get_anthropic_models(api_key: Option<String>) -> Result<Vec<CloudModel>, String> {
    fetch_models(
        "Anthropic",
        "https://api.anthropic.com/v1/models",
        api_key,
        |request, key| {
            request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
        },
        |id| id.starts_with("claude-"),
    )
    .await
}

#[tauri::command]
pub async fn get_groq_models(api_key: Option<String>) -> Result<Vec<CloudModel>, String> {
    fetch_models(
        "Groq",
        "https://api.groq.com/openai/v1/models",
        api_key,
        |request, key| request.bearer_auth(key),
        is_groq_chat_model,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_error::test_support::{assert_private, closed_endpoint, respond_once};

    async fn fetch(url: &str, key: &str) -> Result<Vec<CloudModel>, String> {
        fetch_models(
            "test provider",
            url,
            Some(key.into()),
            |request, key| request.bearer_auth(key),
            |id| id.starts_with("chat"),
        )
        .await
    }

    #[tokio::test]
    async fn a_list_is_cached_only_for_the_key_that_fetched_it() {
        let (url, server) =
            respond_once("200 OK", r#"{"data":[{"id":"chat-1"},{"id":"voice-1"}]}"#).await;
        let chat = vec![CloudModel { id: "chat-1".into() }];
        assert_eq!(fetch(&url, "review-header-secret").await.unwrap(), chat);
        server.await.unwrap();

        // The server is gone, so only the cache can answer.
        assert_eq!(fetch(&url, "review-header-secret").await.unwrap(), chat);
        assert!(fetch(&url, "other key").await.is_err());

        let (url, server) = respond_once("401 Unauthorized", "review-header-secret").await;
        let error = fetch(&url, "rejected key").await.unwrap_err();
        server.await.unwrap();
        assert!(error.contains("HTTP 401"));
        assert_private(&error);
        assert_private(&fetch(&closed_endpoint(), "rejected key").await.unwrap_err());
        assert!(fetch(&url, " ").await.is_err());
    }

    #[test]
    fn openai_filter_keeps_only_chat_models() {
        for id in ["gpt-5", "gpt-4o-mini", "chatgpt-4o-latest", "o1", "o3", "o4-mini"] {
            assert!(is_openai_chat_model(id), "{id}");
        }
        for id in [
            "gpt-image-1",
            "gpt-4o-transcribe",
            "gpt-4o-mini-tts",
            "gpt-3.5-turbo-instruct",
            "text-embedding-3-small",
            "whisper-1",
            "dall-e-3",
        ] {
            assert!(!is_openai_chat_model(id), "{id}");
        }
    }
}
