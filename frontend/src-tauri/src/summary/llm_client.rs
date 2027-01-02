use reqwest::{header, Client};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::future::Future;
use std::path::Path;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use log::{info, warn};
use crate::http_error::{request_error, status_error};

const REQUEST_TIMEOUT_DURATION: Duration = Duration::from_secs(300);
pub(crate) const CANCELLED_MESSAGE: &str = "Summary generation was cancelled";

async fn await_or_cancel<T>(
    operation: impl Future<Output = T>,
    cancellation_token: Option<&CancellationToken>,
) -> Result<T, String> {
    let Some(token) = cancellation_token else {
        return Ok(operation.await);
    };

    tokio::select! {
        biased;
        _ = token.cancelled() => Err(CANCELLED_MESSAGE.to_string()),
        result = operation => Ok(result),
    }
}

/// The model and connection settings that every request of one summary shares.
#[derive(Clone, Copy)]
pub(crate) struct LlmConnection<'a> {
    pub client: &'a Client,
    pub provider: &'a LLMProvider,
    pub model_name: &'a str,
    pub api_key: &'a str,
    pub ollama_endpoint: Option<&'a str>,
    /// Context window (in tokens) to request from Ollama.
    pub ollama_context_size: Option<usize>,
    pub custom_openai_endpoint: Option<&'a str>,
    // The three sampling values are set only for the CustomOpenAI provider.
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    /// Required for the BuiltInAI provider.
    pub app_data_dir: Option<&'a Path>,
    pub cancellation_token: Option<&'a CancellationToken>,
}

impl LlmConnection<'_> {
    pub fn is_cancelled(&self) -> bool {
        self.cancellation_token
            .is_some_and(CancellationToken::is_cancelled)
    }
}

#[derive(Debug, Serialize)]
struct ChatMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Debug, Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
}

fn build_request_body(
    connection: &LlmConnection<'_>,
    system_prompt: &str,
    user_prompt: &str,
) -> serde_json::Value {
    let model = connection.model_name;
    let user_message = ChatMessage { role: "user", content: user_prompt };
    let system_message = ChatMessage { role: "system", content: system_prompt };
    match connection.provider {
        LLMProvider::Claude => serde_json::json!({
            "model": model,
            // Shared budget: on models with thinking enabled by default this
            // covers thinking tokens as well as the answer.
            "max_tokens": 8192,
            "system": system_prompt,
            "messages": [user_message],
        }),
        // Ollama's OpenAI-compatible endpoint cannot set the context window. It cuts
        // prompts above the server default (often 4096 tokens) without an error.
        // `truncate` and `shift` make newer servers report an overflow instead.
        LLMProvider::Ollama => serde_json::json!({
            "model": model,
            "messages": [system_message, user_message],
            "stream": false,
            "think": false,
            "truncate": false,
            "shift": false,
            "options": { "num_ctx": connection.ollama_context_size },
        }),
        _ => serde_json::json!(ChatRequest {
            model,
            messages: [system_message, user_message],
            max_tokens: connection.max_tokens,
            temperature: connection.temperature,
            top_p: connection.top_p,
        }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LlmCompletion {
    pub content: String,
    pub reasoning_stripped: bool,
}

impl LlmCompletion {
    /// Rejects an answer that a token limit cut off, because its last sections are missing.
    fn new(
        content: Option<&str>,
        reasoning_stripped: bool,
        stop_reason: Option<&str>,
    ) -> Result<Self, String> {
        if matches!(
            stop_reason,
            Some("length" | "max_tokens" | "model_context_window_exceeded")
        ) {
            return Err("The model reached its output limit before the text was complete. Increase the token limit or choose a model with a larger one, then try again.".to_string());
        }
        Ok(Self {
            content: content.unwrap_or_default().trim().to_string(),
            reasoning_stripped,
        })
    }
}

fn has_text(text: Option<&str>) -> bool {
    text.is_some_and(|text| !text.trim().is_empty())
}

#[derive(Deserialize, Debug)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize, Debug)]
struct Choice {
    message: MessageContent,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Debug)]
struct MessageContent {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
}

impl ChatResponse {
    fn completion(&self) -> Result<LlmCompletion, String> {
        let choice = self.choices.first().ok_or("No content in LLM response")?;
        let message = &choice.message;
        LlmCompletion::new(
            message.content.as_deref(),
            has_text(message.reasoning.as_deref()) || has_text(message.reasoning_content.as_deref()),
            choice.finish_reason.as_deref(),
        )
    }
}

#[derive(Deserialize, Debug)]
struct OllamaChatResponse {
    message: OllamaMessage,
    #[serde(default)]
    done_reason: Option<String>,
}

#[derive(Deserialize, Debug)]
struct OllamaMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
}

impl OllamaChatResponse {
    fn completion(&self) -> Result<LlmCompletion, String> {
        LlmCompletion::new(
            self.message.content.as_deref(),
            has_text(self.message.thinking.as_deref()),
            self.done_reason.as_deref(),
        )
    }
}

#[derive(Deserialize, Debug)]
struct ClaudeChatResponse {
    content: Vec<ClaudeChatContent>,
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Deserialize, Debug)]
struct ClaudeChatContent {
    #[serde(rename = "type")]
    block_type: String,
    text: Option<String>,
}

impl ClaudeChatResponse {
    fn completion(&self) -> Result<LlmCompletion, String> {
        let content = self
            .content
            .iter()
            .find(|block| block.block_type == "text")
            .and_then(|block| block.text.as_deref());
        let completion = LlmCompletion::new(
            content,
            self.content.iter().any(|block| {
                matches!(block.block_type.as_str(), "thinking" | "redacted_thinking")
            }),
            self.stop_reason.as_deref(),
        )?;
        content.ok_or("No text content in LLM response")?;
        Ok(completion)
    }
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

/// Sends one prompt to the selected provider.
///
/// Returns the visible content and whether private reasoning was removed.
pub(crate) async fn generate_summary(
    connection: &LlmConnection<'_>,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<LlmCompletion, String> {
    let LlmConnection { client, provider, model_name, api_key, cancellation_token, .. } = *connection;
    if connection.is_cancelled() {
        return Err(CANCELLED_MESSAGE.to_string());
    }

    let mut headers = header::HeaderMap::new();
    let api_url = match provider {
        // Uses the local sidecar, no HTTP API
        LLMProvider::BuiltInAI => {
            let app_data_dir = connection
                .app_data_dir
                .ok_or("app_data_dir is required for BuiltInAI provider")?;
            return crate::summary::summary_engine::generate_with_builtin(
                &app_data_dir.to_path_buf(),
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
        LLMProvider::OpenAI => "https://api.openai.com/v1/chat/completions".to_string(),
        LLMProvider::Groq => "https://api.groq.com/openai/v1/chat/completions".to_string(),
        LLMProvider::OpenRouter => "https://openrouter.ai/api/v1/chat/completions".to_string(),
        LLMProvider::Claude => "https://api.anthropic.com/v1/messages".to_string(),
        LLMProvider::Ollama => format!(
            "{}/api/chat",
            crate::ollama::base_url(connection.ollama_endpoint)
        ),
        LLMProvider::CustomOpenAI => {
            let endpoint = connection
                .custom_openai_endpoint
                .ok_or("Custom OpenAI endpoint not configured")?;
            format!("{}/chat/completions", endpoint.trim_end_matches('/'))
        }
    };

    if provider == &LLMProvider::Claude {
        headers.insert(
            "x-api-key",
            api_key
                .parse()
                .map_err(|_| "Invalid API key format".to_string())?,
        );
        headers.insert(
            "anthropic-version",
            header::HeaderValue::from_static("2023-06-01"),
        );
    } else {
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", api_key)
                .parse()
                .map_err(|_| "Invalid authorization header".to_string())?,
        );
    }

    info!("🐞 LLM Request to {:?}: model={}", provider, model_name);

    let request = client
        .post(api_url)
        .headers(headers)
        .json(&build_request_body(connection, system_prompt, user_prompt))
        .timeout(REQUEST_TIMEOUT_DURATION)
        .send();
    let response = await_or_cancel(request, cancellation_token)
        .await?
        .map_err(|e| {
            if e.is_timeout() {
                format!(
                    "LLM request timed out after {} seconds",
                    REQUEST_TIMEOUT_DURATION.as_secs()
                )
            } else {
                format!("Failed to send request to LLM: {}", request_error(&e))
            }
        })?;

    let status = response.status();
    if !status.is_success() {
        // Never log or return the body: a server can echo the request URL or credentials there.
        warn!("LLM API request failed; provider={:?}, status={}", provider, status);
        return Err(format!("LLM API request failed: {}", status_error(status)));
    }

    let completion = match provider {
        LLMProvider::Claude => read_json::<ClaudeChatResponse>(response, cancellation_token)
            .await?
            .completion(),
        LLMProvider::Ollama => read_json::<OllamaChatResponse>(response, cancellation_token)
            .await?
            .completion(),
        _ => read_json::<ChatResponse>(response, cancellation_token)
            .await?
            .completion(),
    };
    info!("🐞 LLM Response received from {:?}", provider);
    completion
}

async fn read_json<T: DeserializeOwned>(
    response: reqwest::Response,
    cancellation_token: Option<&CancellationToken>,
) -> Result<T, String> {
    await_or_cancel(response.json::<T>(), cancellation_token)
        .await?
        .map_err(|e| format!("Failed to parse LLM response: {}", request_error(&e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_error::test_support::{assert_private, closed_endpoint, respond_once};
    use serde_json::json;
    use std::{cell::Cell, task::Poll};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        sync::oneshot,
        time::timeout,
    };

    fn connection<'a>(
        client: &'a Client,
        provider: &'a LLMProvider,
        endpoint: &'a str,
        cancellation_token: Option<&'a CancellationToken>,
    ) -> LlmConnection<'a> {
        LlmConnection {
            client,
            provider,
            model_name: "model",
            api_key: "review-header-secret",
            ollama_endpoint: Some(endpoint),
            ollama_context_size: Some(8192),
            custom_openai_endpoint: Some(endpoint),
            max_tokens: None,
            temperature: None,
            top_p: None,
            app_data_dir: None,
            cancellation_token,
        }
    }

    #[tokio::test]
    async fn summary_request_errors_do_not_expose_endpoint_or_response_credentials() {
        let client = Client::new();
        for provider in [LLMProvider::Ollama, LLMProvider::CustomOpenAI] {
            for cancellation in [None, Some(CancellationToken::new())] {
                let endpoint = closed_endpoint();
                let error = generate_summary(
                    &connection(&client, &provider, &endpoint, cancellation.as_ref()),
                    "system",
                    "user",
                )
                .await
                .unwrap_err();
                assert_private(&error);
            }
            for (status, body, expected) in [
                (
                    "401 Unauthorized",
                    "review-password review-query-secret review-header-secret",
                    "HTTP 401",
                ),
                (
                    "500 Internal Server Error",
                    "review-password review-query-secret review-header-secret",
                    "HTTP 500",
                ),
                (
                    "200 OK",
                    r#"{"choices":"review-header-secret","message":"review-header-secret"}"#,
                    "decoded",
                ),
            ] {
                let (endpoint, server) = respond_once(status, body).await;
                let error = generate_summary(
                    &connection(&client, &provider, &endpoint, None),
                    "system",
                    "user",
                )
                .await
                .unwrap_err();
                server.await.unwrap();
                assert_private(&error);
                assert!(error.contains(expected), "{error}");
            }
        }
    }

    #[tokio::test]
    async fn ollama_requests_set_the_context_window_on_the_native_endpoint() {
        let (endpoint, server) = respond_once(
            "200 OK",
            r#"{"message":{"role":"assistant","content":" Meeting summary. ","thinking":"private"},"done":true,"done_reason":"stop"}"#,
        )
        .await;
        // Users often enter the address with a trailing slash.
        let endpoint = format!("{}/", endpoint.split("/v1").next().unwrap());
        let completion = generate_summary(
            &connection(&Client::new(), &LLMProvider::Ollama, &endpoint, None),
            "system",
            "user",
        )
        .await
        .unwrap();
        assert_eq!(
            completion,
            LlmCompletion {
                content: "Meeting summary.".to_string(),
                reasoning_stripped: true,
            }
        );

        let request = String::from_utf8(server.await.unwrap()).unwrap();
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /api/chat HTTP/1.1"), "{head}");
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["options"]["num_ctx"], 8192);
        assert_eq!(body["truncate"], false);
        assert_eq!(body["think"], false);
        assert_eq!(body["stream"], false);
        assert_eq!(body["messages"][1]["content"], "user");
    }

    #[test]
    fn custom_sampling_is_sent_only_when_set() {
        let client = Client::new();
        let default = connection(&client, &LLMProvider::CustomOpenAI, "", None);
        assert_eq!(
            build_request_body(&default, "sys", "user"),
            json!({
                "model": "model",
                "messages": [
                    {"role": "system", "content": "sys"},
                    {"role": "user", "content": "user"},
                ],
            })
        );
        let custom = build_request_body(
            &LlmConnection {
                max_tokens: Some(12),
                temperature: Some(0.3),
                top_p: Some(0.8),
                ..default
            },
            "sys",
            "user",
        );
        assert_eq!(custom["max_tokens"], 12);
        assert_eq!(custom["temperature"].as_f64(), Some(0.3_f32 as f64));
        assert_eq!(custom["top_p"].as_f64(), Some(0.8_f32 as f64));
    }

    #[test]
    fn compatible_reasoning_is_separate_from_visible_content() {
        for message in [
            json!({"reasoning_content": "private"}),
            json!({"content": null, "reasoning_content": "private"}),
        ] {
            let response: ChatResponse = serde_json::from_value(json!({
                "choices": [{"message": message}]
            }))
            .unwrap();
            assert_eq!(
                response.completion().unwrap(),
                LlmCompletion {
                    content: String::new(),
                    reasoning_stripped: true,
                }
            );
        }
    }

    #[test]
    fn answers_cut_off_by_a_token_limit_are_errors() {
        let compatible: ChatResponse = serde_json::from_value(json!({
            "choices": [{"message": {"content": "# Half a rep"}, "finish_reason": "length"}]
        }))
        .unwrap();
        let ollama: OllamaChatResponse = serde_json::from_value(json!({
            "message": {"content": "# Half a rep"}, "done_reason": "length"
        }))
        .unwrap();
        let claude: ClaudeChatResponse = serde_json::from_value(json!({
            "content": [{"type": "text", "text": "# Half a rep"}], "stop_reason": "max_tokens"
        }))
        .unwrap();
        for result in [compatible.completion(), ollama.completion(), claude.completion()] {
            assert!(result.unwrap_err().contains("output limit"));
        }
    }

    #[tokio::test]
    async fn cancellation_prevents_io_from_being_polled() {
        let cancellation_token = CancellationToken::new();
        cancellation_token.cancel();
        let polled = Cell::new(false);

        let result = await_or_cancel(
            std::future::poll_fn(|_| {
                polled.set(true);
                Poll::<()>::Pending
            }),
            Some(&cancellation_token),
        )
        .await;

        assert_eq!(result, Err(CANCELLED_MESSAGE.to_string()));
        assert!(!polled.get());
    }

    #[tokio::test]
    async fn cancellation_during_the_response_body_returns_promptly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (headers_sent, mut headers_ready) = oneshot::channel();
        let (release_body, body_released) = oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            assert_ne!(stream.read(&mut request).await.unwrap(), 0);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            stream.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = headers_sent.send(());
            let _ = body_released.await;
        });

        let client = Client::new();
        let cancellation_token = CancellationToken::new();
        let connection =
            connection(&client, &LLMProvider::Ollama, &endpoint, Some(&cancellation_token));
        let generation = generate_summary(&connection, "system", "user");
        tokio::pin!(generation);

        tokio::select! {
            biased;
            result = &mut generation => panic!("generation ended before the body: {result:?}"),
            _ = &mut headers_ready => {}
        }

        cancellation_token.cancel();
        let result = timeout(Duration::from_secs(1), &mut generation).await;
        let _ = release_body.send(());
        server.await.unwrap();
        assert_eq!(
            result.expect("cancellation should end the request before the body arrives"),
            Err(CANCELLED_MESSAGE.to_string())
        );
    }

    #[test]
    fn claude_response_uses_exact_block_types() {
        let response: ClaudeChatResponse = serde_json::from_value(json!({
            "content": [
                {"type": "analysis", "text": "not visible"},
                {"type": "thinking", "thinking": "private"},
                {"type": "text", "text": "Meeting summary."}
            ],
            "stop_reason": "end_turn"
        }))
        .unwrap();
        assert_eq!(
            response.completion(),
            Ok(LlmCompletion {
                content: "Meeting summary.".to_string(),
                reasoning_stripped: true,
            })
        );
    }
}
