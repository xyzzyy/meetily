use anyhow::Result;
use log::{info, warn};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};
use tauri_plugin_store::StoreExt;

use crate::database::repositories::setting::SettingsRepository;
use crate::state::AppState;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct OnboardingStatus {
    pub version: String,
    pub completed: bool,
    pub current_step: u8,
    pub model_status: ModelStatus,
    pub last_updated: String,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct ModelStatus {
    pub parakeet: String, // "downloaded" | "not_downloaded" | "downloading"
    pub summary: String,  // Generic field for summary model (Qwen 3.5 or legacy Gemma variants)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_summary_model: Option<String>,
}

impl Default for OnboardingStatus {
    fn default() -> Self {
        Self {
            version: "1.0".to_string(),
            completed: false,
            current_step: 1,
            model_status: ModelStatus {
                parakeet: "not_downloaded".to_string(),
                summary: "not_downloaded".to_string(), // Changed from gemma
                selected_summary_model: None,
            },
            last_updated: chrono::Utc::now().to_rfc3339(),
        }
    }
}

const STORE: &str = "onboarding-status.json";

pub async fn load_onboarding_status<R: Runtime>(app: &AppHandle<R>) -> Result<OnboardingStatus> {
    Ok(read_status(app)
        .inspect_err(|e| warn!("Failed to read onboarding store: {e}, using defaults"))
        .unwrap_or_default()
        .unwrap_or_default())
}

fn read_status<R: Runtime>(app: &AppHandle<R>) -> Result<Option<OnboardingStatus>, String> {
    let store = app
        .store(STORE)
        .map_err(|e| format!("Failed to access store: {e}"))?;
    // Distinguish a missing key from a saved but unreadable status.
    Ok(store.get("status").map(|value| {
        serde_json::from_value(value)
            .inspect_err(|e| warn!("Failed to deserialize onboarding status: {e}, using defaults"))
            .unwrap_or_default()
    }))
}

pub async fn save_onboarding_status<R: Runtime>(
    app: &AppHandle<R>,
    status: &OnboardingStatus,
) -> Result<()> {
    let store = app
        .store(STORE)
        .map_err(|e| anyhow::anyhow!("Failed to access onboarding store: {e}"))?;
    let mut value = serde_json::to_value(status)
        .map_err(|e| anyhow::anyhow!("Failed to serialize onboarding status: {e}"))?;
    value["last_updated"] = chrono::Utc::now().to_rfc3339().into();
    store.set("status", value);
    store
        .save()
        .map_err(|e| anyhow::anyhow!("Failed to save onboarding store to disk: {e}"))
}

pub async fn reset_onboarding_status<R: Runtime>(app: &AppHandle<R>) -> Result<()> {
    let store = app
        .store(STORE)
        .map_err(|e| anyhow::anyhow!("Failed to access onboarding store: {e}"))?;
    store.delete("status");
    store
        .save()
        .map_err(|e| anyhow::anyhow!("Failed to save onboarding store after reset: {e}"))
}

#[tauri::command]
pub async fn get_onboarding_status<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Option<OnboardingStatus>, String> {
    read_status(&app)
}

#[tauri::command]
pub async fn save_onboarding_status_cmd<R: Runtime>(
    app: AppHandle<R>,
    status: OnboardingStatus,
) -> Result<(), String> {
    save_onboarding_status(&app, &status)
        .await
        .map_err(|e| format!("Failed to save onboarding status: {}", e))
}

#[tauri::command]
pub async fn reset_onboarding_status_cmd<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    reset_onboarding_status(&app)
        .await
        .map_err(|e| format!("Failed to reset onboarding status: {}", e))
}

#[tauri::command]
pub async fn complete_onboarding<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    model: String,
) -> Result<(), String> {
    info!("Completing onboarding with builtin-ai model: {}", model);

    // Persist both model settings before marking onboarding complete.
    let pool = state.db_manager.pool();
    SettingsRepository::save_model_config(pool, "builtin-ai", &model, "large-v3", None)
        .await
        .map_err(|e| format!("Failed to save builtin-ai model config: {e}"))?;
    SettingsRepository::save_transcript_config(
        pool,
        "parakeet",
        crate::config::DEFAULT_PARAKEET_MODEL,
    )
    .await
    .map_err(|e| format!("Failed to save transcription model config: {e}"))?;

    let mut status = load_onboarding_status(&app)
        .await
        .map_err(|e| format!("Failed to load onboarding status: {}", e))?;

    status.completed = true;
    status.current_step = 4; // Max step (4 on macOS with permissions, 3 on other platforms)
    status.model_status.parakeet = "downloaded".to_string();
    status.model_status.summary = "downloaded".to_string();
    status.model_status.selected_summary_model = Some(model.clone());

    save_onboarding_status(&app, &status)
        .await
        .map_err(|e| format!("Failed to save completed onboarding status: {}", e))?;

    info!("Onboarding completed successfully with model: {}", model);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboarding_status_deserializes_without_selected_summary_model() {
        let status: OnboardingStatus = serde_json::from_str(
            r#"{
                "version": "1.0",
                "completed": true,
                "current_step": 4,
                "model_status": {
                    "parakeet": "downloaded",
                    "summary": "downloaded"
                },
                "last_updated": "2026-05-30T00:00:00Z"
            }"#,
        )
        .expect("old onboarding status should remain compatible");

        assert_eq!(status.model_status.selected_summary_model, None);
    }
}
