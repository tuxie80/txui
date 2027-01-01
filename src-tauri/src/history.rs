/// Query history stored in an in-process SQLite database.
/// Kept simple: no ORM, raw sqlx queries.
mod digests;
mod incidents;
mod migration_registry;
mod migrations;
mod queries;

use anyhow::Result;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

#[allow(unused_imports)]
pub use digests::{
    delete_digest_snapshot, diff_digest_rows, get_digest_snapshot, list_digest_snapshots,
    save_digest_snapshot, DigestDelta, DigestRowIn, DigestSnapshotMeta, DigestSnapshotStored,
    StoredDigestRow,
};
#[allow(unused_imports)]
pub use incidents::{
    delete_deadlock_event, get_deadlock_event, list_deadlock_events, list_galera_events,
    record_deadlock_event, record_galera_event, DeadlockEvent, DeadlockEventMeta, GaleraEvent,
};
#[allow(unused_imports)]
pub use queries::{
    clear_connection, delete_entry, digest_stats, fingerprint_sql, insert, search, DigestStats,
    HistoryEntry,
};

/// Shared history store handle.
///
/// The pool itself — no mutex. `SqlitePool` is `Sync + Clone` and already
/// serialises (max_connections = 1), so the old `Arc<Mutex<SqlitePool>>` added
/// nothing but contention: every hot-path history/audit insert stalled behind
/// whatever slow read held the lock (a 5 000-row digest scan, an audit LIKE).
/// Multi-statement atomicity, where needed, uses explicit SQLite transactions
/// (`pool.begin()`), which the write sites already do.
pub type HistoryStore = SqlitePool;

pub async fn open(data_dir: &std::path::Path) -> Result<HistoryStore> {
    let db_path = data_dir.join("history.db");
    // WAL + synchronous=NORMAL, applied to every pooled connection: history
    // writes ride on the query critical path, and SQLite's defaults (rollback
    // journal + synchronous=FULL) fsync on every commit. The same settings
    // db/sqlite.rs gives a freshly created user file.
    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5))
        .foreign_keys(true);
    // WAL allows concurrent readers alongside a writer; busy_timeout avoids
    // spurious SQLITE_BUSY under brief write contention. (open_in_memory stays
    // at max_connections = 1 because SQLite :memory: creates a distinct DB per
    // connection.)
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(opts)
        .await?;
    migrations::migrate(&pool).await?;
    Ok(pool)
}

/// In-memory fallback store: same schema, nothing persisted. The startup path
/// uses it when history.db cannot be opened (corruption, a stale WAL from a
/// crashed second instance) — running with amnesiac history beats panicking
/// before any window exists (WP-10 10.4).
pub async fn open_in_memory() -> Result<HistoryStore> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().in_memory(true))
        .await?;
    migrations::migrate(&pool).await?;
    Ok(pool)
}
