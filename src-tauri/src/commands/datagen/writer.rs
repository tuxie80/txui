/// Chunked and parallel single-table writer for `generate_data`, plus shared
/// FK pool loaders, adaptive INSERT batching, and per-engine chunk writers
/// reused by `db_writer`.
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use uuid::Uuid;

use crate::db::connection::get_session_pub;
use crate::db::types::LiveSession;
use crate::state::AppState;

use super::super::datagen_fk::{self, FkPool, FkPools, SelfRefCtx};
use super::super::datagen_formula;
use super::rng::{GenValue, Rng};
use super::{
    default_locale, gen_row, normalize_unique_groups, quote_datagen_table, validate_unique_groups,
    ColumnSpec,
};

pub(super) const CHUNK_ROWS: usize = 10_000;
const STMT_BYTES_CAP: usize = 4 * 1024 * 1024; // stay far under max_allowed_packet

/// Parallel writers (Phase 2a): absent/0/1 is today's single-writer pipeline.
/// Capped at 8 — past that the server, not the client, is the wall, and each
/// writer replays the full RNG stream (see below), so writer N costs N×
/// generator CPU.
pub(super) const MAX_WRITERS: u32 = 8;

/// The most rows a T-SQL `INSERT … VALUES` will accept.
///
/// A hard server limit, not a tuning choice: 1001 tuples is Msg 10738, *"The
/// number of row value expressions in the INSERT statement exceeds the maximum
/// allowed number of 1000 row values"* — verified on SQL Server 2022. The
/// adaptive sizing below grows towards 10,000 on the other engines, so this cap
/// is applied on every iteration rather than once at the start.
pub(super) const MSSQL_MAX_VALUES_ROWS: usize = 1000;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenRun {
    pub session_id: Uuid,
    /// Pre-quoted, possibly schema-qualified (the UI builds it engine-correctly)
    pub table: String,
    pub specs: Vec<ColumnSpec>,
    pub row_count: u64,
    pub seed: u32,
    pub seq_start: i64,
    /// Cross-run continuation base for unique columns (the target table's
    /// existing row count, probed via resolve_unique_offset): the scramble/tag
    /// start at row `i + unique_offset`. Absent/0 → fresh-table values,
    /// byte-identical to before.
    #[serde(default)]
    pub unique_offset: u64,
    /// Dictionary pack for name/place/company columns (Phase 2).
    #[serde(default = "default_locale")]
    pub locale: String,
    /// CREATE TABLE to run first (design-new-table mode)
    pub create_ddl: Option<String>,
    /// PostgreSQL COPY FROM STDIN fast path
    pub use_copy: bool,
    /// Parallel writers (Phase 2a): N pooled connections writing disjoint row
    /// ranges (`row_idx % writers == writer_index`). Absent/1 = the original
    /// single-writer pipeline, byte-identical; clamped to [1, MAX_WRITERS].
    /// Ignored on SQL Server, whose session IS one pinned connection.
    #[serde(default)]
    pub writers: Option<u32>,
    pub run_key: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GenEvent {
    Progress {
        rows_done:    u64,
        rows_total:   u64,
        rows_per_sec: u64,
    },
    Done {
        rows:      u64,
        ms:        u64,
        cancelled: bool,
    },
}

pub(super) async fn generate_data_inner(
    run: GenRun,
    on_event: Channel<GenEvent>,
    state: &AppState,
) -> Result<(), crate::apperror::AppError> {
    if state.is_read_only(&run.session_id).await {
        return Err("connection is read-only — data generation is blocked".into());
    }
    state.check_prod_bulk(&run.session_id, "data generation").await?;
    // A bad formula (unknown/later column, parse error) is a config error —
    // refuse the run before a single row is written. Same for a malformed
    // composite uniqueness group.
    datagen_formula::validate_specs(&run.specs)?;
    validate_unique_groups(&run.specs)?;
    // Generation runs on its own pooled connections with its own transactions,
    // so it cannot join a pinned one. Writing anyway would put every generated
    // row outside the transaction the user believes they are inside — and a
    // later Rollback would leave all of them in place.
    if state.has_open_transaction(&run.session_id).await {
        return Err("a transaction is open on this session — commit or roll back first. \
                    Generation writes on its own connections, so its rows would not be \
                    part of your transaction and Rollback would not remove them."
            .into());
    }
    let session = get_session_pub(run.session_id, &state.sessions).await?;
    let quote = match session.as_ref() {
        LiveSession::Mysql(_) => '`',
        LiveSession::Postgres(_) => '"',
        LiveSession::SqlServer(_) => '[',
        _ => return Err("data generation is not supported for this engine".into()),
    };
    let mut run = run;
    run.table = quote_datagen_table(quote, &run.table)?;

    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    // Session-prefixed so `cancel_session_work` finds it on close; the cancel
    // command resolves the bare key via `take_ext_job`.
    let run_key = crate::state::ext_job_key(run.session_id, &run.run_key);
    state.ext_jobs.write().await.insert(run_key.clone(), cancel_tx);
    let result = match session.as_ref() {
        LiveSession::Mysql(pool) => write_mysql(pool.clone(), run, on_event, cancel_rx).await,
        LiveSession::Postgres(pool) => write_postgres(pool.clone(), run, on_event, cancel_rx).await,
        LiveSession::SqlServer(_) => {
            write_sqlserver(session.clone(), run, on_event, cancel_rx).await
        }
        _ => unreachable!("the quote match above already rejected this engine"),
    };
    state.ext_jobs.write().await.remove(&run_key);
    result
}

/// COPY … FROM STDIN on the dedicated connection (PG fast path).
async fn copy_pg(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Postgres>,
    copy_sql: &str,
    data: &[u8],
) -> Result<(), crate::apperror::AppError> {
    let mut sink = conn
        .copy_in_raw(copy_sql)
        .await
        .map_err(|e| format!("COPY failed: {e}"))?;
    if let Err(e) = sink.send(data).await {
        let _ = sink.abort("send failed").await;
        return Err(format!("COPY stream failed: {e}").into());
    }
    sink.finish()
        .await
        .map_err(|e| format!("COPY finish failed: {e}"))?;
    Ok(())
}

/// Load parent value pools for every FK pick unit (`fk_groups`: one per
/// single FK column, one per composite group) so children reference real
/// parent rows. Phase 4b:
///   • a group pointing at the table being generated resolves WITHOUT a query
///     (`self_ref_pool` — the table is empty at load time);
///   • a parent past FK_POOL_CAP distinct tuples is subsampled by a seeded
///     keyed hash (`pool_sample_sql`) — the old silent 10k ceiling is gone;
///   • a pool that FAILS to load is still a hard error, not a silent None:
///     every child row getting a NULL FK because of a mistyped column,
///     discovered after inserting millions of rows, is worse than stopping.
pub(super) async fn load_fk_pools_my(
    conn: &mut sqlx::MySqlConnection,
    specs: &[ColumnSpec],
    seed: u32,
    self_ref: Option<&SelfRefCtx<'_>>,
) -> Result<FkPools, String> {
    let mut fk = FkPools::planned(specs);
    for gi in 0..fk.groups.len() {
        let g = fk.groups[gi].clone();
        if let Some(ctx) = self_ref {
            if let Some(pool) = datagen_fk::self_ref_pool(&g, ctx, '`')? {
                fk.pools[g.lead] = Some(pool);
                continue;
            }
        }
        let mut sql = datagen_fk::pool_select_sql(&g.table, &g.columns, '`');
        let mut r = crate::db::mysql::execute(&mut *conn, &sql).await.map_err(|e| {
            format!(
                "FK pool for column '{}' ({}) failed: {e:#}",
                specs[g.lead].name, g.table
            )
        })?;
        if r.rows.len() > datagen_fk::FK_POOL_CAP {
            sql = datagen_fk::pool_sample_sql(&g.table, &g.columns, '`', seed);
            r = crate::db::mysql::execute(&mut *conn, &sql)
                .await
                .map_err(|e| {
                    format!(
                        "FK pool sample for column '{}' ({}) failed: {e:#}",
                        specs[g.lead].name, g.table
                    )
                })?;
        }
        fk.pools[g.lead] = Some(FkPool::Tuples(datagen_fk::rows_to_tuples(
            r.rows,
            g.columns.len(),
        )));
    }
    Ok(fk)
}

pub(super) async fn load_fk_pools_pg(
    conn: &mut sqlx::PgConnection,
    specs: &[ColumnSpec],
    seed: u32,
    self_ref: Option<&SelfRefCtx<'_>>,
) -> Result<FkPools, String> {
    let mut fk = FkPools::planned(specs);
    for gi in 0..fk.groups.len() {
        let g = fk.groups[gi].clone();
        if let Some(ctx) = self_ref {
            if let Some(pool) = datagen_fk::self_ref_pool(&g, ctx, '"')? {
                fk.pools[g.lead] = Some(pool);
                continue;
            }
        }
        let mut sql = datagen_fk::pool_select_sql(&g.table, &g.columns, '"');
        let mut r = crate::db::postgres::execute(&mut *conn, &sql)
            .await
            .map_err(|e| {
                format!(
                    "FK pool for column '{}' ({}) failed: {e:#}",
                    specs[g.lead].name, g.table
                )
            })?;
        if r.rows.len() > datagen_fk::FK_POOL_CAP {
            sql = datagen_fk::pool_sample_sql(&g.table, &g.columns, '"', seed);
            r = crate::db::postgres::execute(&mut *conn, &sql)
                .await
                .map_err(|e| {
                    format!(
                        "FK pool sample for column '{}' ({}) failed: {e:#}",
                        specs[g.lead].name, g.table
                    )
                })?;
        }
        fk.pools[g.lead] = Some(FkPool::Tuples(datagen_fk::rows_to_tuples(
            r.rows,
            g.columns.len(),
        )));
    }
    Ok(fk)
}

/// Quoted column list for the INSERT/COPY heads.
pub(super) fn column_list(specs: &[ColumnSpec], quote: char) -> String {
    specs
        .iter()
        .map(|s| {
            format!(
                "{q}{}{q}",
                s.name.replace(quote, &format!("{q}{q}", q = quote)),
                q = quote
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Generator task: chunks through a bounded channel — the generator runs at
/// most one chunk ahead of the writer, so memory stays O(chunk) at any count.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_generator(
    specs: Vec<ColumnSpec>,
    total: u64,
    seed: u32,
    seq_start: i64,
    locale: String,
    fk_pools: FkPools,
    unique_offset: u64,
) -> tokio::sync::mpsc::Receiver<Vec<Vec<GenValue>>> {
    spawn_generator_partition(
        specs,
        total,
        seed,
        seq_start,
        locale,
        fk_pools,
        0,
        1,
        unique_offset,
    )
}

pub(super) fn effective_writers(writers: Option<u32>) -> u32 {
    writers.unwrap_or(1).clamp(1, MAX_WRITERS)
}

/// Clamp parallel writers to the pool's available connection budget, leaving
/// one slot free on multi-connection pools so concurrent UI queries / cancels
/// cannot starve or deadlock a default 4-connection pool.
pub(super) fn clamp_writers_to_pool(writers: Option<u32>, max_connections: u32) -> u32 {
    let pool_cap = max_connections.saturating_sub(1).max(1);
    effective_writers(writers).min(pool_cap)
}

/// Rows owned by writer `w` of `n` over `[0, total)` under the
/// `i % n == w` partition. Summed over all writers this is exactly `total`.
/// The production predicate is the modulo check in `spawn_generator_partition`;
/// this counting twin exists so the tests can prove the split is disjoint and
/// complete (and exact at u64 scale).
#[cfg(test)]
pub(super) fn partition_count(total: u64, w: u32, n: u32) -> u64 {
    debug_assert!(w < n);
    total.saturating_sub(w as u64).saturating_add((n as u64) - 1) / n as u64
}

/// rows/s for progress events. Saturating: a speculative u64-scale row count
/// must never overflow the ×1000 — the release profile is panic=abort, so an
/// overflow here would crash the app, not print a wrong number.
pub(super) fn rate_per_sec(rows_done: u64, ms: u64) -> u64 {
    rows_done.saturating_mul(1000) / ms.max(1)
}

/// The partitioned generator behind the parallel-writer path: writer
/// `writer_index` of `writers` owns exactly the row indices `i` with
/// `i % writers == writer_index` — a disjoint, complete split of `[0, total)`
/// (asserted by the tests). `writers == 1` degrades to the exact chunk stream
/// the original `spawn_generator` produced.
///
/// Row VALUES stay a pure function of `(seed, row_idx)`: the single-writer run
/// draws one sequential mulberry32 stream, so each writer replays that same
/// stream from row 0 and drops the rows it does not own — the draws still
/// happen, keeping the stream position exact. Generation is ~10⁷ rows/s of CPU
/// while the write it feeds is ~10⁵ rows/s of round-trips (docs/DATAGEN_DEEPDIVE
/// §G2), so N writers paying N× generator CPU to remove the writer wall is the
/// right trade — and it is what keeps a seeded run bit-identical at any writer
/// count.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_generator_partition(
    mut specs: Vec<ColumnSpec>,
    total: u64,
    seed: u32,
    seq_start: i64,
    locale: String,
    fk_pools: FkPools,
    writer_index: u32,
    writers: u32,
    unique_offset: u64,
) -> tokio::sync::mpsc::Receiver<Vec<Vec<GenValue>>> {
    debug_assert!(writers >= 1 && writer_index < writers);
    // Composite uniqueness groups: non-anchor members generate freely — the
    // flag is cleared here (validation ran at the command boundary), so
    // gen_row passes them through and the anchor alone carries the group.
    normalize_unique_groups(&mut specs);
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<Vec<GenValue>>>(2);
    tokio::task::spawn_blocking(move || {
        let mut rng = Rng(seed);
        let mut row_idx: u64 = 0;
        while row_idx < total {
            let mut chunk: Vec<Vec<GenValue>> =
                Vec::with_capacity(((total - row_idx).min(CHUNK_ROWS as u64)) as usize);
            while row_idx < total && chunk.len() < CHUNK_ROWS {
                let row = gen_row(
                    &specs,
                    &mut rng,
                    row_idx,
                    seq_start,
                    &locale,
                    &fk_pools,
                    total,
                    seed,
                    unique_offset,
                );
                if writers == 1 || row_idx % writers as u64 == writer_index as u64 {
                    chunk.push(row);
                }
                row_idx += 1;
            }
            if chunk.is_empty() {
                break; // this writer owns no rows in the remainder (writers > total)
            }
            if tx.blocking_send(chunk).is_err() {
                return; // writer gone (cancel/error) — stop generating
            }
        }
    });
    rx
}

/// One cancel in, N out. `generate_data` registers a single oneshot in
/// `ext_jobs` (so `cancel_datagen` and `cancel_session_work` keep working
/// unchanged); for a parallel run this fan-out forwards that one signal to
/// every writer, and a failed writer fires it too, so the rest stop at their
/// next statement boundary.
pub(super) struct CancelFanout(std::sync::Mutex<Vec<tokio::sync::oneshot::Sender<()>>>);

impl CancelFanout {
    pub(super) fn with_receivers(n: u32) -> (Self, Vec<tokio::sync::oneshot::Receiver<()>>) {
        let mut senders = Vec::with_capacity(n as usize);
        let mut receivers = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let (tx, rx) = tokio::sync::oneshot::channel();
            senders.push(tx);
            receivers.push(rx);
        }
        (Self(std::sync::Mutex::new(senders)), receivers)
    }

    /// Idempotent: every registered writer is signalled, exactly once each.
    pub(super) fn fire(&self) {
        if let Ok(mut senders) = self.0.lock() {
            for tx in senders.drain(..) {
                let _ = tx.send(());
            }
        }
    }
}

/// Live per-writer counters shared between the writer tasks and the
/// orchestrator. `done` tracks the writer's open chunk too (it feeds the live
/// rate); `committed` advances only after a chunk's COMMIT — that is the
/// number the abort report owes the user, because parallel per-chunk commits
/// mean a failed run leaves partial data behind.
pub(super) struct WriterStats {
    done:      Vec<std::sync::atomic::AtomicU64>,
    committed: Vec<std::sync::atomic::AtomicU64>,
}

impl WriterStats {
    pub(super) fn new(n: u32) -> Self {
        Self {
            done:      (0..n).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
            committed: (0..n).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
        }
    }

    pub(super) fn set_done(&self, w: usize, v: u64) {
        self.done[w].store(v, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn set_committed(&self, w: usize, v: u64) {
        self.committed[w].store(v, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn total_done(&self) -> u64 {
        self.done
            .iter()
            .map(|a| a.load(std::sync::atomic::Ordering::Relaxed))
            .sum()
    }

    pub(super) fn committed_snapshot(&self) -> Vec<u64> {
        self.committed
            .iter()
            .map(|a| a.load(std::sync::atomic::Ordering::Relaxed))
            .collect()
    }
}

fn send_progress(
    on_event: &Channel<GenEvent>,
    started: std::time::Instant,
    rows_done: u64,
    total: u64,
) {
    let ms = started.elapsed().as_millis().max(1) as u64;
    let _ = on_event.send(GenEvent::Progress {
        rows_done,
        rows_total: total,
        rows_per_sec: rate_per_sec(rows_done, ms),
    });
}

/// One chunk, one transaction. Returns Ok(true) when the run was cancelled
/// mid-chunk (the transaction was rolled back). Keeping the connection borrow
/// INSIDE this call (never live across the channel recv await) is what keeps
/// rustc's auto-trait checker happy — see rustc#102211.
/// `progress` fires with the running rows_done after every statement — the
/// caller decides what event to emit (single-table vs whole-database run).
#[allow(clippy::too_many_arguments)]
pub(super) async fn write_chunk_my<F: Fn(u64) + Send + Sync>(
    conn: &mut sqlx::pool::PoolConnection<sqlx::MySql>,
    table: &str,
    cols: &str,
    chunk: &[Vec<GenValue>],
    rows_per_stmt: &mut usize,
    rows_done: &mut u64,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    progress: &F,
) -> Result<bool, crate::apperror::AppError> {
    crate::db::mysql::execute(&mut **conn, "BEGIN")
        .await
        .map(|_| ())?;
    let mut i = 0;
    while i < chunk.len() {
        if cancel_rx.try_recv().is_ok() {
            let _ = crate::db::mysql::execute(&mut **conn, "ROLLBACK").await;
            return Ok(true);
        }
        let (stmt, n) = build_insert(table, cols, &chunk[i..], *rows_per_stmt, true);
        let t0 = std::time::Instant::now();
        if let Err(e) = crate::db::mysql::execute(&mut **conn, &stmt).await {
            let _ = crate::db::mysql::execute(&mut **conn, "ROLLBACK").await;
            return Err(format!("insert failed after {rows_done} committed rows: {e}").into());
        }
        *rows_per_stmt = adapt(*rows_per_stmt, t0.elapsed().as_millis());
        i += n;
        *rows_done += n as u64;
        progress(*rows_done);
    }
    crate::db::mysql::execute(&mut **conn, "COMMIT")
        .await
        .map(|_| ())?;
    Ok(false)
}

/// One single-table generator writer per engine (WP-16 16.3, the
/// run_engine!/browse_runner! pattern): the scaffolding — acquire, optional
/// CREATE, FK pools, generator channel, adaptive chunk loop, Done event — is
/// identical; only the driver module, the identifier quote and the chunk
/// writer differ, and the byte-cap/progress logic had already begun to drift
/// between the copies. `$($use_copy)?` threads PG's COPY fast-path flag;
/// MySQL has no equivalent argument.
///
/// `writers > 1` (Phase 2a) takes the parallel branch below: N writer tasks,
/// each on its OWN pooled connection with its own partitioned sub-generator
/// and adaptive sizing, one oneshot fan-out for cancel, and per-writer
/// committed counts in the abort report. `writers == 1` runs the original
/// single-writer body unchanged.
macro_rules! gen_writer {
    ($name:ident, $pool:ty, $exec:path, $load_pools:path, $quote:literal, $write_chunk:ident $(, $use_copy:ident)?) => {
        pub(super) async fn $name(
            pool: $pool,
            run: GenRun,
            on_event: Channel<GenEvent>,
            mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
        ) -> Result<(), crate::apperror::AppError> {
            let writers = clamp_writers_to_pool(run.writers, pool.options().get_max_connections());
            let started = std::time::Instant::now();
            let cols = column_list(&run.specs, $quote);
            let mut conn = pool.acquire().await?;
            if let Some(ddl) = &run.create_ddl {
                $exec(&mut *conn, ddl).await.map(|_| ()).map_err(|e| format!("CREATE failed: {e}"))?;
            }
            // Design-new-table mode starts from an EMPTY table: a
            // self-referencing FK resolves arithmetically (FkPool::SelfSeq)
            // instead of loading an empty pool. Fill-existing mode has no
            // DDL and loads the pool from the rows already there, as before.
            let self_ctx = run.create_ddl.as_ref().map(|_| SelfRefCtx {
                table_key: datagen_fk::ident_key(&run.table, $quote),
                seq_start: run.seq_start,
                specs: &run.specs,
            });
            let fk_pools = $load_pools(&mut conn, &run.specs, run.seed, self_ctx.as_ref()).await?;
            drop(self_ctx);
            if writers == 1 {
                let mut rx = spawn_generator(run.specs.clone(), run.row_count, run.seed, run.seq_start, run.locale.clone(), fk_pools, run.unique_offset);
                let mut rows_done: u64 = 0;
                let mut rows_per_stmt: usize = 2_000;
                let mut cancelled = false;
                let progress = |done: u64| send_progress(&on_event, started, done, run.row_count);
                while let Some(chunk) = rx.recv().await {
                    if $write_chunk(&mut conn, &run.table, &cols, &chunk, $(run.$use_copy,)?
                        &mut rows_per_stmt, &mut rows_done, &mut cancel_rx, &progress).await?
                    {
                        cancelled = true;
                        break;
                    }
                }
                rx.close();
                let _ = on_event.send(GenEvent::Done {
                    rows: rows_done, ms: started.elapsed().as_millis() as u64, cancelled,
                });
                return Ok(());
            }

            // ── Parallel writers ────────────────────────────────────────────
            // The DDL is already applied and the FK pools loaded on `conn`;
            // every writer clones the pools and acquires its own connection.
            drop(conn);
            $(let $use_copy = run.$use_copy;)?
            let total = run.row_count;
            let stats = std::sync::Arc::new(WriterStats::new(writers));
            let (fanout, receivers) = CancelFanout::with_receivers(writers);
            let fanout = std::sync::Arc::new(fanout);
            let on_event = std::sync::Arc::new(on_event);
            // The one registered cancel fans out to every writer; a failed
            // writer fires the same fan-out to stop the rest.
            let forwarder = {
                let fanout = fanout.clone();
                tokio::spawn(async move { let _ = cancel_rx.await; fanout.fire(); })
            };
            let mut set = tokio::task::JoinSet::new();
            for (w, mut writer_cancel) in receivers.into_iter().enumerate() {
                let pool = pool.clone();
                let specs = run.specs.clone();
                let table = run.table.clone();
                let cols = cols.clone();
                let locale = run.locale.clone();
                let fk_pools = fk_pools.clone();
                let stats = stats.clone();
                let on_event = on_event.clone();
                let (seed, seq_start, unique_offset) = (run.seed, run.seq_start, run.unique_offset);
                set.spawn(async move {
                    let mut conn = pool.acquire().await
                        .map_err(|e| format!("writer {w}: connection acquire failed: {e}"))?;
                    let mut rx = spawn_generator_partition(
                        specs, total, seed, seq_start, locale, fk_pools, w as u32, writers, unique_offset);
                    let mut rows_done: u64 = 0;
                    let mut committed: u64 = 0;
                    let mut rows_per_stmt: usize = 2_000;
                    let progress = |done: u64| {
                        stats.set_done(w, done);
                        send_progress(&on_event, started, stats.total_done(), total);
                    };
                    let mut cancelled = false;
                    while let Some(chunk) = rx.recv().await {
                        if $write_chunk(&mut conn, &table, &cols, &chunk, $($use_copy,)?
                            &mut rows_per_stmt, &mut rows_done, &mut writer_cancel, &progress)
                            .await
                            .map_err(|e| format!("writer {w}: {e}"))?
                        {
                            cancelled = true;
                            break;
                        }
                        // COMMIT landed — only now does the chunk count as
                        // committed, the number the abort report owes the user.
                        committed += chunk.len() as u64;
                        stats.set_committed(w, committed);
                    }
                    rx.close();
                    Ok::<bool, crate::apperror::AppError>(cancelled)
                });
            }
            let mut first_err: Option<String> = None;
            let mut cancelled = false;
            while let Some(res) = set.join_next().await {
                match res {
                    Ok(Ok(was_cancelled)) => cancelled |= was_cancelled,
                    Ok(Err(e)) => {
                        if first_err.is_none() { first_err = Some(e.to_string()); }
                        fanout.fire(); // stop the rest at their next statement
                    }
                    Err(e) => {
                        if first_err.is_none() { first_err = Some(format!("a writer task failed: {e}")); }
                        fanout.fire();
                    }
                }
            }
            forwarder.abort();
            let committed = stats.committed_snapshot();
            let total_committed: u64 = committed.iter().sum();
            if let Some(e) = first_err {
                // Honesty over tidiness: per-chunk commits on N connections
                // cannot be undone together, so say exactly what stayed.
                let breakdown = committed.iter().enumerate()
                    .map(|(w, n)| format!("writer {w} committed {n}"))
                    .collect::<Vec<_>>().join(", ");
                return Err(format!(
                    "{e} — parallel run aborted; the committed chunks stay in the table \
                     ({breakdown}; {total_committed} of {total} rows committed)"
                ).into());
            }
            let _ = on_event.send(GenEvent::Done {
                rows: total_committed, ms: started.elapsed().as_millis() as u64, cancelled,
            });
            Ok(())
        }
    };
}

// ── SQL Server ───────────────────────────────────────────────────────────────
//
// Not built from `gen_writer!`, and not because of a missing generic: the macro
// is written around `pool.acquire()`, and a SQL Server session is not a pool —
// it IS one pinned connection. Which is what this path wants anyway, since the
// per-chunk transaction has to land on the same connection as the inserts.

/// Bracket-quote an identifier for T-SQL; `]` doubles.
pub(super) fn ms_ident(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// The column list, bracket-quoted.
pub(super) fn ms_column_list(specs: &[ColumnSpec]) -> String {
    specs
        .iter()
        .map(|s| ms_ident(&s.name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Parent value pools for `fk` columns — the SQL Server twin of
/// load_fk_pools_my/pg. The SQL differences (TOP instead of LIMIT, bracket
/// quoting, HASHBYTES for the seeded sample) live in `datagen_fk`'s builders,
/// which take the `[` quote style.
pub(super) async fn load_fk_pools_ms(
    session: &crate::db::sqlserver::SqlServerSession,
    specs: &[ColumnSpec],
    seed: u32,
    self_ref: Option<&SelfRefCtx<'_>>,
) -> Result<FkPools, String> {
    let mut fk = FkPools::planned(specs);
    for gi in 0..fk.groups.len() {
        let g = fk.groups[gi].clone();
        if let Some(ctx) = self_ref {
            if let Some(pool) = datagen_fk::self_ref_pool(&g, ctx, '[')? {
                fk.pools[g.lead] = Some(pool);
                continue;
            }
        }
        let mut sql = datagen_fk::pool_select_sql(&g.table, &g.columns, '[');
        let mut r = crate::db::sqlserver::execute(session, &sql)
            .await
            .map_err(|e| {
                format!(
                    "FK pool for column '{}' ({}) failed: {e:#}",
                    specs[g.lead].name, g.table
                )
            })?;
        if r.rows.len() > datagen_fk::FK_POOL_CAP {
            sql = datagen_fk::pool_sample_sql(&g.table, &g.columns, '[', seed);
            r = crate::db::sqlserver::execute(session, &sql)
                .await
                .map_err(|e| {
                    format!(
                        "FK pool sample for column '{}' ({}) failed: {e:#}",
                        specs[g.lead].name, g.table
                    )
                })?;
        }
        fk.pools[g.lead] = Some(FkPool::Tuples(datagen_fk::rows_to_tuples(
            r.rows,
            g.columns.len(),
        )));
    }
    Ok(fk)
}

/// One chunk, in its own transaction.
#[allow(clippy::too_many_arguments)]
pub(super) async fn write_chunk_ms<F: Fn(u64) + Send + Sync>(
    session: &crate::db::sqlserver::SqlServerSession,
    table: &str,
    cols: &str,
    chunk: &[Vec<GenValue>],
    rows_per_stmt: &mut usize,
    rows_done: &mut u64,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    progress: &F,
) -> Result<bool, crate::apperror::AppError> {
    use crate::db::sqlserver::execute as ms;
    // `BEGIN` alone opens a statement BLOCK in T-SQL, not a transaction, and
    // the batch is rejected outright (Msg 102).
    ms(session, "BEGIN TRANSACTION").await.map(|_| ())?;
    let mut i = 0;
    while i < chunk.len() {
        if cancel_rx.try_recv().is_ok() {
            let _ = ms(session, "ROLLBACK").await;
            return Ok(true);
        }
        let batch = (*rows_per_stmt).min(MSSQL_MAX_VALUES_ROWS);
        // `false`: T-SQL does not treat a backslash as an escape, so doubling
        // it the MySQL way would write two backslashes into the column.
        let (stmt, n) = build_insert(table, cols, &chunk[i..], batch, false);
        let t0 = std::time::Instant::now();
        if let Err(e) = ms(session, &stmt).await {
            let _ = ms(session, "ROLLBACK").await;
            return Err(format!("insert failed after {rows_done} committed rows: {e}").into());
        }
        *rows_per_stmt = adapt(*rows_per_stmt, t0.elapsed().as_millis()).min(MSSQL_MAX_VALUES_ROWS);
        i += n;
        *rows_done += n as u64;
        progress(*rows_done);
    }
    ms(session, "COMMIT").await.map(|_| ())?;
    Ok(false)
}

async fn write_sqlserver(
    session: std::sync::Arc<crate::db::types::LiveSession>,
    run: GenRun,
    on_event: Channel<GenEvent>,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), crate::apperror::AppError> {
    let crate::db::types::LiveSession::SqlServer(s) = session.as_ref() else {
        return Err("not a SQL Server session".into());
    };
    // `run.writers` is deliberately ignored: a SQL Server session IS one
    // pinned connection (see the section header above), so there is no pool
    // to parallelize across. The UI greys the control for this engine.
    let started = std::time::Instant::now();
    let cols = ms_column_list(&run.specs);
    if let Some(ddl) = &run.create_ddl {
        crate::db::sqlserver::execute(s, ddl)
            .await
            .map(|_| ())
            .map_err(|e| format!("CREATE failed: {e}"))?;
    }
    // Design-new-table mode: self-referencing FKs resolve arithmetically —
    // see the gen_writer! call site for the why.
    let self_ctx = run.create_ddl.as_ref().map(|_| SelfRefCtx {
        table_key: datagen_fk::ident_key(&run.table, '['),
        seq_start: run.seq_start,
        specs:     &run.specs,
    });
    let fk_pools = load_fk_pools_ms(s, &run.specs, run.seed, self_ctx.as_ref()).await?;
    drop(self_ctx);
    let mut rx = spawn_generator(
        run.specs.clone(),
        run.row_count,
        run.seed,
        run.seq_start,
        run.locale.clone(),
        fk_pools,
        run.unique_offset,
    );
    let mut rows_done: u64 = 0;
    // Start at the cap rather than the shared 2,000: the first statement would
    // otherwise be rejected before the adaptive sizing ever ran.
    let mut rows_per_stmt: usize = MSSQL_MAX_VALUES_ROWS;
    let mut cancelled = false;
    let progress = |done: u64| send_progress(&on_event, started, done, run.row_count);
    while let Some(chunk) = rx.recv().await {
        if write_chunk_ms(
            s,
            &run.table,
            &cols,
            &chunk,
            &mut rows_per_stmt,
            &mut rows_done,
            &mut cancel_rx,
            &progress,
        )
        .await?
        {
            cancelled = true;
            break;
        }
    }
    rx.close();
    let _ = on_event.send(GenEvent::Done {
        rows:      rows_done,
        ms:        started.elapsed().as_millis() as u64,
        cancelled,
    });
    Ok(())
}

// ── MySQL LOAD DATA LOCAL INFILE: evaluated and DECLINED (Phase 2a, 2026-10-17)
//
// By the numbers, not by taste:
//   • This row-by-row writer only ever serves runs BELOW the server-path
//     threshold (SERVER_THRESHOLD = 200_000 rows, utils/datagenSql.ts); past
//     that the panel switches to server-side INSERT…SELECT, measured
//     ~285–300k rows/s (docs/DATAGEN_DEEPDIVE.md §G2). The whole tier this
//     writer serves is ~1.5 s of inserting at the measured 137k rows/s
//     (debug build, local PG, 200k×3 cols) — the single writer is not the
//     wall where this path is actually used.
//   • adapt() converges to its designed ceiling (10k rows / 4 MiB per
//     statement) within a handful of statements on any connection faster
//     than 50 ms/round-trip, so the client side is at maximum early in a
//     run; LOAD DATA's estimated 300k–1M rows/s would shave ~1 s off a
//     workload this path never sees at scale.
//   • sqlx has no streaming LOCAL INFILE support (the client pushes the file
//     inline in the protocol handshake), so the path would mean a SECOND
//     MySQL driver — a whole extra auth/TLS/pool stack in the dependency
//     tree for one fast path — and LOCAL INFILE is off by default on current
//     MySQL (local_infile=0) and commonly stripped in hardened deployments,
//     so the fast path would regularly not exist at runtime anyway.
//   • When the single connection IS the wall (slow LAN / SSH tunnel, where
//     per-statement RTT dominates), the parallel writers above multiply
//     throughput without any new dependency.
// Revisit only with a measured run where adaptive INSERT saturates below the
// 200k threshold AND writers=MAX_WRITERS is already on.
gen_writer!(
    write_mysql,
    sqlx::MySqlPool,
    crate::db::mysql::execute,
    load_fk_pools_my,
    '`',
    write_chunk_my
);
gen_writer!(
    write_postgres,
    sqlx::PgPool,
    crate::db::postgres::execute,
    load_fk_pools_pg,
    '"',
    write_chunk_pg,
    use_copy
);

/// PG chunk writer — INSERT path (per-chunk transaction) or COPY fast path
/// (one atomic COPY per chunk). Same cancel/borrow/progress contract as the
/// MySQL one.
#[allow(clippy::too_many_arguments)]
pub(super) async fn write_chunk_pg<F: Fn(u64) + Send + Sync>(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Postgres>,
    table: &str,
    cols: &str,
    chunk: &[Vec<GenValue>],
    use_copy: bool,
    rows_per_stmt: &mut usize,
    rows_done: &mut u64,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    progress: &F,
) -> Result<bool, crate::apperror::AppError> {
    if cancel_rx.try_recv().is_ok() {
        return Ok(true);
    }
    if use_copy {
        let mut csv = String::with_capacity(chunk.len() * 64);
        for row in chunk {
            let line: Vec<String> = row.iter().map(|v| v.csv_field()).collect();
            csv.push_str(&line.join(","));
            csv.push('\n');
        }
        let copy_sql = format!("COPY {table} ({cols}) FROM STDIN WITH (FORMAT csv)");
        copy_pg(conn, &copy_sql, csv.as_bytes())
            .await
            .map_err(|e| format!("{e} (after {rows_done} rows)"))?;
        *rows_done += chunk.len() as u64;
        progress(*rows_done);
        return Ok(false);
    }
    crate::db::postgres::execute(&mut **conn, "BEGIN")
        .await
        .map(|_| ())?;
    let mut i = 0;
    while i < chunk.len() {
        if cancel_rx.try_recv().is_ok() {
            let _ = crate::db::postgres::execute(&mut **conn, "ROLLBACK").await;
            return Ok(true);
        }
        let (stmt, n) = build_insert(table, cols, &chunk[i..], *rows_per_stmt, false);
        let t0 = std::time::Instant::now();
        if let Err(e) = crate::db::postgres::execute(&mut **conn, &stmt).await {
            let _ = crate::db::postgres::execute(&mut **conn, "ROLLBACK").await;
            return Err(format!("insert failed after {rows_done} committed rows: {e}").into());
        }
        *rows_per_stmt = adapt(*rows_per_stmt, t0.elapsed().as_millis());
        i += n;
        *rows_done += n as u64;
        progress(*rows_done);
    }
    crate::db::postgres::execute(&mut **conn, "COMMIT")
        .await
        .map(|_| ())?;
    Ok(false)
}

/// Multi-row INSERT from the head of `rows`, capped by row count AND bytes.
/// Returns (statement, rows consumed).
pub(super) fn build_insert(
    table: &str,
    cols: &str,
    rows: &[Vec<GenValue>],
    max_rows: usize,
    mysql: bool,
) -> (String, usize) {
    let mut sql = format!("INSERT INTO {table} ({cols}) VALUES\n");
    // Literals are written straight into the statement buffer — no per-value
    // or per-tuple Strings (WP-11 11.2). The byte cap is enforced by writing
    // the tuple, then truncating it back out if it overflowed (never for the
    // first tuple: one row must always fit or nothing ever sends).
    let mut n = 0;
    for row in rows.iter().take(max_rows) {
        let mark = sql.len();
        if n > 0 {
            sql.push_str(",\n");
        }
        sql.push('(');
        let mut first = true;
        for v in row {
            if !first {
                sql.push_str(", ");
            }
            first = false;
            v.sql_literal_into(mysql, &mut sql);
        }
        sql.push(')');
        if n > 0 && sql.len() > STMT_BYTES_CAP {
            sql.truncate(mark);
            break;
        }
        n += 1;
    }
    (sql, n)
}

/// Self-tuning statement size: fast round-trips grow it, slow ones shrink it —
/// local sockets and SSH tunnels converge to sensible sizes on their own.
pub(super) fn adapt(rows_per_stmt: usize, elapsed_ms: u128) -> usize {
    if elapsed_ms < 50 {
        (rows_per_stmt * 2).min(10_000)
    } else if elapsed_ms > 1_000 {
        (rows_per_stmt / 2).max(250)
    } else {
        rows_per_stmt
    }
}
