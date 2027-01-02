// High-level client API for built-in AI summary generation
// Provides simple interface for generating text using the sidecar

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::models::{self, ModelDef, SamplingParams};
use super::sidecar::SidecarManager;

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    Generate {
        prompt: String,
        max_tokens: i32,
        context_size: u32,
        model_path: String,
        #[serde(flatten)]
        sampling: SamplingParams,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Response { text: String, error: Option<String> },
    Error { message: String },
}

static SIDECAR_MANAGER: Mutex<Option<Arc<SidecarManager>>> = Mutex::const_new(None);

/// Resolve the model file in the owned or shared models directory and require it to exist.
fn existing_model_path(app_data_dir: &Path, model: &ModelDef) -> Result<PathBuf> {
    let path = models::get_model_path(app_data_dir, model)?;
    if !path.exists() {
        bail!(
            "Model file not found: {}. Please download the model '{}' first.",
            path.display(),
            model.name
        );
    }
    Ok(path)
}

/// Generate text using built-in AI
pub async fn generate_with_builtin(
    app_data_dir: &Path,
    model_name: &str,
    system_prompt: &str,
    user_prompt: &str,
    cancellation_token: Option<&CancellationToken>,
) -> Result<String> {
    log::info!("Built-in AI generation request, model: {}", model_name);

    let model_def = models::get_model_by_name(model_name)
        .ok_or_else(|| anyhow!("Unknown model: {}", model_name))?;
    let model_path = existing_model_path(app_data_dir, &model_def)?;
    let request_json = serde_json::to_string(&Request::Generate {
        prompt: models::format_prompt(&model_def.template, system_prompt, user_prompt)?,
        max_tokens: models::DEFAULT_MAX_TOKENS,
        context_size: model_def.context_size,
        model_path: model_path.to_string_lossy().to_string(),
        sampling: model_def.sampling.sanitize_for_llama_helper(),
    })?;

    let manager = {
        let mut global_manager = SIDECAR_MANAGER.lock().await;
        match global_manager.as_ref() {
            Some(manager) => manager.clone(),
            None => global_manager
                .insert(Arc::new(SidecarManager::new()?))
                .clone(),
        }
    };

    let response_json = manager
        .send_request(
            &model_path,
            &request_json,
            Duration::from_secs(models::GENERATION_TIMEOUT_SECS),
            cancellation_token,
        )
        .await?;

    match parse_response(&response_json)? {
        Response::Response { text, error } => {
            if let Some(err_msg) = error {
                Err(anyhow!("Generation failed: {}", err_msg))
            } else {
                log::info!("Generation completed: {} chars", text.len());
                Ok(text)
            }
        }
        Response::Error { message } => Err(anyhow!("Sidecar error: {}", message)),
    }
}

/// The error is stored with the meeting. It must not quote the response, which can
/// hold meeting content, and `serde_json` error messages quote their input.
fn parse_response(response_json: &str) -> Result<Response> {
    serde_json::from_str(response_json).map_err(|e| {
        anyhow!(
            "Failed to parse the helper response (line {}, column {})",
            e.line(),
            e.column()
        )
    })
}

/// Shutdown the global sidecar (graceful cleanup)
/// Detaches the current manager and spawns a background task to drain active requests
pub async fn shutdown_sidecar_gracefully() -> Result<()> {
    let manager = SIDECAR_MANAGER.lock().await.take();
    if let Some(manager) = manager {
        log::info!("Detaching sidecar manager for graceful shutdown");
        tokio::spawn(async move { manager.shutdown_gracefully().await });
    }
    Ok(())
}

/// Stop the global sidecar at app exit without waiting for active requests to complete.
pub async fn force_shutdown_sidecar() -> Result<()> {
    let manager = SIDECAR_MANAGER.lock().await.take();
    if let Some(manager) = manager {
        log::info!("Force shutting down sidecar for app exit");
        manager.shutdown().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_model_path_switches_to_owned_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let branch = dir.path().join(crate::storage_safety::BRANCH_IDENTIFIER);
        let owned = models::get_models_directory(&branch);
        let shared = dir
            .path()
            .join(crate::storage_safety::OFFICIAL_IDENTIFIER)
            .join("models/summary");
        std::fs::create_dir_all(&owned).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        let model = models::get_model_by_name("gemma3:1b").unwrap();
        let shared_path = shared.join(&model.gguf_file);
        let owned_path = owned.join(&model.gguf_file);
        std::fs::write(&shared_path, b"shared").unwrap();

        assert_eq!(existing_model_path(&branch, &model).unwrap(), shared_path);
        std::fs::write(&owned_path, b"owned").unwrap();
        assert_eq!(existing_model_path(&branch, &model).unwrap(), owned_path);
        std::fs::remove_file(&owned_path).unwrap();
        assert_eq!(existing_model_path(&branch, &model).unwrap(), shared_path);
        std::fs::remove_file(&shared_path).unwrap();
        assert!(existing_model_path(&branch, &model).is_err());
    }

    #[test]
    fn response_parse_error_does_not_quote_the_response() {
        for response in [
            r#"{"type":"response","text":"SYNTHETIC-SECRET"#,
            r#"{"type":"SYNTHETIC-SECRET"}"#,
            r#""SYNTHETIC-SECRET""#,
        ] {
            let error = parse_response(response).unwrap_err();
            let stored = format!("{error:#} {error:?}");
            assert!(!stored.contains("SYNTHETIC-SECRET"), "{stored}");
        }
    }

    #[test]
    fn test_request_serialization() {
        let request = Request::Generate {
            prompt: "test prompt".to_string(),
            max_tokens: 512,
            context_size: 2048,
            model_path: "/path/to/model.gguf".to_string(),
            sampling: models::SamplingParams {
                temperature: 1.0,
                top_k: 64,
                top_p: 0.95,
                presence_penalty: 0.3,
                frequency_penalty: 0.0,
                repeat_penalty: 1.05,
                penalty_last_n: 256,
                stop_tokens: vec!["<end_of_turn>".to_string()],
            },
        };

        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"type\":\"generate\""));
        assert!(json.contains("\"prompt\":\"test prompt\""));
        assert!(json.contains("\"max_tokens\":512"));
        assert!(json.contains("\"temperature\":1.0"));
        assert!(json.contains("\"presence_penalty\":0.3"));
        assert!(json.contains("\"frequency_penalty\":0.0"));
        assert!(json.contains("\"repeat_penalty\":1.05"));
        assert!(json.contains("\"penalty_last_n\":256"));
        assert!(json.contains("\"stop_tokens\":[\"<end_of_turn>\"]"));
    }

    #[test]
    fn test_response_deserialization() {
        let json = r#"{"type":"response","text":"generated text","error":null}"#;
        let response: Response = serde_json::from_str(json).unwrap();

        match response {
            Response::Response { text, error } => {
                assert_eq!(text, "generated text");
                assert!(error.is_none());
            }
            _ => panic!("Wrong response type"),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_a_waiting_request_leaves_the_running_request_alone() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("fake-helper");
        std::fs::write(
            &helper,
            "#!/bin/sh\nwhile read -r line; do\n  case \"$line\" in\n    *slow*) sleep 4; echo '{\"type\":\"response\",\"text\":\"first\",\"error\":null}' ;;\n    *) echo '{\"type\":\"response\",\"text\":\"second\",\"error\":null}' ;;\n  esac\ndone\n",
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let manager = Arc::new(SidecarManager::with_helper(
            helper,
            Duration::from_secs(300),
        ));
        let model = directory.path().join("model");

        let running = tokio::spawn({
            let manager = manager.clone();
            let model = model.clone();
            async move {
                manager
                    .send_request(&model, "slow", Duration::from_secs(20), None)
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        let token = CancellationToken::new();
        let waiting = tokio::spawn({
            let manager = manager.clone();
            let model = model.clone();
            let token = token.clone();
            async move {
                manager
                    .send_request(&model, "fast", Duration::from_secs(20), Some(&token))
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        token.cancel();

        let cancelled = waiting.await.unwrap();
        let response = running.await.unwrap();
        manager.shutdown().await;

        assert!(cancelled.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(
            response.unwrap(),
            "{\"type\":\"response\",\"text\":\"first\",\"error\":null}"
        );
    }

    #[test]
    fn test_error_response_deserialization() {
        let json = r#"{"type":"error","message":"something went wrong"}"#;
        let response: Response = serde_json::from_str(json).unwrap();

        match response {
            Response::Error { message } => {
                assert_eq!(message, "something went wrong");
            }
            _ => panic!("Wrong response type"),
        }
    }
}
