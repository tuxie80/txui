use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::apperror::{AppError, ErrorCode};
use crate::canonical::{
    BinaryEncoding, BoolEncoding, CanonicalKind, CanonicalOptions, DecimalEncoding, IntEncoding,
    NullEncoding, push_len_prefixed, update_len_prefixed as hash_part,
};
use crate::db::types::{Engine, QueryResult};
use crate::state::AppState;

use super::audit::{effective_database, run_tracked_lab_job, LabAuditMeta};
use super::conn::{is_cancel_or_timeout, LabConnection};
use super::{validate_input, QueryLabBaselineInput, QueryLabCleanup, MAX_QUERY_LAB_SQL_BYTES};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryLabRewriteCandidateInput {
    pub id: String,
    pub name: String,
    pub sql: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryLabRewriteInput {
    pub baseline: QueryLabBaselineInput,
    pub candidate: QueryLabRewriteCandidateInput,
    pub row_order_policy: String,
    pub max_rows: u64,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct QueryLabResultColumn {
    pub name: String,
    pub type_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryLabResultEvidence {
    pub columns: Vec<QueryLabResultColumn>,
    pub rows_observed: u64,
    pub bytes_observed: u64,
    pub sha256: Option<String>,
    pub complete: bool,
    pub unverified_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryLabRewriteResponse {
    pub run_key: String,
    pub spec_sha256: String,
    pub candidate_id: String,
    pub backend_id: u64,
    pub correctness: String,
    pub reason: Option<String>,
    pub row_order_policy: String,
    pub max_rows: u64,
    pub max_bytes: u64,
    pub baseline: QueryLabResultEvidence,
    pub candidate: QueryLabResultEvidence,
    pub cleanup: QueryLabCleanup,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryLabBenchmarkInput {
    pub rewrite: QueryLabRewriteInput,
    pub warmup_runs: u64,
    pub repetitions: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryLabBenchmarkPair {
    pub repetition: u64,
    pub order: String,
    pub baseline_ms: u64,
    pub candidate_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryLabTimingSummary {
    pub count: u64,
    pub min_ms: u64,
    pub median_ms: f64,
    pub p95_ms: u64,
    pub max_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryLabBenchmarkResponse {
    pub run_key: String,
    pub spec_sha256: String,
    pub candidate_id: String,
    pub backend_id: u64,
    pub warmup_runs: u64,
    pub repetitions: u64,
    pub pairs: Vec<QueryLabBenchmarkPair>,
    pub baseline_ms: Vec<u64>,
    pub candidate_ms: Vec<u64>,
    pub baseline: QueryLabTimingSummary,
    pub candidate: QueryLabTimingSummary,
    pub baseline_sha256: Option<String>,
    pub candidate_sha256: Option<String>,
    pub cleanup: QueryLabCleanup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BenchmarkSide {
    Baseline,
    Candidate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BenchmarkStep {
    pub(super) measured: bool,
    pub(super) repetition: u64,
    pub(super) side: BenchmarkSide,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct BenchmarkControl {
    pub(super) cancel_after: Option<u64>,
}

const QUERY_LAB_CANONICAL_OPTIONS: CanonicalOptions<'static> = CanonicalOptions {
    null_encoding: NullEncoding::BareTag,
    int_encoding: IntEncoding::DecimalText,
    decimal_encoding: DecimalEncoding::Normalized,
    bool_encoding: BoolEncoding::TaggedByte,
    binary_encoding: BinaryEncoding::PlainHex {
        not_text_err: "Query Lab BYTEA is not hexadecimal text",
        invalid_hex_err: "Query Lab BYTEA is not valid hexadecimal",
    },
    scalar_type_err: "Query Lab scalar value does not match its declared type",
    int_err: "Query Lab integer is not an exact i128",
    decimal_err: "Query Lab decimal is not exact or finite",
    bool_err: "Query Lab boolean does not match its declared type",
    json_number_err:
        "Query Lab JSON number is not an exact integer; lossy floating-point comparison is refused",
};

fn canonical_cell(
    engine: Engine,
    type_name: &str,
    value: &serde_json::Value,
) -> Result<Vec<u8>, String> {
    if value.is_null() {
        return Ok(vec![b'z']);
    }
    let upper = type_name.to_ascii_uppercase();
    let integer = match engine {
        Engine::Mysql => matches!(
            upper.as_str(),
            "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "INTEGER" | "BIGINT" | "YEAR" | "BIT"
        ),
        Engine::Postgres => matches!(upper.as_str(), "INT2" | "INT4" | "INT8" | "OID"),
        _ => false,
    };
    let decimal = matches!(
        upper.as_str(),
        "DECIMAL" | "NUMERIC" | "DEC" | "FIXED" | "MONEY"
    );
    let boolean = matches!(upper.as_str(), "BOOL" | "BOOLEAN");
    let textual = match engine {
        Engine::Mysql => matches!(
            upper.as_str(),
            "CHAR" | "VARCHAR" | "TEXT" | "TINYTEXT" | "MEDIUMTEXT" | "LONGTEXT" | "ENUM" | "SET"
        ),
        Engine::Postgres => matches!(
            upper.as_str(),
            "TEXT" | "VARCHAR" | "CHAR" | "BPCHAR" | "NAME" | "UUID"
        ),
        _ => false,
    };
    let temporal = matches!(
        upper.as_str(),
        "DATE" | "DATETIME" | "TIMESTAMP" | "TIMESTAMPTZ" | "TIME"
    );
    let binary = match engine {
        Engine::Mysql => upper.contains("BINARY") || upper.contains("BLOB"),
        Engine::Postgres => upper == "BYTEA",
        _ => false,
    };
    let kind = if integer {
        CanonicalKind::Integer
    } else if decimal {
        CanonicalKind::Decimal
    } else if boolean {
        CanonicalKind::Boolean
    } else if textual || temporal {
        CanonicalKind::TextOrTemporal
    } else if binary {
        if engine != Engine::Postgres {
            return Err(format!(
                "Query Lab refuses {type_name} equality because the MySQL decoder does not preserve raw-byte versus UTF-8 ambiguity"
            ));
        }
        CanonicalKind::Binary
    } else if matches!(
        upper.as_str(),
        "FLOAT" | "DOUBLE" | "REAL" | "FLOAT4" | "FLOAT8"
    ) {
        return Err(format!(
            "Query Lab refuses lossy floating-point equality for {type_name}"
        ));
    } else if matches!(upper.as_str(), "JSON" | "JSONB") {
        CanonicalKind::Json
    } else {
        return Err(format!(
            "Query Lab has no exact canonical decoder for {type_name}"
        ));
    };
    crate::canonical::canonical_cell(kind, value, &QUERY_LAB_CANONICAL_OPTIONS)
}

fn result_columns(result: &QueryResult) -> Vec<QueryLabResultColumn> {
    result
        .columns
        .iter()
        .map(|column| QueryLabResultColumn {
            name: column.name.clone(),
            type_name: column.type_name.clone(),
        })
        .collect()
}

pub(super) fn rewrite_result_evidence(
    engine: Engine,
    result: &QueryResult,
    row_order_policy: &str,
    max_bytes: u64,
) -> QueryLabResultEvidence {
    let columns = result_columns(result);
    let rows_observed = result.rows.len() as u64;
    let bytes_observed = result
        .rows
        .iter()
        .map(|row| crate::db::types::row_bytes(row) as u64)
        .sum::<u64>();
    let unverified = |reason: String| QueryLabResultEvidence {
        columns: columns.clone(),
        rows_observed,
        bytes_observed,
        sha256: None,
        complete: false,
        unverified_reason: Some(reason),
    };
    if result.truncated || result.rows.len() > 100_000 {
        return unverified(
            "Query Lab result exceeded the declared row/driver budget; no correctness verdict is available".into(),
        );
    }
    if bytes_observed > max_bytes {
        return unverified(format!(
            "Query Lab result exceeded the declared {max_bytes}-byte budget; no correctness verdict is available"
        ));
    }
    let mut encoded_rows = Vec::with_capacity(result.rows.len());
    for row in &result.rows {
        if row.len() != result.columns.len() {
            return unverified(
                "Query Lab row/column metadata mismatch prevents exact hashing".into(),
            );
        }
        let mut encoded = Vec::new();
        for (column, value) in result.columns.iter().zip(row) {
            match canonical_cell(engine, &column.type_name, value) {
                Ok(cell) => push_len_prefixed(&mut encoded, &cell),
                Err(reason) => return unverified(reason),
            }
        }
        encoded_rows.push(encoded);
    }
    if row_order_policy == "multiset" {
        encoded_rows.sort();
    }
    let mut hash = Sha256::new();
    hash_part(&mut hash, b"TxUI Query Lab result v1");
    hash_part(&mut hash, row_order_policy.as_bytes());
    for column in &columns {
        hash_part(&mut hash, column.name.as_bytes());
        hash_part(&mut hash, column.type_name.as_bytes());
    }
    hash.update((encoded_rows.len() as u64).to_be_bytes());
    for row in encoded_rows {
        hash_part(&mut hash, &row);
    }
    QueryLabResultEvidence {
        columns,
        rows_observed,
        bytes_observed,
        sha256: Some(format!("{:x}", hash.finalize())),
        complete: true,
        unverified_reason: None,
    }
}

pub(super) fn rewrite_correctness(
    baseline: &QueryLabResultEvidence,
    candidate: &QueryLabResultEvidence,
) -> (String, Option<String>) {
    if baseline.columns != candidate.columns {
        return (
            "different".into(),
            Some("Ordered column names/types differ; result equality is invalid".into()),
        );
    }
    if !baseline.complete || !candidate.complete {
        let reasons = [
            baseline.unverified_reason.clone(),
            candidate.unverified_reason.clone(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" | ");
        return ("unverified".into(), Some(reasons));
    }
    if baseline.sha256 != candidate.sha256 {
        return (
            "different".into(),
            Some(
                "Complete canonical result hashes differ; a faster rewrite would be invalid_results, never a winner".into(),
            ),
        );
    }
    ("equal".into(), None)
}

fn select_or_with(sql: &str) -> bool {
    let keyword = sql
        .trim_start()
        .chars()
        .take_while(|character| character.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(keyword.as_str(), "select" | "with")
}

pub(super) fn validate_rewrite_candidate(
    engine: Engine,
    candidate: &QueryLabRewriteCandidateInput,
) -> Result<(), AppError> {
    if candidate.id.is_empty()
        || candidate.id.len() > 80
        || candidate.name.is_empty()
        || candidate.name.len() > 160
    {
        return Err(AppError::bad_request(
            "Query Lab rewrite candidate id/name is invalid",
        ));
    }
    if candidate.sql.len() > MAX_QUERY_LAB_SQL_BYTES {
        return Err(AppError::bad_request(
            "Query Lab rewrite SQL exceeds the 2 MiB limit",
        ));
    }
    let statements = crate::sqlguard::split_statements_for(Some(engine), &candidate.sql);
    if statements.len() != 1
        || !select_or_with(&candidate.sql)
        || !crate::sqlguard::is_read_family(&candidate.sql)
        || crate::sqlguard::is_write_for(Some(engine), &candidate.sql)
    {
        return Err(AppError::guard(
            "Query Lab rewrite accepts exactly one read-only statement",
        ));
    }
    Ok(())
}

pub(super) async fn rewrite_inner(
    input: QueryLabRewriteInput,
    state: &AppState,
    cancel: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<QueryLabRewriteResponse, AppError> {
    let validated = validate_input(&input.baseline, state).await?;
    if input.baseline.execution_mode != "measured"
        || input.baseline.index_evidence_mode != "none"
        || !input.baseline.has_rewrite_candidate
        || !input.baseline.evidence.result_equality
        || !select_or_with(&input.baseline.sql)
    {
        return Err(AppError::guard(
            "Query Lab rewrite requires measured mode, result-equality evidence and no index candidate",
        ));
    }
    if !matches!(input.row_order_policy.as_str(), "ordered" | "multiset") {
        return Err(AppError::bad_request(
            "Query Lab row order policy must be ordered or multiset",
        ));
    }
    if !(1..=100_000).contains(&input.max_rows)
        || !(1024..=64 * 1024 * 1024).contains(&input.max_bytes)
    {
        return Err(AppError::bad_request(
            "Query Lab rewrite budgets exceed their declared bounds",
        ));
    }
    validate_rewrite_candidate(validated.engine, &input.candidate)?;
    state
        .guard_statement(&input.baseline.session_id, &input.candidate.sql)
        .await?;
    let database = validated.execution_database.clone();
    let mut conn = LabConnection::acquire(
        input.baseline.session_id,
        state,
        &database,
        validated.timeout_ms,
        "candidate",
        "Query Lab real indexes support MySQL/MariaDB and PostgreSQL only",
    )
    .await?;
    let backend_id = conn.backend_id();
    let result = async {
        let engine = validated.engine;
        let max_bytes = input.max_bytes;
        let baseline_raw = conn
            .capped(&input.baseline.sql, input.max_rows as usize, cancel)
            .await?;
        let policy = input.row_order_policy.clone();
        let baseline = tokio::task::spawn_blocking(move || {
            rewrite_result_evidence(engine, &baseline_raw, &policy, max_bytes)
        })
        .await
        .map_err(|e| AppError::local(format!("Query Lab baseline hashing failed: {e}")))?;

        let candidate_raw = conn
            .capped(&input.candidate.sql, input.max_rows as usize, cancel)
            .await?;
        let policy = input.row_order_policy.clone();
        let candidate = tokio::task::spawn_blocking(move || {
            rewrite_result_evidence(engine, &candidate_raw, &policy, max_bytes)
        })
        .await
        .map_err(|e| AppError::local(format!("Query Lab candidate hashing failed: {e}")))?;

        let (correctness, reason) = rewrite_correctness(&baseline, &candidate);
        Ok((correctness, reason, baseline, candidate))
    }
    .await;
    let mut result = match result {
        Err(error) if is_cancel_or_timeout(&error) => {
            conn.abort_on_cancel_or_timeout(state, input.baseline.session_id)
                .await;
            return Err(error);
        }
        other => other,
    };
    if let Err(error) = conn.restore().await {
        if result.is_ok() {
            result = Err(error);
        }
    }
    if let Err(error) = conn.close().await {
        if result.is_ok() {
            result = Err(error);
        }
    }
    result.map(|(correctness, reason, baseline, candidate)| QueryLabRewriteResponse {
        run_key: input.baseline.run_key.clone(),
        spec_sha256: input.baseline.spec_sha256.clone(),
        candidate_id: input.candidate.id.clone(),
        backend_id,
        correctness,
        reason,
        row_order_policy: input.row_order_policy,
        max_rows: input.max_rows,
        max_bytes: input.max_bytes,
        baseline,
        candidate,
        cleanup: QueryLabCleanup {
            timeout_restored: true,
            connection_closed: true,
            hypopg_reset: None,
        },
    })
}

pub async fn execute_rewrite(
    input: QueryLabRewriteInput,
    state: &AppState,
) -> Result<QueryLabRewriteResponse, AppError> {
    let baseline = &input.baseline;
    let audit = LabAuditMeta {
        run_id: format!("query-lab-rewrite:{}", baseline.run_key),
        session_id: baseline.session_id,
        tab_title: "Query Optimization Lab (rewrite)",
        database: effective_database(baseline),
        source: "query_lab_rewrite",
        engine: baseline.engine.clone(),
        sql: format!(
            "{}\n-- Query Lab rewrite candidate: {}\n{}",
            baseline.sql, input.candidate.id, input.candidate.sql
        ),
        log_label: "rewrite",
    };
    let session_id = baseline.session_id;
    let run_key = baseline.run_key.clone();
    run_tracked_lab_job(
        state,
        session_id,
        &run_key,
        "This Query Lab rewrite run is already active",
        audit,
        move |mut cancel_rx| async move { rewrite_inner(input, state, &mut cancel_rx).await },
    )
    .await
}

pub(super) fn benchmark_steps(
    warmup_runs: u64,
    repetitions: u64,
) -> Result<Vec<BenchmarkStep>, AppError> {
    if warmup_runs > 10 || repetitions == 0 || repetitions > 30 {
        return Err(AppError::bad_request(
            "Query Lab benchmark requires 0–10 warmups and 1–30 repetitions",
        ));
    }
    let mut steps = Vec::with_capacity((warmup_runs as usize + repetitions as usize) * 2);
    for (measured, count) in [(false, warmup_runs), (true, repetitions)] {
        for repetition in 1..=count {
            let baseline_first = repetition % 2 == 1;
            steps.push(BenchmarkStep {
                measured,
                repetition,
                side: if baseline_first {
                    BenchmarkSide::Baseline
                } else {
                    BenchmarkSide::Candidate
                },
            });
            steps.push(BenchmarkStep {
                measured,
                repetition,
                side: if baseline_first {
                    BenchmarkSide::Candidate
                } else {
                    BenchmarkSide::Baseline
                },
            });
        }
    }
    Ok(steps)
}

pub(super) fn timing_summary(values: &[u64]) -> Result<QueryLabTimingSummary, AppError> {
    if values.is_empty() {
        return Err(AppError::local("Query Lab benchmark has no measured timings"));
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let middle = sorted.len() / 2;
    let median_ms = if sorted.len() % 2 == 1 {
        sorted[middle] as f64
    } else {
        (sorted[middle - 1] + sorted[middle]) as f64 / 2.0
    };
    Ok(QueryLabTimingSummary {
        count: sorted.len() as u64,
        min_ms: sorted[0],
        median_ms,
        p95_ms: sorted[(sorted.len() * 95).div_ceil(100).saturating_sub(1)],
        max_ms: sorted[sorted.len() - 1],
    })
}

pub(super) async fn benchmark_inner(
    input: QueryLabBenchmarkInput,
    state: &AppState,
    cancel: &mut tokio::sync::oneshot::Receiver<()>,
    control: BenchmarkControl,
) -> Result<QueryLabBenchmarkResponse, AppError> {
    let steps = benchmark_steps(input.warmup_runs, input.repetitions)?;
    let correctness = rewrite_inner(input.rewrite.clone(), state, cancel).await?;
    if correctness.correctness != "equal" {
        return Err(AppError::guard(
            "Query Lab benchmark requires equal rewrite results; invalid_results cannot be timed as a winner",
        ));
    }
    let validated = validate_input(&input.rewrite.baseline, state).await?;
    let database = validated.execution_database.clone();
    let mut conn = LabConnection::acquire(
        input.rewrite.baseline.session_id,
        state,
        &database,
        validated.timeout_ms,
        "candidate",
        "Query Lab real indexes support MySQL/MariaDB and PostgreSQL only",
    )
    .await?;
    let backend_id = conn.backend_id();
    let result = async {
        let mut pairs = Vec::with_capacity(input.repetitions as usize);
        let mut baseline_ms = Vec::with_capacity(input.repetitions as usize);
        let mut candidate_ms = Vec::with_capacity(input.repetitions as usize);
        let mut current_pair: Option<QueryLabBenchmarkPair> = None;
        let mut completed = 0_u64;
        for step in steps {
            if cancel.try_recv().is_ok() {
                return Err(AppError::new(
                    ErrorCode::Cancelled,
                    "Query Lab benchmark was cancelled between runs",
                ));
            }
            let sql = match step.side {
                BenchmarkSide::Baseline => &input.rewrite.baseline.sql,
                BenchmarkSide::Candidate => &input.rewrite.candidate.sql,
            };
            let elapsed = conn.timed(sql, validated.timeout_ms, cancel).await?;
            completed += 1;
            if step.measured {
                if current_pair
                    .as_ref()
                    .is_none_or(|pair| pair.repetition != step.repetition)
                {
                    if let Some(pair) = current_pair.take() {
                        pairs.push(pair);
                    }
                    current_pair = Some(QueryLabBenchmarkPair {
                        repetition: step.repetition,
                        order: if step.side == BenchmarkSide::Baseline {
                            "baseline_first".into()
                        } else {
                            "candidate_first".into()
                        },
                        baseline_ms: 0,
                        candidate_ms: 0,
                    });
                }
                let pair = current_pair.as_mut().expect("pair was just initialized");
                match step.side {
                    BenchmarkSide::Baseline => {
                        pair.baseline_ms = elapsed;
                        baseline_ms.push(elapsed);
                    }
                    BenchmarkSide::Candidate => {
                        pair.candidate_ms = elapsed;
                        candidate_ms.push(elapsed);
                    }
                }
            }
            if control.cancel_after == Some(completed) {
                return Err(AppError::new(
                    ErrorCode::Cancelled,
                    "Query Lab benchmark was cancelled between runs",
                ));
            }
        }
        if let Some(pair) = current_pair {
            pairs.push(pair);
        }
        let baseline = timing_summary(&baseline_ms)?;
        let candidate = timing_summary(&candidate_ms)?;
        Ok((pairs, baseline_ms, candidate_ms, baseline, candidate))
    }
    .await;
    let mut result = match result {
        Err(error) if is_cancel_or_timeout(&error) => {
            conn.abort_on_cancel_or_timeout(state, input.rewrite.baseline.session_id)
                .await;
            return Err(error);
        }
        other => other,
    };
    if let Err(error) = conn.restore().await {
        if result.is_ok() {
            result = Err(error);
        }
    }
    if let Err(error) = conn.close().await {
        if result.is_ok() {
            result = Err(error);
        }
    }
    result.map(
        |(pairs, baseline_ms, candidate_ms, baseline, candidate)| QueryLabBenchmarkResponse {
            run_key: input.rewrite.baseline.run_key.clone(),
            spec_sha256: input.rewrite.baseline.spec_sha256.clone(),
            candidate_id: input.rewrite.candidate.id.clone(),
            backend_id,
            warmup_runs: input.warmup_runs,
            repetitions: input.repetitions,
            pairs,
            baseline_ms,
            candidate_ms,
            baseline,
            candidate,
            baseline_sha256: correctness.baseline.sha256,
            candidate_sha256: correctness.candidate.sha256,
            cleanup: QueryLabCleanup {
                timeout_restored: true,
                connection_closed: true,
                hypopg_reset: None,
            },
        },
    )
}

pub async fn execute_benchmark(
    input: QueryLabBenchmarkInput,
    state: &AppState,
) -> Result<QueryLabBenchmarkResponse, AppError> {
    let rewrite = &input.rewrite;
    let baseline = &rewrite.baseline;
    let audit = LabAuditMeta {
        run_id: format!("query-lab-benchmark:{}", baseline.run_key),
        session_id: baseline.session_id,
        tab_title: "Query Optimization Lab (benchmark)",
        database: effective_database(baseline),
        source: "query_lab_benchmark",
        engine: baseline.engine.clone(),
        sql: format!(
            "{}\n-- Query Lab benchmark candidate: {}\n{}",
            baseline.sql, rewrite.candidate.id, rewrite.candidate.sql
        ),
        log_label: "benchmark",
    };
    let session_id = baseline.session_id;
    let run_key = baseline.run_key.clone();
    run_tracked_lab_job(
        state,
        session_id,
        &run_key,
        "This Query Lab benchmark is already active",
        audit,
        move |mut cancel_rx| async move {
            benchmark_inner(input, state, &mut cancel_rx, BenchmarkControl::default()).await
        },
    )
    .await
}
