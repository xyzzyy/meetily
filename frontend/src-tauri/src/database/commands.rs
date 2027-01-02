use log::{error, info};
use serde::Serialize;
use std::path::PathBuf;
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
pub async fn select_legacy_database_path(app: AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;

    info!("Opening dialog to select legacy database location");

    let file_path = app
        .dialog()
        .file()
        .add_filter("Database Files", &["db"])
        .blocking_pick_file();

    if let Some(path) = file_path {
        let path_str = path.to_string();
        info!("User selected path: {}", path_str);
        Ok(Some(path_str))
    } else {
        info!("User cancelled file selection");
        Ok(None)
    }
}

/// Detect legacy database from a selected path (root repo, backend folder, or db file)
#[tauri::command]
pub async fn detect_legacy_database(selected_path: String) -> Result<Option<String>, String> {
    let path = PathBuf::from(&selected_path);

    info!("Detecting legacy database from path: {}", selected_path);

    // Case 1: User selected the .db file directly
    if path.is_file() {
        if let Some(extension) = path.extension() {
            if extension == "db" {
                info!("Direct .db file selected: {}", selected_path);
                return Ok(Some(selected_path));
            }
        }
    }

    // Case 2: User selected directory containing meeting_minutes.db
    if path.is_dir() {
        let direct_db = path.join("meeting_minutes.db");
        if direct_db.exists() && direct_db.is_file() {
            let db_path = direct_db.to_string_lossy().to_string();
            info!("Found database in selected directory: {}", db_path);
            return Ok(Some(db_path));
        }

        // Case 3: User selected root repo (check backend subdirectory)
        let backend_db = path.join("backend").join("meeting_minutes.db");
        if backend_db.exists() && backend_db.is_file() {
            let db_path = backend_db.to_string_lossy().to_string();
            info!("Found database in backend subdirectory: {}", db_path);
            return Ok(Some(db_path));
        }
    }

    info!("No legacy database found at path: {}", selected_path);
    Ok(None)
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

/// Protocol errors already contain the message for the user. SQLx's default
/// prefix would incorrectly suggest that the data is invalid.
fn user_message(context: &str, error: sqlx::Error) -> String {
    match error {
        sqlx::Error::Protocol(message) => message,
        error => format!("{context}: {error}"),
    }
}

static DATABASE_INITIALIZATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const DATABASE_ALREADY_INITIALIZED: &str = "The database is already initialized.";

fn database_state_installed<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    app.try_state::<AppState>().is_some()
}

fn ensure_database_not_installed<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<(), String> {
    if database_state_installed(app) {
        return Err(DATABASE_ALREADY_INITIALIZED.to_string());
    }
    Ok(())
}

async fn install_state(
    app: &AppHandle,
    db_manager: &DatabaseManager,
    context: &str,
) -> Result<(), String> {
    let speaker_store = SpeakerFeatureStore::new_from_app_handle(app)
        .await
        .map_err(|e| format!("Failed to initialize speaker feature store: {e}"))?;
    if let Err(error) = crate::diarization::finalize::reconcile_interrupted_runs(
        db_manager.pool(),
        speaker_store.pool(),
    )
    .await
    .map_err(|e| format!("{context}: {e}"))
    {
        speaker_store.pool().close().await;
        return Err(error);
    }
    let speaker_pool = speaker_store.pool().clone();
    if !app.manage(AppState {
        db_manager: db_manager.clone(),
        speaker_store,
    }) {
        speaker_pool.close().await;
        return Err(DATABASE_ALREADY_INITIALIZED.to_string());
    }
    Ok(())
}

/// Import legacy database and initialize the database manager
#[tauri::command]
pub async fn import_and_initialize_database(
    app: AppHandle,
    legacy_db_path: String,
) -> Result<(), String> {
    let _guard = DATABASE_INITIALIZATION.lock().await;
    ensure_database_not_installed(&app)?;
    let staged = DatabaseManager::stage_legacy_import(&app, &legacy_db_path)
        .await
        .map_err(|e| user_message("Failed to import database", e))?;
    let existing_speaker = super::manager::StagedImport::existing_speaker_store_any(staged.app_dir())
        .map_err(|e| user_message("Failed to import database", e))?;

    let (db_manager, speaker_store) = if staged.speaker_created() || !existing_speaker {
        let staged_speaker_store = SpeakerFeatureStore::new(staged.staged_speaker_path())
            .await
            .map_err(|e| format!("Failed to initialize speaker feature store: {e}"))?;
        if let Err(error) = crate::diarization::finalize::reconcile_interrupted_runs(
            staged.db_manager().pool(),
            staged_speaker_store.pool(),
        )
        .await
        {
            staged_speaker_store.pool().close().await;
            staged.db_manager().pool().close().await;
            return Err(format!("Could not recover imported speaker data: {error}"));
        }
        staged
            .commit_with_speaker(staged_speaker_store)
            .await
            .map_err(|e| user_message("Failed to import database", e))?
    } else {
        if !staged.app_dir().join("speaker_recognition.sqlite").exists() {
            staged.db_manager().pool().close().await;
            return Err(
                "A speaker database WAL or journal already exists without speaker_recognition.sqlite. Refusing to create a new speaker database next to it."
                    .to_string(),
            );
        }
        let speaker_store = SpeakerFeatureStore::new_from_app_handle(&app)
            .await
            .map_err(|e| format!("Failed to initialize speaker feature store: {e}"))?;
        if let Err(error) = crate::diarization::finalize::reconcile_interrupted_runs(
            staged.db_manager().pool(),
            speaker_store.pool(),
        )
        .await
        {
            speaker_store.pool().close().await;
            staged.db_manager().pool().close().await;
            return Err(format!("Could not recover imported speaker data: {error}"));
        }
        let db_manager = match staged.commit().await {
            Ok(manager) => manager,
            Err(error) => {
                speaker_store.pool().close().await;
                return Err(user_message("Failed to import database", error));
            }
        };
        (db_manager, speaker_store)
    };

    let db_pool = db_manager.pool().clone();
    let speaker_pool = speaker_store.pool().clone();
    if !app.manage(AppState {
        db_manager,
        speaker_store,
    }) {
        speaker_pool.close().await;
        db_pool.close().await;
        return Err(DATABASE_ALREADY_INITIALIZED.to_string());
    }
    app.emit("database-initialized", ())
        .map_err(|e| format!("Failed to emit database-initialized event: {e}"))
}

async fn open_fresh_database_in<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    dir: &std::path::Path,
) -> Result<(DatabaseManager, tokio::sync::MutexGuard<'static, ()>), String> {
    let guard = DATABASE_INITIALIZATION.lock().await;
    ensure_database_not_installed(app)?;
    let database = dir.join("meeting_minutes.sqlite");
    let legacy = dir.join("meeting_minutes.db");
    let db_manager = DatabaseManager::open(&database, &legacy.to_string_lossy())
        .await
        .map_err(|e| user_message("Failed to initialize database", e))?;
    Ok((db_manager, guard))
}

/// Initialize a fresh database (for users who don't want to import)
#[tauri::command]
pub async fn initialize_fresh_database(app: AppHandle) -> Result<(), String> {
    let dir = crate::storage_safety::branch_app_data_dir(&app)?;
    let (db_manager, _guard) = open_fresh_database_in(&app, &dir).await?;
    install_state(
        &app,
        &db_manager,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn initialization_is_rejected_when_database_state_is_already_installed() {
        let app = tauri::test::mock_app();
        assert!(ensure_database_not_installed(app.handle()).is_ok());
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("meeting_minutes.sqlite");
        let missing = dir.path().join("missing.db");
        let db_manager = DatabaseManager::new(
            &database.to_string_lossy(),
            &missing.to_string_lossy(),
        )
        .await
        .unwrap();
        let speaker_store = SpeakerFeatureStore::new(&dir.path().join("speaker_recognition.sqlite"))
            .await
            .unwrap();
        app.manage(AppState {
            db_manager,
            speaker_store,
        });
        assert_eq!(
            ensure_database_not_installed(app.handle()).unwrap_err(),
            DATABASE_ALREADY_INITIALIZED
        );
    }

    #[tokio::test]
    async fn fresh_initialization_waits_for_lock_and_rejects_installed_state() {
        let app = tauri::test::mock_app();
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("meeting_minutes.sqlite");

        // Holding DATABASE_INITIALIZATION must block fresh initialization so it
        // cannot create or open a database while an import is running.
        let guard = DATABASE_INITIALIZATION.lock().await;
        let blocked = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            open_fresh_database_in(app.handle(), dir.path()),
        )
        .await;
        assert!(
            blocked.is_err(),
            "fresh initialization must wait for DATABASE_INITIALIZATION"
        );
        assert!(
            !database.exists(),
            "fresh initialization must not create the database while lock is held"
        );
        drop(guard);

        let (manager, _guard) = open_fresh_database_in(app.handle(), dir.path())
            .await
            .unwrap();
        drop(_guard);
        let speaker_store = SpeakerFeatureStore::new(&dir.path().join("speaker_recognition.sqlite"))
            .await
            .unwrap();
        app.manage(AppState {
            db_manager: manager,
            speaker_store,
        });

        let error = open_fresh_database_in(app.handle(), dir.path())
            .await
            .err()
            .expect("fresh initialization must be rejected when AppState is installed");
        assert_eq!(error, DATABASE_ALREADY_INITIALIZED);
    }
}
