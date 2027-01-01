//! Shared driver helpers (WP-16 16.2) — the small utilities every engine had
//! its own copy of, hoisted so they cannot drift again.

use anyhow::Result;

/// Percent-encode a userinfo component so a password containing `@`, `:`, `/`
/// or `#` cannot break the URL apart — an unencoded credential produced an
/// unparseable URL, or worse, silently truncated the secret. (Was duplicated
/// verbatim in the redis and mongodb drivers.)
pub fn userinfo_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// The macOS ::1 trap, in one place: after a network change "localhost" can
/// resolve to ::1 ONLY, failing later re-dials with ENETUNREACH although the
/// session connected fine. Pinning the IPv4 loopback removes DNS from every
/// re-dial; a TCP peer at 127.0.0.1 maps to the same server account either
/// way. Callers keep their own guards (an SSH tunnel override, a MySQL/PG
/// socket path) and pin only when those do not apply.
pub fn pin_localhost(host: &str) -> &str {
    if host.eq_ignore_ascii_case("localhost") { "127.0.0.1" } else { host }
}

/// Bound a pool's initial connect — sqlx has no per-options connect timeout
/// (steady-state acquires are covered by acquire_timeout), and unbounded
/// means sitting on the OS's SYN retries when the host is simply off. Never
/// unbounded: `None` falls back to DEFAULT_CONNECT_TIMEOUT_SECS. Errors are
/// rendered through `fmt_err` (the driver's fmt_conn_error) — this unifies
/// the drift where PG returned sqlx's two-line Display while MySQL rendered
/// one actionable line (unified on the MySQL behavior).
pub async fn connect_bounded<T>(
    connect: impl std::future::Future<Output = std::result::Result<T, sqlx::Error>>,
    connect_timeout_secs: Option<u32>,
    fmt_err: impl Fn(&sqlx::Error) -> String,
) -> Result<T> {
    let secs = connect_timeout_secs
        .map(u64::from)
        .unwrap_or(super::types::DEFAULT_CONNECT_TIMEOUT_SECS);
    tokio::time::timeout(std::time::Duration::from_secs(secs), connect)
        .await
        .map_err(|_| anyhow::anyhow!("connection timed out after {secs}s"))?
        .map_err(|e| anyhow::anyhow!("{}", fmt_err(&e)))
}

/// JSON-row string cell (duckdb/sqlserver catalog readers share this shape).
pub fn col_str(row: &super::types::Row, i: usize) -> String {
    row.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

/// JSON-row boolean cell. Union of the two drivers\' historical readings —
/// DuckDB catalogs deliver real JSON booleans (occasionally "true" text from
/// an expression), SQL Server delivers `bit` as bool and numeric 0/1 — so one
/// reader accepts all three spellings.
pub fn col_bool(row: &super::types::Row, i: usize) -> bool {
    match row.get(i) {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_i64() == Some(1),
        Some(serde_json::Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Compare an active result set's captured columns against an incoming row's
/// `(name, type_name)` column metadata without allocating.
pub fn same_columns<'a>(
    cols: &[super::types::ColumnInfo],
    incoming: impl ExactSizeIterator<Item = (&'a str, &'a str)>,
) -> bool {
    cols.len() == incoming.len()
        && cols
            .iter()
            .zip(incoming)
            .all(|(a, (name, type_name))| a.name == name && a.type_name == type_name)
}

/// Shared multi-result-set streaming collector for `execute_capped` across
/// MySQL, PostgreSQL, and SQLite.
///
/// Captures column metadata per result set (starting a new set on an end-of-set
/// / DML boundary or whenever a row's column names/types differ from the active
/// set), enforces both the optional row cap (`max_rows`, counted across all
/// sets) and the byte cap (`max_bytes`, defaulting to `MAX_RESULT_BYTES`),
/// tracks `execution_ms` (time to first row) vs `fetch_ms`, and finalizes into
/// a `QueryResult` (first columned set at the top level, remaining sets in
/// `result_sets`, or an affected-rows summary when no columned sets arrived).
///
/// `M` holds optional per-set driver metadata (e.g. pre-classified MySQL column
/// type classes) computed once per result set rather than per row.
pub struct MultiSetCollector<M = ()> {
    start: std::time::Instant,
    first_row_ms: Option<u64>,
    affected: Option<u64>,
    sets: Vec<(Vec<super::types::ColumnInfo>, M, Vec<super::types::Row>)>,
    set_complete: bool,
    max_rows: Option<usize>,
    max_bytes: usize,
    total_rows: usize,
    total_bytes: usize,
    truncated: bool,
}

impl<M> MultiSetCollector<M> {
    /// Start a collector bounded by `max_rows` (if any) and `MAX_RESULT_BYTES`.
    pub fn new(max_rows: Option<usize>) -> Self {
        Self::with_byte_limit(max_rows, super::types::MAX_RESULT_BYTES)
    }

    /// Start a collector with an explicit byte budget (used by unit tests).
    pub fn with_byte_limit(max_rows: Option<usize>, max_bytes: usize) -> Self {
        Self {
            start: std::time::Instant::now(),
            first_row_ms: None,
            affected: None,
            sets: Vec::new(),
            set_complete: false,
            max_rows,
            max_bytes,
            total_rows: 0,
            total_bytes: 0,
            truncated: false,
        }
    }

    /// Record a DML / end-of-set completion item from `fetch_many`.
    pub fn on_done(&mut self, rows_affected: u64) {
        self.affected = Some(self.affected.unwrap_or(0) + rows_affected);
        self.set_complete = self.sets.last().is_some_and(|(_, _, rows)| !rows.is_empty());
    }

    /// Ingest one streamed row.
    ///
    /// Returns `true` to continue draining the stream, or `false` once
    /// `max_rows` or `max_bytes` is hit (setting `truncated = true`), in which
    /// case the caller should break out of the stream loop.
    pub fn push_row<'a, I>(
        &mut self,
        incoming_cols: I,
        build_meta: impl FnOnce(&[super::types::ColumnInfo]) -> M,
        decode: impl FnOnce(&[super::types::ColumnInfo], &M) -> super::types::Row,
    ) -> bool
    where
        I: ExactSizeIterator<Item = (&'a str, &'a str)> + Clone,
    {
        if self.first_row_ms.is_none() {
            self.first_row_ms = Some(self.start.elapsed().as_millis() as u64);
        }
        let needs_new_set = self.set_complete
            || self
                .sets
                .last()
                .is_none_or(|(cols, _, _)| !same_columns(cols, incoming_cols.clone()));
        if needs_new_set {
            self.set_complete = false;
            let columns: Vec<super::types::ColumnInfo> = incoming_cols
                .map(|(name, type_name)| super::types::ColumnInfo {
                    name: name.to_string(),
                    type_name: type_name.to_string(),
                    nullable: true,
                })
                .collect();
            let meta = build_meta(&columns);
            self.sets.push((columns, meta, Vec::new()));
        }
        if self.max_rows.is_some_and(|cap| self.total_rows >= cap) {
            self.truncated = true;
            return false;
        }
        let (columns, meta, _) = self.sets.last().expect("a row always has a set");
        let decoded = decode(columns, meta);
        self.total_bytes = self
            .total_bytes
            .saturating_add(super::types::row_bytes(&decoded));
        if self.total_bytes > self.max_bytes {
            self.truncated = true;
            return false;
        }
        let (_, _, rows) = self.sets.last_mut().expect("a row always has a set");
        rows.push(decoded);
        self.total_rows += 1;
        true
    }

    /// Finalize all collected sets into a `QueryResult`.
    pub fn finish(self) -> super::types::QueryResult {
        let elapsed = self.start.elapsed().as_millis() as u64;
        let execution_ms = self.first_row_ms.unwrap_or(elapsed);
        let fetch_ms = elapsed.saturating_sub(execution_ms);
        let truncated = self.truncated;
        let mut result_sets: Vec<super::types::QueryResult> = self
            .sets
            .into_iter()
            .filter(|(cols, _, _)| !cols.is_empty())
            .map(|(columns, _, rows)| super::types::QueryResult {
                result_sets: vec![],
                columns,
                rows,
                rows_affected: None,
                execution_ms,
                fetch_ms,
                warnings: vec![],
                truncated,
                geo_bbox: None,
            })
            .collect();
        if !result_sets.is_empty() {
            let mut first = result_sets.remove(0);
            first.result_sets = result_sets;
            return first;
        }
        super::types::QueryResult {
            result_sets: vec![],
            columns: vec![],
            rows: vec![],
            rows_affected: self.affected,
            execution_ms,
            fetch_ms: 0,
            warnings: vec![],
            truncated: false,
            geo_bbox: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn userinfo_encoding_survives_hostile_passwords() {
        assert_eq!(userinfo_encode("p@ss:w/rd#1"), "p%40ss%3Aw%2Frd%231");
        assert_eq!(userinfo_encode("plain-2.0_~"), "plain-2.0_~");
    }

    #[test]
    fn localhost_pins_case_insensitively() {
        assert_eq!(pin_localhost("localhost"), "127.0.0.1");
        assert_eq!(pin_localhost("LOCALHOST"), "127.0.0.1");
        assert_eq!(pin_localhost("db.internal"), "db.internal");
    }

    #[test]
    fn col_readers_accept_every_engine_spelling() {
        let row: super::super::types::Row = vec![
            serde_json::json!("x"), serde_json::json!(true),
            serde_json::json!(1), serde_json::json!("TRUE"), serde_json::json!(0),
        ];
        assert_eq!(col_str(&row, 0), "x");
        assert!(col_bool(&row, 1));
        assert!(col_bool(&row, 2));
        assert!(col_bool(&row, 3));
        assert!(!col_bool(&row, 4));
        assert!(!col_bool(&row, 9));
    }

    #[test]
    fn multi_set_collector_splits_sets_on_column_change_and_done_markers() {
        let mut c = MultiSetCollector::<usize>::new(None);
        let mut meta_builds = 0usize;

        let cols_a = [("id", "INT")];
        let cols_b = [("id", "INT"), ("name", "VARCHAR")];

        assert!(c.push_row(
            cols_a.iter().copied(),
            |cols| { meta_builds += 1; cols.len() },
            |_, &n| { assert_eq!(n, 1); vec![serde_json::json!(1)] },
        ));
        // Same columns, no on_done -> stays in set 1, build_meta not re-run.
        assert!(c.push_row(
            cols_a.iter().copied(),
            |cols| { meta_builds += 1; cols.len() },
            |_, &n| { assert_eq!(n, 1); vec![serde_json::json!(2)] },
        ));
        assert_eq!(meta_builds, 1);

        // End-of-set marker separates identical columns into a second set.
        c.on_done(0);
        assert!(c.push_row(
            cols_a.iter().copied(),
            |cols| { meta_builds += 1; cols.len() },
            |_, &n| { assert_eq!(n, 1); vec![serde_json::json!(3)] },
        ));
        assert_eq!(meta_builds, 2);

        // Column shape change starts a third set without an explicit on_done.
        assert!(c.push_row(
            cols_b.iter().copied(),
            |cols| { meta_builds += 1; cols.len() },
            |_, &n| { assert_eq!(n, 2); vec![serde_json::json!(4), serde_json::json!("four")] },
        ));
        assert_eq!(meta_builds, 3);

        let res = c.finish();
        assert!(!res.truncated);
        assert_eq!(res.columns.len(), 1);
        assert_eq!(res.rows, vec![vec![serde_json::json!(1)], vec![serde_json::json!(2)]]);
        assert_eq!(res.result_sets.len(), 2);
        assert_eq!(res.result_sets[0].rows, vec![vec![serde_json::json!(3)]]);
        assert_eq!(res.result_sets[1].columns.len(), 2);
        assert_eq!(
            res.result_sets[1].rows,
            vec![vec![serde_json::json!(4), serde_json::json!("four")]]
        );
    }

    #[test]
    fn multi_set_collector_enforces_row_cap_across_sets() {
        let mut c = MultiSetCollector::<()>::new(Some(2));
        let cols = [("x", "INT")];
        assert!(c.push_row(cols.iter().copied(), |_| (), |_, _| vec![serde_json::json!(1)]));
        c.on_done(0);
        assert!(c.push_row(cols.iter().copied(), |_| (), |_, _| vec![serde_json::json!(2)]));
        // Third row hits the cap across sets and stops without decoding.
        let mut decoded_third = false;
        assert!(!c.push_row(cols.iter().copied(), |_| (), |_, _| {
            decoded_third = true;
            vec![serde_json::json!(3)]
        }));
        assert!(!decoded_third);

        let res = c.finish();
        assert!(res.truncated);
        assert_eq!(res.rows.len(), 1);
        assert_eq!(res.result_sets.len(), 1);
        assert_eq!(res.result_sets[0].rows.len(), 1);
        assert!(res.result_sets[0].truncated);
    }

    #[test]
    fn multi_set_collector_enforces_byte_budget_and_drops_overflow_row() {
        let mut c = MultiSetCollector::<()>::with_byte_limit(None, 32);
        let cols = [("payload", "TEXT")];
        // Small row fits within 32 bytes.
        assert!(c.push_row(cols.iter().copied(), |_| (), |_, _| vec![serde_json::json!("ok")]));
        // Large row exceeds 32 bytes and must not be retained.
        assert!(!c.push_row(
            cols.iter().copied(),
            |_| (),
            |_, _| vec![serde_json::json!("x".repeat(64))],
        ));

        let res = c.finish();
        assert!(res.truncated);
        assert_eq!(res.rows, vec![vec![serde_json::json!("ok")]]);
    }

    #[test]
    fn multi_set_collector_dml_only_aggregates_rows_affected() {
        let mut c = MultiSetCollector::<()>::new(Some(100));
        c.on_done(3);
        c.on_done(4);
        let res = c.finish();
        assert!(res.columns.is_empty());
        assert!(res.rows.is_empty());
        assert_eq!(res.rows_affected, Some(7));
        assert!(!res.truncated);
        assert_eq!(res.fetch_ms, 0);
    }
}
