use std::future::Future;
use std::time::Instant;

use uuid::Uuid;

use crate::apperror::AppError;
use crate::state::AppState;

use super::QueryLabBaselineInput;

pub(super) struct LabAuditMeta {
    pub run_id: String,
    pub session_id: Uuid,
    pub tab_title: &'static str,
    pub database: String,
    pub source: &'static str,
    pub engine: String,
    pub sql: String,
    pub log_label: &'static str,
}

pub(super) fn effective_database(baseline: &QueryLabBaselineInput) -> String {
    baseline
        .scratch
        .as_ref()
        .map(|scratch| scratch.database.clone())
        .unwrap_or_else(|| baseline.database.clone())
}

pub(super) async fn record_lab_audit<T>(
    state: &AppState,
    meta: LabAuditMeta,
    started: Instant,
    started_at: String,
    result: &Result<T, AppError>,
) {
    let session_start = state.session_starts.read().await.get(&meta.session_id).cloned();
    let (ok, error, code) = match result {
        Ok(_) => (true, None, ""),
        Err(error) => (false, Some(error.message.clone()), error.code.as_str()),
    };
    let entry = crate::commands::audit::AuditInsert {
        run_id: meta.run_id,
        stmt_index: Some(1),
        stmt_total: Some(1),
        session_id: meta.session_id.to_string(),
        tab_title: meta.tab_title.into(),
        database: meta.database,
        source: meta.source.into(),
        started_at,
        ended_at: crate::commands::audit::lifecycle_now(),
        duration_ms: started.elapsed().as_millis() as i64,
        connection_name: session_start
            .as_ref()
            .map(|value| value.connection_name.clone())
            .unwrap_or_default(),
        db_user: session_start
            .as_ref()
            .map(|value| value.db_user.clone())
            .unwrap_or_default(),
        engine: meta.engine,
        ok,
        rows_out: 0,
        rows_affected: None,
        error,
        error_code: code.into(),
        db_code: String::new(),
        sqlstate: String::new(),
        sql: meta.sql,
    };
    if let Err(error) = crate::commands::audit::insert(&state.history, &entry).await {
        eprintln!("[audit] query lab {} insert failed: {error:#}", meta.log_label);
    }
}

pub(super) async fn run_tracked_lab_job<T, F, Fut>(
    state: &AppState,
    session_id: Uuid,
    run_key: &str,
    duplicate_err: &'static str,
    audit_meta: LabAuditMeta,
    run: F,
) -> Result<T, AppError>
where
    F: FnOnce(tokio::sync::oneshot::Receiver<()>) -> Fut,
    Fut: Future<Output = Result<T, AppError>>,
{
    let started = Instant::now();
    let started_at = crate::commands::audit::lifecycle_now();
    let key = crate::state::ext_job_key(session_id, run_key);
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    {
        let mut jobs = state.ext_jobs.write().await;
        if jobs.contains_key(&key) {
            return Err(AppError::bad_request(duplicate_err));
        }
        jobs.insert(key.clone(), cancel_tx);
    }
    let result = run(cancel_rx).await;
    state.ext_jobs.write().await.remove(&key);
    record_lab_audit(state, audit_meta, started, started_at, &result).await;
    result
}
