// audio/transcription/engine.rs
//
// TranscriptionEngine enum and model initialization/validation logic.

use super::provider::TranscriptionProvider;
use log::{info, warn};
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime};

// ============================================================================
// TRANSCRIPTION ENGINE ENUM
// ============================================================================

// Transcription engine abstraction to support multiple providers
pub enum TranscriptionEngine {
    Whisper(Arc<crate::whisper_engine::WhisperEngine>),  // Direct access (backward compat)
    Parakeet(Arc<crate::parakeet_engine::ParakeetEngine>), // Direct access (backward compat)
    Provider(Arc<dyn TranscriptionProvider>),  // Trait-based (preferred for new code)
}

impl TranscriptionEngine {
    /// Check if the engine has a model loaded
    pub async fn is_model_loaded(&self) -> bool {
        match self {
            Self::Whisper(engine) => engine.is_model_loaded().await,
            Self::Parakeet(engine) => engine.is_model_loaded().await,
            Self::Provider(provider) => provider.is_model_loaded().await,
        }
    }

    /// Get the current model name
    pub async fn get_current_model(&self) -> Option<String> {
        match self {
            Self::Whisper(engine) => engine.get_current_model().await,
            Self::Parakeet(engine) => engine.get_current_model().await,
            Self::Provider(provider) => provider.get_current_model().await,
        }
    }

    /// Get the provider name for logging
    pub fn provider_name(&self) -> &str {
        match self {
            Self::Whisper(_) => "Whisper (direct)",
            Self::Parakeet(_) => "Parakeet (direct)",
            Self::Provider(provider) => provider.provider_name(),
        }
    }
}

// ============================================================================
// MODEL VALIDATION AND INITIALIZATION
// ============================================================================

/// Load the saved transcript configuration without substituting an engine.
///
/// A settings read failure must reach the user: silently switching to Parakeet
/// makes the app use a model the user did not choose and hides the real error.
async fn get_transcript_config_or_error<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<crate::api::api::TranscriptConfig, String> {
    let result = crate::api::api::api_get_transcript_config(
        app.clone(),
        app.clone().state(),
        None,
    )
    .await;
    let config = require_transcript_config(result)?;
    info!(
        "📝 Transcript config - provider: {}, model: {}",
        config.provider, config.model
    );
    Ok(config)
}

fn require_transcript_config(
    result: Result<Option<crate::api::api::TranscriptConfig>, String>,
) -> Result<crate::api::api::TranscriptConfig, String> {
    match result {
        Ok(Some(config)) => Ok(config),
        Ok(None) => Err(
            "No transcription model is configured. Select a model in Settings.".to_string(),
        ),
        Err(e) => {
            warn!("⚠️ Failed to get transcript config: {}", e);
            Err(format!(
                "Could not load transcription settings: {}. Select a transcription model in Settings and try again.",
                e
            ))
        }
    }
}

pub async fn validate_transcription_model_ready<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let config = get_transcript_config_or_error(app).await?;
    match config.provider.as_str() {
        "localWhisper" => {
            crate::whisper_engine::commands::whisper_init()
                .await
                .map_err(|e| format!("Failed to initialize speech recognition: {e}"))?;
            let model_name = crate::whisper_engine::commands::whisper_validate_model_ready_with_config(app).await?;
            info!("Whisper model validation successful: {model_name} is ready");
            Ok(())
        }
        "parakeet" => {
            crate::parakeet_engine::commands::parakeet_init()
                .await
                .map_err(|e| format!("Failed to initialize Parakeet speech recognition: {e}"))?;
            let model_name = crate::parakeet_engine::commands::parakeet_validate_model_ready_with_config(app).await?;
            info!("Parakeet model validation successful: {model_name} is ready");
            Ok(())
        }
        "nemotron" => crate::nemotron::validate_install(app, &config.model),
        "cohere" => crate::cohere::validate_install(app, &config.model),
        "funasr" => {
            crate::funasr_engine::normalize_language(
                crate::get_language_preference_internal().as_deref(),
            )?;
            let model_name = crate::funasr_engine::commands::validate_model_ready_with_config(app).await?;
            info!("FUN-ASR model validation successful: {model_name} is ready");
            Ok(())
        }
        other => Err(format!(
            "Provider '{other}' is not supported for local transcription. Please select 'localWhisper', 'parakeet', 'funasr', 'nemotron' or 'cohere'."
        )),
    }
}

pub async fn get_or_init_transcription_engine<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<TranscriptionEngine, String> {
    let config = get_transcript_config_or_error(app).await?;
    match config.provider.as_str() {
        "parakeet" => {
            let engine = crate::parakeet_engine::commands::PARAKEET_ENGINE
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| "Parakeet engine not initialized. This should not happen after validation.".to_string())?;
            if engine.is_model_loaded().await {
                Ok(TranscriptionEngine::Parakeet(engine))
            } else {
                Err("Parakeet engine initialized but no model loaded. This should not happen after validation.".to_string())
            }
        }
        "nemotron" => Ok(TranscriptionEngine::Provider(Arc::new(
            crate::nemotron::configured_provider(app, Some(&config.model)).await?,
        ))),
        "cohere" => Ok(TranscriptionEngine::Provider(Arc::new(
            crate::cohere::configured_provider(app, Some(&config.model)).await?,
        ))),
        "funasr" => {
            let engine = crate::funasr_engine::commands::FUNASR_ENGINE
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| "FUN-ASR engine not initialized. This should not happen after validation.".to_string())?;
            if engine.is_model_loaded().await {
                Ok(TranscriptionEngine::Provider(Arc::new(
                    super::funasr_provider::FunAsrProvider::new(engine),
                )))
            } else {
                Err("FUN-ASR engine initialized but no model loaded. This should not happen after validation.".to_string())
            }
        }
        "localWhisper" => Ok(TranscriptionEngine::Whisper(get_or_init_whisper(app).await?)),
        other => Err(format!(
            "Provider '{other}' is not supported for local transcription. Please select 'localWhisper', 'parakeet', 'funasr', 'nemotron' or 'cohere'."
        )),
    }
}

pub async fn get_or_init_whisper<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<Arc<crate::whisper_engine::WhisperEngine>, String> {
    let saved_config = crate::api::api::api_get_transcript_config(app.clone(), app.clone().state(), None)
        .await
        .ok()
        .flatten();

    let existing = crate::whisper_engine::commands::WHISPER_ENGINE.lock().unwrap().clone();
    if let Some(engine) = existing {
        if engine.is_model_loaded().await {
            let current = engine.get_current_model().await.unwrap_or_else(|| "unknown".to_string());
            let expected = saved_config
                .as_ref()
                .filter(|c| c.provider == "localWhisper" && !c.model.is_empty())
                .map(|c| c.model.as_str());
            match expected {
                Some(exp) if exp != current => {
                    info!("Loaded model '{current}' doesn't match saved config '{exp}', reloading...");
                    engine.unload_model().await;
                }
                _ => {
                    info!("Reusing loaded Whisper model '{current}'");
                    return Ok(engine);
                }
            }
        }
    }

    crate::whisper_engine::commands::whisper_init()
        .await
        .map_err(|e| format!("Failed to initialize Whisper engine: {e}"))?;
    let engine = crate::whisper_engine::commands::WHISPER_ENGINE
        .lock()
        .unwrap()
        .clone()
        .ok_or("Failed to get initialized engine")?;

    let model_to_load = match saved_config {
        Some(c) if c.provider == "localWhisper" => c.model,
        Some(c) => {
            return Err(format!(
                "Cannot initialize Whisper engine: Config uses '{}' provider. This is a bug in the transcription task initialization.",
                c.provider
            ));
        }
        None => "small".to_string(),
    };

    let models = engine
        .discover_models()
        .await
        .map_err(|e| format!("Failed to discover models: {e}"))?;

    match models.iter().find(|m| m.name == model_to_load) {
        Some(model) => match model.status {
            crate::whisper_engine::ModelStatus::Available => {
                engine
                    .load_model(&model_to_load)
                    .await
                    .map_err(|e| format!("Failed to load model '{model_to_load}': {e}"))?;
            }
            crate::whisper_engine::ModelStatus::Missing => {
                return Err(format!(
                    "Model '{model_to_load}' is not downloaded. Please download it first from the settings."
                ));
            }
            crate::whisper_engine::ModelStatus::Downloading { progress } => {
                return Err(format!(
                    "Model '{model_to_load}' is currently downloading ({progress}%). Please wait for it to complete."
                ));
            }
            crate::whisper_engine::ModelStatus::Error(ref err) => {
                return Err(format!(
                    "Model '{model_to_load}' has an error: {err}. Please check the model or try downloading it again."
                ));
            }
            crate::whisper_engine::ModelStatus::Corrupted { .. } => {
                return Err(format!(
                    "Model '{model_to_load}' is corrupted. Please delete it and download again from the settings."
                ));
            }
        },
        None => {
            let fallback = models
                .iter()
                .find(|m| matches!(m.status, crate::whisper_engine::ModelStatus::Available))
                .ok_or_else(|| format!(
                    "Model '{model_to_load}' is not supported and no other models are available. Please download a model from the settings."
                ))?;
            warn!("Model '{model_to_load}' not found, falling back to '{}'", fallback.name);
            engine
                .load_model(&fallback.name)
                .await
                .map_err(|e| format!("Failed to load fallback model '{}': {e}", fallback.name))?;
        }
    }

    Ok(engine)
}

#[cfg(test)]
mod tests {
    use super::require_transcript_config;
    use crate::api::api::TranscriptConfig;

    fn config(provider: &str) -> TranscriptConfig {
        TranscriptConfig {
            provider: provider.to_string(),
            model: format!("{}-model", provider),
            api_key: None,
        }
    }

    #[test]
    fn config_errors_are_surfaced_instead_of_defaulting_to_parakeet() {
        let error = require_transcript_config(Err("database is locked".to_string()))
            .expect_err("config errors must not be hidden");
        assert!(error.contains("database is locked"));
        assert!(!error.to_lowercase().contains("parakeet"));
    }

    #[test]
    fn missing_config_asks_the_user_to_select_a_model() {
        let error =
            require_transcript_config(Ok(None)).expect_err("missing config is not a model choice");
        assert!(error.contains("No transcription model is configured"));
    }

    #[test]
    fn the_saved_provider_is_preserved() {
        let config = require_transcript_config(Ok(Some(config("funasr")))).unwrap();
        assert_eq!(config.provider, "funasr");
        assert_eq!(config.model, "funasr-model");
    }
}
