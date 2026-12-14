use sqlx::{
    migrate::MigrateDatabase,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    Result, Sqlite, SqlitePool, Transaction,
};
use std::fs;
use std::path::Path;
use std::time::Duration;

use super::recovery;

pub(crate) fn tuned_sqlite_options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        .pragma("cache_size", "-32000")
        .pragma("temp_store", "MEMORY")
        .pragma("mmap_size", "268435456")
}

#[derive(Clone)]
pub struct DatabaseManager {
    pool: SqlitePool,
}

impl DatabaseManager {
    pub async fn new(tauri_db_path: &str, backend_db_path: &str) -> Result<Self> {
        if let Some(parent_dir) = Path::new(tauri_db_path).parent() {
            if !parent_dir.exists() {
                fs::create_dir_all(parent_dir).map_err(|e| sqlx::Error::Io(e))?;
            }
        }

        if !Path::new(tauri_db_path).exists() {
            // A WAL next to a missing database belongs to an earlier file. SQLite
            // would apply it to the new one, so move it aside first.
            if let Some(moved) = recovery::set_aside_orphaned_wal(Path::new(tauri_db_path))
                .map_err(sqlx::Error::Io)?
            {
                log::warn!(
                    "Moved a WAL left from an earlier database file to {}",
                    moved.display()
                );
            }
            if Path::new(backend_db_path).exists() {
                log::info!(
                    "Copying database from {} to {}",
                    backend_db_path,
                    tauri_db_path
                );
                fs::copy(backend_db_path, tauri_db_path).map_err(|e| sqlx::Error::Io(e))?;
            } else {
                log::info!("Creating database at {}", tauri_db_path);
                Sqlite::create_database(tauri_db_path).await?;
            }
        }

        super::compatibility::prepare_upstream_compatible_core(Path::new(tauri_db_path))
            .await
            .map_err(sqlx::Error::Protocol)?;

        let pool = SqlitePoolOptions::new()
            .connect_with(tuned_sqlite_options(Path::new(tauri_db_path)))
            .await?;

        if let Err(error) = sqlx::migrate!("./migrations").run(&pool).await {
            // Close before returning so no connection still has the file open if
            // the caller goes on to inspect or repair it.
            pool.close().await;
            return Err(error.into());
        }

        Ok(DatabaseManager { pool })
    }

    /// Open the core database. When that fails, check a copy of the files to
    /// tell a damaged database apart from other failures.
    pub(crate) async fn open(database: &Path, backend_db_path: &str) -> Result<Self> {
        let database_path = database.to_string_lossy().to_string();
        let open_error = match Self::new(&database_path, backend_db_path).await {
            Ok(manager) => return Ok(manager),
            Err(error) => error,
        };
        if !database.exists() {
            return Err(open_error);
        }
        match recovery::is_readable(database).await {
            Ok(true) => {
                log::error!("Database connection failed; the database files are readable: {}", open_error);
                Err(open_error)
            }
            Ok(false) => {
                log::error!("The database file is damaged: {}", open_error);
                Err(sqlx::Error::Protocol(recovery::damaged_message(database, &open_error)))
            }
            Err(check_error) => {
                log::error!("Could not check the database files ({}): {}", check_error, open_error);
                Err(open_error)
            }
        }
    }

    // NOTE: So for the first time users they needs to start the application
    // after they can just delete the existing .sqlite file and then copy the existing .db file to
    // the current app dir, So the system detects legacy db and copy it and starts with that data
    // (Newly created .sqlite with the copied content from .db)
    pub async fn new_from_app_handle(app_handle: &tauri::AppHandle) -> Result<Self> {
        // Resolve the app's data directory
        let app_data_dir = crate::storage_safety::branch_app_data_dir(app_handle)
            .map_err(|message| sqlx::Error::Protocol(message))?;
        if !app_data_dir.exists() {
            fs::create_dir_all(&app_data_dir).map_err(|e| sqlx::Error::Io(e))?;
        }

        // Define database paths
        let tauri_db_path = app_data_dir
            .join("meeting_minutes.sqlite")
            .to_string_lossy()
            .to_string();
        // Legacy backend DB path (for auto-migration if exists)
        let backend_db_path = app_data_dir
            .join("meeting_minutes.db")
            .to_string_lossy()
            .to_string();

        log::info!("Tauri DB path: {}", tauri_db_path);
        log::info!("Legacy backend DB path: {}", backend_db_path);

        let manager = Self::open(Path::new(&tauri_db_path), &backend_db_path).await?;
        log::info!("Database opened successfully");
        Ok(manager)
    }

    /// Check if this is the first launch (sqlite database doesn't exist yet)
    pub async fn is_first_launch(app_handle: &tauri::AppHandle) -> Result<bool> {
        let app_data_dir = crate::storage_safety::branch_app_data_dir(app_handle)
            .map_err(|message| sqlx::Error::Protocol(message))?;

        let tauri_db_path = app_data_dir.join("meeting_minutes.sqlite");

        Ok(!tauri_db_path.exists())
    }

    /// Import a legacy database from the specified path and initialize
    pub async fn import_legacy_database(
        app_handle: &tauri::AppHandle,
        legacy_db_path: &str,
    ) -> Result<Self> {
        let app_data_dir = crate::storage_safety::branch_app_data_dir(app_handle)
            .map_err(|message| sqlx::Error::Protocol(message))?;

        if !app_data_dir.exists() {
            fs::create_dir_all(&app_data_dir).map_err(|e| sqlx::Error::Io(e))?;
        }

        // Copy legacy database to app data directory as meeting_minutes.db
        let target_legacy_path = app_data_dir.join("meeting_minutes.db");
        log::info!(
            "Copying legacy database from {} to {}",
            legacy_db_path,
            target_legacy_path.display()
        );

        fs::copy(legacy_db_path, &target_legacy_path).map_err(|e| sqlx::Error::Io(e))?;

        // Now use the standard initialization which will detect and migrate the legacy db
        Self::new_from_app_handle(app_handle).await
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn with_transaction<T, F, Fut>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Transaction<'_, Sqlite>) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let mut tx = self.pool.begin().await?;
        let result = f(&mut tx).await;

        match result {
            Ok(val) => {
                tx.commit().await?;
                Ok(val)
            }
            Err(err) => {
                tx.rollback().await?;
                Err(err)
            }
        }
    }

    /// Cleanup database connection and checkpoint WAL
    /// This should be called on application shutdown to ensure:
    /// - All WAL changes are written to the main database file
    /// - The .wal and .shm files are deleted
    /// - Connection pool is gracefully closed
    pub async fn cleanup(&self) -> Result<()> {
        log::info!("Starting database cleanup...");

        // Force checkpoint of WAL to main database file and remove WAL file
        // TRUNCATE mode: checkpoints all pages AND deletes the WAL file
        match sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await
        {
            Ok(_) => log::info!("WAL checkpoint completed successfully"),
            Err(e) => log::warn!("WAL checkpoint failed (non-fatal): {}", e),
        }

        // Close the connection pool gracefully
        self.pool.close().await;
        log::info!("Database connection pool closed");

        Ok(())
    }
}
