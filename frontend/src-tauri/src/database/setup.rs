use log::info;
use tauri::{AppHandle, Manager};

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

/// Open the speaker store next to an opened core database, finish work that an
/// earlier run left behind, and make both available to commands.
pub(super) async fn manage_databases(
    app: &AppHandle,
    db_manager: DatabaseManager,
) -> Result<(), String> {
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
    Ok(())
}

/// Open the databases at startup. On first launch there is none yet; onboarding
/// calls `check_first_launch` and then imports or creates one.
pub async fn initialize_database_on_startup(app: &AppHandle) -> Result<(), String> {
    let is_first_launch = DatabaseManager::is_first_launch(app)
        .await
        .map_err(|e| format!("Failed to check first launch status: {}", e))?;

    if is_first_launch {
        info!("First launch detected; onboarding will set up the database");
        return Ok(());
    }

    let db_manager = DatabaseManager::new_from_app_handle(app)
        .await
        .map_err(|e| startup_message("Could not open the meeting database", &e))?;
    manage_databases(app, db_manager).await?;
    info!("Database initialized successfully");
    Ok(())
}
