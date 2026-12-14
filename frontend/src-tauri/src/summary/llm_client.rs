use log::{info, warn};
use reqwest::{header, Client};
use serde::Deserialize;
use serde_json::json;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const REQUEST_TIMEOUT_DURATION: Duration = Duration::from_secs(300);

async fn await_or_cancel<T>(
    operation: impl Future<Output = T>,
    cancellation_token: Option<&CancellationToken>,
) -> Result<T, String> {
    let Some(token) = cancellation_token else {
        return Ok(operation.await);
    };

    tokio::select! {
        biased;
        _ = token.cancelled() => Err("Summary generation was cancelled".to_string()),
        result = operation => Ok(result),
    }
}

pub fn build_openai_compat_chat_body(
    provider: &LLMProvider,
    model_name: &str,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    top_p: Option<f32>,
) -> serde_json::Value {
    let mut body = json!({
        "model": model_name,
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": user_prompt},
        ],
    });
    if *provider == LLMProvider::CustomOpenAI {
        if let Some(value) = max_tokens {
            body["max_tokens"] = json!(value);
        }
        if let Some(value) = temperature {
            body["temperature"] = json!(value);
        }
        if let Some(value) = top_p {
            body["top_p"] = json!(value);
        }
    } else if *provider == LLMProvider::Ollama {
        body["reasoning_effort"] = json!("none");
    }
    body
}

#[derive(Deserialize, Debug)]
pub struct ChatResponse {
    pub choices: Vec<Choice>,
}

#[derive(Deserialize, Debug)]
pub struct Choice {
    pub message: MessageContent,
}

#[derive(Deserialize, Debug)]
pub struct MessageContent {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub reasoning_content: Option<String>,
}

// Claude-specific response structure
#[derive(Deserialize, Debug)]
pub struct ClaudeChatResponse {
    pub content: Vec<ClaudeChatContent>,
}

#[derive(Deserialize, Debug)]
pub struct ClaudeChatContent {
    #[serde(rename = "type")]
    pub block_type: String,
    pub text: Option<String>,
}

impl ClaudeChatResponse {
    fn completion(&self) -> Option<LlmCompletion> {
        let content = self
            .content
            .iter()
            .find(|block| block.block_type == "text")
            .and_then(|block| block.text.as_deref())?
            .trim()
            .to_string();
        Some(LlmCompletion {
            content,
            reasoning_stripped: self
                .content
                .iter()
                .any(|block| matches!(block.block_type.as_str(), "thinking" | "redacted_thinking")),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LlmCompletion {
    pub content: String,
    pub reasoning_stripped: bool,
}

impl ChatResponse {
    fn completion(&self) -> Result<LlmCompletion, String> {
        let message = &self
            .choices
            .first()
            .ok_or("No content in LLM response")?
            .message;
        Ok(LlmCompletion {
            content: message
                .content
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_string(),
            reasoning_stripped: [
                message.reasoning.as_deref(),
                message.reasoning_content.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|reasoning| !reasoning.trim().is_empty()),
        })
    }
}

pub(crate) fn ollama_rejects_reasoning_effort(status: reqwest::StatusCode, body: &str) -> bool {
    if !matches!(status.as_u16(), 400 | 422) {
        return false;
    }

    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let rejects_option = |entry: &serde_json::Value| {
        let rejected_field = ["param", "field"].iter().any(|&key| {
            entry[key]
                .as_str()
                .is_some_and(|field| field.eq_ignore_ascii_case("reasoning_effort"))
        });
        rejected_field
            || [entry, &entry["message"]]
                .into_iter()
                .filter_map(|v| v.as_str())
                .any(|message| {
                    let message = message.to_ascii_lowercase();
                    message.contains("reasoning_effort")
                        || (message.contains("think value")
                            && message.contains("none")
                            && (message.contains("not supported") || message.contains("invalid")))
                })
    };
    rejects_option(&value) || rejects_option(&value["error"])
}

/// LLM Provider enumeration for multi-provider support
#[derive(Debug, Clone, PartialEq)]
pub enum LLMProvider {
    OpenAI,
    Claude,
    Groq,
    Ollama,
    OpenRouter,
    BuiltInAI,
    CustomOpenAI,
}

impl LLMProvider {
    /// Parse provider from string (case-insensitive)
    pub fn from_str(s: &str) -> Result<Self, String> {
        match s.to_lowercase().as_str() {
            "openai" => Ok(Self::OpenAI),
            "claude" => Ok(Self::Claude),
            "groq" => Ok(Self::Groq),
            "ollama" => Ok(Self::Ollama),
            "openrouter" => Ok(Self::OpenRouter),
            "builtin-ai" | "local-llama" | "localllama" => Ok(Self::BuiltInAI),
            "custom-openai" => Ok(Self::CustomOpenAI),
            _ => Err(format!("Unsupported LLM provider: {}", s)),
        }
    }
}

pub(crate) async fn generate_summary(
    client: &Client,
    provider: &LLMProvider,
    model_name: &str,
    api_key: &str,
    system_prompt: &str,
    user_prompt: &str,
    ollama_endpoint: Option<&str>,
    custom_openai_endpoint: Option<&str>,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    top_p: Option<f32>,
    app_data_dir: Option<&PathBuf>,
    cancellation_token: Option<&CancellationToken>,
) -> Result<LlmCompletion, String> {
    if cancellation_token.is_some_and(CancellationToken::is_cancelled) {
        return Err("Summary generation was cancelled".into());
    }

    // Handle BuiltInAI provider separately (uses local sidecar, no HTTP API)
    if provider == &LLMProvider::BuiltInAI {
        let app_data_dir = app_data_dir
            .ok_or_else(|| "app_data_dir is required for BuiltInAI provider".to_string())?;

        return crate::summary::summary_engine::generate_with_builtin(
            app_data_dir,
            model_name,
            system_prompt,
            user_prompt,
            cancellation_token,
        )
        .await
        .map(|content| LlmCompletion {
            content,
            reasoning_stripped: false,
        })
        .map_err(|e| e.to_string());
    }

    let mut headers = header::HeaderMap::new();
    let api_url = match provider {
        LLMProvider::OpenAI => "https://api.openai.com/v1/chat/completions".into(),
        LLMProvider::Groq => "https://api.groq.com/openai/v1/chat/completions".into(),
        LLMProvider::OpenRouter => "https://openrouter.ai/api/v1/chat/completions".into(),
        LLMProvider::Ollama => {
            let host = ollama_endpoint.unwrap_or("http://localhost:11434");
            format!("{host}/v1/chat/completions")
        }
        LLMProvider::CustomOpenAI => {
            let endpoint = custom_openai_endpoint.ok_or("Custom OpenAI endpoint not configured")?;
            format!("{}/chat/completions", endpoint.trim_end_matches('/'))
        }
        LLMProvider::Claude => {
            headers.insert(
                "x-api-key",
                api_key.parse().map_err(|_| "Invalid API key format")?,
            );
            headers.insert(
                "anthropic-version",
                header::HeaderValue::from_static("2023-06-01"),
            );
            "https://api.anthropic.com/v1/messages".into()
        }
        LLMProvider::BuiltInAI => unreachable!("handled above"),
    };

    // Add authorization header for non-Claude providers
    if provider != &LLMProvider::Claude {
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", api_key)
                .parse()
                .map_err(|_| "Invalid authorization header".to_string())?,
        );
    }
    // Build request body based on provider
    let mut request_body = if provider != &LLMProvider::Claude {
        build_openai_compat_chat_body(
            provider,
            model_name,
            system_prompt,
            user_prompt,
            max_tokens,
            temperature,
            top_p,
        )
    } else {
        json!({
            "system": system_prompt,
            "model": model_name,
            // Claude shares this budget between thinking and the answer.
            "max_tokens": 8192,
            "messages": [{"role": "user", "content": user_prompt}],
        })
    };

    info!(
        "🐞 LLM Request to {}: model={}",
        provider_name(provider),
        model_name
    );

    let mut retry = false;
    let response = loop {
        let label = if retry { "retry request" } else { "request" };
        let request = client
            .post(&api_url)
            .headers(headers.clone())
            .json(&request_body)
            .timeout(REQUEST_TIMEOUT_DURATION)
            .send();
        let response = await_or_cancel(request, cancellation_token)
            .await?
            .map_err(|e| {
                if e.is_timeout() {
                    format!(
                        "LLM {label} timed out after {} seconds",
                        REQUEST_TIMEOUT_DURATION.as_secs()
                    )
                } else {
                    format!("Failed to send {label} to LLM: {e}")
                }
            })?;
        let status = response.status();
        if status.is_success() {
            break response;
        }
        let body = await_or_cancel(response.text(), cancellation_token)
            .await?
            .unwrap_or_else(|e| format!("Failed to read LLM error response body: {e}"));
        if retry
            || *provider != LLMProvider::Ollama
            || !ollama_rejects_reasoning_effort(status, &body)
        {
            warn!(
                "{}",
                llm_http_failure_log_message(provider, status, body.len())
            );
            return Err(format!(
                "LLM API request failed with status {status}: {body}"
            ));
        }
        warn!("Ollama rejected reasoning_effort; retrying once without it");
        request_body
            .as_object_mut()
            .ok_or("Failed to prepare Ollama compatibility retry")?
            .remove("reasoning_effort");
        retry = true;
    };

    if provider == &LLMProvider::Claude {
        let parsed = await_or_cancel(response.json::<ClaudeChatResponse>(), cancellation_token)
            .await?
            .map_err(|e| format!("Failed to parse LLM response: {e}"))?;
        parsed
            .completion()
            .ok_or_else(|| "No text content in LLM response".to_string())
    } else {
        let parsed = await_or_cancel(response.json::<ChatResponse>(), cancellation_token)
            .await?
            .map_err(|e| format!("Failed to parse LLM response: {e}"))?;
        parsed.completion()
    }
}

fn llm_http_failure_log_message(
    provider: &LLMProvider,
    status: reqwest::StatusCode,
    response_bytes: usize,
) -> String {
    format!(
        "LLM API request failed; provider={}, status={}, response_bytes={}",
        provider_name(provider),
        status,
        response_bytes
    )
}

fn provider_name(provider: &LLMProvider) -> &str {
    match provider {
        LLMProvider::OpenAI => "OpenAI",
        LLMProvider::Claude => "Claude",
        LLMProvider::Groq => "Groq",
        LLMProvider::Ollama => "Ollama",
        LLMProvider::BuiltInAI => "Built-in AI",
        LLMProvider::OpenRouter => "OpenRouter",
        LLMProvider::CustomOpenAI => "Custom OpenAI",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_options_stay_on_their_own_requests() {
        let body = |provider| {
            build_openai_compat_chat_body(
                &provider,
                "model",
                "system",
                "user",
                Some(42),
                None,
                Some(0.5),
            )
        };
        let custom = body(LLMProvider::CustomOpenAI);
        assert_eq!(custom["max_tokens"], 42);
        assert_eq!(custom["top_p"], 0.5);
        assert!(custom.get("temperature").is_none());
        assert!(custom.get("reasoning_effort").is_none());
        let ollama = body(LLMProvider::Ollama);
        assert_eq!(ollama["reasoning_effort"], "none");
        assert!(ollama.get("max_tokens").is_none());
        assert!(body(LLMProvider::OpenAI).get("reasoning_effort").is_none());
    }
}
