use log::{error, info};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use super::manager::DatabaseManager;
use super::repositories::setting::SettingsRepository;
use super::speaker_store::SpeakerFeatureStore;
use crate::state::AppState;
use crate::summary::summary_engine::commands::get_recommended_summary_model_for_current_system;

#[derive(Serialize)]
pub struct DatabaseCheckResult {
    pub exists: bool,
    pub size: u64,
}

/// Check if this is the first launch (no database exists yet)
#[tauri::command]
pub async fn check_first_launch(app: AppHandle) -> Result<bool, String> {
    DatabaseManager::is_first_launch(&app)
        .await
        .map_err(|e| format!("Failed to check first launch: {}", e))
}

/// Check for legacy database in the default app data directory
#[tauri::command]
pub async fn check_default_legacy_database(app: AppHandle) -> Result<Option<String>, String> {
    let app_data_dir = crate::storage_safety::branch_app_data_dir(&app)?;

    let legacy_db = app_data_dir.join("meeting_minutes.db");
    Ok(legacy_db
        .is_file()
        .then(|| legacy_db.to_string_lossy().into_owned()))
}

/// Check if the Homebrew database exists and return its size
/// This is specifically for detecting old Python backend installations
#[tauri::command]
pub async fn check_homebrew_database(path: String) -> Result<Option<DatabaseCheckResult>, String> {
    Ok(std::fs::metadata(path)
        .ok()
        .filter(|file| file.is_file() && file.len() > 0)
        .map(|file| DatabaseCheckResult {
            exists: true,
            size: file.len(),
        }))
}

async fn install_state(
    app: &AppHandle,
    db_manager: DatabaseManager,
    context: &str,
) -> Result<(), String> {
    let speaker_store = SpeakerFeatureStore::new_from_app_handle(app)
        .await
        .map_err(|e| format!("Failed to initialize speaker feature store: {e}"))?;
    crate::diarization::finalize::reconcile_interrupted_runs(
        db_manager.pool(),
        speaker_store.pool(),
    )
    .await
    .map_err(|e| format!("{context}: {e}"))?;
    app.manage(AppState {
        db_manager,
        speaker_store,
    });
    Ok(())
}

/// Import legacy database and initialize the database manager
#[tauri::command]
pub async fn import_and_initialize_database(
    app: AppHandle,
    legacy_db_path: String,
) -> Result<(), String> {
    let db_manager = DatabaseManager::import_legacy_database(&app, &legacy_db_path)
        .await
        .map_err(|e| format!("Failed to import database: {e}"))?;
    install_state(&app, db_manager, "Could not recover imported speaker data").await?;
    app.emit("database-initialized", ())
        .map_err(|e| format!("Failed to emit database-initialized event: {e}"))
}

/// Initialize a fresh database (for users who don't want to import)
#[tauri::command]
pub async fn initialize_fresh_database(app: AppHandle) -> Result<(), String> {
    let db_manager = DatabaseManager::new_from_app_handle(&app)
        .await
        .map_err(|e| format!("Failed to initialize database: {e}"))?;
    install_state(
        &app,
        db_manager.clone(),
        "Could not recover speaker data during initialization",
    )
    .await?;
    let pool = db_manager.pool();

    let model = get_recommended_summary_model_for_current_system().unwrap_or("qwen3.5:2b");
    if let Err(e) =
        SettingsRepository::save_model_config(pool, "builtin-ai", model, "large-v3", None).await
    {
        error!("Failed to set default summary model config: {e}");
    }

    if let Err(e) = SettingsRepository::save_transcript_config(
        pool,
        "parakeet",
        crate::config::DEFAULT_PARAKEET_MODEL,
    )
    .await
    {
        error!("Failed to set default transcription model config: {e}");
    }

    info!("Fresh database initialized successfully with default models");

    // Emit event to notify frontend that database is ready
    app.emit("database-initialized", ())
        .map_err(|e| format!("Failed to emit database-initialized event: {}", e))?;

    Ok(())
}

/// Get the database directory path
#[tauri::command]
pub async fn get_database_directory(app: AppHandle) -> Result<String, String> {
    let app_data_dir = crate::storage_safety::branch_app_data_dir(&app)?;

    Ok(app_data_dir.to_string_lossy().to_string())
}

/// Open the database folder in the system file explorer
#[tauri::command]
pub async fn open_database_folder(app: AppHandle) -> Result<(), String> {
    let app_data_dir = crate::storage_safety::branch_app_data_dir(&app)?;
    crate::utils::open_folder_in_file_manager(&app_data_dir, true)?;
    info!("Opened database folder: {}", app_data_dir.display());
    Ok(())
}
