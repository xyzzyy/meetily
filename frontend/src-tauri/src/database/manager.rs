use sqlx::{migrate::MigrateDatabase, Result, Sqlite, SqlitePool};
use std::fs;
use std::path::Path;

use super::recovery;
use super::repositories::summary::SummaryProcessesRepository;
use super::snapshot;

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
            // A WAL or journal next to a missing database belongs to an earlier
            // file. SQLite would apply it to the new one, so move it aside first.
            for moved in recovery::set_aside_orphaned_files(Path::new(tauri_db_path))
                .map_err(sqlx::Error::Io)?
            {
                log::warn!(
                    "Moved a file left from an earlier database to {}",
                    moved.display()
                );
            }
            if Path::new(backend_db_path).exists() {
                log::info!(
                    "Copying database from {} to {}",
                    backend_db_path,
                    tauri_db_path
                );
                snapshot::copy_database(Path::new(backend_db_path), Path::new(tauri_db_path))
                    .await?;
            } else {
                log::info!("Creating database at {}", tauri_db_path);
                Sqlite::create_database(tauri_db_path).await?;
            }
        }

        super::compatibility::prepare_upstream_compatible_core(Path::new(tauri_db_path))
            .await
            .map_err(sqlx::Error::Protocol)?;

        let pool = SqlitePool::connect(tauri_db_path).await?;

        if let Err(error) = super::indexes::core(&pool).await {
            // Close before returning so no connection still has the file open if
            // the caller goes on to inspect or repair it.
            pool.close().await;
            return Err(error);
        }

        // Summary jobs live only in the process that started them, so a row that
        // is still in progress has no job left to finish or cancel it.
        if let Err(error) = SummaryProcessesRepository::cancel_interrupted(&pool).await {
            pool.close().await;
            return Err(error);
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

    fn app_directory(app: &tauri::AppHandle) -> Result<std::path::PathBuf> {
        crate::storage_safety::branch_app_data_dir(app).map_err(sqlx::Error::Protocol)
    }

    pub async fn new_from_app_handle(app_handle: &tauri::AppHandle) -> Result<Self> {
        let dir = Self::app_directory(app_handle)?;
        let database = dir.join("meeting_minutes.sqlite");
        let legacy = dir.join("meeting_minutes.db");
        Self::open(&database, &legacy.to_string_lossy()).await
    }

    pub async fn is_first_launch(app_handle: &tauri::AppHandle) -> Result<bool> {
        Ok(!Self::app_directory(app_handle)?.join("meeting_minutes.sqlite").exists())
    }

    pub async fn import_legacy_database(
        app_handle: &tauri::AppHandle,
        legacy_db_path: &str,
    ) -> Result<Self> {
        let dir = Self::app_directory(app_handle)?;
        import_legacy_database_into(&dir, Path::new(legacy_db_path)).await
    }

    pub(crate) fn speaker_store_exists(app_handle: &tauri::AppHandle) -> Result<bool> {
        let dir = Self::app_directory(app_handle)?;
        path_exists(&dir.join("speaker_recognition.sqlite"))
    }

    /// Remove the database files created by a failed import so the user can retry.
    pub(crate) fn discard_imported_database(
        app_handle: &tauri::AppHandle,
        remove_speaker_store: bool,
    ) -> Result<()> {
        let dir = Self::app_directory(app_handle)?;
        discard_imported_files(&dir, remove_speaker_store)
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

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

static IMPORT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn path_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(sqlx::Error::Io(error)),
    }
}

fn refuse_existing_database(database: &Path) -> Result<()> {
    if path_exists(database)? {
        return Err(sqlx::Error::Protocol(format!(
            "The database at {} already exists. Refusing to overwrite it.",
            database.display()
        )));
    }
    Ok(())
}

/// Import a selected legacy database directly into the app's new database file.
/// The legacy files in the app folder stay as they are, so another legacy
/// database is not overwritten when one is selected. Refuses to overwrite an
/// existing `meeting_minutes.sqlite`.
async fn import_legacy_database_into(dir: &Path, source: &Path) -> Result<DatabaseManager> {
    let _guard = IMPORT_LOCK.lock().await;
    fs::create_dir_all(dir).map_err(sqlx::Error::Io)?;
    let database = dir.join("meeting_minutes.sqlite");
    refuse_existing_database(&database)?;
    let remove_speaker_store = !path_exists(&dir.join("speaker_recognition.sqlite"))?;
    stage_legacy_database(source, &database).await?;
    let legacy = dir.join("meeting_minutes.db");
    match DatabaseManager::open(&database, &legacy.to_string_lossy()).await {
        Ok(manager) => Ok(manager),
        Err(error) => {
            // Remove the files this call created so a retry is not blocked.
            if let Err(cleanup) = discard_imported_files(dir, remove_speaker_store) {
                log::warn!(
                    "Could not remove the database from a failed import at {}: {}",
                    database.display(),
                    cleanup
                );
            }
            Err(error)
        }
    }
}

fn discard_imported_files(dir: &Path, remove_speaker_store: bool) -> Result<()> {
    remove_database_files(&dir.join("meeting_minutes.sqlite"))?;
    if remove_speaker_store {
        remove_database_files(&dir.join("speaker_recognition.sqlite"))?;
    }
    Ok(())
}

fn remove_database_files(database: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        match fs::remove_file(recovery::companion(database, suffix)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(sqlx::Error::Io(error)),
        }
    }
    Ok(())
}

/// Copy `source` to `staged` through SQLite, skipping the copy when both paths
/// refer to the same file.
async fn stage_legacy_database(source: &Path, staged: &Path) -> Result<()> {
    if matches!((source.canonicalize(), staged.canonicalize()), (Ok(a), Ok(b)) if a == b) {
        return Ok(());
    }
    snapshot::copy_database(source, staged).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
    use sqlx::{ConnectOptions, Connection};
    use std::path::PathBuf;

    async fn connect(path: &Path) -> SqliteConnection {
        SqliteConnectOptions::new().filename(path).connect().await.unwrap()
    }

    async fn run(connection: &mut SqliteConnection, sql: &str) {
        sqlx::query(sql).execute(&mut *connection).await.unwrap();
    }

    async fn add_meetings(connection: &mut SqliteConnection, from: usize, count: usize) {
        for index in from..from + count {
            sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES (?, ?, '2026-01-01', '2026-01-01')")
                .bind(format!("meeting-{index}"))
                .bind(format!("Meeting {index} {}", "x".repeat(200)))
                .execute(&mut *connection)
                .await
                .unwrap();
        }
    }

    /// A migrated app database in WAL mode, as an upgraded install has.
    async fn app_database(path: &Path) {
        let missing_legacy = path.with_extension("missing");
        let manager = DatabaseManager::new(&path.to_string_lossy(), &missing_legacy.to_string_lossy())
            .await
            .unwrap();
        manager.pool.close().await;
        let mut connection = connect(path).await;
        run(&mut connection, "PRAGMA journal_mode=WAL").await;
        connection.close().await.unwrap();
    }

    async fn meeting_count(manager: &DatabaseManager) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM meetings").fetch_one(manager.pool()).await.unwrap()
    }

    async fn quick_check(manager: &DatabaseManager) -> String {
        sqlx::query_scalar("PRAGMA quick_check").fetch_one(manager.pool()).await.unwrap()
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Leaves `database` deleted with its uncheckpointed WAL still next to it, as
    /// happens when a user deletes the file to start over or to re-import.
    async fn delete_database_leaving_its_wal(database: &Path) -> Vec<u8> {
        app_database(database).await;
        let mut connection = connect(database).await;
        add_meetings(&mut connection, 0, 50).await;
        run(&mut connection, "PRAGMA wal_autocheckpoint=0").await;
        run(&mut connection, "PRAGMA wal_checkpoint(TRUNCATE)").await;
        run(&mut connection, "CREATE TABLE added_later (value TEXT)").await;
        add_meetings(&mut connection, 50, 300).await;
        let wal = fs::read(recovery::wal_path(database)).unwrap();
        connection.close().await.unwrap();
        fs::remove_file(database).unwrap();
        fs::write(recovery::wal_path(database), &wal).unwrap();
        fs::write(PathBuf::from(format!("{}-shm", database.display())), b"stale index").unwrap();
        wal
    }

    fn orphaned_wal(dir: &Path) -> PathBuf {
        let names = file_names(dir);
        let name = names
            .iter()
            .find(|name| name.starts_with("meeting_minutes.orphaned-") && name.ends_with(".sqlite-wal"))
            .unwrap_or_else(|| panic!("the old WAL is kept: {names:?}"));
        dir.join(name)
    }

    #[tokio::test]
    async fn a_wal_from_a_deleted_database_is_not_applied_to_the_imported_copy() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("meeting_minutes.sqlite");
        let legacy = dir.path().join("meeting_minutes.db");
        let old_wal = delete_database_leaving_its_wal(&database).await;
        app_database(&legacy).await;
        let mut connection = connect(&legacy).await;
        add_meetings(&mut connection, 0, 3).await;
        connection.close().await.unwrap();

        let manager = DatabaseManager::open(&database, &legacy.to_string_lossy()).await.unwrap();
        assert_eq!(quick_check(&manager).await, "ok");
        assert_eq!(meeting_count(&manager).await, 3, "the database is the imported copy");
        manager.pool.close().await;

        assert_eq!(fs::read(orphaned_wal(dir.path())).unwrap(), old_wal, "the old WAL is kept unchanged");
        assert!(!dir.path().join("meeting_minutes.sqlite-shm").exists() || {
            // A new connection may create its own index; it must not be the stale one.
            fs::read(dir.path().join("meeting_minutes.sqlite-shm")).unwrap() != b"stale index"
        });
    }

    #[tokio::test]
    async fn a_wal_from_a_deleted_database_is_not_applied_to_a_new_database() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("meeting_minutes.sqlite");
        let old_wal = delete_database_leaving_its_wal(&database).await;

        let manager = DatabaseManager::open(&database, &dir.path().join("none.db").to_string_lossy())
            .await
            .unwrap();
        assert_eq!(quick_check(&manager).await, "ok");
        assert_eq!(meeting_count(&manager).await, 0);
        manager.pool.close().await;
        assert_eq!(fs::read(orphaned_wal(dir.path())).unwrap(), old_wal);
    }

    /// The main file and the companion files SQLite keeps data in.
    fn contents(database: &Path) -> Vec<Option<Vec<u8>>> {
        ["", "-wal", "-journal"]
            .iter()
            .map(|suffix| fs::read(recovery::companion(database, suffix)).ok())
            .collect()
    }

    /// A database in rollback-journal mode, as the Python backend leaves it, with
    /// a write that has reached the main file but is not committed.
    async fn unfinished_write(database: &Path) -> SqliteConnection {
        app_database(database).await;
        let mut connection = connect(database).await;
        run(&mut connection, "PRAGMA journal_mode=DELETE").await;
        // Large enough that SQLite must write changed pages to the main file
        // before the commit, even with the page cache that parallel tests share.
        run(
            &mut connection,
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
             INSERT INTO meetings (id, title, created_at, updated_at)
             SELECT 'meeting-' || i, printf('%.1000c', 'x'), '2026-01-01', '2026-01-01' FROM n",
        )
        .await;
        run(&mut connection, "PRAGMA cache_size=10").await;
        run(&mut connection, "BEGIN").await;
        run(&mut connection, "UPDATE meetings SET title = replace(title, 'xxxxxxxxxxx', 'uncommitted')").await;
        connection
    }

    #[tokio::test]
    async fn import_includes_commits_that_are_still_in_the_wal_of_a_running_app() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("old.db");
        let database = dir.path().join("meeting_minutes.sqlite");
        app_database(&source).await;
        let mut writer = connect(&source).await;
        run(&mut writer, "PRAGMA wal_autocheckpoint=0").await;
        add_meetings(&mut writer, 0, 100).await;
        run(&mut writer, "PRAGMA wal_checkpoint(TRUNCATE)").await;
        add_meetings(&mut writer, 100, 20).await;

        // Do not read the source here: closing any handle on a file drops this
        // process's SQLite locks on it, which would disarm the writer.
        let manager = DatabaseManager::open(&database, &source.to_string_lossy()).await.unwrap();
        assert_eq!(meeting_count(&manager).await, 120);
        assert_eq!(quick_check(&manager).await, "ok");
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode").fetch_one(manager.pool()).await.unwrap();
        assert_eq!(mode, "wal", "the journal mode is kept");
        manager.pool.close().await;

        // The same files with no app running, which must also stay as they are.
        let left = dir.path().join("left.db");
        fs::copy(&source, &left).unwrap();
        fs::copy(recovery::wal_path(&source), recovery::wal_path(&left)).unwrap();
        writer.close().await.unwrap();
        let before = contents(&left);
        let database = dir.path().join("from_left.sqlite");
        let manager = DatabaseManager::open(&database, &left.to_string_lossy()).await.unwrap();
        assert_eq!(meeting_count(&manager).await, 120);
        manager.pool.close().await;
        assert_eq!(contents(&left), before);
    }

    #[tokio::test]
    async fn import_leaves_out_a_write_that_a_crash_interrupted() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live.db");
        let source = dir.path().join("old.db");
        let database = dir.path().join("meeting_minutes.sqlite");
        let writer = unfinished_write(&live).await;
        // The files as a crash would leave them: nothing holds a lock on them.
        fs::copy(&live, &source).unwrap();
        fs::copy(recovery::companion(&live, "-journal"), recovery::companion(&source, "-journal")).unwrap();
        writer.close().await.unwrap();
        let before = contents(&source);
        let reached = |bytes: &[u8]| bytes.windows(11).any(|window| window == b"uncommitted");
        assert!(reached(before[0].as_ref().unwrap()), "the write is in the main file");

        let manager = DatabaseManager::open(&database, &source.to_string_lossy()).await.unwrap();
        assert_eq!(quick_check(&manager).await, "ok");
        assert_eq!(meeting_count(&manager).await, 20_000);
        let uncommitted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings WHERE title LIKE '%uncommitted%'")
            .fetch_one(manager.pool())
            .await
            .unwrap();
        assert_eq!(uncommitted, 0);
        manager.pool.close().await;
        assert_eq!(contents(&source), before, "the source is not rolled back or changed");
    }

    #[tokio::test]
    async fn a_source_that_is_being_written_is_refused_and_the_destination_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("old.db");
        let staged = dir.path().join("meeting_minutes.db");
        fs::write(&staged, b"earlier file").unwrap();
        let writer = unfinished_write(&source).await;
        let names = file_names(dir.path());

        let error = stage_legacy_database(&source, &staged).await.unwrap_err();
        assert!(error.to_string().contains("Could not make a safe copy"), "{error}");
        assert_eq!(fs::read(&staged).unwrap(), b"earlier file");
        assert_eq!(file_names(dir.path()), names, "no partial copy stays");
        writer.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_damaged_source_is_refused_and_no_database_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("old.db");
        let database = dir.path().join("meeting_minutes.sqlite");
        fs::write(&source, b"This file is not a SQLite database.").unwrap();

        let error = DatabaseManager::open(&database, &source.to_string_lossy()).await.err().unwrap();
        assert!(error.to_string().contains("Could not make a safe copy"), "{error}");
        assert_eq!(file_names(dir.path()), ["old.db"]);
    }

    #[tokio::test]
    async fn selecting_the_apps_own_legacy_file_keeps_its_data() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("meeting_minutes.db");
        app_database(&staged).await;
        let before = contents(&staged);

        stage_legacy_database(&staged, &staged).await.unwrap();
        assert_eq!(contents(&staged), before);
    }

    #[tokio::test]
    async fn importing_one_legacy_database_keeps_both_source_files() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("app-data");
        let homebrew = dir.path().join("homebrew").join("meeting_minutes.db");
        let app_legacy = app_dir.join("meeting_minutes.db");

        app_database(&homebrew).await;
        let mut connection = connect(&homebrew).await;
        run(&mut connection, "PRAGMA journal_mode=DELETE").await;
        add_meetings(&mut connection, 0, 2).await;
        connection.close().await.unwrap();

        app_database(&app_legacy).await;
        let mut connection = connect(&app_legacy).await;
        run(&mut connection, "PRAGMA journal_mode=DELETE").await;
        add_meetings(&mut connection, 100, 3).await;
        connection.close().await.unwrap();

        let homebrew_before = contents(&homebrew);
        let app_legacy_before = contents(&app_legacy);

        let manager = import_legacy_database_into(&app_dir, &homebrew).await.unwrap();
        assert_eq!(quick_check(&manager).await, "ok");
        assert_eq!(meeting_count(&manager).await, 2, "the selected database is imported");
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM meetings ORDER BY id")
            .fetch_all(manager.pool())
            .await
            .unwrap();
        assert_eq!(ids, ["meeting-0", "meeting-1"]);
        manager.pool.close().await;

        assert_eq!(contents(&homebrew), homebrew_before, "the Homebrew source is unchanged");
        assert_eq!(contents(&app_legacy), app_legacy_before, "the app-folder legacy database is unchanged");
        let mut check = connect(&app_legacy).await;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&mut check)
            .await
            .unwrap();
        check.close().await.unwrap();
        assert_eq!(count, 3);
    }

    #[tokio::test]
    async fn import_refuses_to_overwrite_an_existing_database() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("app-data");
        let database = app_dir.join("meeting_minutes.sqlite");
        let source = dir.path().join("other.db");

        app_database(&database).await;
        let mut connection = connect(&database).await;
        add_meetings(&mut connection, 0, 2).await;
        connection.close().await.unwrap();
        let before = contents(&database);

        app_database(&source).await;
        let mut connection = connect(&source).await;
        add_meetings(&mut connection, 100, 3).await;
        connection.close().await.unwrap();

        let error = import_legacy_database_into(&app_dir, &source).await.err().unwrap();
        assert!(error.to_string().contains("already exists"), "{error}");
        assert_eq!(contents(&database), before);

        let mut check = connect(&database).await;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&mut check)
            .await
            .unwrap();
        check.close().await.unwrap();
        assert_eq!(count, 2);
    }

    #[tokio::test]
    async fn concurrent_imports_create_the_database_once_and_reject_the_second() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("app-data");
        let source_a = dir.path().join("a.db");
        let source_b = dir.path().join("b.db");

        app_database(&source_a).await;
        let mut connection = connect(&source_a).await;
        add_meetings(&mut connection, 0, 2).await;
        connection.close().await.unwrap();

        app_database(&source_b).await;
        let mut connection = connect(&source_b).await;
        add_meetings(&mut connection, 100, 3).await;
        connection.close().await.unwrap();

        let (first, second) = tokio::join!(
            import_legacy_database_into(&app_dir, &source_a),
            import_legacy_database_into(&app_dir, &source_b),
        );

        let (winner, error) = match (first, second) {
            (Ok(manager), Err(error)) | (Err(error), Ok(manager)) => (manager, error),
            (Ok(_), Ok(_)) => panic!("both concurrent imports succeeded"),
            (Err(a), Err(b)) => panic!("both concurrent imports failed: {a}; {b}"),
        };
        assert!(error.to_string().contains("already exists"), "{error}");
        assert_eq!(quick_check(&winner).await, "ok");
        assert!(matches!(meeting_count(&winner).await, 2 | 3));
        winner.pool.close().await;
    }

    #[tokio::test]
    async fn a_failed_import_does_not_block_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("app-data");
        let database = app_dir.join("meeting_minutes.sqlite");
        let damaged = dir.path().join("damaged.db");
        let bad_migration = dir.path().join("bad_migration.db");
        let valid = dir.path().join("valid.db");

        fs::write(&damaged, b"This file is not a SQLite database.").unwrap();

        app_database(&bad_migration).await;
        let mut connection = connect(&bad_migration).await;
        run(&mut connection, "UPDATE _sqlx_migrations SET checksum = X'00' WHERE version = (SELECT MIN(version) FROM _sqlx_migrations)").await;
        connection.close().await.unwrap();

        app_database(&valid).await;
        let mut connection = connect(&valid).await;
        add_meetings(&mut connection, 0, 2).await;
        connection.close().await.unwrap();

        let error = import_legacy_database_into(&app_dir, &damaged).await.err().unwrap();
        assert!(error.to_string().contains("Could not make a safe copy"), "{error}");
        assert!(!database.exists());

        let error = import_legacy_database_into(&app_dir, &bad_migration).await.err().unwrap();
        assert!(!error.to_string().contains("already exists"), "{error}");
        assert!(!database.exists(), "a failed open after copy must not block retry");

        let manager = import_legacy_database_into(&app_dir, &valid).await.unwrap();
        assert_eq!(quick_check(&manager).await, "ok");
        assert_eq!(meeting_count(&manager).await, 2);
        manager.pool.close().await;
    }

    async fn legacy_branch_database(path: &Path, meeting_id: &str, fail_after_separation: bool) {
        app_database(path).await;
        let mut connection = connect(path).await;
        run(&mut connection, &format!(
            "INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('{meeting_id}', 'Legacy', '2026-01-01', '2026-01-01')"
        )).await;
        run(&mut connection, &format!(
            "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration, speaker)
             VALUES ('t-{meeting_id}', '{meeting_id}', 'hello', '00:01', 1.0, 2.0, 1.0, 'mic')"
        )).await;
        for statement in [
            "ALTER TABLE transcripts ADD COLUMN speaker_id TEXT",
            "ALTER TABLE transcripts ADD COLUMN speaker_label TEXT",
            "ALTER TABLE transcripts ADD COLUMN speaker_color TEXT",
            "ALTER TABLE transcripts ADD COLUMN is_overlap INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE transcripts ADD COLUMN diarization_status TEXT NOT NULL DEFAULT 'none'",
            "ALTER TABLE transcripts ADD COLUMN diarization_method TEXT",
            "ALTER TABLE transcripts ADD COLUMN diarization_confidence REAL",
            "ALTER TABLE transcripts ADD COLUMN speaker_profile_id TEXT",
            "ALTER TABLE transcripts ADD COLUMN speaker_source TEXT",
            "ALTER TABLE transcripts ADD COLUMN candidate_speaker_ids TEXT",
            "CREATE TABLE diarization_settings (
                id TEXT PRIMARY KEY, enabled INTEGER NOT NULL DEFAULT 0,
                mode TEXT NOT NULL DEFAULT 'live_plus_post_call',
                show_provisional_labels INTEGER NOT NULL DEFAULT 1,
                post_call_refinement_enabled INTEGER NOT NULL DEFAULT 1,
                overlap_handling TEXT NOT NULL DEFAULT 'multiple_speakers',
                speaker_review_enabled INTEGER NOT NULL DEFAULT 1,
                updated_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP)",
            "INSERT INTO _sqlx_migrations (version, description, installed_on, success, checksum, execution_time)
             VALUES (20260626000100, 'branch-only', CURRENT_TIMESTAMP, 1, x'00', 0)",
        ] {
            run(&mut connection, statement).await;
        }
        if fail_after_separation {
            run(&mut connection, &format!(
                "INSERT INTO summary_processes (meeting_id, status, created_at, updated_at) VALUES ('{meeting_id}', 'PENDING', 0, 0)"
            )).await;
            run(&mut connection,
                "CREATE TRIGGER fail_cancel_interrupted BEFORE UPDATE ON summary_processes
                 BEGIN SELECT RAISE(ABORT, 'simulated post-separation failure'); END"
            ).await;
        }
        connection.close().await.unwrap();
    }

    #[tokio::test]
    async fn failed_import_after_speaker_separation_allows_retry_and_keeps_existing_speaker_store() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("app-data");
        let core_path = app_dir.join("meeting_minutes.sqlite");
        let speaker_path = app_dir.join("speaker_recognition.sqlite");
        let failing_source = dir.path().join("failing_branch.db");
        let valid_source = dir.path().join("valid_branch.db");

        legacy_branch_database(&failing_source, "m-fail", true).await;
        legacy_branch_database(&valid_source, "m-ok", false).await;

        // First import separates speaker data, then fails core migration check.
        let error = import_legacy_database_into(&app_dir, &failing_source).await.err().unwrap();
        assert!(!error.to_string().contains("already exists"), "{error}");
        assert!(!core_path.exists());
        assert!(
            !speaker_path.exists(),
            "speaker database created by the failed import must be removed so retry works"
        );

        // Retry with a valid legacy branch database must succeed.
        let manager = import_legacy_database_into(&app_dir, &valid_source).await.unwrap();
        assert_eq!(quick_check(&manager).await, "ok");
        assert_eq!(meeting_count(&manager).await, 1);
        manager.pool.close().await;
        assert!(speaker_path.exists());

        // A failed import must never delete a speaker database it did not create.
        let preexisting_dir = dir.path().join("preexisting");
        fs::create_dir_all(&preexisting_dir).unwrap();
        let preexisting_speaker = preexisting_dir.join("speaker_recognition.sqlite");
        fs::write(&preexisting_speaker, b"preexisting speaker data").unwrap();

        let error = import_legacy_database_into(&preexisting_dir, &valid_source).await.err().unwrap();
        assert!(error.to_string().contains("already exists"), "{error}");
        assert!(!preexisting_dir.join("meeting_minutes.sqlite").exists());
        assert_eq!(
            fs::read(&preexisting_speaker).unwrap(),
            b"preexisting speaker data",
            "preexisting speaker database must not be deleted"
        );
    }

    #[tokio::test]
    async fn a_replacement_that_stops_before_renaming_keeps_all_committed_meetings() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live.db");
        let source = dir.path().join("old.db");
        let staged = dir.path().join("meeting_minutes.db");
        app_database(&live).await;
        let mut writer = connect(&live).await;
        run(&mut writer, "PRAGMA wal_autocheckpoint=0").await;
        add_meetings(&mut writer, 0, 1).await;
        run(&mut writer, "PRAGMA wal_checkpoint(TRUNCATE)").await;
        add_meetings(&mut writer, 1, 1).await;
        // The old database as a crash leaves it: one meeting in the main file,
        // one only in the WAL.
        fs::copy(&live, &staged).unwrap();
        fs::copy(recovery::wal_path(&live), recovery::wal_path(&staged)).unwrap();
        writer.close().await.unwrap();

        app_database(&source).await;
        let mut source_connection = connect(&source).await;
        add_meetings(&mut source_connection, 0, 3).await;
        source_connection.close().await.unwrap();

        snapshot::fail_before_rename(&staged);
        let error = stage_legacy_database(&source, &staged).await.unwrap_err();
        assert!(error.to_string().contains("simulated stop"), "{error}");

        let mut check = connect(&staged).await;
        let quick: String = sqlx::query_scalar("PRAGMA quick_check").fetch_one(&mut check).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings").fetch_one(&mut check).await.unwrap();
        check.close().await.unwrap();
        assert_eq!(quick, "ok");
        assert_eq!(count, 2, "the old database keeps all committed meetings");
    }

    #[tokio::test]
    async fn a_replacement_that_stops_before_renaming_keeps_a_hot_journal_database() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live.db");
        let source = dir.path().join("old.db");
        let staged = dir.path().join("meeting_minutes.db");
        let writer = unfinished_write(&live).await;
        fs::copy(&live, &staged).unwrap();
        fs::copy(recovery::companion(&live, "-journal"), recovery::companion(&staged, "-journal")).unwrap();
        writer.close().await.unwrap();

        app_database(&source).await;
        let mut source_connection = connect(&source).await;
        add_meetings(&mut source_connection, 0, 3).await;
        source_connection.close().await.unwrap();

        snapshot::fail_before_rename(&staged);
        let error = stage_legacy_database(&source, &staged).await.unwrap_err();
        assert!(error.to_string().contains("simulated stop"), "{error}");

        let mut check = connect(&staged).await;
        let quick: String = sqlx::query_scalar("PRAGMA quick_check").fetch_one(&mut check).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings").fetch_one(&mut check).await.unwrap();
        let uncommitted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings WHERE title LIKE '%uncommitted%'")
            .fetch_one(&mut check)
            .await
            .unwrap();
        check.close().await.unwrap();
        assert_eq!(quick, "ok");
        assert_eq!(count, 20_000);
        assert_eq!(uncommitted, 0, "the interrupted write is rolled back");
    }

    #[tokio::test]
    async fn companions_of_a_replaced_file_are_not_applied_to_the_new_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("old.db");
        let staged = dir.path().join("meeting_minutes.db");
        let database = dir.path().join("meeting_minutes.sqlite");
        app_database(&source).await;
        let mut connection = connect(&source).await;
        add_meetings(&mut connection, 0, 3).await;
        connection.close().await.unwrap();
        fs::write(&staged, b"earlier file").unwrap();
        fs::write(recovery::companion(&staged, "-wal"), b"earlier wal").unwrap();
        fs::write(recovery::companion(&staged, "-journal"), b"earlier journal").unwrap();

        stage_legacy_database(&source, &staged).await.unwrap();
        assert!(!recovery::companion(&staged, "-wal").exists());
        assert!(!recovery::companion(&staged, "-journal").exists());
        let manager = DatabaseManager::open(&database, &staged.to_string_lossy()).await.unwrap();
        assert_eq!(meeting_count(&manager).await, 3);
        manager.pool.close().await;
    }

    #[tokio::test]
    async fn a_damaged_database_is_reported_and_nothing_is_added_on_any_launch() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("meeting_minutes.sqlite");
        let backend = dir.path().join("meeting_minutes.db").to_string_lossy().to_string();
        app_database(&database).await;
        let mut connection = connect(&database).await;
        add_meetings(&mut connection, 0, 300).await;
        connection.close().await.unwrap();

        // Damage the schema page, which every open reads.
        let mut main = fs::read(&database).unwrap();
        main[100..2048].fill(0xAB);
        fs::write(&database, &main).unwrap();

        let mut names = None;
        for _ in 0..3 {
            let error = DatabaseManager::open(&database, &backend)
                .await
                .err()
                .expect("a damaged database cannot open");
            let message = error.to_string();
            assert!(message.contains("damaged") && message.contains("did not delete or replace it"), "{message}");
            assert!(message.contains(&database.display().to_string()), "{message}");
            assert!(database.exists());
            let now = file_names(dir.path());
            assert!(now.iter().all(|name| !name.contains("orphaned") && !name.contains("corrupt")), "{now:?}");
            assert_eq!(names.get_or_insert_with(|| now.clone()), &now, "repeated launches add nothing");
        }
    }

    #[tokio::test]
    async fn a_readable_database_that_fails_for_another_reason_reports_that_failure() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("meeting_minutes.sqlite");
        let backend = dir.path().join("meeting_minutes.db").to_string_lossy().to_string();
        app_database(&database).await;
        let mut connection = connect(&database).await;
        run(&mut connection, "UPDATE _sqlx_migrations SET checksum = X'00' WHERE version = (SELECT MIN(version) FROM _sqlx_migrations)").await;
        connection.close().await.unwrap();
        let main = fs::read(&database).unwrap();
        let before = file_names(dir.path());

        let error = DatabaseManager::open(&database, &backend).await.err().unwrap();
        assert!(!error.to_string().contains("damaged"), "{error}");
        assert_eq!(fs::read(&database).unwrap(), main);
        assert_eq!(file_names(dir.path()), before);
    }
}

#[cfg(test)]
mod interrupted_summary_tests {
    use super::*;

    #[tokio::test]
    async fn opening_the_database_ends_summary_jobs_left_by_the_last_run() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("meeting_minutes.sqlite");
        let path = path.to_string_lossy();
        let missing = directory.path().join("missing.db");
        let missing = missing.to_string_lossy();

        let first = DatabaseManager::new(&path, &missing).await.unwrap();
        sqlx::query(
            "INSERT INTO meetings (id, title, created_at, updated_at) VALUES
             ('new', 'a', 0, 0), ('again', 'b', 0, 0), ('done', 'c', 0, 0)",
        )
        .execute(first.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO summary_processes (meeting_id, status, created_at, updated_at, result, result_backup) VALUES
             ('new', 'PENDING', 0, 0, NULL, NULL),
             ('again', 'processing', 0, 0, 'partial', 'previous'),
             ('done', 'completed', 0, 0, 'kept', NULL)",
        )
        .execute(first.pool())
        .await
        .unwrap();
        first.pool().close().await;

        let second = DatabaseManager::new(&path, &missing).await.unwrap();
        let rows: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT meeting_id, status, result, result_backup FROM summary_processes ORDER BY meeting_id",
        )
        .fetch_all(second.pool())
        .await
        .unwrap();
        let row = |id: &str, status: &str, result: Option<&str>| {
            (id.to_string(), status.to_string(), result.map(str::to_string), None)
        };
        assert_eq!(
            rows,
            vec![
                row("again", "cancelled", Some("previous")),
                row("done", "completed", Some("kept")),
                row("new", "cancelled", None),
            ]
        );
    }
}
