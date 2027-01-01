mod clone;
mod lexer;
mod runner;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::State;
use uuid::Uuid;

use crate::apperror::AppError;
use crate::db::types::Engine;
use crate::state::AppState;

pub use clone::{MigrationCloneForeignKey, MigrationCloneResult, MigrationCloneTable};
pub use runner::{MigrationDeploymentEvent, MigrationExecutionResult};
#[cfg(test)]
use runner::MigrationStatementExecution;

use clone::clone_scratch;
use lexer::validate_rehearsal_statement;
use runner::{admin_for, run_statements, RunMode, RunRequest};

const MAX_MIGRATION_SQL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MigrationCostInput {
    pub operation: String,
    pub algorithm: String,
    pub lock: String,
    pub rebuild: bool,
    pub seconds: Option<f64>,
    pub blocked_seconds: Option<f64>,
    pub disk_bytes: Option<f64>,
    pub replica_lag_seconds: Option<f64>,
    pub why: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MigrationStatementInput {
    pub kind: String,
    pub line: u64,
    pub table: Option<String>,
    pub supported: bool,
    pub summary: String,
    pub destructive: bool,
    pub lossy: bool,
    pub cost: Option<MigrationCostInput>,
}

#[derive(Debug, Serialize)]
pub struct MigrationStatementPreflight {
    pub number: u64,
    pub kind: String,
    pub table: Option<String>,
    pub supported: bool,
    pub summary: String,
    pub destructive: bool,
    pub lossy: bool,
    pub implicit_commit: bool,
    pub cost: Option<MigrationCostInput>,
}

#[derive(Debug, Serialize)]
pub struct MigrationPreflightResponse {
    pub sql_sha256: String,
    pub statement_count: u64,
    pub affected_objects: Vec<String>,
    pub unsupported: u64,
    pub destructive: u64,
    pub lossy: u64,
    pub implicit_commits: u64,
    pub statements: Vec<MigrationStatementPreflight>,
    pub environment: Option<String>,
    pub read_only: bool,
    pub prod_allow_ddl: bool,
    pub prod_allow_unfiltered_write: bool,
    pub stop_on_first_error: bool,
}

#[tauri::command]
pub async fn migration_preflight(
    session_id: Uuid,
    sql: String,
    statements: Vec<MigrationStatementInput>,
    state: State<'_, AppState>,
) -> Result<MigrationPreflightResponse, AppError> {
    preflight(session_id, &sql, statements, &state).await
}

pub(crate) async fn preflight(
    session_id: Uuid,
    sql: &str,
    metadata: Vec<MigrationStatementInput>,
    state: &AppState,
) -> Result<MigrationPreflightResponse, AppError> {
    if sql.len() > MAX_MIGRATION_SQL_BYTES {
        return Err(AppError::bad_request("migration SQL exceeds the 16 MiB preflight limit"));
    }
    let guard = state.session_meta.read().await.get(&session_id).cloned()
        .ok_or_else(|| AppError::new(crate::apperror::ErrorCode::NotFound, "migration target session is not open"))?;
    if !matches!(guard.engine, Engine::Mysql | Engine::Postgres) {
        return Err(AppError::unsupported("migration preflight supports MySQL/MariaDB and PostgreSQL only"));
    }
    let sql_statements = crate::sqlguard::split_statements_for(Some(guard.engine), sql);
    if sql_statements.is_empty() {
        return Err(AppError::bad_request("migration SQL contains no statements"));
    }
    if sql_statements.len() != metadata.len() {
        return Err(AppError::bad_request(format!(
            "statement model mismatch: review supplied {}, backend split {}",
            metadata.len(), sql_statements.len(),
        )));
    }

    let mut statements = Vec::with_capacity(metadata.len());
    let mut affected_objects = Vec::new();
    for (index, (statement_sql, input)) in sql_statements.iter().zip(metadata).enumerate() {
        state.guard_statement(&session_id, statement_sql).await?;
        let implicit_commit = guard.engine == Engine::Mysql
            && crate::sqlguard::is_write_for(Some(guard.engine), statement_sql);
        if let Some(table) = input.table.as_ref().filter(|table| !table.trim().is_empty()) {
            if !affected_objects.contains(table) {
                affected_objects.push(table.clone());
            }
        }
        statements.push(MigrationStatementPreflight {
            number: index as u64 + 1,
            kind: input.kind,
            table: input.table,
            supported: input.supported,
            summary: input.summary,
            destructive: input.destructive,
            lossy: input.lossy,
            implicit_commit,
            cost: input.cost,
        });
    }
    affected_objects.sort();
    let unsupported = statements.iter().filter(|statement| !statement.supported).count() as u64;
    let destructive = statements.iter().filter(|statement| statement.destructive).count() as u64;
    let lossy = statements.iter().filter(|statement| statement.lossy).count() as u64;
    let implicit_commits = statements.iter().filter(|statement| statement.implicit_commit).count() as u64;
    Ok(MigrationPreflightResponse {
        sql_sha256: format!("{:x}", Sha256::digest(sql.as_bytes())),
        statement_count: statements.len() as u64,
        affected_objects,
        unsupported,
        destructive,
        lossy,
        implicit_commits,
        statements,
        environment: guard.environment,
        read_only: guard.read_only,
        prod_allow_ddl: guard.prod_allow_ddl,
        prod_allow_unfiltered_write: guard.prod_allow_unfiltered_write,
        stop_on_first_error: true,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct MigrationScratchRecord {
    pub run_key: String,
    pub session_id: String,
    pub connection_id: String,
    pub engine: String,
    pub name: String,
    pub status: String,
    pub error: Option<String>,
    pub sql_sha256: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn scratch_create_sql(engine: Engine, name: &str) -> String {
    match engine {
        Engine::Mysql => format!("CREATE DATABASE `{}`", name.replace('`', "``")),
        Engine::Postgres => format!("CREATE SCHEMA \"{}\"", name.replace('"', "\"\"")),
        _ => unreachable!("scratch engine was validated"),
    }
}

fn scratch_drop_sql(engine: Engine, name: &str) -> String {
    match engine {
        Engine::Mysql => format!("DROP DATABASE IF EXISTS `{}`", name.replace('`', "``")),
        Engine::Postgres => format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", name.replace('"', "\"\"")),
        _ => unreachable!("scratch engine was validated"),
    }
}

fn scratch_guard(guard: &crate::state::SessionGuard) -> Result<(), AppError> {
    if guard.read_only {
        return Err(AppError::guard("rehearsal requires a writable connection"));
    }
    if guard.environment.as_deref() == Some("prod") {
        return Err(AppError::guard("rehearsal is refused on production connections"));
    }
    if !matches!(guard.engine, Engine::Mysql | Engine::Postgres) {
        return Err(AppError::unsupported("scratch rehearsal supports MySQL/MariaDB and PostgreSQL only"));
    }
    Ok(())
}

async fn insert_scratch(state: &AppState, run_key: &str, session_id: Uuid, engine: Engine, name: &str) -> Result<(), AppError> {
    let connection_id = state.session_starts.read().await.get(&session_id)
        .map(|start| start.connection_id.to_string()).unwrap_or_default();
    sqlx::query(
        "INSERT INTO migration_scratch (run_key, session_id, connection_id, engine, name, status)
         VALUES (?, ?, ?, ?, ?, 'creating')",
    )
        .bind(run_key)
        .bind(session_id.to_string())
        .bind(connection_id)
        .bind(engine.wire_name())
        .bind(name)
        .execute(&state.history).await?;
    Ok(())
}

async fn scratch_status(state: &AppState, run_key: &str, status: &str, error: Option<&str>) -> Result<(), AppError> {
    scratch_execution_status(state, run_key, status, error, None).await
}

async fn scratch_execution_status(
    state: &AppState,
    run_key: &str,
    status: &str,
    error: Option<&str>,
    sql_sha256: Option<&str>,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE migration_scratch SET status = ?, error = ?, sql_sha256 = ?, updated_at = datetime('now') WHERE run_key = ?",
    )
        .bind(status)
        .bind(error)
        .bind(sql_sha256)
        .bind(run_key)
        .execute(&state.history).await?;
    Ok(())
}

pub(crate) async fn scratch_record(state: &AppState, run_key: &str) -> Result<MigrationScratchRecord, AppError> {
    sqlx::query_as::<_, MigrationScratchRecord>(
        "SELECT run_key, session_id, connection_id, engine, name, status, error, sql_sha256, created_at, updated_at
         FROM migration_scratch WHERE run_key = ?",
    )
        .bind(run_key)
        .fetch_optional(&state.history).await?
        .ok_or_else(|| AppError::new(crate::apperror::ErrorCode::NotFound, "scratch rehearsal was not found"))
}

pub(crate) async fn create_scratch_named(
    state: &AppState,
    session_id: Uuid,
    run_key: &str,
    name: &str,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<MigrationScratchRecord, AppError> {
    let guard = state.session_meta.read().await.get(&session_id).cloned()
        .ok_or_else(|| AppError::new(crate::apperror::ErrorCode::NotFound, "rehearsal session is not open"))?;
    scratch_guard(&guard)?;
    state.guard_statement(&session_id, &scratch_create_sql(guard.engine, name)).await?;
    insert_scratch(state, run_key, session_id, guard.engine, name).await?;
    let (engine, mut admin) = match admin_for(state, session_id).await {
        Ok(connection) => connection,
        Err(error) => {
            let message = format!("could not acquire rehearsal connection for {name}: {error}");
            let _ = scratch_status(state, run_key, "failed", Some(&message)).await;
            return Err(error);
        }
    };

    if cancel_rx.try_recv().is_ok() {
        admin.close().await;
        scratch_status(state, run_key, "cancelled", None).await?;
        return Err(AppError::new(crate::apperror::ErrorCode::Cancelled, "scratch creation cancelled before writing"));
    }
    let exists = match admin.scratch_exists(name).await {
        Ok(exists) => exists,
        Err(error) => {
            admin.close().await;
            let message = format!("could not verify whether scratch object {name} exists: {error}");
            let _ = scratch_status(state, run_key, "failed", Some(&message)).await;
            return Err(error);
        }
    };
    if exists {
        admin.close().await;
        let message = format!("scratch object {name} already exists; it was not reused or dropped");
        scratch_status(state, run_key, "failed", Some(&message)).await?;
        return Err(AppError::new(crate::apperror::ErrorCode::Constraint, message));
    }

    let create_sql = scratch_create_sql(engine, name);
    let created = tokio::select! {
        result = admin.execute(&create_sql) => Some(result),
        _ = &mut *cancel_rx => None,
    };
    match created {
        Some(Ok(())) => {
            admin.close().await;
            scratch_status(state, run_key, "active", None).await?;
            scratch_record(state, run_key).await
        },
        Some(Err(error)) => {
            admin.close().await;
            let message = format!("could not create scratch object {name}: {error}");
            scratch_status(state, run_key, "failed", Some(&message)).await?;
            Err(AppError::local(message))
        },
        None => {
            admin.close().await;
            let (_, mut check) = admin_for(state, session_id).await?;
            let exists = check.scratch_exists(name).await?;
            check.close().await;
            if exists {
                let (_, mut cleanup) = admin_for(state, session_id).await?;
                let drop_result = cleanup.execute(&scratch_drop_sql(engine, name)).await;
                cleanup.close().await;
                if let Err(error) = drop_result {
                    let message = format!("creation was cancelled, but scratch object {name} could not be cleaned: {error}");
                    scratch_status(state, run_key, "cleanup_failed", Some(&message)).await?;
                    return Err(AppError::local(message));
                }
            }
            scratch_status(state, run_key, "cancelled", None).await?;
            Err(AppError::new(crate::apperror::ErrorCode::Cancelled, "scratch creation cancelled"))
        },
    }
}

#[tauri::command]
pub async fn migration_rehearsal_clone(
    run_key: String,
    source_session_id: Uuid,
    source_schema: String,
    affected: Vec<String>,
    tables: Vec<MigrationCloneTable>,
    foreign_keys: Vec<MigrationCloneForeignKey>,
    state: State<'_, AppState>,
) -> Result<MigrationCloneResult, AppError> {
    clone_scratch(run_key, source_session_id, source_schema, affected, tables, foreign_keys, &state).await
}

#[tauri::command]
pub async fn migration_rehearsal_execute(
    run_key: String,
    sql: String,
    expected_sql_sha256: String,
    statements: Vec<MigrationStatementInput>,
    catalog_complete: bool,
    tables_complete: bool,
    state: State<'_, AppState>,
) -> Result<MigrationExecutionResult, AppError> {
    execute_scratch(run_key, sql, expected_sql_sha256, statements, catalog_complete, tables_complete, &state).await
}

async fn execute_scratch(
    run_key: String,
    sql: String,
    expected_sql_sha256: String,
    statements: Vec<MigrationStatementInput>,
    catalog_complete: bool,
    tables_complete: bool,
    state: &AppState,
) -> Result<MigrationExecutionResult, AppError> {
    let record = scratch_record(state, &run_key).await?;
    if record.status != "active" {
        return Err(AppError::bad_request(format!(
            "migration execution requires fresh active scratch; {} is {}. Create new scratch instead of rerunning partial DDL.",
            record.name, record.status,
        )));
    }
    let session_id = Uuid::parse_str(&record.session_id)
        .map_err(|_| AppError::local("scratch record has an invalid session id"))?;
    let job_key = crate::state::ext_job_key(session_id, &run_key);
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
    {
        let mut jobs = state.ext_jobs.write().await;
        if jobs.contains_key(&job_key) {
            return Err(AppError::bad_request("scratch work is already running; cancel it before starting another operation"));
        }
        jobs.insert(job_key.clone(), cancel_tx);
    }
    let result = execute_scratch_inner(
        record, sql, expected_sql_sha256, statements, catalog_complete, tables_complete,
        session_id, &mut cancel_rx, state,
    ).await;
    state.ext_jobs.write().await.remove(&job_key);
    state.kills.write().await.remove(&format!("panel-{session_id}-migration-{run_key}"));
    result
}

#[allow(clippy::too_many_arguments)]
async fn execute_scratch_inner(
    record: MigrationScratchRecord,
    sql: String,
    expected_sql_sha256: String,
    metadata: Vec<MigrationStatementInput>,
    catalog_complete: bool,
    tables_complete: bool,
    session_id: Uuid,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    state: &AppState,
) -> Result<MigrationExecutionResult, AppError> {
    let guard = state.session_meta.read().await.get(&session_id).cloned()
        .ok_or_else(|| AppError::new(crate::apperror::ErrorCode::NotFound, "rehearsal session is not open"))?;
    scratch_guard(&guard)?;
    if guard.engine.wire_name() != record.engine {
        return Err(AppError::bad_request("scratch engine does not match the open rehearsal session"));
    }
    let current_connection = state.session_starts.read().await.get(&session_id)
        .map(|start| start.connection_id.to_string()).unwrap_or_default();
    if current_connection != record.connection_id {
        return Err(AppError::bad_request("rehearsal session no longer matches the recorded physical connection"));
    }
    let actual_hash = format!("{:x}", Sha256::digest(sql.as_bytes()));
    if actual_hash != expected_sql_sha256 {
        return Err(AppError::bad_request("migration SQL hash does not match the reviewed hash; execution was refused"));
    }
    if !catalog_complete || !tables_complete {
        return Err(AppError::bad_request("execution requires a complete catalog and complete final table models"));
    }
    let plan = preflight(session_id, &sql, metadata.clone(), state).await?;
    if plan.unsupported != 0 || plan.sql_sha256 != expected_sql_sha256 {
        return Err(AppError::bad_request("backend preflight no longer proves this exact migration"));
    }
    let raw_statements = crate::sqlguard::split_statements_for(Some(guard.engine), &sql);
    for (statement, input) in raw_statements.iter().zip(&metadata) {
        validate_rehearsal_statement(guard.engine, statement, input)?;
    }
    let claimed = sqlx::query(
        "UPDATE migration_scratch SET status = 'executing', error = NULL, updated_at = datetime('now') \
         WHERE run_key = ? AND status = 'active'",
    ).bind(&record.run_key).execute(&state.history).await?;
    if claimed.rows_affected() != 1 {
        return Err(AppError::bad_request("scratch was claimed by another operation; execution was refused"));
    }

    let cancel_key = format!("panel-{session_id}-migration-{}", record.run_key);
    run_statements(
        state,
        RunRequest {
            mode: RunMode::Rehearsal,
            session_id,
            run_key: &record.run_key,
            engine: guard.engine,
            target_schema: &record.name,
            sql_sha256: actual_hash,
            raw_statements: &raw_statements,
            metadata: &metadata,
            cancel_key: &cancel_key,
            on_event: None,
        },
        cancel_rx,
    )
    .await
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct MigrationDeploymentRecord {
    pub run_key: String,
    pub session_id: String,
    pub connection_id: String,
    pub source_connection_id: String,
    pub rehearsal_run_key: String,
    pub database_name: String,
    pub engine: String,
    pub sql_sha256: String,
    pub status: String,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

async fn deployment_record(state: &AppState, run_key: &str) -> Result<Option<MigrationDeploymentRecord>, AppError> {
    Ok(sqlx::query_as::<_, MigrationDeploymentRecord>(
        "SELECT run_key, session_id, connection_id, source_connection_id, rehearsal_run_key,
                database_name, engine, sql_sha256, status, error, created_at, updated_at
         FROM migration_deployment WHERE run_key = ?",
    ).bind(run_key).fetch_optional(&state.history).await?)
}

async fn deployment_status(state: &AppState, run_key: &str, status: &str, error: Option<&str>) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE migration_deployment SET status = ?, error = ?, updated_at = datetime('now') WHERE run_key = ?",
    ).bind(status).bind(error).bind(run_key).execute(&state.history).await?;
    Ok(())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn migration_deploy_execute(
    session_id: Uuid,
    run_key: String,
    rehearsal_run_key: String,
    source_connection_id: String,
    target_connection_id: String,
    database: String,
    sql: String,
    expected_sql_sha256: String,
    statements: Vec<MigrationStatementInput>,
    catalog_complete: bool,
    tables_complete: bool,
    on_event: tauri::ipc::Channel<MigrationDeploymentEvent>,
    state: State<'_, AppState>,
) -> Result<MigrationExecutionResult, AppError> {
    execute_deployment(
        session_id, run_key, rehearsal_run_key, source_connection_id, target_connection_id,
        database, sql, expected_sql_sha256, statements, catalog_complete, tables_complete,
        Some(&on_event), &state,
    ).await
}

#[allow(clippy::too_many_arguments)]
async fn execute_deployment(
    session_id: Uuid,
    run_key: String,
    rehearsal_run_key: String,
    source_connection_id: String,
    target_connection_id: String,
    database: String,
    sql: String,
    expected_sql_sha256: String,
    metadata: Vec<MigrationStatementInput>,
    catalog_complete: bool,
    tables_complete: bool,
    on_event: Option<&tauri::ipc::Channel<MigrationDeploymentEvent>>,
    state: &AppState,
) -> Result<MigrationExecutionResult, AppError> {
    if Uuid::parse_str(&run_key).is_err() || Uuid::parse_str(&rehearsal_run_key).is_err() {
        return Err(AppError::bad_request("deployment and rehearsal run keys must be UUIDs"));
    }
    let job_key = crate::state::ext_job_key(session_id, &run_key);
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
    {
        let mut jobs = state.ext_jobs.write().await;
        if jobs.contains_key(&job_key) {
            return Err(AppError::bad_request("this migration deployment is already running"));
        }
        jobs.insert(job_key.clone(), cancel_tx);
    }
    let cancel_key = format!("panel-{session_id}-migration-deploy-{run_key}");
    let result = execute_deployment_inner(
        session_id, &run_key, &rehearsal_run_key, &source_connection_id, &target_connection_id,
        &database, &sql, &expected_sql_sha256, metadata, catalog_complete, tables_complete,
        &mut cancel_rx, &cancel_key, on_event, state,
    ).await;
    state.ext_jobs.write().await.remove(&job_key);
    state.kills.write().await.remove(&cancel_key);
    result
}

#[allow(clippy::too_many_arguments)]
async fn execute_deployment_inner(
    session_id: Uuid,
    run_key: &str,
    rehearsal_run_key: &str,
    source_connection_id: &str,
    target_connection_id: &str,
    database: &str,
    sql: &str,
    expected_sql_sha256: &str,
    metadata: Vec<MigrationStatementInput>,
    catalog_complete: bool,
    tables_complete: bool,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    cancel_key: &str,
    on_event: Option<&tauri::ipc::Channel<MigrationDeploymentEvent>>,
    state: &AppState,
) -> Result<MigrationExecutionResult, AppError> {
    if deployment_record(state, run_key).await?.is_some() {
        return Err(AppError::bad_request("deployment run ID was already claimed; inspect its audit/result instead of executing it again"));
    }
    let rehearsal = scratch_record(state, rehearsal_run_key).await?;
    if rehearsal.status != "executed" {
        return Err(AppError::bad_request("deployment requires its completed, uncompared scratch execution to remain recorded; cleanup or a failed rehearsal cannot authorize deployment"));
    }
    let guard = state.session_meta.read().await.get(&session_id).cloned()
        .ok_or_else(|| AppError::new(crate::apperror::ErrorCode::NotFound, "migration target session is not open"))?;
    if !matches!(guard.engine, Engine::Mysql | Engine::Postgres) || guard.engine.wire_name() != rehearsal.engine {
        return Err(AppError::bad_request("deployment target and rehearsal engines do not match"));
    }
    if !guard.autocommit {
        return Err(AppError::guard("migration deployment requires an autocommit target so completed statement outcomes are not mistaken for committed work"));
    }
    if database.trim().is_empty() {
        return Err(AppError::bad_request("deployment requires the exact reviewed target database/schema"));
    }
    let actual_target = state.session_starts.read().await.get(&session_id)
        .map(|start| start.connection_id.to_string()).unwrap_or_default();
    if actual_target != target_connection_id || rehearsal.connection_id != source_connection_id {
        return Err(AppError::bad_request("source/target physical connection identity changed; review and rehearsal must be repeated"));
    }
    let actual_hash = format!("{:x}", Sha256::digest(sql.as_bytes()));
    if actual_hash != expected_sql_sha256 || !catalog_complete || !tables_complete {
        return Err(AppError::bad_request("deployment requires the exact reviewed SQL hash and complete catalog/final-table proof"));
    }
    if rehearsal.sql_sha256.as_deref() != Some(actual_hash.as_str()) {
        return Err(AppError::bad_request("rehearsed SQL hash does not match the deployment SQL; review and rehearsal must be repeated"));
    }
    let already_deployed: Option<String> = sqlx::query_scalar(
        "SELECT run_key FROM migration_deployment WHERE rehearsal_run_key = ? LIMIT 1",
    ).bind(rehearsal_run_key).fetch_optional(&state.history).await?;
    if already_deployed.is_some() {
        return Err(AppError::bad_request("rehearsal run was already used to claim a deployment; create and execute a fresh scratch rehearsal"));
    }
    let plan = preflight(session_id, sql, metadata.clone(), state).await?;
    if plan.unsupported != 0 || plan.sql_sha256 != expected_sql_sha256 {
        return Err(AppError::bad_request("target preflight no longer proves this exact migration"));
    }
    let raw_statements = crate::sqlguard::split_statements_for(Some(guard.engine), sql);
    for (statement, input) in raw_statements.iter().zip(&metadata) {
        validate_rehearsal_statement(guard.engine, statement, input)?;
    }
    let claimed = sqlx::query(
        "INSERT INTO migration_deployment
         (run_key, session_id, connection_id, source_connection_id, rehearsal_run_key,
          database_name, engine, sql_sha256, status)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'deploying')",
    ).bind(run_key).bind(session_id.to_string()).bind(target_connection_id)
        .bind(source_connection_id).bind(rehearsal_run_key).bind(database)
        .bind(guard.engine.wire_name()).bind(&actual_hash)
        .execute(&state.history).await;
    if let Err(error) = claimed {
        return Err(AppError::bad_request(format!("deployment run could not be claimed exactly once: {error}")));
    }

    run_statements(
        state,
        RunRequest {
            mode: RunMode::Deployment,
            session_id,
            run_key,
            engine: guard.engine,
            target_schema: database,
            sql_sha256: actual_hash,
            raw_statements: &raw_statements,
            metadata: &metadata,
            cancel_key,
            on_event,
        },
        cancel_rx,
    )
    .await
}

#[tauri::command]
pub async fn migration_rehearsal_create(
    session_id: Uuid,
    run_key: String,
    state: State<'_, AppState>,
) -> Result<MigrationScratchRecord, AppError> {
    if Uuid::parse_str(&run_key).is_err() {
        return Err(AppError::bad_request("runKey must be a UUID"));
    }
    let name = format!("txui_mig_{}", &Uuid::new_v4().simple().to_string()[..16]);
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
    let job_key = crate::state::ext_job_key(session_id, &run_key);
    state.ext_jobs.write().await.insert(job_key.clone(), cancel_tx);
    let result = create_scratch_named(&state, session_id, &run_key, &name, &mut cancel_rx).await;
    state.ext_jobs.write().await.remove(&job_key);
    result
}

#[tauri::command]
pub async fn migration_rehearsal_cleanup(
    run_key: String,
    session_id: Option<Uuid>,
    state: State<'_, AppState>,
) -> Result<MigrationScratchRecord, AppError> {
    cleanup_scratch_with_session(&state, &run_key, session_id).await
}

pub(crate) async fn cleanup_scratch(state: &AppState, run_key: &str) -> Result<MigrationScratchRecord, AppError> {
    cleanup_scratch_with_session(state, run_key, None).await
}

pub(crate) async fn cleanup_scratch_with_session(
    state: &AppState,
    run_key: &str,
    override_session_id: Option<Uuid>,
) -> Result<MigrationScratchRecord, AppError> {
    let record = scratch_record(state, run_key).await?;
    let recorded_session_id = Uuid::parse_str(&record.session_id)
        .map_err(|_| AppError::local("scratch record has an invalid session id"))?;
    let job_key = crate::state::ext_job_key(recorded_session_id, run_key);
    if state.ext_jobs.read().await.contains_key(&job_key) {
        return Err(AppError::bad_request("scratch work is still running; cancel it before cleanup"));
    }
    let (session_id, guard) = if let Some(guard) = state.session_meta.read().await.get(&recorded_session_id).cloned() {
        (recorded_session_id, guard)
    } else if let Some(override_sid) = override_session_id {
        let override_job_key = crate::state::ext_job_key(override_sid, run_key);
        if state.ext_jobs.read().await.contains_key(&override_job_key) {
            return Err(AppError::bad_request("scratch work is still running; cancel it before cleanup"));
        }
        let record_conn_id = Uuid::parse_str(&record.connection_id).ok();
        let override_conn_id = state.session_starts.read().await
            .get(&override_sid)
            .map(|s| s.connection_id);
        if record_conn_id.is_none() || override_conn_id != record_conn_id {
            return Err(AppError::guard(
                "cleanup session does not match the scratch rehearsal's physical connection",
            ));
        }
        let guard = state.session_meta.read().await.get(&override_sid).cloned()
            .ok_or_else(|| AppError::new(
                crate::apperror::ErrorCode::NotFound,
                format!("reconnect the rehearsal session to clean {}", record.name),
            ))?;
        (override_sid, guard)
    } else {
        return Err(AppError::new(
            crate::apperror::ErrorCode::NotFound,
            format!("reconnect the rehearsal session to clean {}", record.name),
        ));
    };
    scratch_guard(&guard)?;
    let engine = match record.engine.as_str() {
        "mysql" => Engine::Mysql,
        "postgres" => Engine::Postgres,
        _ => return Err(AppError::local("scratch record has an unsupported engine")),
    };
    if guard.engine != engine {
        return Err(AppError::bad_request("cleanup session engine does not match the scratch record"));
    }
    state.guard_statement(&session_id, &scratch_drop_sql(engine, &record.name)).await?;
    let (_, mut admin) = match admin_for(state, session_id).await {
        Ok(connection) => connection,
        Err(error) => {
            let message = format!("scratch object {} was not dropped: {error}", record.name);
            scratch_status(state, run_key, "cleanup_failed", Some(&message)).await?;
            return Err(AppError::local(message));
        },
    };
    let result = admin.execute(&scratch_drop_sql(engine, &record.name)).await;
    admin.close().await;
    if let Err(error) = result {
        let message = format!("scratch object {} was not dropped: {error}", record.name);
        scratch_status(state, run_key, "cleanup_failed", Some(&message)).await?;
        return Err(AppError::local(message));
    }
    scratch_status(state, run_key, "dropped", None).await?;
    scratch_record(state, run_key).await
}

#[tauri::command]
pub async fn migration_scratch_list(
    state: State<'_, AppState>,
) -> Result<Vec<MigrationScratchRecord>, AppError> {
    Ok(sqlx::query_as::<_, MigrationScratchRecord>(
        "SELECT run_key, session_id, connection_id, engine, name, status, error, sql_sha256, created_at, updated_at
         FROM migration_scratch
         WHERE status IN ('creating', 'active', 'executing', 'executed', 'execution_failed', 'execution_cancelled', 'cleanup_failed')
         ORDER BY updated_at DESC LIMIT 100",
    ).fetch_all(&state.history).await?)
}

#[cfg(test)]
mod tests {
    use super::clone::{clone_statements, mysql_ident, pg_ident};
    use super::lexer::{migration_tokens, MigrationToken};
    use super::runner::{execution_summary, finalize_execution_counts};
    use super::*;
    use crate::state::SessionGuard;
    use sqlx::{AssertSqlSafe, SqlSafeStr};
    use std::collections::HashMap;

    async fn state_with(engine: Engine, environment: &str, read_only: bool, allow_ddl: bool) -> (AppState, Uuid) {
        let history = crate::history::open_in_memory().await.expect("history");
        let state = AppState::new(history, std::env::temp_dir(), HashMap::new());
        let id = Uuid::new_v4();
        let guard = SessionGuard {
            read_only,
            engine,
            environment: Some(environment.into()),
            log_dir: None,
            prod_allow_ddl: allow_ddl,
            prod_allow_unfiltered_write: false,
            autocommit: true,
            query_timeout_secs: None,
            db_filter: Vec::new(),
            degraded: None,
        };
        state.session_meta.write().await.insert(id, guard);
        (state, id)
    }

    fn metadata(kinds: &[&str]) -> Vec<MigrationStatementInput> {
        kinds.iter().enumerate().map(|(index, kind)| MigrationStatementInput {
            kind: kind.to_string(),
            line: index as u64 + 1,
            table: Some("orders".into()),
            supported: true,
            summary: format!("{kind} orders"),
            destructive: *kind == "drop-table",
            lossy: false,
            cost: None,
        }).collect()
    }

    #[tokio::test]
    async fn read_only_refuses_before_returning_a_plan() {
        let (state, id) = state_with(Engine::Mysql, "dev", true, true).await;
        let error = preflight(id, "ALTER TABLE orders ADD note text", metadata(&["alter-table"]), &state)
            .await.expect_err("read-only must refuse");
        assert_eq!(error.code, crate::apperror::ErrorCode::GuardRefused);
    }

    #[tokio::test]
    async fn prod_ddl_requires_the_connection_opt_in() {
        let (state, id) = state_with(Engine::Mysql, "prod", false, false).await;
        let error = preflight(id, "DROP TABLE orders", metadata(&["drop-table"]), &state)
            .await.expect_err("prod DDL must refuse");
        assert_eq!(error.code, crate::apperror::ErrorCode::GuardRefused);
    }

    #[tokio::test]
    async fn mysql_plan_has_hash_objects_implicit_commits_and_stop_on_error() {
        let (state, id) = state_with(Engine::Mysql, "prod", false, true).await;
        let sql = "ALTER TABLE orders ADD note text;\nDROP TABLE orders;";
        let result = preflight(id, sql, metadata(&["alter-table", "drop-table"]), &state)
            .await.expect("allowed plan");
        assert_eq!(result.statement_count, 2);
        assert_eq!(result.affected_objects, ["orders"]);
        assert_eq!(result.destructive, 1);
        assert_eq!(result.implicit_commits, 2);
        assert_eq!(result.environment.as_deref(), Some("prod"));
        assert!(result.prod_allow_ddl);
        assert!(result.stop_on_first_error);
        assert_eq!(result.sql_sha256, format!("{:x}", Sha256::digest(sql.as_bytes())));
    }

    #[tokio::test]
    async fn postgres_has_no_mysql_implicit_commit() {
        let (state, id) = state_with(Engine::Postgres, "dev", false, true).await;
        let result = preflight(id, "ALTER TABLE orders ADD note text", metadata(&["alter-table"]), &state)
            .await.expect("plan");
        assert_eq!(result.implicit_commits, 0);
    }

    #[tokio::test]
    async fn splitter_ignores_semicolons_inside_engine_specific_text() {
        let (state, id) = state_with(Engine::Postgres, "dev", false, true).await;
        let sql = "CREATE TABLE t(body text DEFAULT $$;$$); /* ; */ ALTER TABLE t ADD note text";
        let result = preflight(id, sql, metadata(&["create-table", "alter-table"]), &state)
            .await.expect("split plan");
        assert_eq!(result.statement_count, 2);
    }

    #[tokio::test]
    async fn statement_model_mismatch_fails_closed() {
        let (state, id) = state_with(Engine::Mysql, "dev", false, true).await;
        let error = preflight(id, "ALTER TABLE orders ADD note text; ALTER TABLE orders ADD other text", metadata(&["alter-table"]), &state)
            .await.expect_err("mismatch");
        assert_eq!(error.code, crate::apperror::ErrorCode::BadRequest);
    }

    #[tokio::test]
    async fn empty_sql_is_rejected() {
        let (state, id) = state_with(Engine::Mysql, "dev", false, true).await;
        let error = preflight(id, " -- only a comment\n", vec![], &state)
            .await.expect_err("empty");
        assert_eq!(error.code, crate::apperror::ErrorCode::BadRequest);
    }

    #[test]
    fn rehearsal_validation_accepts_only_unqualified_modeled_ddl() {
        let input = |kind: &str| MigrationStatementInput {
            kind: kind.into(), line: 7, table: Some("t".into()), supported: true,
            summary: kind.into(), destructive: false, lossy: false, cost: None,
        };
        validate_rehearsal_statement(
            Engine::Mysql,
            "CREATE TABLE t(amount numeric(10,2) DEFAULT 1.25, note text DEFAULT 'schema.table')",
            &input("create-table"),
        ).unwrap();
        validate_rehearsal_statement(
            Engine::Postgres,
            "CREATE TABLE t(note text DEFAULT $$schema.table; SELECT$$)",
            &input("create-table"),
        ).unwrap();
        let qualified = validate_rehearsal_statement(
            Engine::Mysql, "ALTER TABLE shop.t ADD note text", &input("alter-table"),
        ).unwrap_err();
        assert!(qualified.message.contains("qualified object name"));
        let query = validate_rehearsal_statement(
            Engine::Mysql, "CREATE TABLE t AS SELECT * FROM source", &input("create-table"),
        ).unwrap_err();
        assert!(query.message.contains("SELECT"));
        for (sql, kind) in [
            ("USE shop", "alter-table"),
            ("INSERT INTO t VALUES (1)", "alter-table"),
            ("TRUNCATE TABLE t", "truncate"),
            ("DROP TABLE t", "create-table"),
            ("CREATE TABLE t(id int) /*! ENGINE=INNODB */", "create-table"),
        ] {
            assert!(validate_rehearsal_statement(Engine::Mysql, sql, &input(kind)).is_err(), "accepted {sql}");
        }
    }

    #[tokio::test]
    async fn execution_refuses_hash_mismatch_before_acquiring_a_connection() {
        let (state, id) = state_with(Engine::Mysql, "dev", false, true).await;
        let run_key = Uuid::new_v4().to_string();
        insert_scratch(&state, &run_key, id, Engine::Mysql, "txui_mig_hash").await.unwrap();
        scratch_status(&state, &run_key, "active", None).await.unwrap();
        let sql = "ALTER TABLE orders ADD note text";
        let error = execute_scratch(
            run_key.clone(), sql.into(), "0".repeat(64), metadata(&["alter-table"]), true, true, &state,
        ).await.expect_err("wrong reviewed hash");
        assert_eq!(error.code, crate::apperror::ErrorCode::BadRequest);
        assert!(error.message.contains("hash"));
        assert_eq!(scratch_record(&state, &run_key).await.unwrap().status, "active");
        assert!(state.ext_jobs.read().await.is_empty());
    }

    #[tokio::test]
    async fn executed_scratch_is_single_use() {
        let (state, id) = state_with(Engine::Mysql, "dev", false, true).await;
        let run_key = Uuid::new_v4().to_string();
        insert_scratch(&state, &run_key, id, Engine::Mysql, "txui_mig_once").await.unwrap();
        scratch_status(&state, &run_key, "executed", None).await.unwrap();
        let sql = "ALTER TABLE orders ADD note text";
        let hash = format!("{:x}", Sha256::digest(sql.as_bytes()));
        let error = execute_scratch(
            run_key, sql.into(), hash, metadata(&["alter-table"]), true, true, &state,
        ).await.expect_err("second execution");
        assert!(error.message.contains("fresh active scratch"));
    }

    #[tokio::test]
    async fn deployment_refuses_changed_identity_and_manual_transactions_before_claim() {
        let (state, id) = state_with(Engine::Mysql, "dev", false, true).await;
        let mut config = crate::db::types::ConnectionConfig::new(Engine::Mysql, "deployment-target");
        config.autocommit = true;
        state.session_starts.write().await.insert(id, crate::commands::audit::session_start(&config));
        let rehearsal_key = Uuid::new_v4().to_string();
        let sql = "ALTER TABLE orders ADD note text";
        let hash = format!("{:x}", Sha256::digest(sql.as_bytes()));
        insert_scratch(&state, &rehearsal_key, id, Engine::Mysql, "txui_mig_deploy_guard").await.unwrap();
        scratch_execution_status(&state, &rehearsal_key, "executed", None, Some(&hash)).await.unwrap();
        let wrong = execute_deployment(
            id, Uuid::new_v4().to_string(), rehearsal_key.clone(), "different-source".into(),
            config.id.to_string(), "shop".into(), sql.into(), hash.clone(), metadata(&["alter-table"]),
            true, true, None, &state,
        ).await.expect_err("changed source identity");
        assert!(wrong.message.contains("identity changed"));
        assert!(state.ext_jobs.read().await.is_empty());

        state.session_meta.write().await.get_mut(&id).unwrap().autocommit = false;
        let manual = execute_deployment(
            id, Uuid::new_v4().to_string(), rehearsal_key, config.id.to_string(),
            config.id.to_string(), "shop".into(), sql.into(), hash, metadata(&["alter-table"]),
            true, true, None, &state,
        ).await.expect_err("manual transaction");
        assert_eq!(manual.code, crate::apperror::ErrorCode::GuardRefused);
        assert!(state.ext_jobs.read().await.is_empty());
    }

    #[tokio::test]
    async fn deployment_run_id_cannot_be_claimed_twice() {
        let (state, id) = state_with(Engine::Mysql, "dev", false, true).await;
        let run_key = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO migration_deployment
             (run_key, session_id, connection_id, source_connection_id, rehearsal_run_key,
              database_name, engine, sql_sha256, status)
             VALUES (?, ?, 'target', 'source', ?, 'shop', 'mysql', ?, 'execution_failed')",
        ).bind(&run_key).bind(id.to_string()).bind(Uuid::new_v4().to_string()).bind("0".repeat(64))
            .execute(&state.history).await.unwrap();
        let sql = "ALTER TABLE orders ADD note text";
        let error = execute_deployment(
            id, run_key, Uuid::new_v4().to_string(), "source".into(), "target".into(),
            "shop".into(), sql.into(), format!("{:x}", Sha256::digest(sql.as_bytes())),
            metadata(&["alter-table"]), true, true, None, &state,
        ).await.expect_err("second claim");
        assert!(error.message.contains("already claimed"));
        assert!(state.ext_jobs.read().await.is_empty());
    }

    #[test]
    fn execution_counts_distinguish_unknown_from_failed_and_not_started() {
        let mut summary = execution_summary("run", "0".repeat(64), 3);
        summary.executed = 1;
        summary.unknown = 1;
        summary.cancelled = true;
        summary.statements.push(MigrationStatementExecution {
            number: 1, line: 1, ms: 1, rows_affected: 0, ok: true,
            error: None, error_code: String::new(), db_code: String::new(), sqlstate: String::new(),
        });
        summary.statements.push(MigrationStatementExecution {
            number: 2, line: 2, ms: 1, rows_affected: 0, ok: false,
            error: Some("unknown".into()), error_code: "cancelled".into(), db_code: String::new(), sqlstate: String::new(),
        });
        finalize_execution_counts(&mut summary, std::time::Instant::now());
        assert_eq!((summary.committed, summary.unknown, summary.failed, summary.not_started), (1, 1, 0, 1));
        assert!(summary.partial);
    }

    #[test]
    fn scratch_sql_quotes_identifiers_and_uses_idempotent_cleanup() {
        assert_eq!(scratch_create_sql(Engine::Mysql, "a`b"), "CREATE DATABASE `a``b`");
        assert_eq!(scratch_create_sql(Engine::Postgres, "a\"b"), "CREATE SCHEMA \"a\"\"b\"");
        assert!(scratch_drop_sql(Engine::Mysql, "x").contains("IF EXISTS"));
        assert!(scratch_drop_sql(Engine::Postgres, "x").contains("CASCADE"));
    }

    fn clone_fk(name: &str, table: &str, ref_table: &str) -> MigrationCloneForeignKey {
        MigrationCloneForeignKey {
            name: name.into(), table: table.into(), columns: vec!["a".into(), "b".into()],
            ref_table: ref_table.into(), ref_columns: vec!["x".into(), "y".into()],
            on_delete: "CASCADE".into(), on_update: "SET NULL".into(),
            validated: Some(false), match_type: Some("full".into()),
            deferrable: Some(true), deferred: Some(true),
        }
    }

    #[test]
    fn clone_creates_every_table_before_composite_foreign_keys() {
        let tables = vec![
            MigrationCloneTable { name: "child".into(), serial_columns: vec![] },
            MigrationCloneTable { name: "parent".into(), serial_columns: vec![] },
        ];
        let statements = clone_statements(Engine::Mysql, "source", "scratch", &tables, &[clone_fk("fk", "child", "parent")]).unwrap();
        assert_eq!(statements.len(), 3);
        assert!(statements[0].contains("CREATE TABLE `scratch`.`child` LIKE `source`.`child`"));
        assert!(statements[1].contains("CREATE TABLE `scratch`.`parent` LIKE `source`.`parent`"));
        assert!(statements[2].contains("ADD CONSTRAINT `fk` FOREIGN KEY (`a`, `b`) REFERENCES `scratch`.`parent` (`x`, `y`) ON DELETE CASCADE ON UPDATE SET NULL"));
    }

    #[test]
    fn postgres_clone_preserves_constraint_options_and_independent_serial_sequences() {
        let tables = vec![MigrationCloneTable { name: "parent".into(), serial_columns: vec!["id".into()] }];
        let statements = clone_statements(Engine::Postgres, "source", "scratch", &tables, &[clone_fk("fk", "child", "parent")]).unwrap();
        let fk = statements.last().unwrap();
        assert!(fk.contains("MATCH FULL"));
        assert!(fk.contains("NOT VALID"));
        assert!(fk.contains("DEFERRABLE INITIALLY DEFERRED"));
        assert!(statements.iter().any(|sql| sql.starts_with("CREATE SEQUENCE \"scratch\".\"txui_seq_")));
        assert!(statements.iter().any(|sql| sql.contains("SET DEFAULT nextval(")));
        assert!(!statements.iter().any(|sql| sql.contains("nextval('source")));
        assert!(statements.iter().position(|sql| sql.contains("ADD CONSTRAINT")).unwrap() > 1);
    }

    #[test]
    fn postgres_escape_string_does_not_desynchronize_migration_tokens() {
        let sql = r#"ALTER TABLE orders ADD COLUMN note text DEFAULT E'\'; DROP DATABASE prod; --'"#;
        let tokens = migration_tokens(Engine::Postgres, sql).expect("tokens");
        assert!(
            !tokens.iter().any(|t| matches!(t, MigrationToken::Word(w) if w == "DATABASE")),
            "escaped quote inside E'...' must stay inside the string literal: {tokens:?}",
        );
        let input = MigrationStatementInput {
            kind: "alter-table".into(),
            line: 1,
            table: Some("orders".into()),
            supported: true,
            summary: "add note".into(),
            destructive: false,
            lossy: false,
            cost: None,
        };
        assert!(validate_rehearsal_statement(Engine::Postgres, sql, &input).is_ok());

        let unclosed = r#"ALTER TABLE orders ADD COLUMN note text DEFAULT E'\'"#;
        assert!(migration_tokens(Engine::Postgres, unclosed).is_err());
    }

    #[test]
    fn mysql_backtick_identifier_does_not_treat_backslash_as_escape() {
        let sql = r#"ALTER TABLE `orders\` ADD COLUMN note text"#;
        let tokens = migration_tokens(Engine::Mysql, sql).expect("valid backtick ending with backslash");
        assert!(tokens.iter().any(|t| matches!(t, MigrationToken::Word(w) if w == "ADD")));

        // Smuggling a forbidden keyword after a backtick identifier ending in `\`
        // must NOT be hidden inside the identifier.
        let smuggled = r#"CREATE TABLE `t\` AS SELECT 1"#;
        let input = MigrationStatementInput {
            kind: "create-table".into(),
            line: 1,
            table: Some("t".into()),
            supported: true,
            summary: "create".into(),
            destructive: false,
            lossy: false,
            cost: None,
        };
        let err = validate_rehearsal_statement(Engine::Mysql, smuggled, &input).unwrap_err();
        assert!(err.message.contains("SELECT"), "{err}");
    }

    #[tokio::test]
    async fn cleanup_fallback_verifies_override_session_connection_identity() {
        let (state, old_sid) = state_with(Engine::Mysql, "dev", false, true).await;
        let conn_a = crate::db::types::ConnectionConfig::new(Engine::Mysql, "conn-a");
        let conn_b = crate::db::types::ConnectionConfig::new(Engine::Mysql, "conn-b");
        state.session_starts.write().await.insert(old_sid, crate::commands::audit::session_start(&conn_a));

        let run_key = Uuid::new_v4().to_string();
        insert_scratch(&state, &run_key, old_sid, Engine::Mysql, "txui_mig_fallback").await.unwrap();
        scratch_status(&state, &run_key, "active", None).await.unwrap();

        // Simulate disconnect of original session.
        state.session_meta.write().await.remove(&old_sid);
        state.session_starts.write().await.remove(&old_sid);

        // Without override session -> NotFound.
        let missing = cleanup_scratch_with_session(&state, &run_key, None).await.unwrap_err();
        assert_eq!(missing.code, crate::apperror::ErrorCode::NotFound);

        // Override session pointing at a DIFFERENT physical connection -> GuardRefused.
        let wrong_sid = Uuid::new_v4();
        state.session_meta.write().await.insert(wrong_sid, SessionGuard::from_config(&conn_b));
        state.session_starts.write().await.insert(wrong_sid, crate::commands::audit::session_start(&conn_b));
        let refused = cleanup_scratch_with_session(&state, &run_key, Some(wrong_sid)).await.unwrap_err();
        assert_eq!(refused.code, crate::apperror::ErrorCode::GuardRefused);
        assert_eq!(scratch_record(&state, &run_key).await.unwrap().status, "active");

        // Override session pointing at the SAME physical connection passes session/guard checks
        // (and here reaches admin_for, which fails cleanly with cleanup_failed because no pool is attached).
        let reconnected_sid = Uuid::new_v4();
        state.session_meta.write().await.insert(reconnected_sid, SessionGuard::from_config(&conn_a));
        state.session_starts.write().await.insert(reconnected_sid, crate::commands::audit::session_start(&conn_a));
        let err = cleanup_scratch_with_session(&state, &run_key, Some(reconnected_sid)).await.unwrap_err();
        assert!(err.message.contains("txui_mig_fallback"), "{err}");
        assert_eq!(scratch_record(&state, &run_key).await.unwrap().status, "cleanup_failed");
    }

    #[tokio::test]
    async fn create_scratch_marks_failed_when_admin_for_fails() {
        let (state, sid) = state_with(Engine::Mysql, "dev", false, true).await;
        let run_key = Uuid::new_v4().to_string();
        let (_tx, mut rx) = tokio::sync::oneshot::channel();
        // No LiveSession in state.sessions -> admin_for fails after insert_scratch('creating').
        let _ = create_scratch_named(&state, sid, &run_key, "txui_mig_no_pool", &mut rx).await.unwrap_err();
        let rec = scratch_record(&state, &run_key).await.unwrap();
        assert_eq!(rec.status, "failed", "must not remain stuck in 'creating'");
        assert!(rec.error.is_some());
    }

    #[test]
    fn clone_validates_referential_actions_and_quotes_postgres_column_lists() {
        let tables = vec![
            MigrationCloneTable { name: "child".into(), serial_columns: vec![] },
            MigrationCloneTable { name: "parent".into(), serial_columns: vec![] },
        ];
        let mut fk = clone_fk("fk", "child", "parent");
        fk.on_delete = "set   null (tenant_id, \"col\"\"2\")".into();
        fk.on_update = "no action".into();
        let pg_stmts = clone_statements(Engine::Postgres, "source", "scratch", &tables, &[fk.clone()]).unwrap();
        assert!(pg_stmts.last().unwrap().contains("ON DELETE SET NULL (\"tenant_id\", \"col\"\"2\") ON UPDATE NO ACTION"));

        assert!(clone_statements(Engine::Mysql, "source", "scratch", &tables, &[fk]).is_err());

        let mut injected = clone_fk("fk", "child", "parent");
        injected.on_delete = "CASCADE; DROP TABLE users --".into();
        assert_eq!(
            clone_statements(Engine::Postgres, "source", "scratch", &tables, &[injected]).unwrap_err().code,
            crate::apperror::ErrorCode::BadRequest,
        );
    }

    #[tokio::test]
    async fn deployment_refuses_modified_sql_or_reused_rehearsal_run_key() {
        let (state, id) = state_with(Engine::Mysql, "dev", false, true).await;
        let mut config = crate::db::types::ConnectionConfig::new(Engine::Mysql, "deployment-target");
        config.autocommit = true;
        state.session_starts.write().await.insert(id, crate::commands::audit::session_start(&config));

        let rehearsal_key = Uuid::new_v4().to_string();
        let rehearsed_sql = "ALTER TABLE orders ADD note text";
        let rehearsed_hash = format!("{:x}", Sha256::digest(rehearsed_sql.as_bytes()));
        insert_scratch(&state, &rehearsal_key, id, Engine::Mysql, "txui_mig_h6").await.unwrap();
        scratch_execution_status(&state, &rehearsal_key, "executed", None, Some(&rehearsed_hash)).await.unwrap();

        let modified_sql = "DROP TABLE orders";
        let modified_hash = format!("{:x}", Sha256::digest(modified_sql.as_bytes()));
        let mismatch = execute_deployment(
            id, Uuid::new_v4().to_string(), rehearsal_key.clone(), config.id.to_string(),
            config.id.to_string(), "shop".into(), modified_sql.into(), modified_hash,
            metadata(&["drop-table"]), true, true, None, &state,
        ).await.expect_err("modified SQL must be refused");
        assert_eq!(mismatch.code, crate::apperror::ErrorCode::BadRequest);
        assert!(mismatch.message.contains("rehearsed SQL hash"));

        // Claim the rehearsal once, then prove a second deployment with a fresh run_key cannot reuse it.
        sqlx::query(
            "INSERT INTO migration_deployment
             (run_key, session_id, connection_id, source_connection_id, rehearsal_run_key,
              database_name, engine, sql_sha256, status)
             VALUES (?, ?, ?, ?, ?, 'shop', 'mysql', ?, 'executed')",
        )
            .bind(Uuid::new_v4().to_string())
            .bind(id.to_string())
            .bind(config.id.to_string())
            .bind(config.id.to_string())
            .bind(&rehearsal_key)
            .bind(&rehearsed_hash)
            .execute(&state.history).await.unwrap();

        let reused = execute_deployment(
            id, Uuid::new_v4().to_string(), rehearsal_key, config.id.to_string(),
            config.id.to_string(), "shop".into(), rehearsed_sql.into(), rehearsed_hash,
            metadata(&["alter-table"]), true, true, None, &state,
        ).await.expect_err("reused rehearsal_run_key must be refused");
        assert_eq!(reused.code, crate::apperror::ErrorCode::BadRequest);
        assert!(reused.message.contains("already used"));
    }

    #[test]
    fn rehearsal_guard_requires_non_prod_writable_sql_sessions() {
        let mut guard = SessionGuard {
            read_only: false, engine: Engine::Mysql, environment: Some("dev".into()),
            log_dir: None, prod_allow_ddl: true, prod_allow_unfiltered_write: false,
            autocommit: true, query_timeout_secs: None, db_filter: vec![], degraded: None,
        };
        assert!(scratch_guard(&guard).is_ok());
        guard.read_only = true;
        assert_eq!(scratch_guard(&guard).unwrap_err().code, crate::apperror::ErrorCode::GuardRefused);
        guard.read_only = false;
        guard.environment = Some("prod".into());
        assert_eq!(scratch_guard(&guard).unwrap_err().code, crate::apperror::ErrorCode::GuardRefused);
        guard.environment = Some("dev".into());
        guard.engine = Engine::SqlServer;
        assert_eq!(scratch_guard(&guard).unwrap_err().code, crate::apperror::ErrorCode::Unsupported);
    }

    #[tokio::test]
    async fn scratch_registry_retains_active_and_cleanup_failed_records_only() {
        let (state, id) = state_with(Engine::Mysql, "dev", false, true).await;
        insert_scratch(&state, &id.to_string(), id, Engine::Mysql, "txui_mig_test").await.unwrap();
        scratch_status(&state, &id.to_string(), "active", None).await.unwrap();
        let active = scratch_record(&state, &id.to_string()).await.unwrap();
        assert_eq!(active.status, "active");
        assert_eq!(active.name, "txui_mig_test");
        scratch_status(&state, &id.to_string(), "cleanup_failed", Some("left behind")).await.unwrap();
        let failed = scratch_record(&state, &id.to_string()).await.unwrap();
        assert_eq!(failed.error.as_deref(), Some("left behind"));
        scratch_status(&state, &id.to_string(), "dropped", None).await.unwrap();
        assert_eq!(scratch_record(&state, &id.to_string()).await.unwrap().status, "dropped");
    }

    async fn mysql_live_state(pool: sqlx::MySqlPool) -> (AppState, Uuid) {
        let history = crate::history::open_in_memory().await.unwrap();
        let state = AppState::new(history, std::env::temp_dir(), HashMap::new());
        let id = Uuid::new_v4();
        state.sessions.write().await.insert(id, std::sync::Arc::new(crate::db::types::LiveSession::Mysql(pool)));
        let config = crate::db::types::ConnectionConfig::new(Engine::Mysql, "migration-scratch-live");
        state.session_meta.write().await.insert(id, SessionGuard::from_config(&config));
        state.session_starts.write().await.insert(id, crate::commands::audit::session_start(&config));
        (state, id)
    }

    async fn postgres_live_state(pool: sqlx::PgPool) -> (AppState, Uuid) {
        let history = crate::history::open_in_memory().await.unwrap();
        let state = AppState::new(history, std::env::temp_dir(), HashMap::new());
        let id = Uuid::new_v4();
        state.sessions.write().await.insert(id, std::sync::Arc::new(crate::db::types::LiveSession::Postgres(pool)));
        let config = crate::db::types::ConnectionConfig::new(Engine::Postgres, "migration-scratch-live");
        state.session_meta.write().await.insert(id, SessionGuard::from_config(&config));
        state.session_starts.write().await.insert(id, crate::commands::audit::session_start(&config));
        (state, id)
    }

    fn live_scratch_name(label: &str) -> String {
        format!("txui_mig_{label}_{}", &Uuid::new_v4().simple().to_string()[..8])
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp mysql@8.4 or mariadb@11.8"]
    async fn dbctl_mysql_scratch_lifecycle() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::mysql::MySqlPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let (state, session_id) = mysql_live_state(pool.clone()).await;

        let collision = live_scratch_name("collision");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Mysql, &collision)).into_sql_str())
            .execute(&pool).await.unwrap();
        let (_tx, mut rx) = tokio::sync::oneshot::channel();
        let error = create_scratch_named(&state, session_id, &Uuid::new_v4().to_string(), &collision, &mut rx)
            .await.expect_err("collision");
        assert_eq!(error.code, crate::apperror::ErrorCode::Constraint);
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Mysql, &collision)).into_sql_str())
            .execute(&pool).await.unwrap();

        let cancelled = live_scratch_name("cancelled");
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        tx.send(()).unwrap();
        let error = create_scratch_named(&state, session_id, &Uuid::new_v4().to_string(), &cancelled, &mut rx)
            .await.expect_err("pre-cancelled");
        assert_eq!(error.code, crate::apperror::ErrorCode::Cancelled);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = ?")
            .bind(&cancelled).fetch_one(&pool).await.unwrap();
        assert_eq!(count, 0);

        let active = live_scratch_name("active");
        let run_key = Uuid::new_v4().to_string();
        let (_tx, mut rx) = tokio::sync::oneshot::channel();
        let record = create_scratch_named(&state, session_id, &run_key, &active, &mut rx).await.unwrap();
        assert_eq!(record.status, "active");
        let cleaned = cleanup_scratch(&state, &run_key).await.unwrap();
        assert_eq!(cleaned.status, "dropped");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = ?")
            .bind(&active).fetch_one(&pool).await.unwrap();
        assert_eq!(count, 0);

        let leftover = live_scratch_name("leftover");
        let run_key = Uuid::new_v4().to_string();
        let (_tx, mut rx) = tokio::sync::oneshot::channel();
        create_scratch_named(&state, session_id, &run_key, &leftover, &mut rx).await.unwrap();
        pool.close().await;
        let error = cleanup_scratch(&state, &run_key).await.expect_err("closed pool");
        assert!(error.to_string().contains(&leftover), "cleanup error must name the leftover: {error}");
        assert_eq!(scratch_record(&state, &run_key).await.unwrap().status, "cleanup_failed");
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp postgres@18"]
    async fn dbctl_postgres_scratch_lifecycle() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let (state, session_id) = postgres_live_state(pool.clone()).await;
        let active = live_scratch_name("pg_active");
        let run_key = Uuid::new_v4().to_string();
        let (_tx, mut rx) = tokio::sync::oneshot::channel();
        let record = create_scratch_named(&state, session_id, &run_key, &active, &mut rx).await.unwrap();
        assert_eq!(record.status, "active");
        assert_eq!(cleanup_scratch(&state, &run_key).await.unwrap().status, "dropped");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = $1")
            .bind(&active).fetch_one(&pool).await.unwrap();
        assert_eq!(count, 0);

        let cancelled = live_scratch_name("pg_cancelled");
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        tx.send(()).unwrap();
        let error = create_scratch_named(&state, session_id, &Uuid::new_v4().to_string(), &cancelled, &mut rx)
            .await.expect_err("pre-cancelled");
        assert_eq!(error.code, crate::apperror::ErrorCode::Cancelled);
        pool.close().await;
    }

    fn single_fk(name: &str, table: &str, column: &str, ref_table: &str, ref_column: &str) -> MigrationCloneForeignKey {
        MigrationCloneForeignKey {
            name: name.into(), table: table.into(), columns: vec![column.into()],
            ref_table: ref_table.into(), ref_columns: vec![ref_column.into()],
            on_delete: "CASCADE".into(), on_update: "SET NULL".into(),
            validated: Some(false), match_type: Some("full".into()),
            deferrable: Some(true), deferred: Some(true),
        }
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp mysql@8.4 or mariadb@11.8"]
    async fn dbctl_mysql_clone_roundtrip() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::mysql::MySqlPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let (state, session_id) = mysql_live_state(pool.clone()).await;
        let source = live_scratch_name("source");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Mysql, &source)).into_sql_str()).execute(&pool).await.unwrap();
        for sql in [
            "CREATE TABLE parents (id INT UNSIGNED NOT NULL, seq INT UNSIGNED NOT NULL, code VARCHAR(20) NOT NULL, note VARCHAR(40) DEFAULT 'hello', computed VARCHAR(21) GENERATED ALWAYS AS (CONCAT(code,'!')) STORED, PRIMARY KEY(id,seq), UNIQUE KEY uq_code(code)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci",
            "CREATE TABLE children (id INT UNSIGNED PRIMARY KEY, parent_id INT UNSIGNED, parent_seq INT UNSIGNED, self_parent INT UNSIGNED, note VARCHAR(20) DEFAULT 'child', CONSTRAINT fk_composite FOREIGN KEY(parent_id,parent_seq) REFERENCES parents(id,seq) ON DELETE CASCADE ON UPDATE SET NULL, CONSTRAINT fk_self FOREIGN KEY(self_parent) REFERENCES children(id))",
            "CREATE TABLE cyc_a (id INT PRIMARY KEY, b_id INT)",
            "CREATE TABLE cyc_b (id INT PRIMARY KEY, a_id INT)",
            "ALTER TABLE cyc_a ADD CONSTRAINT fk_a_b FOREIGN KEY(b_id) REFERENCES cyc_b(id)",
            "ALTER TABLE cyc_b ADD CONSTRAINT fk_b_a FOREIGN KEY(a_id) REFERENCES cyc_a(id)",
        ] {
            let qualified = if sql.starts_with("CREATE TABLE ") {
                sql.replacen("CREATE TABLE ", &format!("CREATE TABLE `{}`.", source), 1)
            } else {
                sql.replacen("ALTER TABLE ", &format!("ALTER TABLE `{}`.", source), 1)
            };
            sqlx::raw_sql(AssertSqlSafe(qualified).into_sql_str()).execute(&pool).await.unwrap();
        }
        let scratch = live_scratch_name("clone");
        let run_key = Uuid::new_v4().to_string();
        let (_tx, mut rx) = tokio::sync::oneshot::channel();
        create_scratch_named(&state, session_id, &run_key, &scratch, &mut rx).await.unwrap();
        let tables: Vec<MigrationCloneTable> = ["parents", "children", "cyc_a", "cyc_b"].into_iter().map(|name| MigrationCloneTable {
            name: name.into(), serial_columns: vec![],
        }).collect();
        let fks = vec![
            MigrationCloneForeignKey {
                name: "fk_composite".into(), table: "children".into(), columns: vec!["parent_id".into(), "parent_seq".into()],
                ref_table: "parents".into(), ref_columns: vec!["id".into(), "seq".into()],
                on_delete: "CASCADE".into(), on_update: "SET NULL".into(),
                validated: None, match_type: None, deferrable: None, deferred: None,
            },
            single_fk("fk_self", "children", "self_parent", "children", "id"),
            single_fk("fk_a_b", "cyc_a", "b_id", "cyc_b", "id"),
            single_fk("fk_b_a", "cyc_b", "a_id", "cyc_a", "id"),
        ];
        let result = clone_scratch(
            run_key.clone(), session_id, source.clone(),
            tables.iter().map(|table| table.name.clone()).collect::<Vec<_>>(),
            tables, fks, &state,
        ).await.unwrap();
        assert_eq!(result.tables_cloned, 4);
        assert_eq!(result.foreign_keys_added, 4);
        assert_eq!(result.statements_executed, result.total_statements);
        let generated: String = sqlx::query_scalar(
            "SELECT generation_expression FROM information_schema.columns WHERE table_schema = ? AND table_name = 'parents' AND column_name = 'computed'",
        ).bind(&scratch).fetch_one(&pool).await.unwrap();
        assert!(generated.contains("code"), "generated expression changed: {generated}");
        let default: String = sqlx::query_scalar(
            "SELECT column_default FROM information_schema.columns WHERE table_schema = ? AND table_name = 'parents' AND column_name = 'note'",
        ).bind(&scratch).fetch_one(&pool).await.unwrap();
        assert_eq!(default.trim_matches('\''), "hello");
        let fks: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT constraint_name) FROM information_schema.key_column_usage WHERE table_schema = ? AND referenced_table_name IS NOT NULL",
        ).bind(&scratch).fetch_one(&pool).await.unwrap();
        assert_eq!(fks, 4);
        cleanup_scratch(&state, &run_key).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Mysql, &source)).into_sql_str()).execute(&pool).await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp postgres@18"]
    async fn dbctl_postgres_clone_roundtrip() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let (state, session_id) = postgres_live_state(pool.clone()).await;
        let source = live_scratch_name("source");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Postgres, &source)).into_sql_str()).execute(&pool).await.unwrap();
        for sql in [
            "CREATE TABLE parents (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, seq INT NOT NULL, code TEXT NOT NULL, note TEXT DEFAULT 'hello', computed TEXT GENERATED ALWAYS AS (code || '!') STORED, UNIQUE(code), UNIQUE(id,seq))",
            "CREATE TABLE children (id INT PRIMARY KEY, parent_id INT, parent_seq INT, self_parent INT, note TEXT DEFAULT 'child', CONSTRAINT fk_composite FOREIGN KEY(parent_id,parent_seq) REFERENCES parents(id,seq) ON DELETE CASCADE ON UPDATE SET NULL, CONSTRAINT fk_self FOREIGN KEY(self_parent) REFERENCES children(id) MATCH FULL DEFERRABLE INITIALLY DEFERRED NOT VALID)",
            "CREATE TABLE serial_items (id serial PRIMARY KEY, note text DEFAULT 'serial')",
            "CREATE TABLE cyc_a (id INT PRIMARY KEY, b_id INT)",
            "CREATE TABLE cyc_b (id INT PRIMARY KEY, a_id INT)",
            "ALTER TABLE cyc_a ADD CONSTRAINT fk_a_b FOREIGN KEY(b_id) REFERENCES cyc_b(id)",
            "ALTER TABLE cyc_b ADD CONSTRAINT fk_b_a FOREIGN KEY(a_id) REFERENCES cyc_a(id)",
        ] {
            let qualified = if sql.starts_with("CREATE TABLE ") {
                sql.replacen("CREATE TABLE ", &format!("CREATE TABLE \"{}\".", source), 1)
            } else {
                sql.replacen("ALTER TABLE ", &format!("ALTER TABLE \"{}\".", source), 1)
            }
                .replace("REFERENCES parents", &format!("REFERENCES \"{}\".parents", source))
                .replace("REFERENCES children", &format!("REFERENCES \"{}\".children", source))
                .replace("REFERENCES cyc_a", &format!("REFERENCES \"{}\".cyc_a", source))
                .replace("REFERENCES cyc_b", &format!("REFERENCES \"{}\".cyc_b", source));
            sqlx::raw_sql(AssertSqlSafe(qualified).into_sql_str()).execute(&pool).await.unwrap();
        }
        let scratch = live_scratch_name("clone");
        let run_key = Uuid::new_v4().to_string();
        let (_tx, mut rx) = tokio::sync::oneshot::channel();
        create_scratch_named(&state, session_id, &run_key, &scratch, &mut rx).await.unwrap();
        let tables = vec![
            MigrationCloneTable { name: "parents".into(), serial_columns: vec![] },
            MigrationCloneTable { name: "children".into(), serial_columns: vec![] },
            MigrationCloneTable { name: "serial_items".into(), serial_columns: vec!["id".into()] },
            MigrationCloneTable { name: "cyc_a".into(), serial_columns: vec![] },
            MigrationCloneTable { name: "cyc_b".into(), serial_columns: vec![] },
        ];
        let fks = vec![
            MigrationCloneForeignKey {
                name: "fk_composite".into(), table: "children".into(), columns: vec!["parent_id".into(), "parent_seq".into()],
                ref_table: "parents".into(), ref_columns: vec!["id".into(), "seq".into()],
                on_delete: "CASCADE".into(), on_update: "SET NULL".into(),
                validated: Some(true), match_type: Some("simple".into()), deferrable: Some(false), deferred: Some(false),
            },
            single_fk("fk_self", "children", "self_parent", "children", "id"),
            single_fk("fk_a_b", "cyc_a", "b_id", "cyc_b", "id"),
            single_fk("fk_b_a", "cyc_b", "a_id", "cyc_a", "id"),
        ];
        let result = clone_scratch(
            run_key.clone(), session_id, source.clone(),
            tables.iter().map(|table| table.name.clone()).collect::<Vec<_>>(),
            tables, fks, &state,
        ).await.unwrap();
        assert_eq!(result.tables_cloned, 5);
        assert_eq!(result.foreign_keys_added, 4);
        assert_eq!(result.serial_sequences, 1);
        let default: String = sqlx::query_scalar(
            "SELECT pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d JOIN pg_class c ON c.oid = d.adrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relname = 'serial_items' AND d.adnum = 1",
        ).bind(&scratch).fetch_one(&pool).await.unwrap();
        assert!(default.contains(&scratch), "serial still references source: {default}");
        assert!(!default.contains(&source));
        let constraint: String = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'fk_self' AND conrelid = $1::regclass",
        ).bind(format!("{scratch}.children")).fetch_one(&pool).await.unwrap();
        assert!(constraint.contains("MATCH FULL"));
        assert!(constraint.contains("NOT VALID"));
        assert!(constraint.contains("DEFERRABLE INITIALLY DEFERRED"));
        cleanup_scratch(&state, &run_key).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Postgres, &source)).into_sql_str()).execute(&pool).await.unwrap();
        pool.close().await;
    }

    async fn active_execution_scratch(
        state: &AppState,
        session_id: Uuid,
        engine: Engine,
        name: &str,
    ) -> String {
        let run_key = Uuid::new_v4().to_string();
        let (_tx, mut rx) = tokio::sync::oneshot::channel();
        create_scratch_named(state, session_id, &run_key, name, &mut rx).await.unwrap();
        assert_eq!(engine.wire_name(), scratch_record(state, &run_key).await.unwrap().engine);
        run_key
    }

    async fn cancel_once_alter_is_registered(state: &AppState, session_id: Uuid, run_key: &str) {
        let cancel_key = format!("panel-{session_id}-migration-{run_key}");
        let mut registered = false;
        for _ in 0..400 {
            if state.kills.read().await.get(&cancel_key)
                .is_some_and(|handle| handle.fingerprint.to_ascii_uppercase().starts_with("ALTER TABLE")) {
                registered = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(registered, "ALTER never received a backend/fingerprint kill handle");
        let tx = crate::state::take_ext_job(&state.ext_jobs, run_key).await.expect("registered scratch job");
        tx.send(()).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp mysql@8.4 or mariadb@11.8"]
    async fn dbctl_mysql_privilege_denial_leaves_no_scratch() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::mysql::MySqlPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let suffix = &Uuid::new_v4().simple().to_string()[..12];
        let user = format!("txui_read_{suffix}");
        let password = Uuid::new_v4().simple().to_string();
        crate::db::mysql::execute(&pool, &format!("CREATE USER '{user}'@'%' IDENTIFIED BY '{password}'")).await.unwrap();
        crate::db::mysql::execute(&pool, &format!("GRANT SELECT ON *.* TO '{user}'@'%'")).await.unwrap();
        let options = url.parse::<sqlx::mysql::MySqlConnectOptions>().unwrap().username(&user).password(&password);
        let restricted = sqlx::mysql::MySqlPoolOptions::new().max_connections(2).connect_with(options).await.unwrap();
        let (state, session_id) = mysql_live_state(restricted.clone()).await;
        let scratch = live_scratch_name("denied");
        let run_key = Uuid::new_v4().to_string();
        let (_cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
        let error = create_scratch_named(&state, session_id, &run_key, &scratch, &mut cancel_rx)
            .await.expect_err("SELECT-only user must not create scratch");
        assert!(error.message.contains("could not create scratch object"), "{error}");
        assert_eq!(scratch_record(&state, &run_key).await.unwrap().status, "failed");
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = ?")
            .bind(&scratch).fetch_one(&pool).await.unwrap();
        assert_eq!(remaining, 0);
        restricted.close().await;
        crate::db::mysql::execute(&pool, &format!("DROP USER '{user}'@'%'")).await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp postgres@18"]
    async fn dbctl_postgres_privilege_denial_leaves_no_scratch() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let suffix = &Uuid::new_v4().simple().to_string()[..12];
        let role = format!("txui_read_{suffix}");
        let password = Uuid::new_v4().simple().to_string();
        crate::db::postgres::execute(&pool, &format!("CREATE ROLE \"{role}\" LOGIN PASSWORD '{password}'")).await.unwrap();
        let options = url.parse::<sqlx::postgres::PgConnectOptions>().unwrap().username(&role).password(&password);
        let restricted = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect_with(options).await.unwrap();
        let (state, session_id) = postgres_live_state(restricted.clone()).await;
        let scratch = live_scratch_name("pg_denied");
        let run_key = Uuid::new_v4().to_string();
        let (_cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
        let error = create_scratch_named(&state, session_id, &run_key, &scratch, &mut cancel_rx)
            .await.expect_err("role without CREATE must not create scratch");
        assert!(error.message.contains("could not create scratch object"), "{error}");
        assert_eq!(scratch_record(&state, &run_key).await.unwrap().status, "failed");
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = $1")
            .bind(&scratch).fetch_one(&pool).await.unwrap();
        assert_eq!(remaining, 0);
        restricted.close().await;
        crate::db::postgres::execute(&pool, &format!("DROP ROLE \"{role}\"")).await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp mysql@8.4 or mariadb@11.8"]
    async fn dbctl_mysql_execution_success_failure_and_cancel() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::mysql::MySqlPoolOptions::new().max_connections(5).connect(&url).await.unwrap();
        let (state, session_id) = mysql_live_state(pool.clone()).await;

        let success_name = live_scratch_name("execute_ok");
        let success_key = active_execution_scratch(&state, session_id, Engine::Mysql, &success_name).await;
        let success_sql = "CREATE TABLE executed_items(id INT PRIMARY KEY); ALTER TABLE executed_items ADD note VARCHAR(40); CREATE INDEX idx_note ON executed_items(note)";
        let success = execute_scratch(
            success_key.clone(), success_sql.into(),
            format!("{:x}", Sha256::digest(success_sql.as_bytes())),
            metadata(&["create-table", "alter-table", "create-index"]), true, true, &state,
        ).await.unwrap();
        assert!(success.ok);
        assert_eq!(success.executed, 3);
        assert_eq!(success.statements.len(), 3);
        assert!(success.backend_id.is_some());
        assert!(success.statements.iter().all(|statement| statement.ok));
        let selected: Option<String> = sqlx::query_scalar("SELECT DATABASE()").fetch_one(&pool).await.unwrap();
        assert_ne!(selected.as_deref(), Some(success_name.as_str()), "USE leaked into the pool");
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE run_id = ? AND source = 'migration_rehearsal' AND database = ? AND ok = 1",
        ).bind(format!("migration-rehearsal:{success_key}")).bind(&success_name).fetch_one(&state.history).await.unwrap();
        assert_eq!(audited, 3);
        assert_eq!(scratch_record(&state, &success_key).await.unwrap().status, "executed");
        cleanup_scratch(&state, &success_key).await.unwrap();

        let failure_name = live_scratch_name("execute_fail");
        let failure_key = active_execution_scratch(&state, session_id, Engine::Mysql, &failure_name).await;
        let failure_sql = "CREATE TABLE before_failure(id INT PRIMARY KEY); ALTER TABLE missing_table ADD note TEXT; CREATE TABLE never_created(id INT PRIMARY KEY)";
        let failure = execute_scratch(
            failure_key.clone(), failure_sql.into(),
            format!("{:x}", Sha256::digest(failure_sql.as_bytes())),
            metadata(&["create-table", "alter-table", "create-table"]), true, true, &state,
        ).await.unwrap();
        assert!(!failure.ok && !failure.cancelled && failure.partial);
        assert_eq!(failure.executed, 1);
        assert_eq!(failure.failed, 1);
        assert_eq!(failure.statements.len(), 2, "the third statement must not run");
        assert!(!failure.statements[1].ok);
        assert!(!failure.statements[1].db_code.is_empty());
        let remaining: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = ? AND table_name = 'before_failure'",
        ).bind(&failure_name).fetch_one(&pool).await.unwrap();
        assert_eq!(remaining, 1, "partial object must remain inspectable");
        let never: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = ? AND table_name = 'never_created'",
        ).bind(&failure_name).fetch_one(&pool).await.unwrap();
        assert_eq!(never, 0);
        assert_eq!(scratch_record(&state, &failure_key).await.unwrap().status, "execution_failed");
        let retry = execute_scratch(
            failure_key.clone(), failure_sql.into(),
            format!("{:x}", Sha256::digest(failure_sql.as_bytes())),
            metadata(&["create-table", "alter-table", "create-table"]), true, true, &state,
        ).await.expect_err("single-use retry");
        assert!(retry.message.contains("fresh active scratch"));
        cleanup_scratch(&state, &failure_key).await.unwrap();

        let cancel_name = live_scratch_name("execute_cancel");
        let cancel_key = active_execution_scratch(&state, session_id, Engine::Mysql, &cancel_name).await;
        let blocked_table = format!("{}.{}", mysql_ident(&cancel_name), mysql_ident("blocked_alter"));
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {blocked_table}(id INT PRIMARY KEY)")).into_sql_str())
            .execute(&pool).await.unwrap();
        let mut blocker = pool.acquire().await.unwrap();
        sqlx::raw_sql(AssertSqlSafe(format!("LOCK TABLES {blocked_table} READ")).into_sql_str())
            .execute(&mut *blocker).await.unwrap();
        let cancel_sql = "ALTER TABLE blocked_alter ADD note VARCHAR(40)";
        let task = tokio::spawn({
            let state = state.clone();
            let run_key = cancel_key.clone();
            async move { execute_scratch(
                run_key, cancel_sql.into(), format!("{:x}", Sha256::digest(cancel_sql.as_bytes())),
                metadata(&["alter-table"]), true, true, &state,
            ).await }
        });
        cancel_once_alter_is_registered(&state, session_id, &cancel_key).await;
        let cancelled = tokio::time::timeout(std::time::Duration::from_secs(15), task).await
            .expect("cancel did not finish").expect("execution task").expect("execution result");
        sqlx::raw_sql("UNLOCK TABLES").execute(&mut *blocker).await.unwrap();
        drop(blocker);
        assert!(cancelled.cancelled && !cancelled.ok && cancelled.partial);
        assert_eq!(cancelled.executed, 0);
        assert_eq!(cancelled.statements.len(), 1);
        assert_eq!(cancelled.statements[0].error_code, "cancelled");
        assert_eq!(scratch_record(&state, &cancel_key).await.unwrap().status, "execution_cancelled");
        let selected: Option<String> = sqlx::query_scalar("SELECT DATABASE()").fetch_one(&pool).await.unwrap();
        assert_ne!(selected.as_deref(), Some(cancel_name.as_str()));
        cleanup_scratch(&state, &cancel_key).await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp postgres@18"]
    async fn dbctl_postgres_execution_success_failure_and_cancel() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(5).connect(&url).await.unwrap();
        let (state, session_id) = postgres_live_state(pool.clone()).await;

        let success_name = live_scratch_name("pg_execute_ok");
        let success_key = active_execution_scratch(&state, session_id, Engine::Postgres, &success_name).await;
        let success_sql = "CREATE TABLE executed_items(id INT PRIMARY KEY); ALTER TABLE executed_items ADD note VARCHAR(40); CREATE INDEX idx_note ON executed_items(note)";
        let success = execute_scratch(
            success_key.clone(), success_sql.into(),
            format!("{:x}", Sha256::digest(success_sql.as_bytes())),
            metadata(&["create-table", "alter-table", "create-index"]), true, true, &state,
        ).await.unwrap();
        assert!(success.ok);
        assert_eq!(success.executed, 3);
        assert_eq!(success.statements.len(), 3);
        assert!(success.backend_id.is_some());
        let selected: String = sqlx::query_scalar("SELECT current_schema()").fetch_one(&pool).await.unwrap();
        assert_ne!(selected, success_name, "search_path leaked into the pool");
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE run_id = ? AND source = 'migration_rehearsal' AND database = ? AND ok = 1",
        ).bind(format!("migration-rehearsal:{success_key}")).bind(&success_name).fetch_one(&state.history).await.unwrap();
        assert_eq!(audited, 3);
        cleanup_scratch(&state, &success_key).await.unwrap();

        let failure_name = live_scratch_name("pg_execute_fail");
        let failure_key = active_execution_scratch(&state, session_id, Engine::Postgres, &failure_name).await;
        let failure_sql = "CREATE TABLE before_failure(id INT PRIMARY KEY); ALTER TABLE missing_table ADD note TEXT; CREATE TABLE never_created(id INT PRIMARY KEY)";
        let failure = execute_scratch(
            failure_key.clone(), failure_sql.into(),
            format!("{:x}", Sha256::digest(failure_sql.as_bytes())),
            metadata(&["create-table", "alter-table", "create-table"]), true, true, &state,
        ).await.unwrap();
        assert!(!failure.ok && !failure.cancelled && failure.partial);
        assert_eq!(failure.executed, 1);
        assert_eq!(failure.failed, 1);
        assert_eq!(failure.statements.len(), 2);
        assert_eq!(failure.statements[1].db_code, "42P01");
        let remaining: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = $1 AND table_name = 'before_failure'",
        ).bind(&failure_name).fetch_one(&pool).await.unwrap();
        assert_eq!(remaining, 1);
        let never: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = $1 AND table_name = 'never_created'",
        ).bind(&failure_name).fetch_one(&pool).await.unwrap();
        assert_eq!(never, 0);
        assert_eq!(scratch_record(&state, &failure_key).await.unwrap().status, "execution_failed");
        cleanup_scratch(&state, &failure_key).await.unwrap();

        let cancel_name = live_scratch_name("pg_execute_cancel");
        let cancel_key = active_execution_scratch(&state, session_id, Engine::Postgres, &cancel_name).await;
        let blocked_table = format!("{}.{}", pg_ident(&cancel_name), pg_ident("blocked_alter"));
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {blocked_table}(id INT PRIMARY KEY)")).into_sql_str())
            .execute(&pool).await.unwrap();
        let mut blocker = pool.acquire().await.unwrap();
        sqlx::query("BEGIN").execute(&mut *blocker).await.unwrap();
        sqlx::query(AssertSqlSafe(format!("SELECT * FROM {blocked_table}")).into_sql_str())
            .execute(&mut *blocker).await.unwrap();
        let cancel_sql = "ALTER TABLE blocked_alter ADD note VARCHAR(40)";
        let task = tokio::spawn({
            let state = state.clone();
            let run_key = cancel_key.clone();
            async move { execute_scratch(
                run_key, cancel_sql.into(), format!("{:x}", Sha256::digest(cancel_sql.as_bytes())),
                metadata(&["alter-table"]), true, true, &state,
            ).await }
        });
        cancel_once_alter_is_registered(&state, session_id, &cancel_key).await;
        let cancelled = tokio::time::timeout(std::time::Duration::from_secs(15), task).await
            .expect("cancel did not finish").expect("execution task").expect("execution result");
        sqlx::query("ROLLBACK").execute(&mut *blocker).await.unwrap();
        drop(blocker);
        assert!(cancelled.cancelled && !cancelled.ok && cancelled.partial);
        assert_eq!(cancelled.executed, 0);
        assert_eq!(cancelled.statements.len(), 1);
        assert_eq!(cancelled.statements[0].error_code, "cancelled");
        assert_eq!(scratch_record(&state, &cancel_key).await.unwrap().status, "execution_cancelled");
        let selected: String = sqlx::query_scalar("SELECT current_schema()").fetch_one(&pool).await.unwrap();
        assert_ne!(selected, cancel_name);
        cleanup_scratch(&state, &cancel_key).await.unwrap();
        pool.close().await;
    }

    async fn rehearse_for_deployment(
        state: &AppState,
        session_id: Uuid,
        engine: Engine,
        scratch: &str,
        sql: &str,
        kinds: &[&str],
    ) -> String {
        let run_key = active_execution_scratch(state, session_id, engine, scratch).await;
        let outcome = execute_scratch(
            run_key.clone(), sql.into(), format!("{:x}", Sha256::digest(sql.as_bytes())),
            metadata(kinds), true, true, state,
        ).await.unwrap();
        assert!(outcome.ok, "deployment fixture rehearsal failed: {:?}", outcome.error);
        run_key
    }

    async fn cancel_once_deployment_alter_is_registered(state: &AppState, session_id: Uuid, run_key: &str) {
        let cancel_key = format!("panel-{session_id}-migration-deploy-{run_key}");
        let mut registered = false;
        for _ in 0..400 {
            if state.kills.read().await.get(&cancel_key)
                .is_some_and(|handle| handle.fingerprint.to_ascii_uppercase().starts_with("ALTER TABLE")) {
                registered = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(registered, "deployment ALTER never received a backend/fingerprint kill handle");
        let tx = crate::state::take_ext_job(&state.ext_jobs, run_key).await.expect("registered deployment job");
        tx.send(()).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp mysql@8.4 or mariadb@11.8"]
    async fn dbctl_mysql_deployment_success_failure_and_cancel() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::mysql::MySqlPoolOptions::new().max_connections(6).connect(&url).await.unwrap();
        let (state, session_id) = mysql_live_state(pool.clone()).await;
        let connection_id = state.session_starts.read().await.get(&session_id).unwrap().connection_id.to_string();

        let success_sql = "CREATE TABLE deployed_items(id INT PRIMARY KEY); ALTER TABLE deployed_items ADD note VARCHAR(40); CREATE INDEX idx_deployed_note ON deployed_items(note)";
        let success_scratch = live_scratch_name("deploy_rehearse_ok");
        let rehearsal_key = rehearse_for_deployment(
            &state, session_id, Engine::Mysql, &success_scratch, success_sql,
            &["create-table", "alter-table", "create-index"],
        ).await;
        let target = live_scratch_name("deploy_target_ok");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Mysql, &target)).into_sql_str()).execute(&pool).await.unwrap();
        let run_key = Uuid::new_v4().to_string();
        let success = execute_deployment(
            session_id, run_key.clone(), rehearsal_key.clone(), connection_id.clone(), connection_id.clone(),
            target.clone(), success_sql.into(), format!("{:x}", Sha256::digest(success_sql.as_bytes())),
            metadata(&["create-table", "alter-table", "create-index"]), true, true, None, &state,
        ).await.unwrap();
        assert!(success.ok);
        assert_eq!((success.committed, success.unknown, success.failed, success.not_started), (3, 0, 0, 0));
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE run_id = ? AND source = 'migration' AND database = ? AND stmt_total = 3 AND ok = 1",
        ).bind(format!("migration:{run_key}")).bind(&target).fetch_one(&state.history).await.unwrap();
        assert_eq!(audited, 3);
        let indexes: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT index_name) FROM information_schema.statistics WHERE table_schema = ? AND table_name = 'deployed_items'",
        ).bind(&target).fetch_one(&pool).await.unwrap();
        assert_eq!(indexes, 2);
        let retry = execute_deployment(
            session_id, run_key, rehearsal_key.clone(), connection_id.clone(), connection_id.clone(),
            target.clone(), success_sql.into(), format!("{:x}", Sha256::digest(success_sql.as_bytes())),
            metadata(&["create-table", "alter-table", "create-index"]), true, true, None, &state,
        ).await.expect_err("single-use deployment");
        assert!(retry.message.contains("already claimed"));
        cleanup_scratch(&state, &rehearsal_key).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Mysql, &target)).into_sql_str()).execute(&pool).await.unwrap();

        let failure_sql = "CREATE TABLE before_deploy_failure(id INT PRIMARY KEY); CREATE TABLE deploy_conflict(id INT PRIMARY KEY); CREATE TABLE never_deployed(id INT PRIMARY KEY)";
        let failure_scratch = live_scratch_name("deploy_rehearse_fail");
        let failure_rehearsal = rehearse_for_deployment(
            &state, session_id, Engine::Mysql, &failure_scratch, failure_sql,
            &["create-table", "create-table", "create-table"],
        ).await;
        let failure_target = live_scratch_name("deploy_target_fail");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Mysql, &failure_target)).into_sql_str()).execute(&pool).await.unwrap();
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {}.deploy_conflict(id INT PRIMARY KEY)", mysql_ident(&failure_target))).into_sql_str())
            .execute(&pool).await.unwrap();
        let failure_key = Uuid::new_v4().to_string();
        let failure = execute_deployment(
            session_id, failure_key.clone(), failure_rehearsal.clone(), connection_id.clone(), connection_id.clone(),
            failure_target.clone(), failure_sql.into(), format!("{:x}", Sha256::digest(failure_sql.as_bytes())),
            metadata(&["create-table", "create-table", "create-table"]), true, true, None, &state,
        ).await.unwrap();
        assert!(!failure.ok && !failure.cancelled && failure.partial);
        assert_eq!((failure.committed, failure.unknown, failure.failed, failure.not_started), (1, 0, 1, 1));
        assert_eq!(failure.statements.len(), 2);
        let committed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = ? AND table_name = 'before_deploy_failure'",
        ).bind(&failure_target).fetch_one(&pool).await.unwrap();
        assert_eq!(committed, 1, "partial deployment must remain visible");
        let never: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = ? AND table_name = 'never_deployed'",
        ).bind(&failure_target).fetch_one(&pool).await.unwrap();
        assert_eq!(never, 0);
        assert_eq!(deployment_record(&state, &failure_key).await.unwrap().unwrap().status, "execution_failed");
        cleanup_scratch(&state, &failure_rehearsal).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Mysql, &failure_target)).into_sql_str()).execute(&pool).await.unwrap();

        let cancel_sql = "ALTER TABLE blocked_deploy ALTER COLUMN note SET DEFAULT 'x'";
        let cancel_scratch = live_scratch_name("deploy_rehearse_cancel");
        let cancel_rehearsal = active_execution_scratch(&state, session_id, Engine::Mysql, &cancel_scratch).await;
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {}.blocked_deploy(id INT PRIMARY KEY, note VARCHAR(40))", mysql_ident(&cancel_scratch))).into_sql_str())
            .execute(&pool).await.unwrap();
        let rehearsed = execute_scratch(
            cancel_rehearsal.clone(), cancel_sql.into(), format!("{:x}", Sha256::digest(cancel_sql.as_bytes())),
            metadata(&["alter-table"]), true, true, &state,
        ).await.unwrap();
        assert!(rehearsed.ok, "cancel fixture rehearsal: {:?}", rehearsed.error);
        let cancel_target = live_scratch_name("deploy_target_cancel");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Mysql, &cancel_target)).into_sql_str()).execute(&pool).await.unwrap();
        let blocked_table = format!("{}.{}", mysql_ident(&cancel_target), mysql_ident("blocked_deploy"));
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {blocked_table}(id INT PRIMARY KEY, note VARCHAR(40))")).into_sql_str())
            .execute(&pool).await.unwrap();
        let mut blocker = pool.acquire().await.unwrap();
        sqlx::raw_sql(AssertSqlSafe(format!("LOCK TABLES {blocked_table} READ")).into_sql_str()).execute(&mut *blocker).await.unwrap();
        let cancel_key = Uuid::new_v4().to_string();
        let task = tokio::spawn({
            let state = state.clone();
            let run_key = cancel_key.clone();
            let rehearsal = cancel_rehearsal.clone();
            let target = cancel_target.clone();
            let connection = connection_id.clone();
            async move { execute_deployment(
                session_id, run_key, rehearsal, connection.clone(), connection,
                target, cancel_sql.into(), format!("{:x}", Sha256::digest(cancel_sql.as_bytes())),
                metadata(&["alter-table"]), true, true, None, &state,
            ).await }
        });
        cancel_once_deployment_alter_is_registered(&state, session_id, &cancel_key).await;
        let cancelled = tokio::time::timeout(std::time::Duration::from_secs(15), task).await
            .expect("deployment cancel did not finish").expect("deployment task").expect("deployment result");
        sqlx::raw_sql("UNLOCK TABLES").execute(&mut *blocker).await.unwrap();
        drop(blocker);
        assert!(cancelled.cancelled && !cancelled.ok && cancelled.partial);
        assert_eq!((cancelled.committed, cancelled.unknown, cancelled.failed, cancelled.not_started), (0, 1, 0, 0));
        assert_eq!(cancelled.statements.len(), 1);
        let cancel_audit: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE run_id = ? AND source = 'migration' AND error_code = 'cancelled'",
        ).bind(format!("migration:{cancel_key}")).fetch_one(&state.history).await.unwrap();
        assert_eq!(cancel_audit, 1);
        assert!(state.ext_jobs.read().await.is_empty());
        cleanup_scratch(&state, &cancel_rehearsal).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Mysql, &cancel_target)).into_sql_str()).execute(&pool).await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp postgres@18"]
    async fn dbctl_postgres_deployment_success_failure_and_cancel() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(6).connect(&url).await.unwrap();
        let (state, session_id) = postgres_live_state(pool.clone()).await;
        let connection_id = state.session_starts.read().await.get(&session_id).unwrap().connection_id.to_string();

        let success_sql = "CREATE TABLE deployed_items(id INT PRIMARY KEY); ALTER TABLE deployed_items ADD note VARCHAR(40); CREATE INDEX idx_deployed_note ON deployed_items(note)";
        let success_scratch = live_scratch_name("pg_deploy_rehearse_ok");
        let rehearsal_key = rehearse_for_deployment(
            &state, session_id, Engine::Postgres, &success_scratch, success_sql,
            &["create-table", "alter-table", "create-index"],
        ).await;
        let target = live_scratch_name("pg_deploy_target_ok");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Postgres, &target)).into_sql_str()).execute(&pool).await.unwrap();
        let run_key = Uuid::new_v4().to_string();
        let success = execute_deployment(
            session_id, run_key.clone(), rehearsal_key.clone(), connection_id.clone(), connection_id.clone(),
            target.clone(), success_sql.into(), format!("{:x}", Sha256::digest(success_sql.as_bytes())),
            metadata(&["create-table", "alter-table", "create-index"]), true, true, None, &state,
        ).await.unwrap();
        assert!(success.ok);
        assert_eq!((success.committed, success.unknown, success.failed, success.not_started), (3, 0, 0, 0));
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE run_id = ? AND source = 'migration' AND database = ? AND stmt_total = 3 AND ok = 1",
        ).bind(format!("migration:{run_key}")).bind(&target).fetch_one(&state.history).await.unwrap();
        assert_eq!(audited, 3);
        let selected: String = sqlx::query_scalar("SELECT current_schema()").fetch_one(&pool).await.unwrap();
        assert_ne!(selected, target, "deployment search_path leaked into the pool");
        cleanup_scratch(&state, &rehearsal_key).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Postgres, &target)).into_sql_str()).execute(&pool).await.unwrap();

        let failure_sql = "CREATE TABLE before_deploy_failure(id INT PRIMARY KEY); CREATE TABLE deploy_conflict(id INT PRIMARY KEY); CREATE TABLE never_deployed(id INT PRIMARY KEY)";
        let failure_scratch = live_scratch_name("pg_deploy_rehearse_fail");
        let failure_rehearsal = rehearse_for_deployment(
            &state, session_id, Engine::Postgres, &failure_scratch, failure_sql,
            &["create-table", "create-table", "create-table"],
        ).await;
        let failure_target = live_scratch_name("pg_deploy_target_fail");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Postgres, &failure_target)).into_sql_str()).execute(&pool).await.unwrap();
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {}.deploy_conflict(id INT PRIMARY KEY)", pg_ident(&failure_target))).into_sql_str())
            .execute(&pool).await.unwrap();
        let failure = execute_deployment(
            session_id, Uuid::new_v4().to_string(), failure_rehearsal.clone(), connection_id.clone(), connection_id.clone(),
            failure_target.clone(), failure_sql.into(), format!("{:x}", Sha256::digest(failure_sql.as_bytes())),
            metadata(&["create-table", "create-table", "create-table"]), true, true, None, &state,
        ).await.unwrap();
        assert!(!failure.ok && !failure.cancelled);
        assert_eq!((failure.committed, failure.unknown, failure.failed, failure.not_started), (1, 0, 1, 1));
        assert_eq!(failure.statements.len(), 2);
        assert_eq!(failure.statements[1].db_code, "42P07");
        cleanup_scratch(&state, &failure_rehearsal).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Postgres, &failure_target)).into_sql_str()).execute(&pool).await.unwrap();

        let cancel_sql = "ALTER TABLE blocked_deploy ADD note VARCHAR(40)";
        let cancel_scratch = live_scratch_name("pg_deploy_rehearse_cancel");
        let cancel_rehearsal = active_execution_scratch(&state, session_id, Engine::Postgres, &cancel_scratch).await;
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {}.blocked_deploy(id INT PRIMARY KEY)", pg_ident(&cancel_scratch))).into_sql_str())
            .execute(&pool).await.unwrap();
        let rehearsed = execute_scratch(
            cancel_rehearsal.clone(), cancel_sql.into(), format!("{:x}", Sha256::digest(cancel_sql.as_bytes())),
            metadata(&["alter-table"]), true, true, &state,
        ).await.unwrap();
        assert!(rehearsed.ok);
        let cancel_target = live_scratch_name("pg_deploy_target_cancel");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Postgres, &cancel_target)).into_sql_str()).execute(&pool).await.unwrap();
        let blocked_table = format!("{}.{}", pg_ident(&cancel_target), pg_ident("blocked_deploy"));
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {blocked_table}(id INT PRIMARY KEY)")).into_sql_str())
            .execute(&pool).await.unwrap();
        let mut blocker = pool.acquire().await.unwrap();
        sqlx::query("BEGIN").execute(&mut *blocker).await.unwrap();
        sqlx::query(AssertSqlSafe(format!("SELECT * FROM {blocked_table}")).into_sql_str()).execute(&mut *blocker).await.unwrap();
        let cancel_key = Uuid::new_v4().to_string();
        let task = tokio::spawn({
            let state = state.clone();
            let run_key = cancel_key.clone();
            let rehearsal = cancel_rehearsal.clone();
            let target = cancel_target.clone();
            let connection = connection_id.clone();
            async move { execute_deployment(
                session_id, run_key, rehearsal, connection.clone(), connection,
                target, cancel_sql.into(), format!("{:x}", Sha256::digest(cancel_sql.as_bytes())),
                metadata(&["alter-table"]), true, true, None, &state,
            ).await }
        });
        cancel_once_deployment_alter_is_registered(&state, session_id, &cancel_key).await;
        let cancelled = tokio::time::timeout(std::time::Duration::from_secs(15), task).await
            .expect("deployment cancel did not finish").expect("deployment task").expect("deployment result");
        sqlx::query("ROLLBACK").execute(&mut *blocker).await.unwrap();
        drop(blocker);
        assert!(cancelled.cancelled && !cancelled.ok && cancelled.partial);
        assert_eq!((cancelled.committed, cancelled.unknown, cancelled.failed, cancelled.not_started), (0, 1, 0, 0));
        let selected: String = sqlx::query_scalar("SELECT current_schema()").fetch_one(&pool).await.unwrap();
        assert_ne!(selected, cancel_target);
        cleanup_scratch(&state, &cancel_rehearsal).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Postgres, &cancel_target)).into_sql_str()).execute(&pool).await.unwrap();
        pool.close().await;
    }

    type LiveColumns = Vec<(String, String, bool, bool)>;
    type LiveIndexes = Vec<(String, bool, Vec<(i64, String)>)>;
    type LiveFks = Vec<(String, String, String, String, Vec<(i64, String, String)>)>;

    fn live_table_json(
        name: String,
        columns: LiveColumns,
        indexes: LiveIndexes,
        foreign_keys: LiveFks,
    ) -> serde_json::Value {
        serde_json::json!({
            "name": name,
            "complete": true,
            "source": "catalog",
            "columns": columns.into_iter().map(|(name, column_type, nullable, has_default)| serde_json::json!({
                "name": name, "type": column_type, "nullable": nullable, "hasDefault": has_default,
            })).collect::<Vec<_>>(),
            "indexes": indexes.into_iter().map(|(name, unique, columns)| {
                let mut columns = columns;
                columns.sort_by_key(|(seq, _)| *seq);
                serde_json::json!({
                    "name": name,
                    "unique": unique,
                    "columns": columns.into_iter().map(|(_, name)| name).collect::<Vec<_>>(),
                })
            }).collect::<Vec<_>>(),
            "foreignKeys": foreign_keys.into_iter().map(|(name, ref_table, on_delete, _on_update, parts)| {
                let mut parts = parts;
                parts.sort_by_key(|(ordinal, _, _)| *ordinal);
                serde_json::json!({
                    "name": name,
                    "columns": parts.iter().map(|(_, column, _)| column).collect::<Vec<_>>(),
                    "refTable": ref_table,
                    "refColumns": parts.into_iter().map(|(_, _, ref_column)| ref_column).collect::<Vec<_>>(),
                    "onDelete": on_delete,
                })
            }).collect::<Vec<_>>(),
            "rows": null,
            "bytes": null,
        })
    }

    async fn mysql_live_tables(pool: &sqlx::MySqlPool, schema: &str) -> Vec<serde_json::Value> {
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT table_name FROM information_schema.tables WHERE table_schema = ? ORDER BY table_name",
        ).bind(schema).fetch_all(pool).await.unwrap();
        let mut out = Vec::new();
        for name in names {
            let columns = sqlx::query_as::<_, (String, String, String, Option<String>)>(
                "SELECT column_name, column_type, is_nullable, column_default FROM information_schema.columns \
                 WHERE table_schema = ? AND table_name = ? ORDER BY ordinal_position",
            ).bind(schema).bind(&name).fetch_all(pool).await.unwrap().into_iter()
                .map(|(name, kind, nullable, default)| (name, kind, nullable == "YES", default.is_some_and(|value| value.to_uppercase() != "NULL"))).collect();
            let index_rows = sqlx::query_as::<_, (String, i64, u64, String)>(
                "SELECT index_name, non_unique, seq_in_index, column_name FROM information_schema.statistics \
                 WHERE table_schema = ? AND table_name = ? ORDER BY index_name, seq_in_index",
            ).bind(schema).bind(&name).fetch_all(pool).await.unwrap();
            let mut indexes: std::collections::BTreeMap<String, (bool, Vec<(i64, String)>)> = Default::default();
            for (index, non_unique, seq, column) in index_rows {
                indexes.entry(index).or_insert_with(|| (non_unique == 0, Vec::new())).1.push((i64::try_from(seq).unwrap(), column));
            }
            let fk_rows = sqlx::query_as::<_, (String, String, String, String, String, i64, String, String)>(
                "SELECT k.constraint_name, k.column_name, k.referenced_table_name, k.referenced_column_name, \
                        k.table_name, CAST(k.ordinal_position AS SIGNED), r.delete_rule, r.update_rule \
                 FROM information_schema.key_column_usage k \
                 JOIN information_schema.referential_constraints r \
                   ON r.constraint_schema = k.constraint_schema AND r.constraint_name = k.constraint_name \
                 WHERE k.table_schema = ? AND k.table_name = ? AND k.referenced_table_name IS NOT NULL \
                 ORDER BY k.constraint_name, k.ordinal_position",
            ).bind(schema).bind(&name).fetch_all(pool).await.unwrap();
            type LiveFkMap = std::collections::BTreeMap<(String, String, String, String), Vec<(i64, String, String)>>;
            let mut fks: LiveFkMap = Default::default();
            for (fk, column, ref_table, ref_column, _table, ordinal, on_delete, on_update) in fk_rows {
                fks.entry((fk, ref_table, on_delete, on_update)).or_default().push((ordinal, column, ref_column));
            }
            out.push(live_table_json(
                name,
                columns,
                indexes.into_iter().map(|(name, (unique, columns))| (name, unique, columns)).collect(),
                fks.into_iter().map(|((name, ref_table, on_delete, on_update), parts)| (name, ref_table, on_delete, on_update, parts)).collect(),
            ));
        }
        out
    }

    async fn postgres_live_tables(pool: &sqlx::PgPool, schema: &str) -> Vec<serde_json::Value> {
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') ORDER BY c.relname",
        ).bind(schema).fetch_all(pool).await.unwrap();
        let mut out = Vec::new();
        for name in names {
            let columns = sqlx::query_as::<_, (String, String, String, Option<String>)>(
                "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), \
                        CASE WHEN a.attnotnull THEN 'NO' ELSE 'YES' END, pg_get_expr(d.adbin, d.adrelid) \
                 FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
            ).bind(schema).bind(&name).fetch_all(pool).await.unwrap().into_iter()
                .map(|(name, kind, nullable, default)| (name, kind, nullable == "YES", default.is_some_and(|value| value.to_uppercase() != "NULL"))).collect();
            let index_rows = sqlx::query_as::<_, (String, i32, i64, String)>(
                "SELECT CASE WHEN ix.indisprimary THEN 'PRIMARY' ELSE ci.relname END, \
                        CASE WHEN ix.indisunique THEN 0 ELSE 1 END, u.ord, a.attname \
                 FROM pg_index ix JOIN pg_class ci ON ci.oid = ix.indexrelid \
                 JOIN pg_class t ON t.oid = ix.indrelid JOIN pg_namespace n ON n.oid = t.relnamespace \
                 CROSS JOIN LATERAL unnest(ix.indkey) WITH ORDINALITY AS u(attnum, ord) \
                 JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = u.attnum \
                 WHERE n.nspname = $1 AND t.relname = $2 ORDER BY 1, u.ord",
            ).bind(schema).bind(&name).fetch_all(pool).await.unwrap();
            let mut indexes: std::collections::BTreeMap<String, (bool, Vec<(i64, String)>)> = Default::default();
            for (index, non_unique, seq, column) in index_rows {
                indexes.entry(index).or_insert_with(|| (non_unique == 0, Vec::new())).1.push((seq, column));
            }
            let fk_rows = sqlx::query_as::<_, (String, String, String, String, String, i64, String, String)>(
                "SELECT con.conname, sa.attname, tgt.relname, ta.attname, src.relname, u.ord, \
                        CASE con.confdeltype WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' \
                          WHEN 'd' THEN 'SET DEFAULT' WHEN 'r' THEN 'RESTRICT' ELSE 'NO ACTION' END, \
                        CASE con.confupdtype WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' \
                          WHEN 'd' THEN 'SET DEFAULT' WHEN 'r' THEN 'RESTRICT' ELSE 'NO ACTION' END \
                 FROM pg_constraint con JOIN pg_class src ON src.oid = con.conrelid \
                 JOIN pg_namespace n ON n.oid = src.relnamespace JOIN pg_class tgt ON tgt.oid = con.confrelid \
                 CROSS JOIN LATERAL unnest(con.conkey, con.confkey) WITH ORDINALITY AS u(satt, tatt, ord) \
                 JOIN pg_attribute sa ON sa.attrelid = src.oid AND sa.attnum = u.satt \
                 JOIN pg_attribute ta ON ta.attrelid = tgt.oid AND ta.attnum = u.tatt \
                 WHERE con.contype = 'f' AND n.nspname = $1 AND src.relname = $2 \
                 ORDER BY con.conname, u.ord",
            ).bind(schema).bind(&name).fetch_all(pool).await.unwrap();
            type LiveFkMap = std::collections::BTreeMap<(String, String, String, String), Vec<(i64, String, String)>>;
            let mut fks: LiveFkMap = Default::default();
            for (fk, column, ref_table, ref_column, _table, ordinal, on_delete, on_update) in fk_rows {
                fks.entry((fk, ref_table, on_delete, on_update)).or_default().push((ordinal, column, ref_column));
            }
            out.push(live_table_json(
                name,
                columns,
                indexes.into_iter().map(|(name, (unique, columns))| (name, unique, columns)).collect(),
                fks.into_iter().map(|((name, ref_table, on_delete, on_update), parts)| (name, ref_table, on_delete, on_update, parts)).collect(),
            ));
        }
        out
    }

    async fn assert_live_final_proof(
        engine: Engine,
        run_key: &str,
        scratch: &str,
        sql: &str,
        actual_tables: Vec<serde_json::Value>,
    ) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut child = tokio::process::Command::new("node")
            .arg(root.join("dev/migration_final_proof.mjs"))
            .current_dir(root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn().unwrap();
        let input = serde_json::json!({
            "engine": engine.wire_name(), "runKey": run_key, "scratch": scratch,
            "sql": sql, "actualTables": actual_tables,
        });
        tokio::io::AsyncWriteExt::write_all(child.stdin.as_mut().unwrap(), input.to_string().as_bytes()).await.unwrap();
        drop(child.stdin.take());
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success(), "final proof failed: {}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        let evidence: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(evidence["tables"], 2);
        assert_eq!(evidence["plantedVariantsBlocked"], 4);
        assert_eq!(evidence["phase"], "ready");
    }

    const LIVE_PROOF_SQL: &str = "CREATE TABLE parents(id INT PRIMARY KEY); CREATE TABLE children(id INT PRIMARY KEY, parent_id INT, note VARCHAR(40), CONSTRAINT fk_parent FOREIGN KEY(parent_id) REFERENCES parents(id)); CREATE INDEX idx_note ON children(note)";

    #[tokio::test]
    #[ignore = "requires dbctl tmp mysql@8.4 or mariadb@11.8 and node"]
    async fn dbctl_mysql_final_object_proof() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::mysql::MySqlPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let (state, session_id) = mysql_live_state(pool.clone()).await;
        let scratch = live_scratch_name("final_proof");
        let run_key = active_execution_scratch(&state, session_id, Engine::Mysql, &scratch).await;
        let result = execute_scratch(
            run_key.clone(), LIVE_PROOF_SQL.into(), format!("{:x}", Sha256::digest(LIVE_PROOF_SQL.as_bytes())),
            metadata(&["create-table", "create-table", "create-index"]), true, true, &state,
        ).await.unwrap();
        assert!(result.ok);
        assert_live_final_proof(
            Engine::Mysql, &run_key, &scratch, LIVE_PROOF_SQL, mysql_live_tables(&pool, &scratch).await,
        ).await;
        cleanup_scratch(&state, &run_key).await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp postgres@18 and node"]
    async fn dbctl_postgres_final_object_proof() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let (state, session_id) = postgres_live_state(pool.clone()).await;
        let scratch = live_scratch_name("pg_final_proof");
        let run_key = active_execution_scratch(&state, session_id, Engine::Postgres, &scratch).await;
        let result = execute_scratch(
            run_key.clone(), LIVE_PROOF_SQL.into(), format!("{:x}", Sha256::digest(LIVE_PROOF_SQL.as_bytes())),
            metadata(&["create-table", "create-table", "create-index"]), true, true, &state,
        ).await.unwrap();
        assert!(result.ok);
        assert_live_final_proof(
            Engine::Postgres, &run_key, &scratch, LIVE_PROOF_SQL, postgres_live_tables(&pool, &scratch).await,
        ).await;
        cleanup_scratch(&state, &run_key).await.unwrap();
        pool.close().await;
    }

    async fn assert_live_target_proof(
        engine: Engine,
        rehearsal_run_key: &str,
        run_key: &str,
        scratch: &str,
        sql: &str,
        actual_tables: Vec<serde_json::Value>,
        expect_drift: bool,
    ) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut child = tokio::process::Command::new("node")
            .arg(root.join("dev/migration_target_proof.mjs"))
            .current_dir(root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn().unwrap();
        let input = serde_json::json!({
            "engine": engine.wire_name(), "rehearsalRunKey": rehearsal_run_key,
            "runKey": run_key, "scratch": scratch, "sql": sql,
            "actualTables": actual_tables, "expectDrift": expect_drift,
        });
        tokio::io::AsyncWriteExt::write_all(child.stdin.as_mut().unwrap(), input.to_string().as_bytes()).await.unwrap();
        drop(child.stdin.take());
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success(), "target proof failed: {}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        let evidence: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        if expect_drift {
            assert_eq!(evidence["driftBlocked"], true);
        } else {
            assert_eq!(evidence["tables"], 2);
            assert_eq!(evidence["outOfScopeTables"], serde_json::json!(["unrelated_target"]));
            assert_eq!(evidence["plantedVariantsBlocked"], 4);
            assert_eq!(evidence["phase"], "done");
        }
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp mysql@8.4 or mariadb@11.8 and node"]
    async fn dbctl_mysql_deployed_target_verification() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::mysql::MySqlPoolOptions::new().max_connections(5).connect(&url).await.unwrap();
        let (state, session_id) = mysql_live_state(pool.clone()).await;
        let connection_id = state.session_starts.read().await.get(&session_id).unwrap().connection_id.to_string();
        let scratch = live_scratch_name("target_proof_rehearsal");
        let rehearsal_key = rehearse_for_deployment(
            &state, session_id, Engine::Mysql, &scratch, LIVE_PROOF_SQL,
            &["create-table", "create-table", "create-index"],
        ).await;
        let target = live_scratch_name("target_proof");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Mysql, &target)).into_sql_str()).execute(&pool).await.unwrap();
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {}.unrelated_target(id INT PRIMARY KEY)", mysql_ident(&target))).into_sql_str())
            .execute(&pool).await.unwrap();
        let run_key = Uuid::new_v4().to_string();
        let deployed = execute_deployment(
            session_id, run_key.clone(), rehearsal_key.clone(), connection_id.clone(), connection_id,
            target.clone(), LIVE_PROOF_SQL.into(), format!("{:x}", Sha256::digest(LIVE_PROOF_SQL.as_bytes())),
            metadata(&["create-table", "create-table", "create-index"]), true, true, None, &state,
        ).await.unwrap();
        assert!(deployed.ok);
        assert_live_target_proof(
            Engine::Mysql, &rehearsal_key, &run_key, &scratch, LIVE_PROOF_SQL,
            mysql_live_tables(&pool, &target).await, false,
        ).await;
        sqlx::query(AssertSqlSafe(format!("ALTER TABLE {}.children DROP INDEX idx_note", mysql_ident(&target))).into_sql_str())
            .execute(&pool).await.unwrap();
        assert_live_target_proof(
            Engine::Mysql, &rehearsal_key, &run_key, &scratch, LIVE_PROOF_SQL,
            mysql_live_tables(&pool, &target).await, true,
        ).await;
        cleanup_scratch(&state, &rehearsal_key).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Mysql, &target)).into_sql_str()).execute(&pool).await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp postgres@18 and node"]
    async fn dbctl_postgres_deployed_target_verification() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(5).connect(&url).await.unwrap();
        let (state, session_id) = postgres_live_state(pool.clone()).await;
        let connection_id = state.session_starts.read().await.get(&session_id).unwrap().connection_id.to_string();
        let scratch = live_scratch_name("pg_target_proof_rehearsal");
        let rehearsal_key = rehearse_for_deployment(
            &state, session_id, Engine::Postgres, &scratch, LIVE_PROOF_SQL,
            &["create-table", "create-table", "create-index"],
        ).await;
        let target = live_scratch_name("pg_target_proof");
        sqlx::query(AssertSqlSafe(scratch_create_sql(Engine::Postgres, &target)).into_sql_str()).execute(&pool).await.unwrap();
        sqlx::query(AssertSqlSafe(format!("CREATE TABLE {}.unrelated_target(id INT PRIMARY KEY)", pg_ident(&target))).into_sql_str())
            .execute(&pool).await.unwrap();
        let run_key = Uuid::new_v4().to_string();
        let deployed = execute_deployment(
            session_id, run_key.clone(), rehearsal_key.clone(), connection_id.clone(), connection_id,
            target.clone(), LIVE_PROOF_SQL.into(), format!("{:x}", Sha256::digest(LIVE_PROOF_SQL.as_bytes())),
            metadata(&["create-table", "create-table", "create-index"]), true, true, None, &state,
        ).await.unwrap();
        assert!(deployed.ok);
        assert_live_target_proof(
            Engine::Postgres, &rehearsal_key, &run_key, &scratch, LIVE_PROOF_SQL,
            postgres_live_tables(&pool, &target).await, false,
        ).await;
        sqlx::query(AssertSqlSafe(format!("DROP INDEX {}.idx_note", pg_ident(&target))).into_sql_str())
            .execute(&pool).await.unwrap();
        assert_live_target_proof(
            Engine::Postgres, &rehearsal_key, &run_key, &scratch, LIVE_PROOF_SQL,
            postgres_live_tables(&pool, &target).await, true,
        ).await;
        cleanup_scratch(&state, &rehearsal_key).await.unwrap();
        sqlx::query(AssertSqlSafe(scratch_drop_sql(Engine::Postgres, &target)).into_sql_str()).execute(&pool).await.unwrap();
        pool.close().await;
    }
}
