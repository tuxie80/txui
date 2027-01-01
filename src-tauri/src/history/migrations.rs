/// SQLite schema migrations and builtin SQL template seeding for `history.db`.
///
/// Uses `PRAGMA user_version` so an already-migrated database skips all DDL on
/// startup instead of executing 35+ statements on every launch. Whenever a new
/// schema change or builtin SQL template ships, bump `SCHEMA_VERSION`.
use anyhow::Result;
use sqlx::{Row, SqlitePool};

pub(super) const SCHEMA_VERSION: i64 = 1;

/// Rolling cap on audit_log rows — same order as query_history, and the same
/// rolling-bound semantics (enforced by the `audit_log_retention` trigger
/// installed in migrate, amortized one insert in AUDIT_PRUNE_EVERY). The audit
/// log is the store a user would LEAST want silently truncated, so the cap is
/// the generous one: 100k statements is months of interactive use, and the
/// alternative is the unbounded growth the galera poll used to feed.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const MAX_AUDIT_ROWS: i64 = 100_000;

/// See HISTORY_PRUNE_EVERY — same amortization, for the trigger's WHEN clause.
const AUDIT_PRUNE_EVERY: i64 = 256;

/// The audit retention trigger's SQL, parameterized so the store test can
/// exercise the mechanism without inserting 100 001 rows.
///
/// A trigger rather than a call in the insert paths: frontend actions and
/// backend lifecycle/rehearsal work all share the same store, and a cap every
/// caller must remember to apply is a cap that eventually
/// isn't. The WHEN clause is the amortization — NEW.id is the fresh rowid, so
/// the prune fires on a fixed cadence with no shared state.
pub(super) fn audit_retention_trigger_sql(cap: i64, every: i64) -> String {
    format!(
        "CREATE TRIGGER IF NOT EXISTS audit_log_retention AFTER INSERT ON audit_log \
         WHEN NEW.id % {every} = 0 \
         BEGIN \
             DELETE FROM audit_log WHERE id <= \
                 (SELECT id FROM audit_log ORDER BY id DESC LIMIT 1 OFFSET {cap}); \
         END"
    )
}

/// Check whether `column` already exists on `table` via `PRAGMA table_info`.
/// `table` must be a static identifier literal from this module.
async fn column_exists(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    column: &str,
) -> Result<bool> {
    let sql = format!("PRAGMA table_info({table})");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().any(|r| r.get::<String, _>("name") == column))
}

/// Run an `ALTER TABLE … ADD COLUMN …` only when the column does not exist yet,
/// so genuine SQLite failures are propagated instead of swallowed.
pub(super) async fn ensure_column(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    column: &str,
    ddl: &str,
) -> Result<()> {
    if !column_exists(tx, table, column).await? {
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<()> {
    let current_version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(pool)
        .await?;
    if current_version >= SCHEMA_VERSION {
        return Ok(());
    }

    // One transaction for the whole migration: each statement used to be its
    // own autocommit, ~35 of them on every launch.
    let mut tx = pool.begin().await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS query_history (
            id             INTEGER PRIMARY KEY AUTOINCREMENT,
            connection_id  TEXT    NOT NULL,
            engine         TEXT    NOT NULL,
            sql            TEXT    NOT NULL,
            execution_ms   INTEGER NOT NULL DEFAULT 0,
            rows_returned  INTEGER NOT NULL DEFAULT 0,
            error          TEXT,
            created_at     TEXT    NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_history_conn ON query_history(connection_id, created_at DESC)",
    )
    .execute(&mut *tx)
    .await?;

    // The connection-less search branches order by created_at alone — without
    // this, per-keystroke history search was a full-table scan + sort.
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_history_created ON query_history(created_at DESC)",
    )
    .execute(&mut *tx)
    .await?;

    // Multi-server execution log: one run + one row per target server
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS multi_runs (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            sql        TEXT    NOT NULL,
            total      INTEGER NOT NULL,
            ok_count   INTEGER NOT NULL DEFAULT 0,
            err_count  INTEGER NOT NULL DEFAULT 0,
            total_ms   INTEGER NOT NULL DEFAULT 0,
            created_at TEXT    NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS multi_run_results (
            id              INTEGER PRIMARY KEY AUTOINCREMENT,
            run_id          INTEGER NOT NULL,
            connection_id   TEXT    NOT NULL,
            connection_name TEXT    NOT NULL,
            ok              INTEGER NOT NULL,
            rows_returned   INTEGER NOT NULL DEFAULT 0,
            rows_affected   INTEGER,
            execution_ms    INTEGER NOT NULL DEFAULT 0,
            error           TEXT
        )",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_multi_results_run ON multi_run_results(run_id)",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_multi_results_conn_run ON multi_run_results(connection_id, run_id)",
    )
    .execute(&mut *tx)
    .await?;

    // Audit log: one row per executed statement — proofs for who/what/when
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS audit_log (
            id              INTEGER PRIMARY KEY AUTOINCREMENT,
            started_at      TEXT    NOT NULL,
            ended_at        TEXT    NOT NULL,
            duration_ms     INTEGER NOT NULL,
            connection_name TEXT    NOT NULL,
            db_user         TEXT    NOT NULL DEFAULT '',
            engine          TEXT    NOT NULL,
            ok              INTEGER NOT NULL,
            rows_out        INTEGER NOT NULL DEFAULT 0,
            rows_affected   INTEGER,
            error           TEXT,
            sql             TEXT    NOT NULL
        )",
    )
    .execute(&mut *tx)
    .await?;

    // Attribution added after the table shipped, checked via PRAGMA table_info
    // before running ALTER TABLE so real SQLite errors are never masked.
    //
    // Why each column exists: an audit line that says only *what* ran cannot
    // answer the question people actually bring to an audit log — which tab,
    // against which database, as part of which run, and was it something the
    // user typed or something a panel did on its own.
    for (table, column, ddl) in [
        // Groups the statements of one Run into a single unit, so a 10-statement
        // script reads as one run rather than ten unrelated rows.
        ("audit_log", "run_id", "ALTER TABLE audit_log ADD COLUMN run_id TEXT NOT NULL DEFAULT ''"),
        ("audit_log", "stmt_index", "ALTER TABLE audit_log ADD COLUMN stmt_index INTEGER"),
        ("audit_log", "stmt_total", "ALTER TABLE audit_log ADD COLUMN stmt_total INTEGER"),
        // Which connection instance and which tab within it.
        ("audit_log", "session_id", "ALTER TABLE audit_log ADD COLUMN session_id TEXT NOT NULL DEFAULT ''"),
        ("audit_log", "tab_title", "ALTER TABLE audit_log ADD COLUMN tab_title TEXT NOT NULL DEFAULT ''"),
        // The database/schema in effect — the same statement means different
        // things against two schemas, and without this the row cannot say which.
        ("audit_log", "database", "ALTER TABLE audit_log ADD COLUMN database TEXT NOT NULL DEFAULT ''"),
        // What initiated it: editor, browser, panel, shell, kill, datagen.
        ("audit_log", "source", "ALTER TABLE audit_log ADD COLUMN source TEXT NOT NULL DEFAULT 'editor'"),
        // A stable class for the failure, from apperror::ErrorCode.
        ("audit_log", "error_code", "ALTER TABLE audit_log ADD COLUMN error_code TEXT NOT NULL DEFAULT ''"),
        // The server's own error number — 1146, 42P01 — and its SQLSTATE.
        ("audit_log", "db_code", "ALTER TABLE audit_log ADD COLUMN db_code TEXT NOT NULL DEFAULT ''"),
        // Same two on a fleet run.
        ("multi_run_results", "error_code", "ALTER TABLE multi_run_results ADD COLUMN error_code TEXT NOT NULL DEFAULT ''"),
        ("multi_run_results", "db_code", "ALTER TABLE multi_run_results ADD COLUMN db_code TEXT NOT NULL DEFAULT ''"),
        ("audit_log", "sqlstate", "ALTER TABLE audit_log ADD COLUMN sqlstate TEXT NOT NULL DEFAULT ''"),
    ] {
        ensure_column(&mut tx, table, column, ddl).await?;
    }

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_audit_started ON audit_log(started_at DESC)",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_audit_conn_started ON audit_log(connection_name, started_at DESC)",
    )
    .execute(&mut *tx)
    .await?;

    // Pulling one run out of a long audit log is the commonest lookup after
    // "what happened at 14:03", and a scan over every statement ever run is a
    // visible pause once the table is large.
    sqlx::query("CREATE INDEX IF NOT EXISTS idx_audit_run ON audit_log(run_id)")
        .execute(&mut *tx)
        .await?;

    // Counting failures by class over a time range is the whole reason the
    // column exists; without this it is a scan of every row ever written.
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_audit_error_code \
         ON audit_log(error_code, started_at DESC) WHERE error_code <> ''",
    )
    .execute(&mut *tx)
    .await?;

    // Retention cap — see MAX_AUDIT_ROWS / audit_retention_trigger_sql for why
    // this is a trigger and not a call in the insert paths. AssertSqlSafe: the
    // SQL is generated from two integer constants.
    sqlx::query(sqlx::AssertSqlSafe(audit_retention_trigger_sql(
        MAX_AUDIT_ROWS,
        AUDIT_PRUNE_EVERY,
    )))
    .execute(&mut *tx)
    .await?;

    // Saved queries / snippets
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS saved_queries (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            name       TEXT    NOT NULL,
            folder     TEXT    NOT NULL DEFAULT '',
            sql        TEXT    NOT NULL,
            created_at TEXT    NOT NULL DEFAULT (datetime('now')),
            updated_at TEXT    NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut *tx)
    .await?;

    // Stored SQL templates (`?name` editor expansion). `body` uses CodeMirror
    // snippet syntax (${1} tabstop / ${1:default} / ${0} final) stored raw.
    // `builtin` marks seeded rows; see seed_sql_templates for why deleting one
    // is permanent even though seeding runs on migration upgrades.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS sql_templates (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            name        TEXT    UNIQUE NOT NULL,
            engine      TEXT,
            description TEXT    NOT NULL DEFAULT '',
            body        TEXT    NOT NULL,
            builtin     INTEGER NOT NULL DEFAULT 0,
            created_at  TEXT    NOT NULL DEFAULT (datetime('now')),
            updated_at  TEXT    NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut *tx)
    .await?;

    // QAN-style digest snapshots (pg_stat_statements / performance_schema
    // digests): a header per saved snapshot plus one row per digest.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS digest_snapshots (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            connection_id TEXT    NOT NULL,
            engine        TEXT    NOT NULL,
            label         TEXT    NOT NULL DEFAULT '',
            created_at    TEXT    NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_digest_snaps_conn \
         ON digest_snapshots(connection_id, created_at DESC)",
    )
    .execute(&mut *tx)
    .await?;

    // Normalized statement texts, deduped by (connection, digest).
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS digest_texts (
            connection_id TEXT NOT NULL,
            digest_id     TEXT NOT NULL,
            query_text    TEXT NOT NULL,
            PRIMARY KEY (connection_id, digest_id)
        )",
    )
    .execute(&mut *tx)
    .await?;

    // Cumulative counters per digest per snapshot.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS digest_snapshot_rows (
            id               INTEGER PRIMARY KEY AUTOINCREMENT,
            snapshot_id      INTEGER NOT NULL REFERENCES digest_snapshots(id) ON DELETE CASCADE,
            digest_id        TEXT    NOT NULL,
            calls            INTEGER NOT NULL,
            total_ms         REAL    NOT NULL,
            mean_ms          REAL    NOT NULL DEFAULT 0,
            rows_total       INTEGER NOT NULL DEFAULT 0,
            shared_blks_hit  INTEGER NOT NULL DEFAULT 0,
            shared_blks_read INTEGER NOT NULL DEFAULT 0
        )",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_digest_rows_snap ON digest_snapshot_rows(snapshot_id)",
    )
    .execute(&mut *tx)
    .await?;

    // The dead-text cleanup correlates on digest_id; without this it scans
    // every snapshot row of the connection on each save.
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_digest_rows_digest ON digest_snapshot_rows(digest_id)",
    )
    .execute(&mut *tx)
    .await?;

    // Deadlock events: one row per detected deadlock.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS deadlock_events (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            connection_id TEXT    NOT NULL,
            engine        TEXT    NOT NULL,
            detected_at   TEXT    NOT NULL DEFAULT '',
            victim        TEXT    NOT NULL DEFAULT '',
            txn_count     INTEGER NOT NULL DEFAULT 0,
            raw           TEXT    NOT NULL,
            parsed        TEXT    NOT NULL DEFAULT '',
            created_at    TEXT    NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_deadlock_conn \
         ON deadlock_events(connection_id, created_at DESC)",
    )
    .execute(&mut *tx)
    .await?;

    // Historical long-query captures remain in their table for incident_timeline.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS long_query_events (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            connection_id TEXT    NOT NULL,
            engine        TEXT    NOT NULL,
            db_user       TEXT    NOT NULL DEFAULT '',
            host          TEXT    NOT NULL DEFAULT '',
            db            TEXT    NOT NULL DEFAULT '',
            age_secs      INTEGER NOT NULL DEFAULT 0,
            sql           TEXT    NOT NULL,
            created_at    TEXT    NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_long_query_conn \
         ON long_query_events(connection_id, created_at DESC)",
    )
    .execute(&mut *tx)
    .await?;

    // Galera events: one row per wsrep state transition.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS galera_events (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            connection_id TEXT    NOT NULL,
            engine        TEXT    NOT NULL,
            event_type    TEXT    NOT NULL,
            summary       TEXT    NOT NULL,
            detail        TEXT    NOT NULL DEFAULT '',
            ok            INTEGER NOT NULL DEFAULT 1,
            created_at    TEXT    NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_galera_events_conn \
         ON galera_events(connection_id, created_at DESC)",
    )
    .execute(&mut *tx)
    .await?;

    // Migration scratch & deployment registry tables.
    super::migration_registry::migrate_tables(&mut tx).await?;

    // Seed curated SQL templates atomically within the migration transaction.
    seed_sql_templates(&mut tx).await?;

    sqlx::query(sqlx::AssertSqlSafe(format!(
        "PRAGMA user_version = {SCHEMA_VERSION}"
    )))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(())
}

/// Every curated template that has ever shipped, in shipping order.
///
/// Append only. `LEGACY_SEEDED` below records how far this list had got when
/// per-name seed tracking was introduced, so entries before that point are not
/// re-inserted for anyone who had already deleted them.
const BUILTINS: &[(&str, Option<&str>, &str, &str)] = &[
    (
        "processlist",
        Some("mysql"),
        "Sessions by user",
        "SELECT * FROM information_schema.PROCESSLIST WHERE USER = '${1}' ORDER BY TIME DESC;",
    ),
    (
        "longqueries",
        Some("mysql"),
        "Queries running longer than N seconds",
        "SELECT * FROM information_schema.PROCESSLIST WHERE COMMAND = 'Query' AND TIME > ${1:60} ORDER BY TIME DESC;",
    ),
    (
        "locks",
        Some("mysql"),
        "Current InnoDB locks",
        "SELECT * FROM performance_schema.data_locks WHERE OBJECT_SCHEMA = '${1}' ORDER BY THREAD_ID;",
    ),
    (
        "tablestats",
        Some("mysql"),
        "Table sizes in a schema",
        "SELECT TABLE_NAME, TABLE_ROWS, ROUND(DATA_LENGTH/1048576) AS data_mb, ROUND(INDEX_LENGTH/1048576) AS index_mb FROM information_schema.TABLES WHERE TABLE_SCHEMA = '${1}' ORDER BY DATA_LENGTH DESC;",
    ),
    (
        "activity",
        Some("postgres"),
        "Active queries with duration",
        "SELECT pid, usename, state, wait_event, now() - query_start AS duration, query FROM pg_stat_activity WHERE state = 'active' AND pid <> pg_backend_pid() ORDER BY duration DESC;",
    ),
    (
        "pglocks",
        Some("postgres"),
        "Locks not yet granted (waiters)",
        "SELECT * FROM pg_locks WHERE NOT GRANTED;",
    ),
    // ── added after per-name seed tracking ──
    (
        "stats",
        Some("mysql"),
        "InnoDB persistent stats for one table",
        "SELECT * FROM mysql.innodb_table_stats WHERE table_name = '${1}';",
    ),
];

/// The builtins that existed before `seeded_templates` did. On the first start
/// after the upgrade these are marked as already-seeded rather than inserted,
/// which is what stops a builtin the user deleted long ago from coming back.
const LEGACY_SEEDED: &[&str] = &[
    "processlist",
    "longqueries",
    "locks",
    "tablestats",
    "activity",
    "pglocks",
];

/// Curated starter templates.
///
/// A template is inserted the first time its name is seen and never again, so
/// deleting a builtin is permanent — but a builtin added in a later release
/// still reaches installs that already have a populated table (when
/// `SCHEMA_VERSION` is bumped).
async fn seed_sql_templates(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    let fresh_db: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sql_templates")
        .fetch_one(&mut **tx)
        .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS seeded_templates (
            name      TEXT PRIMARY KEY,
            seeded_at TEXT NOT NULL DEFAULT (datetime('now'))
        )",
    )
    .execute(&mut **tx)
    .await?;

    // Backfill: an existing install (templates present, nothing tracked yet)
    // has already had every legacy builtin offered to it once.
    let tracked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM seeded_templates")
        .fetch_one(&mut **tx)
        .await?;
    if tracked == 0 && fresh_db > 0 {
        for name in LEGACY_SEEDED {
            sqlx::query("INSERT OR IGNORE INTO seeded_templates (name) VALUES (?)")
                .bind(name)
                .execute(&mut **tx)
                .await?;
        }
    }

    for (name, engine, description, body) in BUILTINS {
        let seen: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM seeded_templates WHERE name = ?")
                .bind(name)
                .fetch_one(&mut **tx)
                .await?;
        if seen > 0 {
            continue;
        }

        // INSERT OR IGNORE: a user template may already own this name, and
        // their version must win over ours.
        sqlx::query(
            "INSERT OR IGNORE INTO sql_templates (name, engine, description, body, builtin)
             VALUES (?, ?, ?, ?, 1)",
        )
        .bind(name)
        .bind(engine)
        .bind(description)
        .bind(body)
        .execute(&mut **tx)
        .await?;
        sqlx::query("INSERT OR IGNORE INTO seeded_templates (name) VALUES (?)")
            .bind(name)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod migration_tests {
    use super::SCHEMA_VERSION;
    use crate::history;

    /// The audit-log migration has to run against a database that already has
    /// rows in it, which is the case that never gets exercised by a fresh
    /// install. `error_code` arrives as an ALTER with a default, so old rows
    /// must come back readable and be excluded from failure counts rather than
    /// bucketed as a class of their own.
    #[tokio::test]
    async fn error_code_is_added_to_a_database_that_already_has_rows() {
        let dir = std::env::temp_dir().join(format!("txui_hist_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // A database at the previous shape, with a row in it.
        let store = history::open(&dir).await.expect("first open");
        {
            let pool = &store;
            sqlx::query(
                "INSERT INTO audit_log \
                (started_at, ended_at, duration_ms, connection_name, db_user, engine, ok, \
                 rows_out, rows_affected, error, sql) \
                 VALUES ('t','t',1,'c','u','mysql',0,0,NULL,'Lost connection','SELECT 1')",
            )
            .execute(pool)
            .await
            .expect("insert old-shape row");
        }
        store.close().await;

        // Re-opening succeeds cleanly without aborting on already-present columns.
        let store2 = history::open(&dir).await.expect("second open");
        let pool = &store2;
        let (code, err): (String, String) = sqlx::query_as(
            "SELECT error_code, error FROM audit_log ORDER BY id DESC LIMIT 1",
        )
        .fetch_one(pool)
        .await
        .expect("row survived the migration");
        assert_eq!(
            code, "",
            "an existing row must default to no class, not a wrong one"
        );
        assert_eq!(err, "Lost connection", "the prose must survive");

        store2.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn migration_scratch_sha256_upgrade_and_unique_rehearsal_claim() {
        let dir = std::env::temp_dir().join(format!("txui_hist_mig_h6_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Simulate an older history.db whose migration_scratch lacked sql_sha256
        // and whose migration_deployment lacked UNIQUE(rehearsal_run_key).
        {
            let opts = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(dir.join("history.db"))
                .create_if_missing(true);
            let legacy = sqlx::SqlitePool::connect_with(opts).await.unwrap();
            sqlx::query(
                "CREATE TABLE migration_scratch (
                    run_key TEXT PRIMARY KEY, session_id TEXT NOT NULL, connection_id TEXT NOT NULL,
                    engine TEXT NOT NULL, name TEXT NOT NULL, status TEXT NOT NULL, error TEXT,
                    created_at TEXT NOT NULL DEFAULT (datetime('now')),
                    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
                )",
            )
            .execute(&legacy)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO migration_scratch (run_key, session_id, connection_id, engine, name, status)
                 VALUES ('rk1', 's1', 'c1', 'mysql', 'txui_mig_old', 'executed')",
            )
            .execute(&legacy)
            .await
            .unwrap();
            sqlx::query(
                "CREATE TABLE migration_deployment (
                    run_key TEXT PRIMARY KEY, session_id TEXT NOT NULL, connection_id TEXT NOT NULL,
                    source_connection_id TEXT NOT NULL, rehearsal_run_key TEXT NOT NULL,
                    database_name TEXT NOT NULL, engine TEXT NOT NULL, sql_sha256 TEXT NOT NULL,
                    status TEXT NOT NULL, error TEXT,
                    created_at TEXT NOT NULL DEFAULT (datetime('now')),
                    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
                )",
            )
            .execute(&legacy)
            .await
            .unwrap();
            legacy.close().await;
        }

        let store = history::open(&dir).await.expect("upgrade open");
        let sha: Option<String> = sqlx::query_scalar(
            "SELECT sql_sha256 FROM migration_scratch WHERE run_key = 'rk1'",
        )
        .fetch_one(&store)
        .await
        .expect("sql_sha256 column exists");
        assert!(sha.is_none());

        sqlx::query(
            "INSERT INTO migration_deployment
             (run_key, session_id, connection_id, source_connection_id, rehearsal_run_key,
              database_name, engine, sql_sha256, status)
             VALUES ('dep1', 's1', 'c1', 'c1', 'rk1', 'db', 'mysql', 'abc', 'deploying')",
        )
        .execute(&store)
        .await
        .expect("first claim succeeds");

        let dup = sqlx::query(
            "INSERT INTO migration_deployment
             (run_key, session_id, connection_id, source_connection_id, rehearsal_run_key,
              database_name, engine, sql_sha256, status)
             VALUES ('dep2', 's1', 'c1', 'c1', 'rk1', 'db', 'mysql', 'abc', 'deploying')",
        )
        .execute(&store)
        .await;
        assert!(
            dup.is_err(),
            "duplicate rehearsal_run_key must violate unique index"
        );

        store.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn user_version_is_stamped_and_reopen_skips_ddl() {
        let dir =
            std::env::temp_dir().join(format!("txui_hist_uv_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // First open creates schema and stamps PRAGMA user_version = SCHEMA_VERSION.
        let store = history::open(&dir).await.expect("first open");
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&store)
            .await
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION, "user_version must be stamped");

        history::insert(&store, "c1", "mysql", "SELECT 42", 12, 1, None)
            .await
            .expect("insert history row");
        // Drop the retention trigger as a sentinel: if migrate() re-ran DDL on
        // reopen, the trigger would be recreated; skipping DDL leaves it absent.
        sqlx::query("DROP TRIGGER audit_log_retention")
            .execute(&store)
            .await
            .unwrap();
        store.close().await;

        // Reopen: must succeed, skip DDL, keep user_version, and preserve all data.
        let store2 = history::open(&dir).await.expect("second open");
        let version2: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&store2)
            .await
            .unwrap();
        assert_eq!(version2, SCHEMA_VERSION);

        let trigger_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = 'audit_log_retention'",
        )
        .fetch_one(&store2)
        .await
        .unwrap();
        assert_eq!(
            trigger_count, 0,
            "re-opening an already-migrated DB must skip DDL statements"
        );

        let rows = history::search(&store2, Some("c1"), None, 10)
            .await
            .expect("search preserved data");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].sql, "SELECT 42");

        store2.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
