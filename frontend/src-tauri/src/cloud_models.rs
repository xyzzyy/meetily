use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};
use tauri::command;

const CACHE_TTL: Duration = Duration::from_secs(300);

fn hash_key(provider: &str, api_key: &str) -> String {
    let mut h = Sha256::new();
    h.update(provider.as_bytes());
    h.update(b":");
    h.update(api_key.as_bytes());
    format!("{:x}", h.finalize())
}

struct CachedList<T> {
    items: Vec<T>,
    fetched_at: Instant,
}

fn cache_get<T: Clone>(
    cache: &RwLock<HashMap<String, CachedList<T>>>,
    key: &str,
) -> Option<Vec<T>> {
    let guard = cache.read().ok()?;
    let entry = guard.get(key)?;
    (entry.fetched_at.elapsed() < CACHE_TTL).then(|| entry.items.clone())
}

fn cache_set<T: Clone>(
    cache: &RwLock<HashMap<String, CachedList<T>>>,
    key: String,
    items: Vec<T>,
) {
    if let Ok(mut guard) = cache.write() {
        guard.insert(
            key,
            CachedList {
                items,
                fetched_at: Instant::now(),
            },
        );
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct OpenAIModel {
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AnthropicModel {
    pub id: String,
    pub display_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GroqModel {
    pub id: String,
    pub owned_by: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct OpenRouterModel {
    pub id: String,
    pub name: String,
    pub context_length: Option<u32>,
    pub prompt_price: Option<String>,
    pub completion_price: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiListResponse<T> {
    data: Vec<T>,
}

#[derive(Debug, Deserialize)]
struct BasicApiModel {
    id: String,
    display_name: Option<String>,
    owned_by: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenRouterApiModel {
    id: String,
    name: Option<String>,
    context_length: Option<u32>,
    #[serde(default)]
    top_provider: Option<OpenRouterTopProvider>,
    #[serde(default)]
    pricing: Option<OpenRouterPricing>,
}

#[derive(Debug, Deserialize, Default)]
struct OpenRouterTopProvider {
    context_length: Option<u32>,
}

#[derive(Debug, Deserialize, Default)]
struct OpenRouterPricing {
    prompt: Option<String>,
    completion: Option<String>,
}

static OPENAI_CACHE: Lazy<RwLock<HashMap<String, CachedList<OpenAIModel>>>> =
    Lazy::new(Default::default);
static ANTHROPIC_CACHE: Lazy<RwLock<HashMap<String, CachedList<AnthropicModel>>>> =
    Lazy::new(Default::default);
static GROQ_CACHE: Lazy<RwLock<HashMap<String, CachedList<GroqModel>>>> =
    Lazy::new(Default::default);
static OPENROUTER_CACHE: Lazy<RwLock<HashMap<String, CachedList<OpenRouterModel>>>> =
    Lazy::new(Default::default);

const OPENAI_FALLBACK: &[&str] = &[
    "gpt-5",
    "gpt-5-mini",
    "gpt-4o",
    "gpt-4.1",
    "gpt-4-turbo",
    "gpt-3.5-turbo",
    "gpt-4o-2024-11-20",
    "gpt-4o-2024-08-06",
    "gpt-4o-mini-2024-07-18",
    "gpt-4.1-2025-04-14",
    "gpt-4.1-nano-2025-04-14",
    "gpt-4.1-mini-2025-04-14",
    "o4-mini-2025-04-16",
    "o3-2025-04-16",
    "o3-mini-2025-01-31",
    "o1-2024-12-17",
    "o1-mini-2024-09-12",
    "gpt-4-turbo-2024-04-09",
    "gpt-4-0125-Preview",
    "gpt-4-vision-preview",
    "gpt-4-1106-Preview",
    "gpt-3.5-turbo-0125",
    "gpt-3.5-turbo-1106",
];

const ANTHROPIC_FALLBACK: &[(&str, &str)] = &[
    ("claude-sonnet-4-5-20250929", "Claude 4.5 Sonnet"),
    ("claude-haiku-4-5-20251001", "Claude 4.5 Haiku"),
    ("claude-opus-4-1-20250805", "Claude 4.1 Opus"),
    ("claude-sonnet-4-20250514", "Claude 4 Sonnet"),
];

const GROQ_FALLBACK: &[&str] = &["llama-3.3-70b-versatile"];

async fn fetch_cached_models<T, F>(
    provider: &str,
    url: &str,
    api_key: Option<String>,
    headers: &[(&str, &str)],
    cache: &RwLock<HashMap<String, CachedList<T>>>,
    fallback: impl Fn() -> Vec<T>,
    map_item: F,
) -> Result<Vec<T>, String>
where
    T: Clone,
    F: Fn(BasicApiModel) -> Option<T>,
{
    let Some(key) = api_key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) else {
        return Ok(fallback());
    };
    let cache_key = hash_key(provider, &key);
    if let Some(cached) = cache_get(cache, &cache_key) {
        return Ok(cached);
    }

    let mut req = crate::http::api_client()
        .get(url)
        .timeout(Duration::from_secs(5));
    for &(name, value) in headers {
        let val = value.replace("{KEY}", &key);
        req = req.header(name, val);
    }

    let resp = match req.send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            log::warn!("{provider} API returned status {}. Using fallback models.", r.status());
            return Ok(fallback());
        }
        Err(e) => {
            log::warn!("Failed to fetch {provider} models: {e}. Using fallback.");
            return Ok(fallback());
        }
    };

    let parsed: ApiListResponse<BasicApiModel> = match resp.json().await {
        Ok(data) => data,
        Err(e) => {
            log::warn!("Failed to parse {provider} response: {e}. Using fallback.");
            return Ok(fallback());
        }
    };

    let models: Vec<T> = parsed.data.into_iter().filter_map(map_item).collect();
    if models.is_empty() {
        return Ok(fallback());
    }
    cache_set(cache, cache_key, models.clone());
    Ok(models)
}

#[command]
pub async fn get_openai_models(api_key: Option<String>) -> Result<Vec<OpenAIModel>, String> {
    fetch_cached_models(
        "openai",
        "https://api.openai.com/v1/models",
        api_key,
        &[("Authorization", "Bearer {KEY}")],
        &OPENAI_CACHE,
        || OPENAI_FALLBACK.iter().map(|id| OpenAIModel { id: (*id).to_string() }).collect(),
        |m| {
            let id = m.id.to_lowercase();
            let ok = (id.starts_with("gpt-")
                || id.starts_with("o1-")
                || id.starts_with("o3-")
                || id.starts_with("o4-")
                || id.starts_with("chatgpt-"))
                && !["embedding", "tts", "whisper", "dall-e", "babbage", "davinci", "instruct", "realtime", "audio"]
                    .iter()
                    .any(|excl| id.contains(excl));
            ok.then_some(OpenAIModel { id: m.id })
        },
    )
    .await
}

#[command]
pub async fn get_anthropic_models(api_key: Option<String>) -> Result<Vec<AnthropicModel>, String> {
    fetch_cached_models(
        "anthropic",
        "https://api.anthropic.com/v1/models",
        api_key,
        &[("x-api-key", "{KEY}"), ("anthropic-version", "2023-06-01")],
        &ANTHROPIC_CACHE,
        || {
            ANTHROPIC_FALLBACK
                .iter()
                .map(|(id, name)| AnthropicModel {
                    id: (*id).to_string(),
                    display_name: Some((*name).to_string()),
                })
                .collect()
        },
        |m| {
            m.id.to_lowercase()
                .starts_with("claude-")
                .then_some(AnthropicModel {
                    id: m.id,
                    display_name: m.display_name,
                })
        },
    )
    .await
}

#[command]
pub async fn get_groq_models(api_key: Option<String>) -> Result<Vec<GroqModel>, String> {
    fetch_cached_models(
        "groq",
        "https://api.groq.com/openai/v1/models",
        api_key,
        &[("Authorization", "Bearer {KEY}")],
        &GROQ_CACHE,
        || {
            GROQ_FALLBACK
                .iter()
                .map(|id| GroqModel {
                    id: (*id).to_string(),
                    owned_by: None,
                })
                .collect()
        },
        |m| {
            let id = m.id.to_lowercase();
            let ok = !["whisper", "embed", "guard", "tool-use"]
                .iter()
                .any(|excl| id.contains(excl));
            ok.then_some(GroqModel {
                id: m.id,
                owned_by: m.owned_by,
            })
        },
    )
    .await
}

#[command]
pub async fn get_openrouter_models() -> Result<Vec<OpenRouterModel>, String> {
    if let Some(cached) = cache_get(&OPENROUTER_CACHE, "openrouter") {
        return Ok(cached);
    }
    let response = crate::http::api_client()
        .get("https://openrouter.ai/api/v1/models")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("Failed to make HTTP request: {}", e))?;

    if !response.status().is_success() {
        return Err(format!("HTTP request failed with status: {}", response.status()));
    }

    let api_response: ApiListResponse<OpenRouterApiModel> = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse JSON response: {}", e))?;

    let models: Vec<OpenRouterModel> = api_response
        .data
        .into_iter()
        .map(|m| OpenRouterModel {
            id: m.id,
            name: m.name.unwrap_or_else(|| "Unknown".to_string()),
            context_length: m
                .top_provider
                .as_ref()
                .and_then(|tp| tp.context_length)
                .or(m.context_length),
            prompt_price: m.pricing.as_ref().and_then(|p| p.prompt.clone()),
            completion_price: m.pricing.as_ref().and_then(|p| p.completion.clone()),
        })
        .collect();

    cache_set(&OPENROUTER_CACHE, "openrouter".to_string(), models.clone());
    Ok(models)
}
