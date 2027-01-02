//! Copying a database that the app does not own.
//!
//! A SQLite database can be more than its main file: recent commits can still be
//! in the `-wal` file, and a `-journal` file can hold the pages needed to undo
//! an unfinished write. A file copy of the main file alone loses data or keeps
//! half of a write, so the copy is made by SQLite itself.

use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{ConnectOptions, Connection};
use std::path::Path;

use super::recovery;

/// The extended result code for a hot journal that a read-only connection cannot
/// roll back.
const SQLITE_READONLY_ROLLBACK: &str = "776";

/// Make `destination` a consistent copy of the database at `source`.
///
/// `source` is opened read-only and may be in use by another app. `destination`
/// is replaced only after the copy passes a check, so a failure leaves any file
/// already there as it was.
pub(crate) async fn copy_database(source: &Path, destination: &Path) -> sqlx::Result<()> {
    copy_checked(source, destination).await.map_err(|error| {
        sqlx::Error::Protocol(format!(
            "Could not make a safe copy of the database at {} ({error}).\n\n\
             Nothing was imported from it. Close other apps that use it, then open \
             Meetily Branch again.",
            source.display()
        ))
    })
}

async fn copy_checked(source: &Path, destination: &Path) -> sqlx::Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| sqlx::Error::Protocol("the destination has no folder".into()))?;
    // Next to the destination, so the finished copy can be renamed into place.
    let scratch = tempfile::Builder::new()
        .prefix(".import-")
        .tempdir_in(parent)?;
    let staged = scratch.path().join("snapshot.sqlite");

    match vacuum_into(source, &staged, true).await {
        Err(sqlx::Error::Database(error))
            if error.code().as_deref() == Some(SQLITE_READONLY_ROLLBACK) =>
        {
            let recovered = copy_with_journal(source, scratch.path())?;
            vacuum_into(&recovered, &staged, false).await?;
        }
        result => result?,
    }
    if !recovery::check_database(&staged).await? {
        return Err(sqlx::Error::Protocol("the copy is damaged".into()));
    }
    // VACUUM INTO does not promise that its output has reached the disk.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&staged)?
        .sync_all()?;

    let has_companions = ["-wal", "-shm", "-journal"]
        .iter()
        .any(|suffix| recovery::companion(destination, suffix).exists());
    if destination.exists() && has_companions {
        match recovery::fold_into_main(destination).await {
            Ok(()) => {}
            Err(error) if recovery::is_not_a_database(&error) => {
                // The old file is not a database, so its companions cannot hold
                // committed changes that a replacement would lose.
                recovery::move_companions_aside(destination)?;
            }
            Err(error) => return Err(error),
        }
    } else if !destination.exists() {
        recovery::set_aside_orphaned_files(destination)?;
    }
    #[cfg(test)]
    if take_fail_before_rename(destination) {
        return Err(sqlx::Error::Protocol(
            "simulated stop before rename".into(),
        ));
    }
    std::fs::rename(&staged, destination)?;
    Ok(())
}

#[cfg(test)]
static FAIL_BEFORE_RENAME: std::sync::Mutex<Option<std::path::PathBuf>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn fail_before_rename(destination: &Path) {
    *FAIL_BEFORE_RENAME.lock().unwrap() = Some(destination.to_path_buf());
}

#[cfg(test)]
fn take_fail_before_rename(destination: &Path) -> bool {
    let mut pending = FAIL_BEFORE_RENAME.lock().unwrap();
    if pending.as_deref() == Some(destination) {
        *pending = None;
        true
    } else {
        false
    }
}

async fn connect(database: &Path, read_only: bool) -> sqlx::Result<SqliteConnection> {
    SqliteConnectOptions::new()
        .filename(database)
        .read_only(read_only)
        .create_if_missing(false)
        .connect()
        .await
}

/// `VACUUM INTO` reads `source` in one transaction and writes only the committed
/// data to `target`. The copy keeps the journal mode of the source.
async fn vacuum_into(source: &Path, target: &Path, read_only: bool) -> sqlx::Result<()> {
    let mut connection = connect(source, read_only).await?;
    let journal_mode = async {
        sqlx::query("VACUUM INTO ?")
            .bind(target.to_string_lossy().into_owned())
            .execute(&mut connection)
            .await?;
        sqlx::query_scalar::<_, String>("PRAGMA journal_mode")
            .fetch_one(&mut connection)
            .await
    }
    .await;
    let closed = connection.close().await;
    let journal_mode = journal_mode?;
    closed?;

    if journal_mode == "wal" {
        let mut copy = connect(target, false).await?;
        sqlx::query("PRAGMA journal_mode=WAL")
            .execute(&mut copy)
            .await?;
        copy.close().await?;
    }
    Ok(())
}

/// A hot journal is left by a write that never finished, and rolling it back
/// changes the database. Do that on a copy of both files and leave the originals.
fn copy_with_journal(source: &Path, scratch: &Path) -> sqlx::Result<std::path::PathBuf> {
    let copy = scratch.join("recover.sqlite");
    let journal = recovery::companion(source, "-journal");
    let journal_copy = recovery::companion(&copy, "-journal");
    std::fs::copy(source, &copy)?;
    std::fs::copy(&journal, &journal_copy)?;
    // No lock protects these files from another app while they are copied.
    if std::fs::read(source)? != std::fs::read(&copy)?
        || std::fs::read(&journal)? != std::fs::read(&journal_copy)?
    {
        return Err(sqlx::Error::Protocol(
            "it changed while it was copied".into(),
        ));
    }
    Ok(copy)
}
