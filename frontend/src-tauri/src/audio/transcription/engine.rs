// TranscriptionEngine enum and model initialization/validation logic.

use super::provider::TranscriptionProvider;
use log::{info, warn};
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime};

// Transcription engine abstraction to support multiple providers
pub enum TranscriptionEngine {
    Whisper(Arc<crate::whisper_engine::WhisperEngine>),
    Parakeet(Arc<crate::parakeet_engine::ParakeetEngine>),
    Provider(Arc<dyn TranscriptionProvider>),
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
}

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

/// Validate that the selected transcription model is ready before starting recording
pub async fn validate_transcription_model_ready<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    // Use the configured provider; do not fall back to a different engine.
    let config = get_transcript_config_or_error(app).await?;

    // Validate based on provider
    match config.provider.as_str() {
        "localWhisper" => {
            info!("🔍 Validating Whisper model...");
            crate::whisper_engine::commands::whisper_init()
                .await
                .map_err(|e| format!("Failed to initialize speech recognition: {e}"))?;
            crate::whisper_engine::commands::whisper_validate_model_ready_with_config(app)
                .await
                .map(|_| ())
        }
        "parakeet" => {
            info!("🔍 Validating Parakeet model...");
            crate::parakeet_engine::commands::parakeet_init()
                .await
                .map_err(|e| format!("Failed to initialize Parakeet speech recognition: {e}"))?;
            crate::parakeet_engine::commands::parakeet_validate_model_ready_with_config(app)
                .await
                .map(|_| ())
        }
        "nemotron" => {
            crate::nemotron::validate_install(app, &config.model)
        }
        "cohere" => {
            crate::cohere::validate_install(app, &config.model)
        }
        "funasr" => {
            // Every chunk would fail with an unsupported language, so refuse
            // to start rather than record without a transcript.
            crate::funasr_engine::normalize_language(
                crate::get_language_preference_internal().as_deref(),
            )?;
            info!("🔍 Validating FUN-ASR model...");
            crate::funasr_engine::commands::validate_model_ready_with_config(app)
                .await
                .map(|_| ())
        }
        other => {
            warn!("❌ Unsupported transcription provider for local recording: {}", other);
            Err(format!(
                "Provider '{}' is not supported for local transcription. Please select 'localWhisper', 'parakeet', 'funasr', 'nemotron' or 'cohere'.",
                other
            ))
        }
    }
}

/// Get or initialize the appropriate transcription engine based on provider configuration
pub async fn get_or_init_transcription_engine<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<TranscriptionEngine, String> {
    // Use the configured provider; do not fall back to a different engine.
    let config = get_transcript_config_or_error(app).await?;

    // Initialize the appropriate engine based on provider
    match config.provider.as_str() {
        "parakeet" => {
            info!("🦜 Initializing Parakeet transcription engine");

            let engine = {
                let guard = crate::parakeet_engine::commands::PARAKEET_ENGINE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.as_ref().cloned()
            };
            match engine {
                Some(engine) if engine.is_model_loaded().await => {
                    Ok(TranscriptionEngine::Parakeet(engine))
                }
                Some(_) => Err("Parakeet engine initialized but no model loaded. This should not happen after validation.".to_string()),
                None => Err("Parakeet engine not initialized. This should not happen after validation.".to_string()),
            }
        }
        "nemotron" => {
            Ok(TranscriptionEngine::Provider(Arc::new(
                crate::nemotron::configured_provider(app, Some(&config.model)).await?,
            )))
        }
        "cohere" => {
            Ok(TranscriptionEngine::Provider(Arc::new(
                crate::cohere::configured_provider(app, Some(&config.model)).await?,
            )))
        }
        "funasr" => {
            info!("Initializing FUN-ASR transcription engine");
            let engine = {
                let guard = crate::funasr_engine::commands::FUNASR_ENGINE.lock().unwrap();
                guard.as_ref().cloned()
            };
            match engine {
                Some(engine) if engine.is_model_loaded().await => Ok(TranscriptionEngine::Provider(
                    Arc::new(super::funasr_provider::FunAsrProvider::new(engine)),
                )),
                Some(_) => Err("FUN-ASR engine initialized but no model loaded. This should not happen after validation.".to_string()),
                None => Err("FUN-ASR engine not initialized. This should not happen after validation.".to_string()),
            }
        }
        "localWhisper" => {
            info!("🎤 Initializing Whisper transcription engine");
            // Validation has loaded the configured model.
            let engine = {
                let guard = crate::whisper_engine::commands::WHISPER_ENGINE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.as_ref().cloned()
            };
            match engine {
                Some(engine) if engine.is_model_loaded().await => {
                    Ok(TranscriptionEngine::Whisper(engine))
                }
                Some(_) => Err("Whisper engine initialized but no model loaded. This should not happen after validation.".to_string()),
                None => Err("Whisper engine not initialized. This should not happen after validation.".to_string()),
            }
        }
        other => {
            warn!("❌ Unsupported transcription provider for local recording: {}", other);
            Err(format!(
                "Provider '{}' is not supported for local transcription. Please select 'localWhisper', 'parakeet', 'funasr', 'nemotron' or 'cohere'.",
                other
            ))
        }
    }
}

/// Load the requested Whisper model for a batch job (import or retranscription).
/// Keeps the current model when it is already the requested one.
pub(crate) async fn batch_whisper_engine(
    model: &str,
) -> anyhow::Result<Arc<crate::whisper_engine::WhisperEngine>> {
    let engine = {
        let guard = crate::whisper_engine::commands::WHISPER_ENGINE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.as_ref().cloned()
    }
    .ok_or_else(|| anyhow::anyhow!("Whisper engine not initialized"))?;
    let current = engine.get_current_model().await;
    if current.as_deref() != Some(model) {
        info!("Loading Whisper model '{model}' (current: {current:?})");
        // Discovery fills the model list that load_model reads.
        if let Err(e) = engine.discover_models().await {
            warn!("Whisper model discovery failed (continuing): {e}");
        }
        engine
            .load_model(model)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to load Whisper model '{model}': {e}"))?;
    }
    Ok(engine)
}

/// The Parakeet counterpart of [`batch_whisper_engine`].
pub(crate) async fn batch_parakeet_engine(
    model: &str,
) -> anyhow::Result<Arc<crate::parakeet_engine::ParakeetEngine>> {
    let engine = {
        let guard = crate::parakeet_engine::commands::PARAKEET_ENGINE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.as_ref().cloned()
    }
    .ok_or_else(|| anyhow::anyhow!("Parakeet engine not initialized"))?;
    let current = engine.get_current_model().await;
    if current.as_deref() != Some(model) {
        info!("Loading Parakeet model '{model}' (current: {current:?})");
        // Discovery fills the model list that load_model reads.
        if let Err(e) = engine.discover_models().await {
            warn!("Parakeet model discovery failed (continuing): {e}");
        }
        engine
            .load_model(model)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to load Parakeet model '{model}': {e}"))?;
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
