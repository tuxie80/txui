/// Shared execution engine for both migration scratch rehearsals and live
/// deployments: detached admin connection acquisition, backend ID lookup,
/// target schema selection, kill-handle registration, statement drain loop,
/// per-statement audit logging, clean teardown, and status persistence.
use futures_util::TryStreamExt;
use serde::Serialize;
use sqlx::{AssertSqlSafe, Connection, SqlSafeStr};
use uuid::Uuid;

use crate::apperror::AppError;
use crate::db::types::Engine;
use crate::state::AppState;

use super::clone::{mysql_ident, pg_ident};
use super::{deployment_status, scratch_execution_status, MigrationStatementInput};

pub(super) enum AdminConnection {
    My(sqlx::MySqlConnection),
    Pg(sqlx::PgConnection),
}

impl AdminConnection {
    pub(super) async fn execute(&mut self, sql: &str) -> Result<(), AppError> {
        match self {
            Self::My(conn) => sqlx::raw_sql(AssertSqlSafe(sql.to_owned()).into_sql_str())
                .execute(conn)
                .await
                .map(|_| ())
                .map_err(AppError::from),
            Self::Pg(conn) => sqlx::raw_sql(AssertSqlSafe(sql.to_owned()).into_sql_str())
                .execute(conn)
                .await
                .map(|_| ())
                .map_err(AppError::from),
        }
    }

    pub(super) async fn drain(&mut self, sql: &str) -> Result<u64, sqlx::Error> {
        let mut affected = 0u64;
        match self {
            Self::My(conn) => {
                let mut stream = sqlx::raw_sql(AssertSqlSafe(sql)).fetch_many(conn);
                while let Some(item) = stream.try_next().await? {
                    if let sqlx::Either::Left(done) = item {
                        affected = affected.saturating_add(done.rows_affected());
                    }
                }
            }
            Self::Pg(conn) => {
                let mut stream = sqlx::raw_sql(AssertSqlSafe(sql)).fetch_many(conn);
                while let Some(item) = stream.try_next().await? {
                    if let sqlx::Either::Left(done) = item {
                        affected = affected.saturating_add(done.rows_affected());
                    }
                }
            }
        }
        Ok(affected)
    }

    pub(super) async fn backend_id(&mut self) -> Result<u64, AppError> {
        match self {
            Self::My(conn) => Ok(sqlx::query_scalar("SELECT CONNECTION_ID()")
                .fetch_one(conn)
                .await?),
            Self::Pg(conn) => {
                let id: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                    .fetch_one(conn)
                    .await?;
                u64::try_from(id)
                    .map_err(|_| AppError::local("PostgreSQL returned an invalid backend pid"))
            }
        }
    }

    pub(super) async fn scratch_exists(&mut self, name: &str) -> Result<bool, AppError> {
        let count: i64 = match self {
            Self::My(conn) => sqlx::query_scalar(
                "SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = ?",
            )
            .bind(name)
            .fetch_one(conn)
            .await?,
            Self::Pg(conn) => sqlx::query_scalar(
                "SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = $1",
            )
            .bind(name)
            .fetch_one(conn)
            .await?,
        };
        Ok(count > 0)
    }

    pub(super) async fn close(self) {
        let _ = self.close_checked().await;
    }

    pub(super) async fn close_checked(self) -> Result<(), AppError> {
        match self {
            Self::My(conn) => conn.close().await.map_err(AppError::from),
            Self::Pg(conn) => conn.close().await.map_err(AppError::from),
        }
    }
}

pub(super) async fn admin_for(
    state: &AppState,
    session_id: Uuid,
) -> Result<(Engine, AdminConnection), AppError> {
    let session = crate::db::connection::get_session_pub(session_id, &state.sessions).await?;
    match session.as_ref() {
        crate::db::types::LiveSession::Mysql(pool) => {
            Ok((Engine::Mysql, AdminConnection::My(pool.acquire().await?.detach())))
        }
        crate::db::types::LiveSession::Postgres(pool) => {
            Ok((Engine::Postgres, AdminConnection::Pg(pool.acquire().await?.detach())))
        }
        _ => Err(AppError::unsupported(
            "scratch rehearsal supports MySQL/MariaDB and PostgreSQL only",
        )),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationStatementExecution {
    pub number:        u64,
    pub line:          u64,
    pub ms:            u64,
    pub rows_affected: u64,
    pub ok:            bool,
    pub error:         Option<String>,
    pub error_code:    String,
    pub db_code:       String,
    pub sqlstate:      String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationExecutionResult {
    pub run_key:         String,
    pub sql_sha256:      String,
    pub backend_id:      Option<u64>,
    pub statement_total: u64,
    pub executed:        u64,
    pub committed:       u64,
    pub unknown:         u64,
    pub failed:          u64,
    pub not_started:     u64,
    pub statements:      Vec<MigrationStatementExecution>,
    pub ok:              bool,
    pub cancelled:       bool,
    pub partial:         bool,
    pub ms:              u64,
    pub error:           Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MigrationDeploymentEvent {
    Started {
        run_key:         String,
        statement_total: u64,
        database:        String,
    },
    Backend {
        backend_id: u64,
    },
    Statement {
        statement:   MigrationStatementExecution,
        committed:   u64,
        unknown:     u64,
        failed:      u64,
        not_started: u64,
    },
    Done {
        ok:          bool,
        cancelled:   bool,
        committed:   u64,
        unknown:     u64,
        failed:      u64,
        not_started: u64,
    },
}

fn send_deployment_event(
    on_event: Option<&tauri::ipc::Channel<MigrationDeploymentEvent>>,
    event: MigrationDeploymentEvent,
) {
    if let Some(channel) = on_event {
        let _ = channel.send(event);
    }
}

pub(super) fn execution_summary(
    run_key: &str,
    sql_sha256: String,
    statement_total: usize,
) -> MigrationExecutionResult {
    MigrationExecutionResult {
        run_key:         run_key.into(),
        sql_sha256,
        backend_id:      None,
        statement_total: statement_total as u64,
        executed:        0,
        committed:       0,
        unknown:         0,
        failed:          0,
        not_started:     statement_total as u64,
        statements:      Vec::new(),
        ok:              false,
        cancelled:       false,
        partial:         false,
        ms:              0,
        error:           None,
    }
}

pub(super) fn finalize_execution_counts(
    summary: &mut MigrationExecutionResult,
    started: std::time::Instant,
) {
    summary.committed = summary.executed;
    summary.not_started = summary
        .statement_total
        .saturating_sub(summary.statements.len() as u64);
    summary.ms = started.elapsed().as_millis() as u64;
    summary.partial = summary.executed > 0
        || summary.failed > 0
        || summary.unknown > 0
        || !summary.ok && !summary.statements.is_empty();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunMode {
    Rehearsal,
    Deployment,
}

pub(super) struct RunRequest<'a> {
    pub mode:           RunMode,
    pub session_id:     Uuid,
    pub run_key:        &'a str,
    pub engine:         Engine,
    pub target_schema:  &'a str,
    pub sql_sha256:     String,
    pub raw_statements: &'a [String],
    pub metadata:       &'a [MigrationStatementInput],
    pub cancel_key:     &'a str,
    pub on_event:       Option<&'a tauri::ipc::Channel<MigrationDeploymentEvent>>,
}

async fn finish_run(
    state: &AppState,
    req: &RunRequest<'_>,
    status: &str,
    started: std::time::Instant,
    mut summary: MigrationExecutionResult,
) -> Result<MigrationExecutionResult, AppError> {
    finalize_execution_counts(&mut summary, started);
    match req.mode {
        RunMode::Rehearsal => {
            let persisted_hash = (status == "executed").then_some(summary.sql_sha256.as_str());
            if let Err(error) = scratch_execution_status(
                state,
                req.run_key,
                status,
                summary.error.as_deref(),
                persisted_hash,
            )
            .await
            {
                summary.ok = false;
                summary.partial = true;
                let message = format!(
                    "execution finished, but its scratch registry state could not be saved: {error}"
                );
                summary.error = Some(match summary.error {
                    Some(previous) => format!("{previous}; {message}"),
                    None => message,
                });
            }
        }
        RunMode::Deployment => {
            if let Err(error) =
                deployment_status(state, req.run_key, status, summary.error.as_deref()).await
            {
                summary.ok = false;
                summary.partial = true;
                let message = format!(
                    "deployment finished, but its durable run state could not be saved: {error}"
                );
                summary.error = Some(match summary.error {
                    Some(previous) => format!("{previous}; {message}"),
                    None => message,
                });
            }
            send_deployment_event(
                req.on_event,
                MigrationDeploymentEvent::Done {
                    ok:          summary.ok,
                    cancelled:   summary.cancelled,
                    committed:   summary.committed,
                    unknown:     summary.unknown,
                    failed:      summary.failed,
                    not_started: summary.not_started,
                },
            );
        }
    }
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
async fn audit_statement(
    state: &AppState,
    req: &RunRequest<'_>,
    statement: &MigrationStatementExecution,
    total: usize,
    sql: &str,
    started_at: String,
) {
    let start = state.session_starts.read().await.get(&req.session_id).cloned();
    let (run_id, tab_title, source, log_label) = match req.mode {
        RunMode::Rehearsal => (
            format!("migration-rehearsal:{}", req.run_key),
            "Migration Cockpit (rehearsal)",
            "migration_rehearsal",
            "migration rehearsal",
        ),
        RunMode::Deployment => (
            format!("migration:{}", req.run_key),
            "Migration Cockpit (deployment)",
            "migration",
            "migration deployment",
        ),
    };
    let entry = crate::commands::audit::AuditInsert {
        run_id,
        stmt_index: Some(statement.number as i64),
        stmt_total: Some(total as i64),
        session_id: req.session_id.to_string(),
        tab_title: tab_title.into(),
        database: req.target_schema.into(),
        source: source.into(),
        started_at,
        ended_at: crate::commands::audit::lifecycle_now(),
        duration_ms: statement.ms as i64,
        connection_name: start
            .as_ref()
            .map(|value| value.connection_name.clone())
            .unwrap_or_default(),
        db_user: start
            .as_ref()
            .map(|value| value.db_user.clone())
            .unwrap_or_default(),
        engine: req.engine.wire_name().into(),
        ok: statement.ok,
        rows_out: 0,
        rows_affected: statement.ok.then_some(statement.rows_affected as i64),
        error: statement.error.clone(),
        error_code: statement.error_code.clone(),
        db_code: statement.db_code.clone(),
        sqlstate: statement.sqlstate.clone(),
        sql: sql.into(),
    };
    if let Err(error) = crate::commands::audit::insert(&state.history, &entry).await {
        eprintln!("[audit] {log_label} insert failed: {error:#}");
    }
}

/// Unified acquire → backend_id → select-schema → kill-registration →
/// drain-loop execution engine shared by scratch rehearsal and deployment.
pub(super) async fn run_statements(
    state: &AppState,
    req: RunRequest<'_>,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<MigrationExecutionResult, AppError> {
    let started = std::time::Instant::now();
    let total = req.raw_statements.len();
    let mut summary = execution_summary(req.run_key, req.sql_sha256.clone(), total);
    let is_rehearsal = req.mode == RunMode::Rehearsal;

    if req.mode == RunMode::Deployment {
        send_deployment_event(
            req.on_event,
            MigrationDeploymentEvent::Started {
                run_key:         req.run_key.into(),
                statement_total: total as u64,
                database:        req.target_schema.into(),
            },
        );
    }

    if cancel_rx.try_recv().is_ok() {
        summary.cancelled = true;
        summary.error = Some(if is_rehearsal {
            "migration rehearsal cancelled before acquiring a connection; no migration statement ran".into()
        } else {
            "deployment cancelled before acquiring a connection; no migration statement ran".into()
        });
        return finish_run(state, &req, "execution_cancelled", started, summary).await;
    }

    let acquired = tokio::select! {
        result = admin_for(state, req.session_id) => Some(result),
        _ = &mut *cancel_rx => None,
    };
    let (_, mut admin) = match acquired {
        Some(Ok(connection)) => connection,
        Some(Err(error)) => {
            summary.error = Some(if is_rehearsal {
                format!("could not acquire the pinned rehearsal connection: {error}")
            } else {
                format!("could not acquire the dedicated deployment connection: {error}")
            });
            return finish_run(state, &req, "execution_failed", started, summary).await;
        }
        None => {
            summary.cancelled = true;
            summary.error = Some(if is_rehearsal {
                "migration rehearsal cancelled before acquiring a connection; no migration statement ran".into()
            } else {
                "deployment cancelled before acquiring a connection; no migration statement ran".into()
            });
            return finish_run(state, &req, "execution_cancelled", started, summary).await;
        }
    };

    let backend = tokio::select! {
        result = admin.backend_id() => Some(result),
        _ = &mut *cancel_rx => None,
    };
    match backend {
        Some(Ok(id)) => summary.backend_id = Some(id),
        Some(Err(error)) => {
            let _ = admin.close_checked().await;
            summary.error = Some(if is_rehearsal {
                format!("could not identify the pinned rehearsal backend: {error}")
            } else {
                format!("could not identify the dedicated deployment backend: {error}")
            });
            return finish_run(state, &req, "execution_failed", started, summary).await;
        }
        None => {
            let _ = admin.close_checked().await;
            summary.cancelled = true;
            summary.error = Some(if is_rehearsal {
                "migration rehearsal cancelled before selecting scratch; no migration statement ran".into()
            } else {
                "deployment cancelled before selecting the target; no migration statement ran".into()
            });
            return finish_run(state, &req, "execution_cancelled", started, summary).await;
        }
    }

    let backend_id = summary.backend_id.expect("backend id was assigned");
    if req.mode == RunMode::Deployment {
        send_deployment_event(req.on_event, MigrationDeploymentEvent::Backend { backend_id });
    }

    let select_target = match req.engine {
        Engine::Mysql => format!("USE {}", mysql_ident(req.target_schema)),
        Engine::Postgres => format!("SET search_path TO {}", pg_ident(req.target_schema)),
        _ => unreachable!("migration engine was validated"),
    };
    state.kills.write().await.insert(
        req.cancel_key.into(),
        crate::state::KillHandle {
            backend_id,
            fingerprint: crate::db::connection::statement_fingerprint(&select_target),
        },
    );
    let selected = tokio::select! {
        result = admin.drain(&select_target) => Some(result),
        _ = &mut *cancel_rx => None,
    };
    match selected {
        Some(Ok(_)) => {
            state.kills.write().await.remove(req.cancel_key);
        }
        Some(Err(error)) => {
            state.kills.write().await.remove(req.cancel_key);
            let _ = admin.close_checked().await;
            summary.error = Some(if is_rehearsal {
                format!("could not select recorded scratch {}: {error}", req.target_schema)
            } else {
                format!("could not select reviewed deployment target {}: {error}", req.target_schema)
            });
            return finish_run(state, &req, "execution_failed", started, summary).await;
        }
        None => {
            crate::commands::query::stop_in_flight(
                req.session_id,
                req.cancel_key,
                &state.sessions,
                &state.kills,
                &state.ch_kills,
            )
            .await;
            let _ = admin.close_checked().await;
            summary.cancelled = true;
            summary.error = Some(if is_rehearsal {
                "migration rehearsal cancelled while selecting scratch; no migration statement ran".into()
            } else {
                "deployment cancelled while selecting the target; no migration statement ran".into()
            });
            return finish_run(state, &req, "execution_cancelled", started, summary).await;
        }
    }

    for (index, (statement_sql, input)) in req
        .raw_statements
        .iter()
        .zip(req.metadata)
        .enumerate()
    {
        if cancel_rx.try_recv().is_ok() {
            summary.cancelled = true;
            summary.error = Some(if is_rehearsal {
                format!(
                    "cancelled before statement {}; earlier statements remain in scratch",
                    index + 1
                )
            } else {
                format!(
                    "cancelled before statement {}; committed statements were not rolled back",
                    index + 1
                )
            });
            break;
        }
        let statement_started = std::time::Instant::now();
        let statement_started_at = crate::commands::audit::lifecycle_now();
        state.kills.write().await.insert(
            req.cancel_key.into(),
            crate::state::KillHandle {
                backend_id,
                fingerprint: crate::db::connection::statement_fingerprint(statement_sql),
            },
        );
        let outcome = tokio::select! {
            result = admin.drain(statement_sql) => Some(result),
            _ = &mut *cancel_rx => None,
        };
        let number = index as u64 + 1;
        let statement = match outcome {
            Some(Ok(rows)) => {
                state.kills.write().await.remove(req.cancel_key);
                summary.executed += 1;
                MigrationStatementExecution {
                    number,
                    line: input.line,
                    ms: statement_started.elapsed().as_millis() as u64,
                    rows_affected: rows,
                    ok: true,
                    error: None,
                    error_code: String::new(),
                    db_code: String::new(),
                    sqlstate: String::new(),
                }
            }
            Some(Err(error)) => {
                state.kills.write().await.remove(req.cancel_key);
                summary.failed += 1;
                let error = AppError::from(error);
                MigrationStatementExecution {
                    number,
                    line: input.line,
                    ms: statement_started.elapsed().as_millis() as u64,
                    rows_affected: 0,
                    ok: false,
                    error: Some(error.display()),
                    error_code: error.code.as_str().into(),
                    db_code: error.db_code.unwrap_or_default(),
                    sqlstate: error.sqlstate.unwrap_or_default(),
                }
            }
            None => {
                crate::commands::query::stop_in_flight(
                    req.session_id,
                    req.cancel_key,
                    &state.sessions,
                    &state.kills,
                    &state.ch_kills,
                )
                .await;
                summary.cancelled = true;
                summary.unknown += 1;
                MigrationStatementExecution {
                    number,
                    line: input.line,
                    ms: statement_started.elapsed().as_millis() as u64,
                    rows_affected: 0,
                    ok: false,
                    error: Some(if is_rehearsal {
                        "cancellation requested before this statement completed; its server outcome is unverified".into()
                    } else {
                        "cancellation requested before this statement completed; its server outcome is unknown and no rollback is claimed".into()
                    }),
                    error_code: crate::apperror::ErrorCode::Cancelled.as_str().into(),
                    db_code: String::new(),
                    sqlstate: String::new(),
                }
            }
        };
        if !statement.ok && summary.error.is_none() {
            summary.error = statement.error.clone();
        }
        audit_statement(
            state,
            &req,
            &statement,
            total,
            statement_sql,
            statement_started_at,
        )
        .await;
        if req.mode == RunMode::Deployment {
            summary.not_started = (total - index - 1) as u64;
            send_deployment_event(
                req.on_event,
                MigrationDeploymentEvent::Statement {
                    statement:   statement.clone(),
                    committed:   summary.executed,
                    unknown:     summary.unknown,
                    failed:      summary.failed,
                    not_started: summary.not_started,
                },
            );
        }
        summary.statements.push(statement);
        if summary.cancelled || summary.failed > 0 {
            break;
        }
        if cancel_rx.try_recv().is_ok() {
            summary.cancelled = true;
            summary.error = Some(if is_rehearsal {
                format!(
                    "cancelled after statement {number}; completed work remains in scratch"
                )
            } else {
                format!(
                    "cancelled after statement {number}; committed statements were not rolled back"
                )
            });
            break;
        }
    }

    if !summary.cancelled && summary.failed == 0 && summary.executed as usize == total {
        summary.ok = true;
        summary.error = None;
    } else if summary.error.is_none() {
        summary.error = Some(if is_rehearsal {
            format!(
                "migration rehearsal stopped after {}/{} statements; scratch was not rolled back",
                summary.executed, total,
            )
        } else {
            format!(
                "deployment stopped after {}/{} statements; committed work was not rolled back",
                summary.executed, total,
            )
        });
    }

    if let Err(error) = admin.close_checked().await {
        summary.ok = false;
        let message = if is_rehearsal {
            format!("pinned rehearsal connection could not be closed cleanly: {error}")
        } else {
            format!("dedicated deployment connection could not be closed cleanly: {error}")
        };
        summary.error = Some(match summary.error.take() {
            Some(previous) => format!("{previous}; {message}"),
            None => message,
        });
    }

    let status = if summary.cancelled {
        "execution_cancelled"
    } else if summary.ok {
        "executed"
    } else {
        "execution_failed"
    };
    finish_run(state, &req, status, started, summary).await
}
