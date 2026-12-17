use once_cell::sync::OnceCell;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use tauri::command;

pub(crate) fn model_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceCell<reqwest::Client> = OnceCell::new();
    CLIENT.get_or_try_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("Cannot create HTTP client: {e}"))
    })
}

const TTL: Duration = Duration::from_secs(300);
type Catalog = Option<(Instant, Vec<OpenRouterModel>)>;

fn fresh_models(cache: &Catalog) -> Option<Vec<OpenRouterModel>> {
    let (time, models) = cache.as_ref()?;
    (time.elapsed() < TTL && !models.is_empty()).then(|| models.clone())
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

#[derive(Debug, Deserialize)]
struct OpenRouterResponse {
    data: Vec<OpenRouterApiModel>,
}

#[command]
pub async fn get_openrouter_models() -> Result<Vec<OpenRouterModel>, String> {
    // Only this public catalogue is shared. Local model lists can depend on credentials.
    static CACHE: tokio::sync::Mutex<Catalog> = tokio::sync::Mutex::const_new(None);
    let mut cache = CACHE.lock().await;
    if let Some(models) = fresh_models(&cache) {
        return Ok(models);
    }
    let response = model_client()?
        .get("https://openrouter.ai/api/v1/models")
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

    let api_response: OpenRouterResponse = response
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

    *cache = Some((Instant::now(), models.clone()));
    Ok(models)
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
    assert!(fresh_models(&Some((Instant::now(), vec![]))).is_none());
    let mut cache = Some((Instant::now(), vec![model]));
    assert_eq!(fresh_models(&cache).unwrap()[0].id, "test");
    cache.as_mut().unwrap().0 -= TTL;
    assert!(fresh_models(&cache).is_none());
}
