/// Schema migrations and registry DDL for migration rehearsal scratch and
/// deployment claim tracking (`migration_scratch`, `migration_deployment`).
use anyhow::Result;

use super::migrations::ensure_column;

/// Create and upgrade the migration scratch & deployment registry tables inside
/// the caller's migration transaction.
pub(super) async fn migrate_tables(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS migration_scratch (
            run_key       TEXT PRIMARY KEY,
            session_id    TEXT NOT NULL,
            connection_id TEXT NOT NULL,
            engine        TEXT NOT NULL,
            name          TEXT NOT NULL,
            status        TEXT NOT NULL,
            error         TEXT,
            sql_sha256    TEXT,
            created_at    TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at    TEXT NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut **tx)
    .await?;

    ensure_column(
        tx,
        "migration_scratch",
        "sql_sha256",
        "ALTER TABLE migration_scratch ADD COLUMN sql_sha256 TEXT",
    )
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_migration_scratch_status
         ON migration_scratch(status, updated_at DESC)",
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS migration_deployment (
            run_key              TEXT PRIMARY KEY,
            session_id           TEXT NOT NULL,
            connection_id        TEXT NOT NULL,
            source_connection_id TEXT NOT NULL,
            rehearsal_run_key    TEXT NOT NULL UNIQUE,
            database_name        TEXT NOT NULL,
            engine               TEXT NOT NULL,
            sql_sha256           TEXT NOT NULL,
            status               TEXT NOT NULL,
            error                TEXT,
            created_at           TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at           TEXT NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_migration_deployment_rehearsal_run_key
         ON migration_deployment(rehearsal_run_key)",
    )
    .execute(&mut **tx)
    .await?;

    Ok(())
}
