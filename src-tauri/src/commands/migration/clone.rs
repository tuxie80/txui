/// Schema-clone SQL builders and scratch cloning orchestration for migration
/// rehearsal.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::apperror::AppError;
use crate::db::types::Engine;
use crate::state::AppState;

use super::runner::admin_for;
use super::{scratch_guard, scratch_record, scratch_status};

#[derive(Debug, Clone, Deserialize)]
pub struct MigrationCloneTable {
    pub name:           String,
    pub serial_columns: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MigrationCloneForeignKey {
    pub name:        String,
    pub table:       String,
    pub columns:     Vec<String>,
    pub ref_table:   String,
    pub ref_columns: Vec<String>,
    pub on_delete:   String,
    pub on_update:   String,
    pub validated:   Option<bool>,
    pub match_type:  Option<String>,
    pub deferrable:  Option<bool>,
    pub deferred:    Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct MigrationCloneResult {
    pub run_key:             String,
    pub tables_cloned:       u64,
    pub statements_executed: u64,
    pub total_statements:    u64,
    pub serial_sequences:    u64,
    pub foreign_keys_added:  u64,
}

pub(super) fn mysql_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

pub(super) fn pg_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn pg_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn parse_pg_action_columns(inner: &str) -> Result<Vec<String>, AppError> {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return Err(AppError::bad_request(
            "referential action column list cannot be empty",
        ));
    }
    let bytes = trimmed.as_bytes();
    let mut cols = Vec::new();
    let mut i = 0usize;
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(AppError::bad_request(
                "invalid referential action column list",
            ));
        }
        let col = if bytes[i] == b'"' {
            i += 1;
            let mut out = String::new();
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        out.push('"');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                let ch = trimmed[i..].chars().next().expect("valid utf-8 boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
            if !closed || out.is_empty() || out.contains('\0') {
                return Err(AppError::bad_request(
                    "invalid quoted column in referential action",
                ));
            }
            out
        } else {
            let start = i;
            let first = trimmed[i..].chars().next().expect("non-empty");
            if !(first.is_ascii_alphabetic() || first == '_') {
                return Err(AppError::bad_request(
                    "invalid identifier in referential action",
                ));
            }
            i += first.len_utf8();
            while i < bytes.len() {
                let ch = trimmed[i..].chars().next().expect("valid utf-8 boundary");
                if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
                    i += ch.len_utf8();
                } else {
                    break;
                }
            }
            trimmed[start..i].to_string()
        };
        cols.push(col);
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b',' {
            i += 1;
        } else {
            return Err(AppError::bad_request(
                "unexpected token in referential action column list",
            ));
        }
    }
    Ok(cols)
}

fn normalize_referential_action(engine: Engine, raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    let collapsed = trimmed
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let upper = collapsed.to_ascii_uppercase();
    match upper.as_str() {
        "NO ACTION" | "RESTRICT" | "CASCADE" | "SET NULL" | "SET DEFAULT" => return Ok(upper),
        _ => {}
    }
    if engine == Engine::Postgres {
        let bytes = trimmed.as_bytes();
        let mut i = 0usize;
        let take_kw = |pos: &mut usize, kw: &str| -> bool {
            let b = kw.as_bytes();
            if *pos + b.len() > bytes.len() {
                return false;
            }
            if !bytes[*pos..*pos + b.len()].eq_ignore_ascii_case(b) {
                return false;
            }
            if *pos + b.len() < bytes.len()
                && (bytes[*pos + b.len()].is_ascii_alphanumeric()
                    || bytes[*pos + b.len()] == b'_')
            {
                return false;
            }
            *pos += b.len();
            true
        };
        if take_kw(&mut i, "SET") {
            let ws_start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i > ws_start {
                let kind = if take_kw(&mut i, "NULL") {
                    Some("SET NULL")
                } else if take_kw(&mut i, "DEFAULT") {
                    Some("SET DEFAULT")
                } else {
                    None
                };
                if let Some(prefix) = kind {
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if bytes.get(i) == Some(&b'(')
                        && trimmed.ends_with(')')
                        && i < trimmed.len() - 1
                    {
                        let inner = &trimmed[i + 1..trimmed.len() - 1];
                        let cols = parse_pg_action_columns(inner)?;
                        let quoted = cols
                            .iter()
                            .map(|c| pg_ident(c))
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Ok(format!("{prefix} ({quoted})"));
                    }
                }
            }
        }
    }
    Err(AppError::bad_request(format!(
        "unsupported foreign key referential action: {trimmed}"
    )))
}

pub(super) fn clone_statements(
    engine: Engine,
    source_schema: &str,
    scratch_schema: &str,
    tables: &[MigrationCloneTable],
    foreign_keys: &[MigrationCloneForeignKey],
) -> Result<Vec<String>, AppError> {
    let q = match engine {
        Engine::Mysql => mysql_ident,
        Engine::Postgres => pg_ident,
        _ => unreachable!("clone engine was validated"),
    };
    let qualified = |schema: &str, table: &str| format!("{}.{}", q(schema), q(table));
    let mut tables = tables.to_vec();
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    let mut statements = Vec::new();
    for table in &tables {
        statements.push(match engine {
            Engine::Mysql => format!(
                "CREATE TABLE {} LIKE {}",
                qualified(scratch_schema, &table.name),
                qualified(source_schema, &table.name),
            ),
            Engine::Postgres => format!(
                "CREATE TABLE {} (LIKE {} INCLUDING ALL)",
                qualified(scratch_schema, &table.name),
                qualified(source_schema, &table.name),
            ),
            _ => unreachable!(),
        });
        for column in &table.serial_columns {
            let sequence = format!(
                "txui_seq_{}",
                &format!(
                    "{:x}",
                    Sha256::digest(format!("{scratch_schema}/{}/{column}", table.name).as_bytes())
                )[..16]
            );
            statements.push(format!(
                "CREATE SEQUENCE {}",
                qualified(scratch_schema, &sequence)
            ));
            statements.push(format!(
                "ALTER TABLE {} ALTER COLUMN {} DROP DEFAULT",
                qualified(scratch_schema, &table.name),
                q(column),
            ));
            statements.push(format!(
                "ALTER TABLE {} ALTER COLUMN {} SET DEFAULT nextval({}::regclass)",
                qualified(scratch_schema, &table.name),
                q(column),
                pg_literal(&format!("{}.{}", q(scratch_schema), q(&sequence))),
            ));
        }
    }
    let mut foreign_keys = foreign_keys.to_vec();
    foreign_keys.sort_by(|a, b| a.table.cmp(&b.table).then(a.name.cmp(&b.name)));
    for fk in foreign_keys {
        let on_delete = normalize_referential_action(engine, &fk.on_delete)?;
        let on_update = normalize_referential_action(engine, &fk.on_update)?;
        let mut sql = format!(
            "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
            qualified(scratch_schema, &fk.table),
            q(&fk.name),
            fk.columns
                .iter()
                .map(|column| q(column))
                .collect::<Vec<_>>()
                .join(", "),
            qualified(scratch_schema, &fk.ref_table),
            fk.ref_columns
                .iter()
                .map(|column| q(column))
                .collect::<Vec<_>>()
                .join(", "),
        );
        if engine == Engine::Postgres {
            match fk.match_type.as_deref() {
                Some("full") => sql.push_str(" MATCH FULL"),
                Some("partial") => sql.push_str(" MATCH PARTIAL"),
                _ => {}
            }
        }
        sql.push_str(&format!(" ON DELETE {on_delete} ON UPDATE {on_update}"));
        if engine == Engine::Postgres {
            if fk.validated == Some(false) {
                sql.push_str(" NOT VALID");
            }
            if fk.deferrable == Some(true) {
                sql.push_str(" DEFERRABLE");
                if fk.deferred == Some(true) {
                    sql.push_str(" INITIALLY DEFERRED");
                }
            }
        }
        statements.push(sql);
    }
    Ok(statements)
}

pub(super) async fn clone_scratch(
    run_key: String,
    source_session_id: Uuid,
    source_schema: String,
    affected: Vec<String>,
    tables: Vec<MigrationCloneTable>,
    foreign_keys: Vec<MigrationCloneForeignKey>,
    state: &AppState,
) -> Result<MigrationCloneResult, AppError> {
    let record = scratch_record(state, &run_key).await?;
    let session_id = Uuid::parse_str(&record.session_id)
        .map_err(|_| AppError::local("scratch record has an invalid session id"))?;
    let job_key = crate::state::ext_job_key(session_id, &run_key);
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
    {
        let mut jobs = state.ext_jobs.write().await;
        if jobs.contains_key(&job_key) {
            return Err(AppError::bad_request(
                "scratch work is already running; cancel it before starting another operation",
            ));
        }
        jobs.insert(job_key.clone(), cancel_tx);
    }
    let result = clone_scratch_inner(
        run_key,
        source_session_id,
        source_schema,
        affected,
        tables,
        foreign_keys,
        &mut cancel_rx,
        state,
    )
    .await;
    state.ext_jobs.write().await.remove(&job_key);
    result
}

#[allow(clippy::too_many_arguments)]
async fn clone_scratch_inner(
    run_key: String,
    source_session_id: Uuid,
    source_schema: String,
    affected: Vec<String>,
    tables: Vec<MigrationCloneTable>,
    foreign_keys: Vec<MigrationCloneForeignKey>,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    state: &AppState,
) -> Result<MigrationCloneResult, AppError> {
    let record = scratch_record(state, &run_key).await?;
    if record.status != "active" {
        return Err(AppError::bad_request(
            "clone requires an active scratch rehearsal",
        ));
    }
    let session_id = Uuid::parse_str(&record.session_id)
        .map_err(|_| AppError::local("scratch record has an invalid session id"))?;
    let guard = state
        .session_meta
        .read()
        .await
        .get(&session_id)
        .cloned()
        .ok_or_else(|| {
            AppError::new(
                crate::apperror::ErrorCode::NotFound,
                "rehearsal session is not open",
            )
        })?;
    scratch_guard(&guard)?;
    let source_connection = state
        .session_starts
        .read()
        .await
        .get(&source_session_id)
        .map(|start| start.connection_id.to_string())
        .unwrap_or_default();
    if source_connection != record.connection_id {
        return Err(AppError::bad_request(
            "the initial native clone requires source and rehearsal sessions on the same connection",
        ));
    }
    if source_schema.trim().is_empty() || affected.is_empty() {
        return Err(AppError::bad_request(
            "choose a source schema and at least one affected table",
        ));
    }
    let mut names: std::collections::BTreeSet<String> = affected.iter().cloned().collect();
    loop {
        let before = names.len();
        for fk in &foreign_keys {
            if names.contains(&fk.table) || names.contains(&fk.ref_table) {
                names.insert(fk.table.clone());
                names.insert(fk.ref_table.clone());
            }
        }
        if names.len() == before {
            break;
        }
    }
    let tables: Vec<_> = tables
        .into_iter()
        .filter(|table| names.contains(&table.name))
        .collect();
    if tables.is_empty() {
        return Err(AppError::bad_request(
            "none of the affected tables exists in the source catalog",
        ));
    }
    let foreign_keys: Vec<_> = foreign_keys
        .into_iter()
        .filter(|fk| names.contains(&fk.table) && names.contains(&fk.ref_table))
        .collect();
    let serial_sequences = tables
        .iter()
        .map(|table| table.serial_columns.len() as u64)
        .sum();
    let foreign_keys_added = foreign_keys.len() as u64;
    let statements = clone_statements(
        guard.engine,
        &source_schema,
        &record.name,
        &tables,
        &foreign_keys,
    )?;
    let total_statements = statements.len() as u64;
    let tables_cloned = tables.len() as u64;

    let (_, mut admin) = admin_for(state, session_id).await?;
    if guard.engine == Engine::Postgres {
        let search_path = format!("SET search_path TO {}", pg_ident(&source_schema));
        if let Err(error) = admin.execute(&search_path).await {
            admin.close().await;
            return Err(AppError::local(format!(
                "cannot select clone source schema: {error}"
            )));
        }
    }
    let mut executed = 0;
    for statement in statements {
        state.guard_statement(&session_id, &statement).await?;
        let result = tokio::select! {
            result = admin.execute(&statement) => Some(result),
            _ = &mut *cancel_rx => None,
        };
        match result {
            Some(Ok(())) => executed += 1,
            Some(Err(error)) => {
                admin.close().await;
                let message = format!(
                    "clone stopped at statement {}/{}: {error}; SQL: {statement}; earlier cloned objects remain in {}",
                    executed + 1,
                    total_statements,
                    record.name
                );
                scratch_status(state, &run_key, "active", Some(&message)).await?;
                return Err(AppError::local(message));
            }
            None => {
                admin.close().await;
                let message = format!(
                    "clone cancelled after {}/{} statements; earlier cloned objects remain in {}",
                    executed, total_statements, record.name
                );
                scratch_status(state, &run_key, "active", Some(&message)).await?;
                return Err(AppError::new(
                    crate::apperror::ErrorCode::Cancelled,
                    message,
                ));
            }
        }
    }
    admin.close().await;
    scratch_status(state, &run_key, "active", None).await?;
    Ok(MigrationCloneResult {
        run_key,
        tables_cloned,
        statements_executed: executed,
        total_statements,
        serial_sequences,
        foreign_keys_added,
    })
}
