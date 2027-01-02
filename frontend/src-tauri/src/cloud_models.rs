use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::RwLock;
use std::time::{Duration, Instant};
use tauri::command;
use tokio::sync::Mutex;

const CACHE_TTL: Duration = Duration::from_secs(300);

// Keep at most one list per provider. Never return a previous account's models.
struct CachedList<T> {
    key_hash: [u8; 32],
    items: Vec<T>,
    fetched_at: Instant,
}

type ModelCache<T> = RwLock<Option<CachedList<T>>>;

fn cached<T: Clone>(cache: &ModelCache<T>, key_hash: &[u8; 32]) -> Option<Vec<T>> {
    let guard = cache.read().ok()?;
    let entry = guard.as_ref()?;
    (entry.key_hash == *key_hash && entry.fetched_at.elapsed() < CACHE_TTL)
        .then(|| entry.items.clone())
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ModelListResponse<T> {
    pub models: Vec<T>,
    pub is_fallback: bool,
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

static OPENAI_CACHE: Lazy<ModelCache<OpenAIModel>> = Lazy::new(Default::default);
static ANTHROPIC_CACHE: Lazy<ModelCache<AnthropicModel>> = Lazy::new(Default::default);
static GROQ_CACHE: Lazy<ModelCache<GroqModel>> = Lazy::new(Default::default);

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
    authorize: impl FnOnce(reqwest::RequestBuilder, &str) -> reqwest::RequestBuilder,
    cache: &ModelCache<T>,
    fallback: impl Fn() -> Vec<T>,
    map_item: F,
) -> Result<ModelListResponse<T>, String>
where
    T: Clone,
    F: Fn(BasicApiModel) -> Option<T>,
{
    let fallback_response = || {
        Ok(ModelListResponse {
            models: fallback(),
            is_fallback: true,
        })
    };
    let Some(key) = api_key
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
    else {
        return fallback_response();
    };
    let key_hash = Sha256::digest(key.as_bytes()).into();
    if let Some(cached) = cached(cache, &key_hash) {
        return Ok(ModelListResponse {
            models: cached,
            is_fallback: false,
        });
    }

    let req = crate::http::api_client()
        .get(url)
        .timeout(Duration::from_secs(5));
    let req = authorize(req, &key);
    let resp = match req.send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            log::warn!(
                "{provider} API returned status {}. Using fallback models.",
                r.status()
            );
            return fallback_response();
        }
        Err(e) => {
            log::warn!("Failed to fetch {provider} models: {e}. Using fallback.");
            return fallback_response();
        }
    };

    let parsed: ApiListResponse<BasicApiModel> = match resp.json().await {
        Ok(data) => data,
        Err(e) => {
            log::warn!("Failed to parse {provider} response: {e}. Using fallback.");
            return fallback_response();
        }
    };

    let models: Vec<T> = parsed.data.into_iter().filter_map(map_item).collect();
    if models.is_empty() {
        return fallback_response();
    }
    if let Ok(mut guard) = cache.write() {
        *guard = Some(CachedList {
            key_hash,
            items: models.clone(),
            fetched_at: Instant::now(),
        });
    }
    Ok(ModelListResponse {
        models,
        is_fallback: false,
    })
}

#[command]
pub async fn get_openai_models(
    api_key: Option<String>,
) -> Result<ModelListResponse<OpenAIModel>, String> {
    fetch_cached_models(
        "openai",
        "https://api.openai.com/v1/models",
        api_key,
        |req, key| req.bearer_auth(key),
        &OPENAI_CACHE,
        || {
            OPENAI_FALLBACK
                .iter()
                .map(|id| OpenAIModel {
                    id: (*id).to_string(),
                })
                .collect()
        },
        |m| is_openai_chat_model(&m.id).then_some(OpenAIModel { id: m.id }),
    )
    .await
}

fn is_openai_chat_model(id: &str) -> bool {
    let id = id.to_lowercase();
    // A fine-tuned ID is "ft:<base model>:<org>:<suffix>:<id>". Check the base model.
    let id = match id.strip_prefix("ft:") {
        Some(tuned) => tuned.split(':').next().unwrap_or_default(),
        None => id.as_str(),
    };
    let ok = (id == "o1"
        || id == "o3"
        || id.starts_with("gpt-")
        || id.starts_with("o1-")
        || id.starts_with("o3-")
        || id.starts_with("o4-")
        || id.starts_with("chatgpt-"))
        && ![
            "embedding",
            "tts",
            "whisper",
            "dall-e",
            "babbage",
            "davinci",
            "instruct",
            "realtime",
            "audio",
        ]
        .iter()
        .any(|excl| id.contains(excl));
    ok
}

#[command]
pub async fn get_anthropic_models(
    api_key: Option<String>,
) -> Result<ModelListResponse<AnthropicModel>, String> {
    fetch_cached_models(
        "anthropic",
        "https://api.anthropic.com/v1/models",
        api_key,
        |req, key| {
            req.header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
        },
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
pub async fn get_groq_models(
    api_key: Option<String>,
) -> Result<ModelListResponse<GroqModel>, String> {
    fetch_cached_models(
        "groq",
        "https://api.groq.com/openai/v1/models",
        api_key,
        |req, key| req.bearer_auth(key),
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

// OpenRouter publishes one catalogue for every account, so it needs no key.
#[derive(Default)]
struct Catalog {
    models: Option<(Instant, Vec<OpenRouterModel>)>,
    failure: Option<(Instant, String)>,
}

fn fresh_models(cache: &Catalog) -> Option<Vec<OpenRouterModel>> {
    let (time, models) = cache.models.as_ref()?;
    (time.elapsed() < CACHE_TTL && !models.is_empty()).then(|| models.clone())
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
struct OpenRouterApiModel {
    id: String,
    name: Option<String>,
    context_length: Option<u32>,
    #[serde(default)]
    top_provider: Option<TopProvider>,
    #[serde(default)]
    pricing: Option<Pricing>,
}

#[derive(Debug, Deserialize, Default)]
struct TopProvider {
    context_length: Option<u32>,
}

#[derive(Debug, Deserialize, Default)]
struct Pricing {
    prompt: Option<String>,
    completion: Option<String>,
}

#[command]
pub async fn get_openrouter_models() -> Result<Vec<OpenRouterModel>, String> {
    // Only this public catalogue is shared. Local model lists can depend on credentials.
    static CACHE: Lazy<Mutex<Catalog>> = Lazy::new(Default::default);
    shared_catalog(&CACHE, "https://openrouter.ai/api/v1/models").await
}

// One request runs at a time. Callers that wait for it share its result.
async fn shared_catalog(cache: &Mutex<Catalog>, url: &str) -> Result<Vec<OpenRouterModel>, String> {
    let called_at = Instant::now();
    let mut cache = cache.lock().await;
    if let Some(models) = fresh_models(&cache) {
        return Ok(models);
    }
    // A request failed while this caller waited. Do not start another one.
    // A later call tries again.
    if let Some((failed_at, error)) = &cache.failure {
        if *failed_at >= called_at {
            return Err(error.clone());
        }
    }
    let result = fetch_catalog(url).await;
    match &result {
        Ok(models) => cache.models = Some((Instant::now(), models.clone())),
        Err(error) => cache.failure = Some((Instant::now(), error.clone())),
    }
    result
}

async fn fetch_catalog(url: &str) -> Result<Vec<OpenRouterModel>, String> {
    let response = crate::http::api_client()
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("Failed to make HTTP request: {}", e))?;

    if !response.status().is_success() {
        return Err(format!(
            "HTTP request failed with status: {}",
            response.status()
        ));
    }

    let api_response: ApiListResponse<OpenRouterApiModel> = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse JSON response: {}", e))?;

    let models: Vec<_> = api_response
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

    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_rejects_other_accounts_and_expired_entries() {
        let cache = RwLock::new(Some(CachedList {
            key_hash: [1; 32],
            items: vec!["model"],
            fetched_at: Instant::now(),
        }));
        assert_eq!(cached(&cache, &[1; 32]), Some(vec!["model"]));
        assert!(cached(&cache, &[2; 32]).is_none());
        cache.write().unwrap().as_mut().unwrap().fetched_at -= CACHE_TTL;
        assert!(cached(&cache, &[1; 32]).is_none());
    }

    #[test]
    fn openai_filter_accepts_exact_o1_and_o3_fallback_ids() {
        for id in [
            "o1", "o3", "O1", "O3", "o1-mini", "o3-mini", "o4-mini", "gpt-4o",
        ] {
            assert!(is_openai_chat_model(id), "{id} should be accepted");
        }
        for id in [
            "o1x",
            "o3x",
            "o2",
            "o4",
            "o10",
            "text-embedding-3-small",
            "gpt-4o-audio-preview",
            "whisper-1",
            "tts-1",
            "dall-e-3",
        ] {
            assert!(!is_openai_chat_model(id), "{id} should be rejected");
        }
    }

    #[test]
    fn openai_filter_accepts_fine_tuned_chat_models() {
        // The custom suffix must not change the type of the base model.
        for id in [
            "ft:gpt-4o-mini-2024-07-18:test-org::abc123",
            "ft:gpt-3.5-turbo-0125:test-org:audio-notes:abc123",
            "ft:o4-mini-2025-04-16:test-org::abc123",
        ] {
            assert!(is_openai_chat_model(id), "{id} should be accepted");
        }
        for id in [
            "ft:davinci-002:test-org::abc123",
            "ft:babbage-002:test-org::abc123",
            "ft:gpt-4o-audio-preview:test-org::abc123",
        ] {
            assert!(!is_openai_chat_model(id), "{id} should be rejected");
        }
    }

    #[tokio::test]
    async fn missing_credentials_use_provider_fallbacks() {
        let openai = get_openai_models(None).await.unwrap();
        assert!(openai.is_fallback);
        assert_eq!(openai.models[0].id, OPENAI_FALLBACK[0]);

        let groq = get_groq_models(Some(" ".into())).await.unwrap();
        assert!(groq.is_fallback);
        assert_eq!(groq.models[0].id, GROQ_FALLBACK[0]);

        let anthropic = get_anthropic_models(None).await.unwrap();
        assert!(anthropic.is_fallback);
        assert_eq!(
            anthropic.models[0].display_name.as_deref(),
            Some(ANTHROPIC_FALLBACK[0].1)
        );
    }

    #[tokio::test]
    async fn discovery_marks_fallback_and_real_responses() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_requests = requests.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                server_requests.fetch_add(1, Ordering::SeqCst);
                let response = if req.starts_with("GET /ok ") {
                    let body = r#"{"data":[{"id":"gpt-4o-mini"}]}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if req.starts_with("GET /empty ") {
                    let body = r#"{"data":[{"id":"whisper-1"}]}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let cache: ModelCache<String> = RwLock::new(None);
        let fetch = |path: &str| {
            let url = format!("http://{addr}{path}");
            let cache = &cache;
            async move {
                fetch_cached_models(
                    "openai",
                    &url,
                    Some("test-key".into()),
                    |req, key| req.bearer_auth(key),
                    cache,
                    || vec!["fallback-model".to_string()],
                    |m| m.id.starts_with("gpt-").then_some(m.id),
                )
                .await
            }
        };

        // HTTP error returns fallback and does not cache it.
        let err_resp = fetch("/fail").await.unwrap();
        assert!(err_resp.is_fallback);
        assert_eq!(err_resp.models, vec!["fallback-model"]);
        assert!(cache.read().unwrap().is_none());

        // Empty filtered list returns fallback and does not cache it.
        let empty_resp = fetch("/empty").await.unwrap();
        assert!(empty_resp.is_fallback);
        assert_eq!(empty_resp.models, vec!["fallback-model"]);
        assert!(cache.read().unwrap().is_none());

        // Successful response returns real list and caches it.
        let ok_resp = fetch("/ok").await.unwrap();
        assert!(!ok_resp.is_fallback);
        assert_eq!(ok_resp.models, vec!["gpt-4o-mini"]);
        let count_after_ok = requests.load(Ordering::SeqCst);

        // Cached response is also marked as a real (non-fallback) list.
        let cached_resp = fetch("/ok").await.unwrap();
        assert!(!cached_resp.is_fallback);
        assert_eq!(cached_resp.models, vec!["gpt-4o-mini"]);
        assert_eq!(requests.load(Ordering::SeqCst), count_after_ok);

        server.abort();

        // Network failure returns fallback.
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        let offline_cache: ModelCache<String> = RwLock::new(None);
        let offline_resp = fetch_cached_models(
            "openai",
            &format!("http://{closed_addr}/models"),
            Some("test-key".into()),
            |req, key| req.bearer_auth(key),
            &offline_cache,
            || vec!["fallback-model".to_string()],
            |m| Some(m.id),
        )
        .await
        .unwrap();
        assert!(offline_resp.is_fallback);
        assert_eq!(offline_resp.models, vec!["fallback-model"]);
    }

    #[test]
    fn public_catalog_expires_and_empty_lists_are_retried() {
        let model = OpenRouterModel {
            id: "test".into(),
            name: "Test".into(),
            context_length: None,
            prompt_price: None,
            completion_price: None,
        };
        let catalog = |models| Catalog {
            models: Some((Instant::now(), models)),
            failure: None,
        };
        assert!(fresh_models(&catalog(vec![])).is_none());
        let mut cache = catalog(vec![model]);
        assert_eq!(fresh_models(&cache).unwrap()[0].id, "test");
        cache.models.as_mut().unwrap().0 -= CACHE_TTL;
        assert!(fresh_models(&cache).is_none());
    }

    #[tokio::test]
    async fn waiting_callers_share_a_failed_request() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncWriteExt;

        static REQUESTS: AtomicUsize = AtomicUsize::new(0);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/models", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                REQUESTS.fetch_add(1, Ordering::SeqCst);
                // Give the other callers time to wait for the first request.
                tokio::time::sleep(Duration::from_millis(50)).await;
                let response = b"HTTP/1.1 503 Service Unavailable\r\n\
                    Content-Length: 0\r\nConnection: close\r\n\r\n";
                stream.write_all(response).await.unwrap();
            }
        });

        let cache = Mutex::new(Catalog::default());
        let (first, second, third) = tokio::join!(
            shared_catalog(&cache, &url),
            shared_catalog(&cache, &url),
            shared_catalog(&cache, &url),
        );
        assert!(first.is_err() && second.is_err() && third.is_err());
        assert_eq!(REQUESTS.load(Ordering::SeqCst), 1);

        assert!(shared_catalog(&cache, &url).await.is_err());
        assert_eq!(
            REQUESTS.load(Ordering::SeqCst),
            2,
            "a later call tries again"
        );
        server.abort();
    }
}
