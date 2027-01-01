//! Optional indexes must not make the database unreadable by older builds.
use sha2::{Digest, Sha384};
use sqlx::{
    migrate::{MigrateError, Migrator},
    Executor, SqlitePool,
};

const INDEX_VERSION: i64 = 20261214000000;
// Keep these scripts byte-for-byte stable. SQLx used their SHA-384 checksums.
const CORE: &str = include_str!("indexes/core.sql");
const SPEAKERS: &str = include_str!("indexes/speakers.sql");

pub(super) async fn core(pool: &SqlitePool) -> sqlx::Result<()> {
    initialize(pool, &sqlx::migrate!("./migrations"), CORE).await
}

pub(super) async fn speakers(pool: &SqlitePool) -> sqlx::Result<()> {
    initialize(pool, &sqlx::migrate!("./speaker-migrations"), SPEAKERS).await
}

async fn initialize(
    pool: &SqlitePool,
    migrations: &Migrator,
    indexes: &'static str,
) -> sqlx::Result<()> {
    match migrations.run(pool).await {
        Ok(()) => {
            pool.execute(indexes).await?;
        }
        Err(MigrateError::VersionMissing(INDEX_VERSION)) => {
            // Early PR builds recorded these indexes as schema changes. Retire
            // only the exact successful entry, and roll back if validation fails.
            let mut tx = pool.begin().await?;
            sqlx::query(
                "DELETE FROM _sqlx_migrations WHERE version = ? AND success = 1 AND checksum = ?",
            )
            .bind(INDEX_VERSION)
            .bind(Sha384::digest(indexes.as_bytes()).to_vec())
            .execute(&mut *tx)
            .await?;
            migrations
                .run_direct(&mut *tx)
                .await
                .map_err(migration_error)?;
            tx.execute(indexes).await?;
            tx.commit().await?;
        }
        Err(error) => return Err(migration_error(error)),
    }
    Ok(())
}

fn migration_error(error: MigrateError) -> sqlx::Error {
    if let MigrateError::VersionMissing(version) = error {
        log::error!("Unsupported database migration {version}");
        return sqlx::Error::Protocol(
            "This database was updated by another version of Meetily Branch. Open it with the version that last updated it or a newer compatible version. Keep the existing database files.".into(),
        );
    }
    error.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::migrate::{Migrate, Migration, MigrationType};

    async fn apply(pool: &SqlitePool, version: i64, sql: &'static str) {
        let migration = Migration::new(
            version,
            "test".into(),
            MigrationType::Simple,
            sql.into(),
            false,
        );
        pool.acquire()
            .await
            .unwrap()
            .apply(&migration)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn old_build_can_reopen_both_stores_after_upgrade_and_fresh_install() {
        for (schema, indexes, name) in [
            (
                sqlx::migrate!("./migrations"),
                CORE,
                "idx_meetings_created_at",
            ),
            (
                sqlx::migrate!("./speaker-migrations"),
                SPEAKERS,
                "idx_speaker_segments_profile",
            ),
        ] {
            let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
            initialize(&pool, &schema, indexes).await.unwrap();
            schema.run(&pool).await.unwrap();
            apply(&pool, INDEX_VERSION, indexes).await;
            assert!(matches!(
                schema.run(&pool).await,
                Err(MigrateError::VersionMissing(INDEX_VERSION))
            ));
            initialize(&pool, &schema, indexes).await.unwrap();
            schema.run(&pool).await.unwrap();
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM sqlite_master WHERE type='index' AND name=?",
            )
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(count, 1);
        }
    }

    #[tokio::test]
    async fn unsupported_changes_keep_history_and_explain_how_to_reopen() {
        for sql in [CORE, "SELECT 1"] {
            let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
            core(&pool).await.unwrap();
            apply(&pool, INDEX_VERSION, sql).await;
            if sql == CORE {
                apply(&pool, INDEX_VERSION + 1, "SELECT 2").await;
            }
            let error = core(&pool).await.unwrap_err();
            assert!(error.to_string().contains("newer compatible version"));
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version >= ?")
                    .bind(INDEX_VERSION)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(count, if sql == CORE { 2 } else { 1 });
        }
    }
}
