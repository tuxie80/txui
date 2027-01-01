/// Whole-database multi-table writer (roadmap G3/G4): topologically sorted
/// parent-first table generation with per-table seed offsets and FK pool
/// loading between tables.
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use uuid::Uuid;

use crate::db::connection::get_session_pub;
use crate::db::types::LiveSession;
use crate::state::AppState;

use super::super::datagen_fk::{self, SelfRefCtx};
use super::super::datagen_formula;
use super::writer::{
    column_list, load_fk_pools_ms, load_fk_pools_my, load_fk_pools_pg, ms_column_list,
    rate_per_sec, spawn_generator, write_chunk_ms, write_chunk_my, write_chunk_pg,
    MSSQL_MAX_VALUES_ROWS,
};
use super::{default_locale, quote_datagen_table, validate_unique_groups, ColumnSpec};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableRun {
    /// Pre-quoted, schema-qualified name for SQL
    pub table:      String,
    /// Bare name for progress display
    pub label:      String,
    pub specs:      Vec<ColumnSpec>,
    pub row_count:  u64,
    pub seq_start:  i64,
    /// CREATE TABLE (+ separate CREATE INDEX statements on PG) run before inserting
    pub create_ddl: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbGenRun {
    pub session_id: Uuid,
    /// Statements run once, before any table (CREATE DATABASE/SCHEMA, USE …)
    pub pre_ddl:    Vec<String>,
    /// The frontend sends these FK-topologically ordered; generate_database
    /// re-sorts them server-side anyway (stable — a valid input is unchanged)
    /// and REFUSES the run with a readable report on a dependency cycle
    /// rather than inserting children before their parents.
    pub tables:     Vec<TableRun>,
    pub seed:       u32,
    /// One dictionary pack for the whole database run (Phase 2).
    #[serde(default = "default_locale")]
    pub locale:     String,
    pub use_copy:   bool,
    pub run_key:    String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DbGenEvent {
    /// A new table starts (index is 0-based)
    Table {
        index: usize,
        count: usize,
        label: String,
    },
    Progress {
        label:        String,
        rows_done:    u64,
        rows_total:   u64,
        total_done:   u64,
        total_rows:   u64,
        rows_per_sec: u64,
    },
    Done {
        rows:      u64,
        tables:    usize,
        ms:        u64,
        cancelled: bool,
    },
}

pub(super) async fn generate_database_inner(
    run: DbGenRun,
    on_event: Channel<DbGenEvent>,
    state: &AppState,
) -> Result<(), crate::apperror::AppError> {
    if state.is_read_only(&run.session_id).await {
        return Err("connection is read-only — data generation is blocked".into());
    }
    // This one also CREATEs and DROPs tables, so the border matters more here.
    state
        .check_prod_bulk(&run.session_id, "database generation")
        .await?;
    if state.has_open_transaction(&run.session_id).await {
        return Err("a transaction is open on this session — commit or roll back first. \
                    Generation writes on its own connections, so its rows would not be \
                    part of your transaction and Rollback would not remove them."
            .into());
    }
    let session = get_session_pub(run.session_id, &state.sessions).await?;

    // Phase 4b: the FK graph is sorted server-side, not trusted. The sort is
    // stable (an already-valid order — every shipped kit — comes back
    // identical, so per-table seed offsets don't move), self-references and
    // parents outside the run are not constraints, and a cycle is refused
    // with a readable report instead of hanging or generating orphans.
    let quote = match session.as_ref() {
        LiveSession::Mysql(_) => '`',
        LiveSession::Postgres(_) => '"',
        LiveSession::SqlServer(_) => '[',
        _ => return Err("data generation is not supported for this engine".into()),
    };
    let mut run = run;
    for t in &mut run.tables {
        datagen_formula::validate_specs(&t.specs)?;
        validate_unique_groups(&t.specs)?;
        t.table = quote_datagen_table(quote, &t.table)?;
    }
    {
        let topo: Vec<datagen_fk::TopoTable> = run
            .tables
            .iter()
            .map(|t| datagen_fk::TopoTable {
                key:   datagen_fk::ident_key(&t.table, quote),
                label: t.label.clone(),
                refs:  datagen_fk::fk_groups(&t.specs)
                    .iter()
                    .map(|g| datagen_fk::ident_key(&g.table, quote))
                    .collect(),
            })
            .collect();
        let order = datagen_fk::topo_order(&topo)?;
        if order.iter().enumerate().any(|(i, &o)| o != i) {
            let mut slots: Vec<Option<TableRun>> = run.tables.drain(..).map(Some).collect();
            run.tables = order
                .into_iter()
                .map(|i| slots[i].take().expect("each index used once"))
                .collect();
        }
    }

    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    // Session-prefixed so `cancel_session_work` finds it on close.
    let run_key = crate::state::ext_job_key(run.session_id, &run.run_key);
    state.ext_jobs.write().await.insert(run_key.clone(), cancel_tx);
    let result = match session.as_ref() {
        LiveSession::Mysql(pool) => db_write_mysql(pool.clone(), run, on_event, cancel_rx).await,
        LiveSession::Postgres(pool) => {
            db_write_postgres(pool.clone(), run, on_event, cancel_rx).await
        }
        LiveSession::SqlServer(_) => {
            db_write_sqlserver(session.clone(), run, on_event, cancel_rx).await
        }
        _ => unreachable!("the quote match above already rejected this engine"),
    };
    state.ext_jobs.write().await.remove(&run_key);
    result
}

fn db_progress(
    on_event: &Channel<DbGenEvent>,
    started: std::time::Instant,
    label: &str,
    rows_done: u64,
    rows_total: u64,
    total_done: u64,
    total_rows: u64,
) {
    let ms = started.elapsed().as_millis().max(1) as u64;
    let _ = on_event.send(DbGenEvent::Progress {
        label: label.to_string(),
        rows_done,
        rows_total,
        total_done,
        total_rows,
        rows_per_sec: rate_per_sec(total_done, ms),
    });
}

/// The whole-database twin of gen_writer! — many tables, parents first
/// (sorted in generate_database), per-table seed offsets so the run stays
/// reproducible; same engine-parameterization (WP-16 16.3).
macro_rules! db_gen_writer {
    ($name:ident, $pool:ty, $exec:path, $load_pools:path, $quote:literal, $write_chunk:ident $(, $use_copy:ident)?) => {
        async fn $name(
            pool: $pool,
            run: DbGenRun,
            on_event: Channel<DbGenEvent>,
            mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
        ) -> Result<(), crate::apperror::AppError> {
            let started = std::time::Instant::now();
            let mut conn = pool.acquire().await?;
            for ddl in &run.pre_ddl {
                $exec(&mut *conn, ddl).await.map(|_| ())
                    .map_err(|e| format!("DDL failed: {e}\n{ddl}"))?;
            }
            let total_rows: u64 = run.tables.iter().map(|t| t.row_count).sum();
            let table_count = run.tables.len();
            let mut total_done: u64 = 0;
            let mut cancelled = false;
            for (ti, t) in run.tables.iter().enumerate() {
                let _ = on_event.send(DbGenEvent::Table { index: ti, count: table_count, label: t.label.clone() });
                for ddl in &t.create_ddl {
                    $exec(&mut *conn, ddl).await.map(|_| ())
                        .map_err(|e| format!("CREATE {} failed: {e}", t.label))?;
                }
                // Parents are already inserted (topological order) — pools see them.
                // A self-referencing FK (manager_id → employees.id) resolves
                // arithmetically instead: the table is empty at this point,
                // so a loaded pool would be empty (Phase 4b).
                let table_seed = run.seed.wrapping_add(ti as u32);
                let self_ctx = SelfRefCtx {
                    table_key: datagen_fk::ident_key(&t.table, $quote),
                    seq_start: t.seq_start,
                    specs: &t.specs,
                };
                let fk_pools = $load_pools(&mut conn, &t.specs, table_seed, Some(&self_ctx)).await?;
                // Per-table seed offset: each table gets its own stream, still
                // fully reproducible from the run seed. Kits always create
                // fresh tables, so there is nothing to continue past (0).
                let mut rx = spawn_generator(t.specs.clone(), t.row_count,
                    table_seed, t.seq_start, run.locale.clone(), fk_pools, 0);
                let cols = column_list(&t.specs, $quote);
                let mut rows_done: u64 = 0;
                let mut rows_per_stmt: usize = 2_000;
                let base = total_done;
                let progress = |done: u64| db_progress(&on_event, started, &t.label,
                    done, t.row_count, base + done, total_rows);
                while let Some(chunk) = rx.recv().await {
                    if $write_chunk(&mut conn, &t.table, &cols, &chunk, $(run.$use_copy,)?
                        &mut rows_per_stmt, &mut rows_done, &mut cancel_rx, &progress).await
                        .map_err(|e| format!("{}: {e}", t.label))?
                    {
                        cancelled = true;
                        break;
                    }
                }
                rx.close();
                total_done = base + rows_done;
                if cancelled { break; }
            }
            let _ = on_event.send(DbGenEvent::Done {
                rows: total_done, tables: table_count,
                ms: started.elapsed().as_millis() as u64, cancelled,
            });
            Ok(())
        }
    };
}

/// The whole-database twin of `write_sqlserver`.
///
/// Same reason it is not built from `db_gen_writer!`: a SQL Server session is
/// one pinned connection, not a pool. Which is also what the per-table
/// transactions want — every chunk commits on the same connection the CREATEs
/// ran on, so a cancel leaves a coherent database rather than half a table
/// belonging to a connection that has gone back to the pool.
pub(super) async fn db_write_sqlserver(
    session: std::sync::Arc<crate::db::types::LiveSession>,
    run: DbGenRun,
    on_event: Channel<DbGenEvent>,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), crate::apperror::AppError> {
    let crate::db::types::LiveSession::SqlServer(s) = session.as_ref() else {
        return Err("not a SQL Server session".into());
    };
    use crate::db::sqlserver::execute as ms;

    let started = std::time::Instant::now();
    for ddl in &run.pre_ddl {
        ms(s, ddl)
            .await
            .map(|_| ())
            .map_err(|e| format!("DDL failed: {e}\n{ddl}"))?;
    }
    let total_rows: u64 = run.tables.iter().map(|t| t.row_count).sum();
    let table_count = run.tables.len();
    let mut total_done: u64 = 0;
    let mut cancelled = false;

    for (ti, t) in run.tables.iter().enumerate() {
        let _ = on_event.send(DbGenEvent::Table {
            index: ti,
            count: table_count,
            label: t.label.clone(),
        });
        for ddl in &t.create_ddl {
            ms(s, ddl)
                .await
                .map(|_| ())
                .map_err(|e| format!("CREATE {} failed: {e}", t.label))?;
        }
        // Parents are inserted first (the tables were topologically sorted in
        // generate_database), so the pools see real parent rows. A
        // self-referencing FK resolves arithmetically (FkPool::SelfSeq).
        let table_seed = run.seed.wrapping_add(ti as u32);
        let self_ctx = SelfRefCtx {
            table_key: datagen_fk::ident_key(&t.table, '['),
            seq_start: t.seq_start,
            specs:     &t.specs,
        };
        let fk_pools = load_fk_pools_ms(s, &t.specs, table_seed, Some(&self_ctx)).await?;
        // Kits always create fresh tables — nothing to continue past (0).
        let mut rx = spawn_generator(
            t.specs.clone(),
            t.row_count,
            table_seed,
            t.seq_start,
            run.locale.clone(),
            fk_pools,
            0,
        );
        let cols = ms_column_list(&t.specs);
        let mut rows_done: u64 = 0;
        // Starts AT the cap rather than the shared 2,000 — a first statement of
        // 2,000 VALUES rows is Msg 10738 before the adaptive sizing ever runs.
        let mut rows_per_stmt: usize = MSSQL_MAX_VALUES_ROWS;
        let base = total_done;
        let progress = |done: u64| {
            db_progress(
                &on_event,
                started,
                &t.label,
                done,
                t.row_count,
                base + done,
                total_rows,
            )
        };
        while let Some(chunk) = rx.recv().await {
            if write_chunk_ms(
                s,
                &t.table,
                &cols,
                &chunk,
                &mut rows_per_stmt,
                &mut rows_done,
                &mut cancel_rx,
                &progress,
            )
            .await
            .map_err(|e| format!("{}: {e}", t.label))?
            {
                cancelled = true;
                break;
            }
        }
        rx.close();
        total_done = base + rows_done;
        if cancelled {
            break;
        }
    }

    let _ = on_event.send(DbGenEvent::Done {
        rows:      total_done,
        tables:    table_count,
        ms:        started.elapsed().as_millis() as u64,
        cancelled,
    });
    Ok(())
}

db_gen_writer!(
    db_write_mysql,
    sqlx::MySqlPool,
    crate::db::mysql::execute,
    load_fk_pools_my,
    '`',
    write_chunk_my
);
db_gen_writer!(
    db_write_postgres,
    sqlx::PgPool,
    crate::db::postgres::execute,
    load_fk_pools_pg,
    '"',
    write_chunk_pg,
    use_copy
);
