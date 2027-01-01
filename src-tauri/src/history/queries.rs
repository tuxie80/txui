/// Query history CRUD, retention pruning, statement fingerprinting, and
/// per-statement digest statistics.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::Row;

use super::HistoryStore;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id:            i64,
    pub connection_id: String,
    pub engine:        String,
    pub sql:           String,
    pub execution_ms:  i64,
    pub rows_returned: i64,
    pub error:         Option<String>,
    pub created_at:    String,
}

/// Rolling cap on query_history rows. The table used to grow without bound
/// (the old comment admitted it) — the oldest roll off past the cap, the same
/// trade the digest/deadlock stores in this file make. Generous: at a few
/// hundred bytes a row this is tens of MB, and the digest lookup only ever
/// scans the newest DIGEST_SCAN_ROWS anyway.
const MAX_HISTORY_ROWS: i64 = 100_000;

/// Amortization for the retention prune: the OFFSET-subquery delete scans the
/// cap on the rowid btree, so running it on EVERY insert taxes every executed
/// statement. One insert in HISTORY_PRUNE_EVERY pays it instead; between fires
/// the table overshoots the cap by at most HISTORY_PRUNE_EVERY - 1 rows and
/// then converges — the cap is a rolling bound, not a hard wall.
const HISTORY_PRUNE_EVERY: i64 = 256;

pub async fn insert(
    store: &HistoryStore,
    connection_id: &str,
    engine: &str,
    sql: &str,
    execution_ms: i64,
    rows_returned: i64,
    error: Option<&str>,
) -> Result<i64> {
    insert_capped(
        store,
        connection_id,
        engine,
        sql,
        execution_ms,
        rows_returned,
        error,
        MAX_HISTORY_ROWS,
        HISTORY_PRUNE_EVERY,
    )
    .await
}

/// `cap` is a parameter so the retention test does not have to insert 100 001
/// rows to see one roll off (the digest-snapshot store's pattern); same for
/// `prune_every` — a test passes 1 for the strict, every-insert behaviour.
#[allow(clippy::too_many_arguments)]
async fn insert_capped(
    store: &HistoryStore,
    connection_id: &str,
    engine: &str,
    sql: &str,
    execution_ms: i64,
    rows_returned: i64,
    error: Option<&str>,
    cap: i64,
    prune_every: i64,
) -> Result<i64> {
    let pool = store;
    let id = sqlx::query(
        "INSERT INTO query_history (connection_id, engine, sql, execution_ms, rows_returned, error)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(connection_id)
    .bind(engine)
    .bind(sql)
    .bind(execution_ms)
    .bind(rows_returned)
    .bind(error)
    .execute(pool)
    .await?
    .last_insert_rowid();
    // Retention: delete everything older than the cap-th newest row. With
    // fewer rows the subquery yields NULL and `id <= NULL` matches nothing.
    // Amortized by rowid cadence (see HISTORY_PRUNE_EVERY): no shared state,
    // and deterministic for a given table.
    if prune_every <= 1 || id % prune_every == 0 {
        sqlx::query(
            "DELETE FROM query_history WHERE id <= \
             (SELECT id FROM query_history ORDER BY id DESC LIMIT 1 OFFSET ?)",
        )
        .bind(cap)
        .execute(pool)
        .await?;
    }
    Ok(id)
}

pub async fn search(
    store: &HistoryStore,
    connection_id: Option<&str>,
    query: Option<&str>,
    limit: i64,
) -> Result<Vec<HistoryEntry>> {
    let pool = store;

    let rows = match (connection_id, query) {
        (Some(cid), Some(q)) => {
            let pattern = format!("%{}%", q);
            sqlx::query(
                "SELECT id, connection_id, engine, sql, execution_ms, rows_returned, error, created_at \
                 FROM query_history WHERE connection_id = ? AND sql LIKE ? \
                 ORDER BY created_at DESC LIMIT ?",
            )
            .bind(cid)
            .bind(pattern)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        (Some(cid), None) => {
            sqlx::query(
                "SELECT id, connection_id, engine, sql, execution_ms, rows_returned, error, created_at \
                 FROM query_history WHERE connection_id = ? \
                 ORDER BY created_at DESC LIMIT ?",
            )
            .bind(cid)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        (None, Some(q)) => {
            let pattern = format!("%{}%", q);
            sqlx::query(
                "SELECT id, connection_id, engine, sql, execution_ms, rows_returned, error, created_at \
                 FROM query_history WHERE sql LIKE ? \
                 ORDER BY created_at DESC LIMIT ?",
            )
            .bind(pattern)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        (None, None) => {
            sqlx::query(
                "SELECT id, connection_id, engine, sql, execution_ms, rows_returned, error, created_at \
                 FROM query_history ORDER BY created_at DESC LIMIT ?",
            )
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
    };

    Ok(rows
        .iter()
        .map(|r| HistoryEntry {
            id:            r.get(0),
            connection_id: r.get(1),
            engine:        r.get(2),
            sql:           r.get(3),
            execution_ms:  r.get(4),
            rows_returned: r.get(5),
            error:         r.get(6),
            created_at:    r.get(7),
        })
        .collect())
}

pub async fn delete_entry(store: &HistoryStore, id: i64) -> Result<()> {
    let pool = store;
    sqlx::query("DELETE FROM query_history WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn clear_connection(store: &HistoryStore, connection_id: &str) -> Result<()> {
    let pool = store;
    sqlx::query("DELETE FROM query_history WHERE connection_id = ?")
        .bind(connection_id)
        .execute(pool)
        .await?;
    Ok(())
}

// ── Statement fingerprints (per-statement digest stats) ─────────────────────
//
// The gutter tooltip's "ran N× in history · p95 …" line. The frontend
// fingerprints the statement it just ran with utils/slowLogParse.ts
// `fingerprint`; the rows here are fingerprinted with THIS Rust mirror, and
// the two must agree byte-for-byte or the lookup never matches. The parity
// tests at the bottom pin the shared cases — change one side, change both.

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Collapse `IN (?, ?, …)` to `IN (?)` — the last step of the TS fingerprint,
/// applied there before the whitespace collapse, here after it (single spaces
/// make the parse trivial either way, and the result is identical).
fn collapse_in_lists(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let is_in = (chars[i] == 'i' || chars[i] == 'I')
            && matches!(chars.get(i + 1), Some('n') | Some('N'))
            && !out.chars().last().is_some_and(is_word_char);
        if is_in {
            // Try `\s* ( \s* ? ( \s* , \s* ? )* \s* )` — on any mismatch the
            // text is left alone, exactly what the regex does.
            let mut j = i + 2;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if chars.get(j) == Some(&'(') {
                j += 1;
                let mut k = j;
                let mut matched = true;
                let mut done = false;
                while !done {
                    while k < chars.len() && chars[k].is_whitespace() {
                        k += 1;
                    }
                    if chars.get(k) == Some(&'?') {
                        k += 1;
                        while k < chars.len() && chars[k].is_whitespace() {
                            k += 1;
                        }
                        match chars.get(k) {
                            Some(',') => {
                                k += 1;
                            }
                            Some(')') => {
                                k += 1;
                                done = true;
                            }
                            _ => {
                                matched = false;
                                done = true;
                            }
                        }
                    } else {
                        matched = false;
                        done = true;
                    }
                }
                if matched {
                    out.push_str("in (?)");
                    i = k;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Normalize a statement to its digest fingerprint: comments stripped, string
/// and number literals → `?`, IN-lists collapsed, whitespace collapsed,
/// lowercased. Mirrors utils/slowLogParse.ts `fingerprint`.
pub fn fingerprint_sql(sql: &str) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Block comment — unterminated eats the rest, like the regex's
        // non-match leaving the opener literal… except JS `/\*.*?\*/` simply
        // never matches an unterminated block, so keep it literal instead.
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            let mut j = i + 2;
            while j + 1 < chars.len() && !(chars[j] == '*' && chars[j + 1] == '/') {
                j += 1;
            }
            if j + 1 < chars.len() {
                out.push(' ');
                i = j + 2;
            } else {
                out.push('/');
                i += 1;
            }
            continue;
        }
        // Line comment — always runs to the newline or EOF.
        if c == '-' && chars.get(i + 1) == Some(&'-') {
            let mut j = i + 2;
            while j < chars.len() && chars[j] != '\n' {
                j += 1;
            }
            out.push(' ');
            i = j;
            continue;
        }
        // String / quoted literal with backslash escapes. Unterminated: the
        // regex never matched, so the quote stays literal.
        if c == '\'' || c == '"' {
            let mut j = i + 1;
            let mut closed = false;
            while j < chars.len() {
                if chars[j] == '\\' {
                    j += 2;
                    continue;
                }
                if chars[j] == c {
                    closed = true;
                    j += 1;
                    break;
                }
                j += 1;
            }
            if closed {
                out.push('?');
                i = j;
            } else {
                out.push(c);
                i += 1;
            }
            continue;
        }
        // Number literal — `\b\d+(\.\d+)?\b`: a digit run (optionally with a
        // decimal tail) bounded by non-word characters on both ends. `123abc`
        // matches nothing in JS (the trailing boundary fails for every
        // backtrack), so leave it literal here too.
        if c.is_ascii_digit() && !out.chars().last().is_some_and(is_word_char) {
            let mut j = i;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if chars.get(j) == Some(&'.')
                && chars.get(j + 1).is_some_and(|d| d.is_ascii_digit())
            {
                j += 1;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
            }
            if chars.get(j).is_none_or(|&n| !is_word_char(n)) {
                out.push('?');
                i = j;
                continue;
            }
        }
        for lc in c.to_lowercase() {
            out.push(lc);
        }
        i += 1;
    }
    // Whitespace collapse + trim.
    let mut collapsed = String::with_capacity(out.len());
    let mut pending_space = false;
    for c in out.chars() {
        if c.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push(c);
        pending_space = false;
    }
    collapse_in_lists(&collapsed)
}

/// How many recent history rows a digest lookup scans. Fingerprinting is a
/// per-row string pass, so this bounds the lookup's cost on an unbounded
/// table; older runs past the cap simply do not count.
const DIGEST_SCAN_ROWS: i64 = 5000;

/// Digest statistics for one statement fingerprint, from the local query
/// history. snake_case on the wire per the struct-payload convention.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigestStats {
    pub runs:      i64,
    pub avg_ms:    f64,
    pub p95_ms:    i64,
    pub last_seen: String,
}

/// Aggregate the successful runs of one statement shape for a connection.
/// `None` (→ null on the wire) when history holds no run of it — a first-time
/// statement is the common case and must not read as an error.
pub async fn digest_stats(
    store: &HistoryStore,
    connection_id: &str,
    fingerprint: &str,
) -> Result<Option<DigestStats>> {
    let pool = store;
    // Errors are excluded: a statement that keeps failing has a duration
    // distribution of its own, and mixing it into the p95 of the successful
    // runs makes both numbers lie.
    let rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT sql, execution_ms, created_at FROM query_history \
         WHERE connection_id = ? AND error IS NULL \
         ORDER BY id DESC LIMIT ?",
    )
    .bind(connection_id)
    .bind(DIGEST_SCAN_ROWS)
    .fetch_all(pool)
    .await?;

    let target_fp = fingerprint.to_string();
    tokio::task::spawn_blocking(move || {
        let mut times: Vec<i64> = Vec::new();
        let mut last_seen = String::new();
        for (sql, exec_ms, created) in rows {
            if fingerprint_sql(&sql) != target_fp {
                continue;
            }
            times.push(exec_ms);
            // created_at is 'YYYY-MM-DD HH:MM:SS' (UTC) — lexicographic IS
            // chronological on that format, so max() is the latest run.
            if created > last_seen {
                last_seen = created;
            }
        }
        if times.is_empty() {
            return None;
        }

        times.sort_unstable();
        let runs = times.len() as i64;
        let avg_ms = times.iter().sum::<i64>() as f64 / runs as f64;
        // Nearest-rank p95: the smallest value at least 95 % of runs are ≤.
        let p95_ms = times[(runs as f64 * 0.95).ceil() as usize - 1];
        Some(DigestStats {
            runs,
            avg_ms,
            p95_ms,
            last_seen,
        })
    })
    .await
    .map_err(|e| anyhow::anyhow!("digest_stats worker failed: {e}"))
}

#[cfg(test)]
mod fingerprint_tests {
    use super::*;
    use crate::history::{
        migrations::{audit_retention_trigger_sql, MAX_AUDIT_ROWS},
        open,
    };

    // Parity with utils/slowLogParse.ts `fingerprint` — the frontend
    // fingerprints the just-run statement with the TS version, this side
    // fingerprints history rows, and a lookup only matches when the two agree.
    // Known divergence, deliberately accepted: the TS pipeline strips
    // line/block comments BEFORE strings, so a `--` inside a string literal
    // eats the rest of the line there and not here. That shape is rare in
    // editor-run SQL, and the failure mode is a silent tooltip miss, not a
    // wrong number.
    #[test]
    fn fingerprint_parity_cases() {
        assert_eq!(
            fingerprint_sql("SELECT * FROM users WHERE id = 42"),
            "select * from users where id = ?"
        );
        assert_eq!(
            fingerprint_sql("select  *  from\nusers  where id=7"),
            "select * from users where id=?"
        );
        assert_eq!(
            fingerprint_sql("SELECT * FROM t WHERE name = 'O''Brien' AND n IN (1, 2, 3)"),
            // `''` is not an escape to either side: two adjacent literals,
            // each → '?' (TS `'(?:[^'\\]|\\.)*'` does the same).
            "select * from t where name = ?? and n in (?)"
        );
        assert_eq!(
            fingerprint_sql("SELECT * FROM t WHERE x = 'a\\'b'"),
            "select * from t where x = ?"
        );
        assert_eq!(
            fingerprint_sql("SELECT * FROM t WHERE id IN (5,6,7)"),
            "select * from t where id in (?)"
        );
        assert_eq!(
            fingerprint_sql("SELECT * FROM t WHERE id IN ( 9 )"),
            "select * from t where id in (?)"
        );
        assert_eq!(
            fingerprint_sql("-- a comment\nSELECT 1; -- tail"),
            "select ?;"
        );
        assert_eq!(
            fingerprint_sql("/* block */ SELECT 1.5, 2"),
            "select ?, ?"
        );
        assert_eq!(
            fingerprint_sql("SELECT \"quoted ident\" FROM t"),
            "select ? from t"
        );
        // word-boundary rules: digits glued to an identifier are not literals
        assert_eq!(
            fingerprint_sql("SELECT a1, t2.x FROM t2"),
            "select a1, t2.x from t2"
        );
        assert_eq!(fingerprint_sql("SELECT 123abc"), "select 123abc");
        assert_eq!(fingerprint_sql("SELECT 1.2.3"), "select ?.?");
        // IN with no list of plain literals is left alone
        assert_eq!(
            fingerprint_sql("SELECT * FROM t WHERE id IN (SELECT id FROM s)"),
            "select * from t where id in (select id from s)"
        );
    }

    async fn temp_store(tag: &str) -> (HistoryStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("txui_fp_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = open(&dir).await.expect("open temp history db");
        (store, dir)
    }

    #[tokio::test]
    async fn digest_stats_aggregates_matching_runs_only() {
        let (store, dir) = temp_store("stats").await;
        let sql_a = "SELECT * FROM users WHERE id = 1";
        // Same shape, different literals → same fingerprint, must aggregate.
        insert(&store, "c", "mysql", sql_a, 100, 1, None)
            .await
            .unwrap();
        insert(
            &store,
            "c",
            "mysql",
            "SELECT * FROM users WHERE id = 999",
            300,
            1,
            None,
        )
        .await
        .unwrap();
        // Failed run of the same shape — excluded (errors have their own
        // distribution; mixing them in makes the p95 lie about success).
        insert(
            &store,
            "c",
            "mysql",
            "select * from users where id=5",
            9000,
            0,
            Some("boom"),
        )
        .await
        .unwrap();
        // Different shape, and a different connection's run of the same shape.
        insert(&store, "c", "mysql", "SELECT 1", 5, 1, None)
            .await
            .unwrap();
        insert(&store, "other", "mysql", sql_a, 7000, 1, None)
            .await
            .unwrap();

        let stats = digest_stats(&store, "c", &fingerprint_sql(sql_a))
            .await
            .unwrap()
            .expect("stats");
        assert_eq!(stats.runs, 2);
        assert_eq!(stats.avg_ms, 200.0);
        assert_eq!(stats.p95_ms, 300, "nearest-rank p95 of [100, 300]");
        assert!(!stats.last_seen.is_empty());

        // A statement that never ran is null, not an error.
        assert!(digest_stats(&store, "c", &fingerprint_sql("DELETE FROM t"))
            .await
            .unwrap()
            .is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn digest_stats_p95_is_nearest_rank() {
        let (store, dir) = temp_store("p95").await;
        // 20 runs, 10..=200 by tens: nearest-rank p95 is the 19th value, 190.
        for i in 1..=20 {
            insert(
                &store,
                "c",
                "mysql",
                &format!("SELECT * FROM t WHERE id = {i}"),
                i * 10,
                1,
                None,
            )
            .await
            .unwrap();
        }
        let stats = digest_stats(&store, "c", &fingerprint_sql("SELECT * FROM t WHERE id = 1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stats.runs, 20);
        assert_eq!(stats.p95_ms, 190);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WP-10 10.1: query_history is no longer unbounded, and the
    /// connection-less search order has an index behind it.
    #[tokio::test]
    async fn history_retention_and_created_index() {
        let (store, dir) = temp_store("hist-cap").await;
        for i in 0..6 {
            // prune_every = 1: the strict every-insert behaviour the cap had
            // before amortization.
            insert_capped(&store, "c", "mysql", &format!("SELECT {i}"), 1, 1, None, 4, 1)
                .await
                .unwrap();
        }
        let rows = search(&store, None, None, 100).await.unwrap();
        assert_eq!(rows.len(), 4, "oldest rolled off past the cap");
        assert!(
            rows.iter()
                .all(|r| r.sql != "SELECT 0" && r.sql != "SELECT 1"),
            "the two oldest must be gone"
        );

        let idx: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_index_list('query_history')")
                .fetch_all(&store)
                .await
                .unwrap();
        assert!(
            idx.iter().any(|n| n == "idx_history_created"),
            "missing index: {idx:?}"
        );

        let audit_idx: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_index_list('audit_log')")
                .fetch_all(&store)
                .await
                .unwrap();
        assert!(
            audit_idx.iter().any(|n| n == "idx_audit_conn_started"),
            "missing audit index: {audit_idx:?}"
        );

        let multi_idx: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_index_list('multi_run_results')")
                .fetch_all(&store)
                .await
                .unwrap();
        assert!(
            multi_idx.iter().any(|n| n == "idx_multi_results_conn_run"),
            "missing multi_run_results index: {multi_idx:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The amortized prune fires on the rowid cadence, not per insert: the
    /// table may overshoot the cap between fires (bounded by prune_every - 1)
    /// and must converge back to the cap when the cadence next fires.
    #[tokio::test]
    async fn history_prune_is_amortized_but_converges() {
        let (store, dir) = temp_store("hist-amort").await;
        // cap 4, prune every 3rd insert. Fires at ids 3 and 6: id 3 is a
        // no-op (fewer rows than the cap's OFFSET), id 6 deletes ids 1–2.
        for i in 0..7 {
            insert_capped(&store, "c", "mysql", &format!("SELECT {i}"), 1, 1, None, 4, 3)
                .await
                .unwrap();
        }
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM query_history")
            .fetch_one(&store)
            .await
            .unwrap();
        assert_eq!(count, 5, "cap 4 + at most prune_every-1 overshoot: {count}");

        // The next cadence tick (id 9) converges back to the strict cap.
        insert_capped(&store, "c", "mysql", "SELECT 7", 1, 1, None, 4, 3)
            .await
            .unwrap();
        insert_capped(&store, "c", "mysql", "SELECT 8", 1, 1, None, 4, 3)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM query_history")
            .fetch_one(&store)
            .await
            .unwrap();
        assert_eq!(count, 4, "converged to the cap on the cadence tick: {count}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// audit_log has the same rolling cap as query_history, enforced by the
    /// installed trigger — the insert paths (frontend audit_insert, backend
    /// lifecycle rows) never see it.
    #[tokio::test]
    async fn audit_retention_trigger_prunes_on_cadence() {
        let (store, dir) = temp_store("audit-cap").await;

        // The production migration must install the trigger.
        let triggers: Vec<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'trigger'")
                .fetch_all(&store)
                .await
                .unwrap();
        assert!(
            triggers.iter().any(|n| n == "audit_log_retention"),
            "missing trigger: {triggers:?}"
        );

        // Exercise the mechanism at test scale: same SQL, small cap/cadence.
        sqlx::query("DROP TRIGGER audit_log_retention")
            .execute(&store)
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(audit_retention_trigger_sql(4, 2)))
            .execute(&store)
            .await
            .unwrap();

        // Fires at ids 2, 4, 6, 8, 10; the first two are no-ops (fewer rows
        // than the cap's OFFSET). Ending ON a fire: converged to the cap.
        for i in 0..10 {
            sqlx::query(
                "INSERT INTO audit_log (started_at, ended_at, duration_ms, connection_name, engine, ok, sql)
                 VALUES ('t', 't', 0, 'c', 'mysql', 1, ?)",
            )
            .bind(format!("SELECT {i}"))
            .execute(&store)
            .await
            .unwrap();
        }
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
            .fetch_one(&store)
            .await
            .unwrap();
        assert_eq!(count, 4, "converged to the cap: {count}");
        let oldest: String = sqlx::query_scalar("SELECT sql FROM audit_log ORDER BY id LIMIT 1")
            .fetch_one(&store)
            .await
            .unwrap();
        assert_eq!(oldest, "SELECT 6", "the oldest six rolled off");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The shipped cap is the query_history one — a deliberate choice, pinned
    /// so a later "tidy the constant" edit has to say it changed the audit
    /// log's retention.
    #[test]
    fn audit_cap_matches_history_cap() {
        assert_eq!(MAX_AUDIT_ROWS, MAX_HISTORY_ROWS);
    }
}
