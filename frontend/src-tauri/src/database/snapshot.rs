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
        // A protocol error's own message, without SQLx's "invalid data" prefix.
        let error = match error {
            sqlx::Error::Protocol(message) => message,
            error => error.to_string(),
        };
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
        return Err(sqlx::Error::Protocol("simulated stop before rename".into()));
    }
    std::fs::rename(&staged, destination)?;
    Ok(())
}

// One entry per destination, so tests that run in parallel do not replace each other's.
#[cfg(test)]
static FAIL_BEFORE_RENAME: std::sync::Mutex<std::collections::BTreeSet<std::path::PathBuf>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

#[cfg(test)]
pub(crate) fn fail_before_rename(destination: &Path) {
    FAIL_BEFORE_RENAME
        .lock()
        .unwrap()
        .insert(destination.to_path_buf());
}

#[cfg(test)]
fn take_fail_before_rename(destination: &Path) -> bool {
    FAIL_BEFORE_RENAME.lock().unwrap().remove(destination)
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
    if !same_contents(source, &copy)? || !same_contents(&journal, &journal_copy)? {
        return Err(sqlx::Error::Protocol(
            "it changed while it was copied".into(),
        ));
    }
    Ok(copy)
}

/// Compares two files in blocks, so a large database is not held in memory.
fn same_contents(left: &Path, right: &Path) -> std::io::Result<bool> {
    use std::io::{BufRead, BufReader};

    let open = |path| std::fs::File::open(path).map(|file| BufReader::with_capacity(1 << 16, file));
    let (mut left, mut right) = (open(left)?, open(right)?);
    loop {
        let (a, b) = (left.fill_buf()?, right.fill_buf()?);
        let length = a.len().min(b.len());
        if length == 0 {
            return Ok(a.is_empty() && b.is_empty());
        }
        if a[..length] != b[..length] {
            return Ok(false);
        }
        left.consume(length);
        right.consume(length);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_copy_does_not_call_the_data_invalid() {
        let error = copy_database(Path::new("source.sqlite"), Path::new("/"))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("(the destination has no folder)"), "{error}");
        assert_eq!(error.matches("invalid data").count(), 1, "{error}");
    }

    #[test]
    fn same_contents_compares_every_block() {
        let folder = tempfile::tempdir().unwrap();
        let (left, right) = (folder.path().join("left"), folder.path().join("right"));
        let mut data = vec![7u8; 200_000];
        std::fs::write(&left, &data).unwrap();
        std::fs::write(&right, &data).unwrap();
        assert!(same_contents(&left, &right).unwrap());

        data[199_999] = 8;
        std::fs::write(&right, &data).unwrap();
        assert!(!same_contents(&left, &right).unwrap());

        std::fs::write(&right, &data[..199_999]).unwrap();
        assert!(!same_contents(&left, &right).unwrap());
    }
}
