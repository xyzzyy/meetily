use log::info;
use tauri::{AppHandle, Emitter, Manager};

use super::manager::DatabaseManager;
use super::speaker_store::SpeakerFeatureStore;
use crate::state::AppState;

fn startup_message(context: &str, error: &(dyn std::error::Error + 'static)) -> String {
    // Protocol errors already contain recovery instructions. SQLx's default
    // prefix would incorrectly suggest that the data is invalid.
    if let Some(sqlx::Error::Protocol(message)) = error.downcast_ref::<sqlx::Error>() {
        return message.clone();
    }
    format!("{context}: {error}")
}

/// Initialize database on app startup
/// Handles first launch detection and conditional initialization
pub async fn initialize_database_on_startup(app: &AppHandle) -> Result<(), String> {
    // Check if this is the first launch (no database exists yet)
    let is_first_launch = DatabaseManager::is_first_launch(app)
        .await
        .map_err(|e| format!("Failed to check first launch status: {}", e))?;

    if is_first_launch {
        info!("First launch detected - will notify window when ready");

        // Delay event emission to ensure window is ready and React listeners are registered
        let app_handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            app_handle
                .emit("first-launch-detected", ())
                .expect("Failed to emit first-launch-detected event");
            info!("Emitted first-launch-detected after delay");
        });
    } else {
        // Normal flow - initialize database immediately
        let db_manager = DatabaseManager::new_from_app_handle(app)
            .await
            .map_err(|e| startup_message("Could not open the meeting database", &e))?;

        let speaker_store = SpeakerFeatureStore::new_from_app_handle(app)
            .await
            .map_err(|e| startup_message("Could not open the speaker database", e.as_ref()))?;
        crate::diarization::finalize::reconcile_interrupted_runs(
            db_manager.pool(),
            speaker_store.pool(),
        )
        .await
        .map_err(|e| format!("Failed to reconcile interrupted speaker refinement: {e}"))?;
        app.manage(AppState {
            db_manager,
            speaker_store,
        });
        crate::audio::trim::report_unfinished(app);
        info!("Database initialized successfully");
    }

    Ok(())
}
