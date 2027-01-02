//! Keeping the core database's WAL consistent with its main file.
//!
//! In WAL mode a database is two files: the main file and a `-wal` file with
//! recent changes that have not been copied into it yet. SQLite applies the WAL
//! named after the database without checking that it belongs to that file. A
//! WAL left over from another copy of the database therefore does not stop the
//! database from opening; it silently replaces pages, and the damage shows up
//! later. It cannot be detected reliably after the fact, so it has to be
//! prevented: whenever the main file is created or replaced, any WAL already
//! next to it belongs to a different file.
//!
//! When the check confirms damage, report it and keep the files. A failed
//! connection already folds a valid WAL into the main file as it closes, so
//! moving the WAL afterwards cannot help. The damage is reported and the files
//! are left as they are.

use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

/// The `-wal` file SQLite pairs with `database`.
pub(crate) fn wal_path(database: &Path) -> PathBuf {
    companion(database, "-wal")
}

fn shm_path(database: &Path) -> PathBuf {
    companion(database, "-shm")
}

pub(crate) fn companion(database: &Path, suffix: &str) -> PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Before `database` is created, move aside a WAL or rollback journal that was
/// left behind by an earlier file of the same name, so SQLite cannot apply it to
/// the new file. Each is renamed to pair with
/// `<name>.orphaned-<time>.<extension>`, so it still opens with its original
/// main file if that is ever put back under that name. Returns the new paths.
///
/// A companion file next to an existing main file can hold committed data, so
/// this does nothing while `database` exists. Call [`fold_into_main`] first.
pub(crate) fn set_aside_orphaned_files(database: &Path) -> std::io::Result<Vec<PathBuf>> {
    if database.exists() {
        return Ok(Vec::new());
    }
    move_companions_aside(database)
}

/// Move companion files aside when the main file cannot hold committed data.
pub(crate) fn move_companions_aside(database: &Path) -> std::io::Result<Vec<PathBuf>> {
    let moved = move_aside(database, &["-wal", "-journal"])?;
    // The -shm file is an index SQLite rebuilds from the WAL; it holds no data.
    match std::fs::remove_file(shm_path(database)) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    Ok(moved)
}

fn move_aside(database: &Path, suffixes: &[&str]) -> std::io::Result<Vec<PathBuf>> {
    let orphan = unused_orphan_path(database);
    let mut moved = Vec::new();
    for suffix in suffixes {
        let file = companion(database, suffix);
        if file.exists() {
            let target = companion(&orphan, suffix);
            std::fs::rename(&file, &target)?;
            moved.push(target);
        }
    }
    Ok(moved)
}

/// Whether the header of `database` says it uses a rollback journal. Such a
/// database never needs a `-wal` file.
fn uses_rollback_journal(database: &Path) -> std::io::Result<bool> {
    let mut header = Vec::new();
    std::fs::File::open(database)?
        .take(20)
        .read_to_end(&mut header)?;
    // The file format write and read versions: 1 is rollback journal, 2 is WAL.
    Ok(header.get(18..20) == Some(&[1, 1][..]))
}

/// Fold every committed change of an existing `database` into its main file.
/// A hot rollback journal is rolled back and a WAL is checkpointed, so the main
/// file alone holds the old state. SQLite removes the companion files it has
/// used; any other is moved aside, not deleted. This fails, and leaves the WAL
/// in place, while another connection has a WAL database open. The database is
/// left in rollback journal mode.
pub(crate) async fn fold_into_main(database: &Path) -> sqlx::Result<()> {
    // SQLite deletes the companions of an empty file, and applies a WAL it
    // finds next to a rollback journal database. Move them before it can.
    if std::fs::metadata(database)?.len() == 0 {
        move_companions_aside(database)?;
        return Ok(());
    }
    if uses_rollback_journal(database)? {
        move_aside(database, &["-wal"])?;
    }
    let mut connection = SqliteConnectOptions::new()
        .filename(database)
        .create_if_missing(false)
        .connect()
        .await?;
    let result = async {
        // Reading the schema rolls back a hot rollback journal.
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sqlite_master")
            .fetch_one(&mut connection)
            .await?;
        // Leaving WAL mode needs the database to itself. SQLite then
        // checkpoints the WAL and removes it.
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode=DELETE")
            .fetch_one(&mut connection)
            .await?;
        if mode != "delete" {
            return Err(sqlx::Error::Protocol(format!(
                "the database at {} is busy",
                database.display()
            )));
        }
        Ok(())
    }
    .await;
    let closed = connection.close().await;
    result?;
    closed?;
    move_companions_aside(database)?;
    Ok(())
}

/// Whether an error says the file is not a SQLite database (SQLITE_NOTADB).
pub(crate) fn is_not_a_database(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Database(error) => error
            .code()
            .and_then(|code| code.parse::<i32>().ok())
            .is_some_and(|code| code & 0xff == 26),
        _ => false,
    }
}

fn unused_orphan_path(database: &Path) -> PathBuf {
    let stem = database
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "database".to_string());
    let extension = database
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut attempt = 1;
    loop {
        let suffix = if attempt == 1 {
            String::new()
        } else {
            format!("-{attempt}")
        };
        let candidate =
            database.with_file_name(format!("{stem}.orphaned-{stamp}{suffix}{extension}"));
        if ["", "-wal", "-journal"]
            .iter()
            .all(|suffix| !companion(&candidate, suffix).exists())
        {
            return candidate;
        }
        attempt += 1;
    }
}

/// Whether the database and its WAL can be read without damage. The check runs
/// on a throwaway copy so the real files are not touched. Every connection to
/// the database must be closed first, so the files are not changing while they
/// are copied. Errors that do not confirm damage are returned to the caller.
pub(crate) async fn is_readable(database: &Path) -> sqlx::Result<bool> {
    let scratch = tempfile::tempdir()?;
    let copy = scratch.path().join("check.sqlite");
    std::fs::copy(database, &copy)?;
    let wal = wal_path(database);
    if wal.exists() {
        std::fs::copy(&wal, wal_path(&copy))?;
    }
    check_database(&copy).await
}

pub(crate) async fn check_database(database: &Path) -> sqlx::Result<bool> {
    let result = async {
        let mut connection = SqliteConnectOptions::new()
            .filename(database)
            .create_if_missing(false)
            .connect()
            .await?;
        let rows: sqlx::Result<Vec<String>> = sqlx::query_scalar("PRAGMA quick_check")
            .fetch_all(&mut connection)
            .await;
        let closed = connection.close().await;
        let rows = rows?;
        closed?;
        Ok(matches!(rows.as_slice(), [result] if result == "ok"))
    }
    .await;
    match result {
        Err(sqlx::Error::Database(error)) => {
            // The low byte is the primary SQLite result code, including for
            // extended codes. Only SQLITE_CORRUPT (11) and SQLITE_NOTADB (26)
            // confirm damage. Keep errors such as BUSY, READONLY and IOERR.
            let code = error.code().and_then(|code| code.parse::<i32>().ok());
            if matches!(code.map(|code| code & 0xff), Some(11 | 26)) {
                Ok(false)
            } else {
                Err(sqlx::Error::Database(error))
            }
        }
        result => result,
    }
}

/// Startup message when the database file is damaged.
pub(crate) fn damaged_message(database: &Path, error: &dyn std::fmt::Display) -> String {
    let wal = wal_path(database);
    let files = if wal.exists() {
        format!("{}\n{}", database.display(), wal.display())
    } else {
        database.display().to_string()
    };
    format!(
        "The meeting database is damaged and cannot be read ({error}).\n\n\
         Meetily Branch did not delete or replace it. Keep these files if you want to recover data from them:\n\n\
         {files}\n\n\
         Restore the database from a backup before opening the app again."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_open_is_not_reported_as_damage() {
        let dir = tempfile::tempdir().unwrap();
        let error = check_database(&dir.path().join("missing.sqlite"))
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("14")
        );
    }

    #[tokio::test]
    async fn a_locked_database_is_not_reported_as_damage() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("locked.sqlite");
        let mut connection = SqliteConnectOptions::new()
            .filename(&database)
            .create_if_missing(true)
            .connect()
            .await
            .unwrap();
        sqlx::query("CREATE TABLE meetings (id INTEGER)")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("BEGIN EXCLUSIVE")
            .execute(&mut connection)
            .await
            .unwrap();

        let result = check_database(&database).await;
        sqlx::query("ROLLBACK")
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        let error = result.unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("5")
        );
    }

    #[tokio::test]
    async fn a_non_database_file_is_reported_as_damage_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("invalid.sqlite");
        let bytes = b"This file is not a SQLite database.";
        std::fs::write(&database, bytes).unwrap();

        assert!(!is_readable(&database).await.unwrap());
        assert_eq!(std::fs::read(&database).unwrap(), bytes);
    }

    async fn connect(database: &Path) -> sqlx::sqlite::SqliteConnection {
        SqliteConnectOptions::new()
            .filename(database)
            .create_if_missing(true)
            .connect()
            .await
            .unwrap()
    }

    async fn run(connection: &mut sqlx::sqlite::SqliteConnection, sql: &str) {
        sqlx::query(sql).execute(connection).await.unwrap();
    }

    /// The bytes of the moved-aside file with this suffix.
    fn moved_aside(dir: &Path, suffix: &str) -> Option<Vec<u8>> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                let name = path.to_string_lossy();
                name.contains(".orphaned-") && name.ends_with(suffix)
            })
            .map(|path| std::fs::read(path).unwrap())
    }

    /// A WAL with a committed table, as another database file left it.
    async fn leftover_wal(dir: &Path) -> Vec<u8> {
        let other = dir.join("other.db");
        let mut connection = connect(&other).await;
        run(&mut connection, "PRAGMA journal_mode=WAL").await;
        run(&mut connection, "CREATE TABLE other (id INTEGER)").await;
        let wal = std::fs::read(wal_path(&other)).unwrap();
        connection.close().await.unwrap();
        wal
    }

    #[tokio::test]
    async fn folding_an_empty_file_moves_its_companions_aside() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("empty.sqlite");
        let wal = leftover_wal(dir.path()).await;
        std::fs::write(&database, b"").unwrap();
        std::fs::write(wal_path(&database), &wal).unwrap();
        std::fs::write(companion(&database, "-journal"), b"journal").unwrap();

        fold_into_main(&database).await.unwrap();

        assert_eq!(moved_aside(dir.path(), "-wal"), Some(wal));
        assert_eq!(
            moved_aside(dir.path(), "-journal"),
            Some(b"journal".to_vec())
        );
        assert_eq!(std::fs::read(&database).unwrap(), b"");
    }

    #[tokio::test]
    async fn folding_a_rollback_database_moves_a_leftover_wal_aside() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("rollback.sqlite");
        let wal = leftover_wal(dir.path()).await;
        let mut connection = connect(&database).await;
        run(&mut connection, "CREATE TABLE meetings (id INTEGER)").await;
        connection.close().await.unwrap();
        let main = std::fs::read(&database).unwrap();
        std::fs::write(wal_path(&database), &wal).unwrap();

        fold_into_main(&database).await.unwrap();

        assert_eq!(moved_aside(dir.path(), "-wal"), Some(wal));
        assert_eq!(std::fs::read(&database).unwrap(), main);
    }

    #[tokio::test]
    async fn folding_keeps_a_journal_that_sqlite_did_not_use() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("persist.sqlite");
        let mut connection = connect(&database).await;
        run(&mut connection, "CREATE TABLE meetings (id INTEGER)").await;
        connection.close().await.unwrap();
        // A zeroed header marks a journal SQLite does not play back.
        std::fs::write(companion(&database, "-journal"), [0; 512]).unwrap();

        fold_into_main(&database).await.unwrap();

        assert_eq!(moved_aside(dir.path(), "-journal"), Some(vec![0; 512]));
    }

    #[tokio::test]
    async fn folding_fails_while_another_connection_holds_the_wal_open() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("held.sqlite");
        let mut holder = connect(&database).await;
        run(&mut holder, "PRAGMA journal_mode=WAL").await;
        run(&mut holder, "CREATE TABLE meetings (id INTEGER)").await;

        let result = fold_into_main(&database).await;

        assert!(result.is_err(), "the open database was folded");
        assert!(wal_path(&database).exists());
        assert!(shm_path(&database).exists());
        run(&mut holder, "INSERT INTO meetings VALUES (1)").await;
        let mut reader = connect(&database).await;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&mut reader)
            .await
            .unwrap();
        assert_eq!(count, 1);
        reader.close().await.unwrap();
        holder.close().await.unwrap();
    }
}
