use crate::http_error::{request_error, status_error};
use log::{info, warn};
use reqwest::{header, Client};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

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
    pub app_data_dir: Option<&'a PathBuf>,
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
        LLMProvider::Claude => json!({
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
        LLMProvider::Ollama => json!({
            "model": model,
            "messages": [system_message, user_message],
            "stream": false,
            "think": false,
            "truncate": false,
            "shift": false,
            "options": { "num_ctx": connection.ollama_context_size },
        }),
        _ => {
            let (max_tokens, temperature, top_p) =
                if *connection.provider == LLMProvider::CustomOpenAI {
                    (connection.max_tokens, connection.temperature, connection.top_p)
                } else {
                    (None, None, None)
                };
            json!(ChatRequest {
                model,
                messages: [system_message, user_message],
                max_tokens,
                temperature,
                top_p,
            })
        }
    }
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

// Claude-specific response structure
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
            self.content
                .iter()
                .any(|block| matches!(block.block_type.as_str(), "thinking" | "redacted_thinking")),
            self.stop_reason.as_deref(),
        )?;
        content.ok_or_else(|| "No text content in LLM response".to_string())?;
        Ok(completion)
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

    // Handle BuiltInAI provider separately (uses local sidecar, no HTTP API)
    if provider == &LLMProvider::BuiltInAI {
        let app_data_dir = connection
            .app_data_dir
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

    info!(
        "🐞 LLM Request to {}: model={}",
        provider_name(provider),
        model_name
    );

    let request = client
        .post(&api_url)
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
        let body = await_or_cancel(response.text(), cancellation_token)
            .await?
            .unwrap_or_default();
        warn!(
            "{}",
            llm_http_failure_log_message(provider, status, body.len())
        );
        // A server can echo the request URL or credentials in the body.
        return Err(format!("LLM API request failed: {}", status_error(status)));
    }

    match provider {
        LLMProvider::Claude => read_json::<ClaudeChatResponse>(response, cancellation_token)
            .await?
            .completion(),
        LLMProvider::Ollama => read_json::<OllamaChatResponse>(response, cancellation_token)
            .await?
            .completion(),
        _ => read_json::<ChatResponse>(response, cancellation_token)
            .await?
            .completion(),
    }
}

async fn read_json<T: DeserializeOwned>(
    response: reqwest::Response,
    cancellation_token: Option<&CancellationToken>,
) -> Result<T, String> {
    await_or_cancel(response.json::<T>(), cancellation_token)
        .await?
        .map_err(|e| format!("Failed to parse LLM response: {}", request_error(&e)))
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
    use serde_json::json;
    use std::{cell::Cell, task::Poll};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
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
        use crate::http_error::test_support::{assert_private, closed_endpoint, respond_once};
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
            for (status, body) in [
                (
                    "401 Unauthorized",
                    "review-password review-query-secret review-header-secret",
                ),
                ("200 OK", r#"{"choices":"review-header-secret"}"#),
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
                if status.starts_with("401") {
                    assert!(error.contains("HTTP 401"));
                }
            }
        }
    }

    #[tokio::test]
    async fn ollama_requests_use_the_native_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_http_request(&mut stream).await;
            let body = br#"{"message":{"role":"assistant","content":" Meeting summary. ","thinking":"private"}}"#;
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
            stream.flush().await.unwrap();
            request
        });

        let endpoint = format!("http://{address}");
        let client = Client::new();
        let provider = LLMProvider::Ollama;
        let completion = generate_summary(
            &LlmConnection {
                ollama_endpoint: Some(&endpoint),
                ollama_context_size: Some(8192),
                custom_openai_endpoint: None,
                api_key: "",
                ..connection(&client, &provider, &endpoint, None)
            },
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
        assert_eq!(body["shift"], false);
        assert_eq!(body["think"], false);
        assert_eq!(body["stream"], false);
        assert_eq!(body["messages"][1]["content"], "user");
    }

    #[tokio::test]
    async fn ollama_endpoint_with_trailing_slash_does_not_double_the_path() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_http_request(&mut stream).await;
            let body = br#"{"message":{"role":"assistant","content":" Meeting summary. ","thinking":"private"}}"#;
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
            stream.flush().await.unwrap();
            request
        });

        let endpoint = format!("http://{address}/");
        let client = Client::new();
        let provider = LLMProvider::Ollama;
        let completion = generate_summary(
            &LlmConnection {
                ollama_endpoint: Some(&endpoint),
                ollama_context_size: Some(8192),
                custom_openai_endpoint: None,
                api_key: "",
                ..connection(&client, &provider, &endpoint, None)
            },
            "system",
            "user",
        )
        .await
        .unwrap();
        assert_eq!(completion.content, "Meeting summary.");

        let request = String::from_utf8(server.await.unwrap()).unwrap();
        let head = request.lines().next().unwrap();
        assert!(head.starts_with("POST /api/chat HTTP/1.1"), "{head}");
        assert!(!head.contains("//"), "{head}");
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];

        loop {
            let bytes_read = stream.read(&mut buffer).await.unwrap();
            assert_ne!(bytes_read, 0, "connection closed before completing request");
            request.extend_from_slice(&buffer[..bytes_read]);

            let Some(headers_end) = request
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .map(|position| position + 4)
            else {
                continue;
            };
            let content_length = std::str::from_utf8(&request[..headers_end])
                .unwrap()
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .expect("request should have Content-Length");
            if request.len() >= headers_end + content_length {
                return request;
            }
        }
    }

    #[test]
    fn custom_sampling_is_preserved_and_ollama_sets_its_options() {
        let client = Client::new();
        let openai = LLMProvider::OpenAI;
        let base = connection(&client, &openai, "", None);
        for provider in [
            LLMProvider::OpenAI,
            LLMProvider::Groq,
            LLMProvider::OpenRouter,
            LLMProvider::CustomOpenAI,
        ] {
            assert!(build_request_body(
                &LlmConnection { provider: &provider, ..base },
                "sys",
                "user",
            )
            .get("reasoning_effort")
            .is_none());
        }
        let ollama_provider = LLMProvider::Ollama;
        let ollama = build_request_body(
            &LlmConnection { provider: &ollama_provider, ..base },
            "sys",
            "user",
        );
        assert_eq!(ollama["options"]["num_ctx"], 8192);
        assert_eq!(ollama["truncate"], false);
        assert_eq!(ollama["shift"], false);
        assert_eq!(ollama["think"], false);
        assert_eq!(ollama["stream"], false);
        let custom_provider = LLMProvider::CustomOpenAI;
        let custom = build_request_body(
            &LlmConnection {
                provider: &custom_provider,
                max_tokens: Some(12),
                temperature: Some(0.3),
                top_p: Some(0.8),
                ..base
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
            "choices": [{"message": {"content": "# Half a report"}, "finish_reason": "length"}]
        }))
        .unwrap();
        let expected = "The model reached its output limit before the text was complete. Increase the token limit or choose a model with a larger one, then try again.";
        assert_eq!(compatible.completion(), Err(expected.to_string()));
        for stop_reason in ["max_tokens", "model_context_window_exceeded"] {
            let claude: ClaudeChatResponse = serde_json::from_value(json!({
                "content": [{"type": "text", "text": "# Half a report"}],
                "stop_reason": stop_reason
            }))
            .unwrap();
            assert_eq!(claude.completion(), Err(expected.to_string()));
        }
        let ollama: OllamaChatResponse = serde_json::from_value(json!({
            "message": {"content": "# Half a report"},
            "done_reason": "length"
        }))
        .unwrap();
        assert_eq!(ollama.completion(), Err(expected.to_string()));
    }

    #[test]
    fn ollama_reasoning_is_separate_from_visible_content() {
        let response: OllamaChatResponse = serde_json::from_value(json!({
            "message": {"role": "assistant", "content": " Meeting summary. ", "thinking": "private"},
            "done": true,
            "done_reason": "stop"
        }))
        .unwrap();
        assert_eq!(
            response.completion().unwrap(),
            LlmCompletion {
                content: "Meeting summary.".to_string(),
                reasoning_stripped: true,
            }
        );
    }

    #[tokio::test]
    async fn custom_provider_failure_keeps_response_body_out_of_log_message() {
        let response_body = b"REMOTE_BODY_SECRET";
        let safe_message = llm_http_failure_log_message(
            &LLMProvider::CustomOpenAI,
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            response_body.len(),
        );
        assert_eq!(
            safe_message,
            "LLM API request failed; provider=Custom OpenAI, status=500 Internal Server Error, response_bytes=18"
        );
        assert!(!safe_message.contains("REMOTE_BODY_SECRET"));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _request = read_http_request(&mut stream).await;
            let headers = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response_body.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(response_body).await.unwrap();
            stream.flush().await.unwrap();
        });

        let endpoint = format!("http://{address}");
        let client = Client::new();
        let provider = LLMProvider::CustomOpenAI;
        let error = generate_summary(
            &LlmConnection {
                ollama_endpoint: None,
                ollama_context_size: None,
                custom_openai_endpoint: Some(&endpoint),
                api_key: "",
                ..connection(&client, &provider, &endpoint, None)
            },
            "system",
            "user",
        )
        .await
        .expect_err("custom provider failure should return a safe error");
        server.await.unwrap();

        assert!(error.contains("HTTP 500"), "{error}");
        assert!(!error.contains("REMOTE_BODY_SECRET"), "{error}");
    }

    #[tokio::test]
    async fn cancellation_prevents_compatibility_io_from_being_polled() {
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

    #[test]
    fn claude_response_uses_exact_block_types() {
        let response: ClaudeChatResponse = serde_json::from_value(json!({
            "content": [
                {"type": "analysis", "text": "not visible"},
                {"type": "thinking", "thinking": "private"},
                {"type": "text", "text": "Meeting summary."}
            ]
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
    #[test]
    fn provider_options_stay_on_their_own_requests() {
        let client = Client::new();
        let openai = LLMProvider::OpenAI;
        let base = connection(&client, &openai, "", None);
        let body = |provider: &LLMProvider| {
            build_request_body(
                &LlmConnection {
                    provider,
                    max_tokens: Some(42),
                    top_p: Some(0.5),
                    ..base
                },
                "system",
                "user",
            )
        };
        let custom_provider = LLMProvider::CustomOpenAI;
        let custom = body(&custom_provider);
        assert_eq!(custom["max_tokens"], 42);
        assert_eq!(custom["top_p"], 0.5);
        assert!(custom.get("temperature").is_none());
        assert!(custom.get("reasoning_effort").is_none());
        let ollama_provider = LLMProvider::Ollama;
        let ollama = build_request_body(
            &LlmConnection {
                provider: &ollama_provider,
                ollama_context_size: Some(4096),
                max_tokens: Some(42),
                top_p: Some(0.5),
                ..base
            },
            "system",
            "user",
        );
        assert_eq!(ollama["options"]["num_ctx"], 4096);
        assert!(ollama.get("max_tokens").is_none());
        assert!(ollama.get("reasoning_effort").is_none());
        assert!(body(&openai).get("reasoning_effort").is_none());
    }
}
