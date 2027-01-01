use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use sqlx::{AssertSqlSafe, Connection};
use uuid::Uuid;

use crate::apperror::{AppError, ErrorCode};
use crate::db::types::{LiveSession, QueryResult};
use crate::state::AppState;

use super::{QueryLabPlanEvidence, QueryLabSetting};

const MAX_PLAN_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn plan_text(result: &QueryResult) -> Result<String, AppError> {
    let text = result
        .rows
        .iter()
        .filter_map(|row| row.last())
        .map(|value| match value {
            serde_json::Value::String(text) => text.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        return Err(AppError::local("Query Lab received an empty plan"));
    }
    if text.len() > MAX_PLAN_BYTES {
        return Err(AppError::local(
            "Query Lab plan exceeds the 4 MiB evidence limit",
        ));
    }
    Ok(text)
}

pub(super) fn estimated(
    label: &str,
    format: &str,
    content: String,
    elapsed_ms: u64,
) -> QueryLabPlanEvidence {
    QueryLabPlanEvidence {
        label: label.into(),
        format: format.into(),
        content,
        elapsed_ms,
        elapsed_us: None,
    }
}

pub(super) fn estimated_precise(
    label: &str,
    format: &str,
    content: String,
    started: Instant,
) -> QueryLabPlanEvidence {
    let elapsed = started.elapsed();
    QueryLabPlanEvidence {
        label: label.into(),
        format: format.into(),
        content,
        elapsed_ms: elapsed.as_millis() as u64,
        elapsed_us: Some(elapsed.as_micros() as u64),
    }
}

pub(super) fn pg_option_fallback_sql(error_message: &str, sql: &str) -> Option<String> {
    error_message
        .contains("EXPLAIN option")
        .then(|| format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}"))
}

pub(super) fn is_cancel_or_timeout(error: &AppError) -> bool {
    matches!(error.code, ErrorCode::Cancelled | ErrorCode::Timeout)
}

pub(super) async fn mysql_statement(
    conn: &mut sqlx::MySqlConnection,
    sql: &str,
    cancel: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<QueryResult, AppError> {
    tokio::select! {
        result = crate::db::mysql::execute(conn, sql) => result.map_err(Into::into),
        _ = cancel => Err(AppError::new(ErrorCode::Cancelled, "Query Lab baseline was cancelled")),
    }
}

pub(super) async fn pg_statement(
    conn: &mut sqlx::PgConnection,
    sql: &str,
    cancel: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<QueryResult, AppError> {
    tokio::select! {
        result = crate::db::postgres::execute(conn, sql) => result.map_err(Into::into),
        _ = cancel => Err(AppError::new(ErrorCode::Cancelled, "Query Lab baseline was cancelled")),
    }
}

async fn mysql_measured_statement(
    conn: &mut sqlx::MySqlConnection,
    sql: &str,
    timeout_ms: u64,
    cancel: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<QueryResult, AppError> {
    match tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        mysql_statement(conn, sql, cancel),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(AppError::new(
            ErrorCode::Timeout,
            "Query Lab measured plan exceeded its timeout",
        )),
    }
}

async fn pg_measured_statement(
    conn: &mut sqlx::PgConnection,
    sql: &str,
    timeout_ms: u64,
    cancel: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<QueryResult, AppError> {
    match tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        pg_statement(conn, sql, cancel),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(AppError::new(
            ErrorCode::Timeout,
            "Query Lab measured plan exceeded its timeout",
        )),
    }
}

async fn cancel_mysql_backend_best_effort(pool: &sqlx::MySqlPool, backend_id: u64) {
    if backend_id == 0 {
        return;
    }
    let sql = format!("KILL QUERY {backend_id}");
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        sqlx::query(AssertSqlSafe(sql)).execute(pool),
    )
    .await;
}

pub(super) async fn cancel_pg_backend_best_effort(pool: &sqlx::PgPool, backend_id: u64) {
    let Ok(pid) = i32::try_from(backend_id) else {
        return;
    };
    if pid <= 0 {
        return;
    }
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        sqlx::query("SELECT pg_cancel_backend($1)")
            .bind(pid)
            .execute(pool),
    )
    .await;
}

pub(super) async fn cancel_session_backend_best_effort(
    state: &AppState,
    session_id: Uuid,
    backend_id: u64,
) {
    let Ok(session) = crate::db::connection::get_session_pub(session_id, &state.sessions).await
    else {
        return;
    };
    match session.as_ref() {
        LiveSession::Mysql(pool) => cancel_mysql_backend_best_effort(pool, backend_id).await,
        LiveSession::Postgres(pool) => cancel_pg_backend_best_effort(pool, backend_id).await,
        _ => {}
    }
}

/// Dedicated detached connection for Query Lab experiments (baseline, HypoPG,
/// real-index, rewrite, and benchmark). Captures version, backend id, and
/// original session timeout, switches to the target database/search_path,
/// applies the bounded timeout, and restores + closes cleanly so no session
/// state ever leaks back into the shared pool.
pub(super) enum LabConnection {
    Mysql {
        conn: sqlx::MySqlConnection,
        version: String,
        previous_timeout: f64,
        backend_id: u64,
    },
    Postgres {
        conn: sqlx::PgConnection,
        version: String,
        previous_timeout: String,
        backend_id: u64,
    },
}

impl LabConnection {
    pub(super) async fn acquire(
        session_id: Uuid,
        state: &AppState,
        database: &str,
        timeout_ms: u64,
        label: &str,
        unsupported_msg: &str,
    ) -> Result<Self, AppError> {
        let session = crate::db::connection::get_session_pub(session_id, &state.sessions).await?;
        match session.as_ref() {
            LiveSession::Mysql(pool) => {
                Self::acquire_mysql(pool, database, timeout_ms, label).await
            }
            LiveSession::Postgres(pool) => {
                Self::acquire_postgres(pool, database, timeout_ms, label).await
            }
            _ => Err(AppError::unsupported(unsupported_msg)),
        }
    }

    pub(super) async fn acquire_mysql(
        pool: &sqlx::MySqlPool,
        database: &str,
        timeout_ms: u64,
        label: &str,
    ) -> Result<Self, AppError> {
        let mut conn = pool
            .acquire()
            .await
            .map_err(|error| {
                AppError::local(format!(
                    "Query Lab could not acquire its {label} connection: {error}"
                ))
            })?
            .detach();
        let setup: Result<(String, f64, u64), AppError> = async {
            let version = sqlx::query_scalar::<_, String>("SELECT VERSION()")
                .fetch_one(&mut conn)
                .await?;
            let is_maria = version.to_lowercase().contains("mariadb");
            let previous_timeout = if is_maria {
                sqlx::query_scalar::<_, f64>("SELECT @@max_statement_time")
                    .fetch_one(&mut conn)
                    .await?
            } else {
                sqlx::query_scalar::<_, f64>("SELECT CAST(@@max_execution_time AS DOUBLE)")
                    .fetch_one(&mut conn)
                    .await?
                    / 1000.0
            };
            let backend_id = sqlx::query_scalar::<_, u64>("SELECT CONNECTION_ID()")
                .fetch_one(&mut conn)
                .await?;
            crate::db::mysql::execute(
                &mut conn,
                &format!("USE `{}`", database.replace('`', "``")),
            )
            .await?;
            if is_maria {
                crate::db::mysql::execute(
                    &mut conn,
                    &format!("SET SESSION max_statement_time={}", timeout_ms as f64 / 1000.0),
                )
                .await?;
            } else {
                crate::db::mysql::execute(
                    &mut conn,
                    &format!("SET SESSION max_execution_time={timeout_ms}"),
                )
                .await?;
            }
            Ok((version, previous_timeout, backend_id))
        }
        .await;
        match setup {
            Ok((version, previous_timeout, backend_id)) => Ok(Self::Mysql {
                conn,
                version,
                previous_timeout,
                backend_id,
            }),
            Err(error) => {
                let _ = conn.close().await;
                Err(error)
            }
        }
    }

    pub(super) async fn acquire_postgres(
        pool: &sqlx::PgPool,
        database: &str,
        timeout_ms: u64,
        label: &str,
    ) -> Result<Self, AppError> {
        let mut conn = pool
            .acquire()
            .await
            .map_err(|error| {
                AppError::local(format!(
                    "Query Lab could not acquire its {label} connection: {error}"
                ))
            })?
            .detach();
        let setup: Result<(String, String, u64), AppError> = async {
            let version = sqlx::query_scalar::<_, String>("SELECT version()")
                .fetch_one(&mut conn)
                .await?;
            let backend_id = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
                .fetch_one(&mut conn)
                .await? as u64;
            crate::db::postgres::execute(
                &mut conn,
                &format!("SET search_path TO \"{}\"", database.replace('"', "\"\"")),
            )
            .await?;
            let previous_timeout = sqlx::query_scalar::<_, String>("SHOW statement_timeout")
                .fetch_one(&mut conn)
                .await?;
            crate::db::postgres::execute(
                &mut conn,
                &format!("SET statement_timeout = {timeout_ms}"),
            )
            .await?;
            Ok((version, previous_timeout, backend_id))
        }
        .await;
        match setup {
            Ok((version, previous_timeout, backend_id)) => Ok(Self::Postgres {
                conn,
                version,
                previous_timeout,
                backend_id,
            }),
            Err(error) => {
                let _ = conn.close().await;
                Err(error)
            }
        }
    }

    pub(super) fn backend_id(&self) -> u64 {
        match self {
            Self::Mysql { backend_id, .. } | Self::Postgres { backend_id, .. } => *backend_id,
        }
    }

    pub(super) fn version(&self) -> &str {
        match self {
            Self::Mysql { version, .. } | Self::Postgres { version, .. } => version,
        }
    }

    pub(super) fn pg_conn_mut(&mut self) -> Option<&mut sqlx::PgConnection> {
        match self {
            Self::Postgres { conn, .. } => Some(conn),
            Self::Mysql { .. } => None,
        }
    }

    pub(super) async fn statement(
        &mut self,
        sql: &str,
        cancel: &mut tokio::sync::oneshot::Receiver<()>,
    ) -> Result<QueryResult, AppError> {
        match self {
            Self::Mysql { conn, .. } => mysql_statement(conn, sql, cancel).await,
            Self::Postgres { conn, .. } => pg_statement(conn, sql, cancel).await,
        }
    }

    pub(super) async fn capped(
        &mut self,
        sql: &str,
        max_rows: usize,
        cancel: &mut tokio::sync::oneshot::Receiver<()>,
    ) -> Result<QueryResult, AppError> {
        tokio::select! {
            result = async {
                match self {
                    Self::Mysql { conn, .. } => crate::db::mysql::execute_capped(conn, sql, Some(max_rows)).await,
                    Self::Postgres { conn, .. } => crate::db::postgres::execute_capped(conn, sql, Some(max_rows)).await,
                }
            } => result.map_err(Into::into),
            _ = cancel => Err(AppError::new(ErrorCode::Cancelled, "Query Lab rewrite was cancelled")),
        }
    }

    pub(super) async fn timed(
        &mut self,
        sql: &str,
        timeout_ms: u64,
        cancel: &mut tokio::sync::oneshot::Receiver<()>,
    ) -> Result<u64, AppError> {
        let started = Instant::now();
        let execution = async {
            match self {
                Self::Mysql { conn, .. } => {
                    let mut stream = sqlx::raw_sql(AssertSqlSafe(sql)).fetch_many(conn);
                    while stream.try_next().await?.is_some() {}
                    Ok::<(), sqlx::Error>(())
                }
                Self::Postgres { conn, .. } => {
                    let mut stream = sqlx::raw_sql(AssertSqlSafe(sql)).fetch_many(conn);
                    while stream.try_next().await?.is_some() {}
                    Ok::<(), sqlx::Error>(())
                }
            }
        };
        tokio::select! {
            result = tokio::time::timeout(Duration::from_millis(timeout_ms), execution) => {
                match result {
                    Ok(Ok(())) => Ok(started.elapsed().as_millis() as u64),
                    Ok(Err(error)) => Err(AppError::from(error)),
                    Err(_) => Err(AppError::new(ErrorCode::Timeout, "Query Lab benchmark run exceeded its timeout")),
                }
            },
            _ = cancel => Err(AppError::new(ErrorCode::Cancelled, "Query Lab benchmark run was cancelled")),
        }
    }

    pub(super) async fn raw(&mut self, sql: &str) -> Result<(), AppError> {
        match self {
            Self::Mysql { conn, .. } => crate::db::mysql::execute(conn, sql)
                .await
                .map(|_| ())
                .map_err(Into::into),
            Self::Postgres { conn, .. } => crate::db::postgres::execute(conn, sql)
                .await
                .map(|_| ())
                .map_err(Into::into),
        }
    }

    pub(super) async fn estimated_plan(
        &mut self,
        sql: &str,
        cancel: &mut tokio::sync::oneshot::Receiver<()>,
    ) -> Result<QueryLabPlanEvidence, AppError> {
        let started = Instant::now();
        let result = match self {
            Self::Mysql { conn, .. } => {
                mysql_statement(conn, &format!("EXPLAIN FORMAT=JSON {sql}"), cancel).await?
            }
            Self::Postgres { conn, .. } => {
                pg_statement(conn, &format!("EXPLAIN (FORMAT JSON) {sql}"), cancel).await?
            }
        };
        Ok(estimated(
            "estimated",
            "json",
            plan_text(&result)?,
            started.elapsed().as_millis() as u64,
        ))
    }

    pub(super) async fn measured_plan(
        &mut self,
        sql: &str,
        timeout_ms: u64,
        cancel: &mut tokio::sync::oneshot::Receiver<()>,
        precise: bool,
    ) -> Result<QueryLabPlanEvidence, AppError> {
        let started = Instant::now();
        let (format, result) = match self {
            Self::Mysql { conn, version, .. } => {
                let is_maria = version.to_lowercase().contains("mariadb");
                let (_, explain) =
                    crate::commands::quality::mysql_analyze_statements(version, sql, timeout_ms);
                let result = mysql_measured_statement(conn, &explain, timeout_ms, cancel).await?;
                (if is_maria { "json" } else { "text" }, result)
            }
            Self::Postgres { conn, .. } => {
                let full = format!("EXPLAIN (ANALYZE, BUFFERS, WAL, SETTINGS, FORMAT JSON) {sql}");
                let result = match pg_measured_statement(conn, &full, timeout_ms, cancel).await {
                    Err(error) => match pg_option_fallback_sql(&error.message, sql) {
                        Some(fallback) => {
                            pg_measured_statement(conn, &fallback, timeout_ms, cancel).await?
                        }
                        None => return Err(error),
                    },
                    Ok(res) => res,
                };
                ("json", result)
            }
        };
        let content = plan_text(&result)?;
        Ok(if precise {
            estimated_precise("executed_query", format, content, started)
        } else {
            estimated(
                "executed_query",
                format,
                content,
                started.elapsed().as_millis() as u64,
            )
        })
    }

    pub(super) async fn baseline_settings(
        &mut self,
        timeout_ms: u64,
    ) -> Result<Vec<QueryLabSetting>, AppError> {
        match self {
            Self::Mysql { conn, version, .. } => {
                let is_maria = version.to_lowercase().contains("mariadb");
                let buffer_pool = sqlx::query_scalar::<_, Option<String>>(
                    "SELECT CAST(@@innodb_buffer_pool_size AS CHAR)",
                )
                .fetch_one(conn)
                .await?;
                Ok(vec![
                    QueryLabSetting {
                        name: "innodb_buffer_pool_size".into(),
                        value: buffer_pool,
                    },
                    QueryLabSetting {
                        name: if is_maria {
                            "max_statement_time".into()
                        } else {
                            "max_execution_time".into()
                        },
                        value: Some(timeout_ms.to_string()),
                    },
                ])
            }
            Self::Postgres { conn, .. } => {
                let settings = sqlx::query_as::<_, (String, String, String)>(
                    "SELECT current_setting('shared_buffers'), current_setting('work_mem'), current_setting('effective_cache_size')",
                )
                .fetch_one(conn)
                .await?;
                Ok(vec![
                    QueryLabSetting {
                        name: "shared_buffers".into(),
                        value: Some(settings.0),
                    },
                    QueryLabSetting {
                        name: "work_mem".into(),
                        value: Some(settings.1),
                    },
                    QueryLabSetting {
                        name: "effective_cache_size".into(),
                        value: Some(settings.2),
                    },
                    QueryLabSetting {
                        name: "statement_timeout".into(),
                        value: Some(timeout_ms.to_string()),
                    },
                ])
            }
        }
    }

    pub(super) fn cleanup_setting(&self) -> QueryLabSetting {
        match self {
            Self::Mysql { .. } => QueryLabSetting {
                name: "cleanup".into(),
                value: Some("timeout restored and dedicated connection closed".into()),
            },
            Self::Postgres { .. } => QueryLabSetting {
                name: "cleanup".into(),
                value: Some("statement_timeout restored and dedicated connection closed".into()),
            },
        }
    }

    pub(super) async fn restore(&mut self) -> Result<(), AppError> {
        match self {
            Self::Mysql {
                conn,
                version,
                previous_timeout,
                ..
            } => {
                let sql = if version.to_lowercase().contains("mariadb") {
                    format!("SET SESSION max_statement_time={previous_timeout}")
                } else {
                    format!(
                        "SET SESSION max_execution_time={}",
                        (*previous_timeout * 1000.0) as u64
                    )
                };
                crate::db::mysql::execute(conn, &sql)
                    .await
                    .map(|_| ())
                    .map_err(Into::into)
            }
            Self::Postgres {
                conn,
                previous_timeout,
                ..
            } => {
                sqlx::query("SELECT set_config('statement_timeout', $1, false)")
                    .bind(previous_timeout.as_str())
                    .execute(conn)
                    .await?;
                Ok(())
            }
        }
    }

    pub(super) async fn close(self) -> Result<(), AppError> {
        match self {
            Self::Mysql { conn, .. } => conn.close().await.map_err(Into::into),
            Self::Postgres { conn, .. } => conn.close().await.map_err(Into::into),
        }
    }

    pub(super) async fn abort_on_cancel_or_timeout(self, state: &AppState, session_id: Uuid) {
        let backend_id = self.backend_id();
        cancel_session_backend_best_effort(state, session_id, backend_id).await;
        drop(self);
    }
}
