//! Safe Environment Refresh specifications, masking, preflight and snapshot execution.
//! JSON validation lives in the pure frontend `refreshSpec.ts` contract; target writes
//! exist only in the dedicated guarded `execute` submodule.

use std::path::{Path, PathBuf};
use uuid::Uuid;

const MAX_REFRESH_SPEC_BYTES: usize = 2 * 1024 * 1024;

#[tauri::command]
pub async fn refresh_spec_load(path: PathBuf) -> Result<String, crate::apperror::AppError> {
    let metadata = tokio::fs::metadata(&path).await.map_err(|error| {
        crate::apperror::AppError::local(format!("could not open refresh spec {}: {error}", path.display()))
    })?;
    if metadata.len() > MAX_REFRESH_SPEC_BYTES as u64 {
        return Err(crate::apperror::AppError::bad_request("refresh spec exceeds the 2 MiB limit"));
    }
    tokio::fs::read_to_string(&path).await.map_err(|error| {
        crate::apperror::AppError::local(format!("refresh spec is not valid UTF-8: {error}"))
    })
}

#[tauri::command]
pub async fn refresh_spec_save(path: PathBuf, contents: String) -> Result<u64, crate::apperror::AppError> {
    if contents.len() > MAX_REFRESH_SPEC_BYTES {
        return Err(crate::apperror::AppError::bad_request("refresh spec exceeds the 2 MiB limit"));
    }
    let dir = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let base = path.file_name().and_then(|name| name.to_str()).unwrap_or("refresh.json");
    let tmp = dir.join(format!(".{base}.txui-tmp-{}", Uuid::new_v4().simple()));
    let result: Result<(), std::io::Error> = async {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::File::create(&tmp).await?;
        file.write_all(contents.as_bytes()).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&tmp, &path).await?;
        Ok(())
    }.await;
    if let Err(error) = result {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(crate::apperror::AppError::local(format!("could not save refresh spec {}: {error}", path.display())));
    }
    Ok(contents.len() as u64)
}

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, SqlSafeStr};
use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;
use std::time::Instant;

#[derive(Debug, Deserialize, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct RefreshPreflightTable {
    pub source_schema: String,
    pub target_schema: String,
    pub table: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub struct RefreshPreflightInput {
    pub source_session_id: Uuid,
    pub target_session_id: Uuid,
    pub source_connection_id: Uuid,
    pub target_connection_id: Uuid,
    pub spec_sha256: String,
    pub production_confirmation: Option<String>,
    pub tables: Vec<RefreshPreflightTable>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct RefreshPreflightResponse {
    pub ok: bool,
    pub preflight_sha256: String,
    pub tables: Vec<RefreshEmptyTable>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct RefreshEmptyTable {
    pub source_schema: String,
    pub target_schema: String,
    pub table: String,
    pub empty: bool,
}

#[tauri::command]
pub async fn refresh_preflight(
    input: RefreshPreflightInput,
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<RefreshPreflightResponse, crate::apperror::AppError> {
    preflight_inner(input, &state).await
}

async fn preflight_inner(
    input: RefreshPreflightInput,
    state: &crate::state::AppState,
) -> Result<RefreshPreflightResponse, crate::apperror::AppError> {
    if input.source_session_id == input.target_session_id {
        return Err(bad_request("source and target must be different sessions"));
    }
    if input.spec_sha256.len() != 64 || !input.spec_sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(bad_request("refresh spec hash must be 64 hexadecimal characters"));
    }
    if input.tables.is_empty() {
        return Err(bad_request("at least one selected table is required"));
    }
    for table in &input.tables {
        for name in [&table.source_schema, &table.target_schema, &table.table] {
            if name.is_empty() || name.len() > 64 || name.contains('\0') {
                return Err(bad_request("refresh table/schema identifiers are empty or invalid"));
            }
        }
    }
    let guards = state.session_meta.read().await;
    let source_guard = guards.get(&input.source_session_id)
        .ok_or_else(|| bad_request("source session is not open"))?;
    let target_guard = guards.get(&input.target_session_id)
        .ok_or_else(|| bad_request("target session is not open"))?;
    if source_guard.engine != crate::db::types::Engine::Mysql || target_guard.engine != crate::db::types::Engine::Mysql {
        return Err(bad_request("refresh currently supports same-engine MySQL/MariaDB sessions only"));
    }
    if !source_guard.read_only {
        return Err(crate::apperror::AppError::guard("source session must be read-only for Refresh"));
    }
    if target_guard.read_only {
        return Err(crate::apperror::AppError::guard("target connection is read-only — environment refresh is blocked"));
    }
    if !target_guard.autocommit {
        return Err(crate::apperror::AppError::guard("target must use autocommit for Refresh"));
    }
    if target_guard.environment.as_deref() == Some("prod")
        && input.production_confirmation.as_deref() != Some("I understand — production")
    {
        return Err(crate::apperror::AppError::guard("production target requires the exact typed confirmation: I understand — production"));
    }
    let starts = state.session_starts.read().await;
    let source_start = starts.get(&input.source_session_id)
        .ok_or_else(|| bad_request("source session identity is unavailable"))?;
    let target_start = starts.get(&input.target_session_id)
        .ok_or_else(|| bad_request("target session identity is unavailable"))?;
    if source_start.connection_id != input.source_connection_id || target_start.connection_id != input.target_connection_id {
        return Err(crate::apperror::AppError::guard("source/target connection IDs do not match the open sessions"));
    }
    drop(starts);
    drop(guards);
    if state.has_open_transaction(&input.target_session_id).await {
        return Err(crate::apperror::AppError::guard("target has an open transaction — commit or roll back before Refresh"));
    }
    state.check_prod_bulk(&input.target_session_id, "environment refresh").await?;
    let session = crate::db::connection::get_session_pub(input.target_session_id, &state.sessions).await?;
    let pool = match session.as_ref() {
        crate::db::types::LiveSession::Mysql(pool) => pool,
        _ => return Err(bad_request("refresh currently supports MySQL/MariaDB only")),
    };
    let mut empty_tables = Vec::with_capacity(input.tables.len());
    for table in &input.tables {
        let exists: Option<String> = sqlx::query_scalar(
            "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
        ).bind(&table.target_schema).bind(&table.table).fetch_optional(pool).await?;
        if exists.is_none() {
            return Err(bad_request(format!("target table {}.{} does not exist", table.target_schema, table.table)));
        }
        let quoted_schema = format!("`{}`", table.target_schema.replace('`', "``"));
        let quoted_table = format!("`{}`", table.table.replace('`', "``"));
        let nonempty = sqlx::query(AssertSqlSafe(format!("SELECT 1 FROM {quoted_schema}.{quoted_table} LIMIT 1")).into_sql_str())
            .fetch_optional(pool).await?;
        if nonempty.is_some() {
            return Err(crate::apperror::AppError::guard(format!("target table {}.{} is not empty", table.target_schema, table.table)));
        }
        empty_tables.push(RefreshEmptyTable {
            source_schema: table.source_schema.clone(), target_schema: table.target_schema.clone(),
            table: table.table.clone(), empty: true,
        });
    }
    let preflight_sha256 = format!("{:x}", Sha256::digest(serde_json::json!({
        "spec_sha256": input.spec_sha256,
        "source_session_id": input.source_session_id,
        "target_session_id": input.target_session_id,
        "source_connection_id": input.source_connection_id,
        "target_connection_id": input.target_connection_id,
        "tables": input.tables,
    }).to_string().as_bytes()));
    Ok(RefreshPreflightResponse { ok: true, preflight_sha256, tables: empty_tables })
}

const MAX_MASK_BATCH_ROWS: usize = 10_000;
const MAX_MASK_TEXT_BYTES: usize = 1024 * 1024;
const MAX_UNIQUE_KEYS: usize = 10_000_000;

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub struct RefreshMaskRuleInput {
    pub table: String,
    pub column: String,
    pub rule: String,
    pub generator: Option<String>,
    pub value: Option<Value>,
    pub relation: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub struct RefreshMaskColumnInput {
    pub name: String,
    pub data_type: String,
    pub collation: Option<String>,
    pub char_max_len: Option<u64>,
    pub generation_expression: Option<String>,
    pub extra: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub struct RefreshMaskIndexInput {
    pub name: String,
    pub unique: bool,
    pub columns: Vec<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub struct RefreshMaskTableInput {
    pub name: String,
    pub columns: Vec<RefreshMaskColumnInput>,
    pub indexes: Vec<RefreshMaskIndexInput>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub struct RefreshMaskRelationInput {
    pub relation: String,
    pub table: String,
    pub column: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub struct RefreshMaskRowInput {
    pub table: String,
    pub values: Map<String, Value>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub struct RefreshCommittedScopeInput {
    pub committed_rows: u64,
    pub in_flight_rows: u64,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub struct RefreshMaskBatchInput {
    pub seed: String,
    pub rules: Vec<RefreshMaskRuleInput>,
    pub tables: Vec<RefreshMaskTableInput>,
    pub relations: Vec<RefreshMaskRelationInput>,
    pub rows: Vec<RefreshMaskRowInput>,
    pub allow_fk_breaking: bool,
    pub acknowledge_unmasked_sensitive: bool,
    pub committed_scope: RefreshCommittedScopeInput,
    pub max_unique_keys: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct RefreshMaskBatchResponse {
    pub rows: Vec<RefreshMaskRowInput>,
    pub accepted_rows: u64,
    pub masked_cells: u64,
    pub unique_keys: usize,
    pub elapsed_ms: u64,
}

impl Serialize for RefreshMaskRowInput {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("RefreshMaskRowInput", 2)?;
        state.serialize_field("table", &self.table)?;
        state.serialize_field("values", &self.values)?;
        state.end()
    }
}

fn bad_request(message: impl Into<String>) -> crate::apperror::AppError {
    crate::apperror::AppError::bad_request(message)
}

fn constraint(message: impl Into<String>) -> crate::apperror::AppError {
    crate::apperror::AppError::new(crate::apperror::ErrorCode::Constraint, message)
}

fn generated(column: &RefreshMaskColumnInput) -> bool {
    column.generation_expression.is_some() || column.extra.to_lowercase().contains("generated")
}

fn canonical(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(v) => format!("boolean:{v}"),
        Value::Number(v) => format!("number:{v}"),
        Value::String(v) => format!("string:{}:{v}", v.len()),
        _ => "unsupported".into(),
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(v) => v.clone(),
        Value::Bool(v) => v.to_string(),
        Value::Number(v) => v.to_string(),
        Value::Null => String::new(),
        _ => String::new(),
    }
}

fn generator_params() -> crate::commands::datagen::GenParams {
    serde_json::from_value(serde_json::json!({
        "min": 1.0, "max": 1000.0, "dateFrom": "2024-01-01", "dateTo": "2026-07-01",
        "list": "", "nullPct": 0.0,
    })).expect("static generator parameters")
}

fn generator_alias(name: &str) -> &str {
    match name {
        "person.full_name" => "fullName",
        "person.first_name" => "firstName",
        "person.last_name" => "lastName",
        "internet.email" => "email",
        "internet.username" => "username",
        "company.name" => "company",
        "address.city" => "city",
        "address.country" => "country",
        "phone.number" => "phone",
        "uuid.v4" => "uuid",
        other => other,
    }
}

fn mask_value(
    seed: &str,
    scope: &str,
    rule: &RefreshMaskRuleInput,
    column: &RefreshMaskColumnInput,
    value: &Value,
) -> Result<Value, crate::apperror::AppError> {
    if value.is_null() || rule.rule == "preserve" {
        return Ok(value.clone());
    }
    if rule.rule == "constant" {
        return Ok(rule.value.clone().unwrap_or(Value::Null));
    }
    let input = canonical(value);
    if rule.rule == "hash" {
        let digest = Sha256::digest(format!("{seed}\0{scope}\0{input}").as_bytes());
        return Ok(Value::String(format!("{digest:x}")));
    }
    if matches!(rule.generator.as_deref(), Some("format" | "format_preserving" | "format-preserving")) {
        let text = value_text(value);
        let mut out = String::new();
        for (index, character) in text.chars().enumerate() {
            let digest = Sha256::digest(format!("{seed}\0{scope}\0format\0{index}\0{input}").as_bytes());
            let number = u32::from_be_bytes(digest[..4].try_into().unwrap());
            let mapped = if character.is_alphabetic() {
                let alphabet = if character.is_uppercase() { b"ABCDEFGHIJKLMNOPQRSTUVWXYZ" } else { b"abcdefghijklmnopqrstuvwxyz" };
                alphabet[number as usize % 26] as char
            } else if character.is_numeric() {
                char::from(b'0' + (number % 10) as u8)
            } else {
                character
            };
            out.push(mapped);
        }
        return Ok(Value::String(out));
    }
    let generator = generator_alias(rule.generator.as_deref().unwrap_or(""));
    let seed_digest = Sha256::digest(format!("{seed}\0{scope}\0{input}").as_bytes());
    let rng_seed = u32::from_be_bytes(seed_digest[..4].try_into().unwrap());
    let row_index = u32::from_be_bytes(seed_digest[4..8].try_into().unwrap()) as u64;
    let spec = crate::commands::datagen::ColumnSpec {
        name: column.name.clone(),
        type_name: column.data_type.clone(),
        generator: generator.into(),
        params: generator_params(),
        unique: false,
    };
    let output = crate::commands::datagen::generate_value_at(spec, rng_seed, row_index);
    if output.is_null() {
        return Err(bad_request("unknown or unsupported seeded generator"));
    }
    Ok(output)
}

fn fold_latin(character: char) -> Option<char> {
    let folded = match character {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' | 'Ā' | 'Ă' | 'Ą' => 'A',
        'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'É' | 'È' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => 'E',
        'í' | 'ì' | 'î' | 'ï' | 'ī' | 'ĩ' | 'į' => 'i',
        'Í' | 'Ì' | 'Î' | 'Ï' | 'Ī' | 'Ĩ' | 'Į' => 'I',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ō' | 'ŏ' | 'ő' => 'o',
        'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ō' | 'Ŏ' | 'Ő' => 'O',
        'ú' | 'ù' | 'û' | 'ü' | 'ū' | 'ũ' | 'ů' | 'ű' | 'ų' => 'u',
        'Ú' | 'Ù' | 'Û' | 'Ü' | 'Ū' | 'Ũ' | 'Ů' | 'Ű' | 'Ų' => 'U',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'Ý' | 'Ÿ' | 'Ŷ' => 'Y',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => 'N',
        'ç' | 'ć' | 'ĉ' | 'č' => 'c',
        'Ç' | 'Ć' | 'Ĉ' | 'Č' => 'C',
        'š' | 'ś' | 'ŝ' => 's',
        'Š' | 'Ś' | 'Ŝ' => 'S',
        'ž' | 'ź' | 'ż' => 'z',
        'Ž' | 'Ź' | 'Ż' => 'Z',
        other => return Some(other),
    };
    Some(folded)
}

fn canonical_column(column: &RefreshMaskColumnInput, value: &Value) -> Result<String, crate::apperror::AppError> {
    if value.is_null() {
        return Ok("null".into());
    }
    let data_type = column.data_type.to_lowercase();
    if matches!(data_type.as_str(), "binary" | "varbinary" | "blob" | "tinyblob" | "mediumblob" | "longblob") {
        let object = value.as_object().ok_or_else(|| bad_request("binary unique value has no exact raw-byte envelope"))?;
        let encoded = object.get(execute::REFRESH_BINARY_KEY).and_then(Value::as_str)
            .filter(|_| object.len() == 1)
            .ok_or_else(|| bad_request("binary unique value has no exact raw-byte envelope"))?;
        let bytes = hex::decode(encoded).map_err(|_| bad_request("binary unique value is not valid hexadecimal"))?;
        return Ok(format!("bytes:{}:{}", bytes.len(), hex::encode(bytes)));
    }
    if data_type.contains("int") || data_type.contains("decimal") || data_type.contains("numeric")
        || data_type.contains("float") || data_type.contains("double") || data_type.contains("year")
    {
        let text = value_text(value);
        let decimal = rust_decimal::Decimal::from_str(&text)
            .map_err(|_| bad_request("non-numeric value in a numeric unique column"))?;
        return Ok(format!("n:{}", decimal.normalize()));
    }
    if let Value::Bool(v) = value {
        return Ok(format!("b:{v}"));
    }
    let mut text = value_text(value);
    let collation = column.collation.as_deref().unwrap_or("").to_lowercase();
    if !collation.ends_with("_bin") {
        text = text.trim_end().into();
    }
    if collation.contains("_ai") {
        text = text.chars().map(fold_latin).collect::<Option<String>>()
            .ok_or_else(|| bad_request("unsupported Unicode accent-fold comparison"))?;
    }
    if collation.contains("_ci") {
        text = text.to_lowercase();
    }
    Ok(format!("s:{text}"))
}

fn sensitive(name: &str) -> bool {
    let name = name.to_lowercase();
    ["email", "password", "passwd", "secret", "token", "api_key", "apikey", "ssn",
        "credit_card", "card_number", "iban", "bic", "phone", "mobile", "address",
        "full_name", "first_name", "last_name", "dob", "birth", "passport",
        "national_id", "license", "private_key", "auth",
    ].iter().any(|part| name.contains(part))
}

pub mod execute;

/// Validated, pre-indexed mask plan that can be prepared once before a
/// multi-chunk Refresh execution and applied synchronously to each chunk
/// inside `spawn_blocking` without re-cloning or re-validating rules per chunk.
pub(crate) struct PreparedRefreshMask {
    seed: String,
    allow_fk_breaking: bool,
    max_unique_keys: usize,
    tables: BTreeMap<String, RefreshMaskTableInput>,
    rules: BTreeMap<String, RefreshMaskRuleInput>,
}

impl PreparedRefreshMask {
    pub(crate) fn prepare(input: &RefreshMaskBatchInput) -> Result<Self, crate::apperror::AppError> {
        if input.rules.len() > 10_000 || input.tables.len() > 1000 || input.max_unique_keys == 0 || input.max_unique_keys > MAX_UNIQUE_KEYS {
            return Err(bad_request("refresh mask batch metadata or unique-key cap is invalid"));
        }
        let mut tables: BTreeMap<String, RefreshMaskTableInput> = BTreeMap::new();
        for table in &input.tables {
            if tables.insert(table.name.clone(), table.clone()).is_some() {
                return Err(bad_request("refresh mask batch contains duplicate tables"));
            }
        }
        let mut rules: BTreeMap<String, RefreshMaskRuleInput> = BTreeMap::new();
        for rule in &input.rules {
            let key = format!("{}.{}", rule.table, rule.column);
            if rules.insert(key, rule.clone()).is_some() {
                return Err(bad_request("refresh mask batch contains duplicate table/column rules"));
            }
        }
        for (name, rule) in &rules {
            let table = tables.get(&rule.table).ok_or_else(|| bad_request(format!("{name} has no catalog table")))?;
            let column = table.columns.iter().find(|column| column.name == rule.column)
                .ok_or_else(|| bad_request(format!("{name} has no catalog column")))?;
            if generated(column) && rule.rule != "preserve" {
                return Err(bad_request(format!("{name} is generated and must be recomputed by the target")));
            }
            if rule.rule == "hash" && column.char_max_len.is_some_and(|length| length < 64) {
                return Err(bad_request(format!("{name} cannot store a 64-character SHA-256 mask")));
            }
            if rule.rule != "preserve" && matches!(column.data_type.to_lowercase().as_str(),
                "binary" | "varbinary" | "blob" | "tinyblob" | "mediumblob" | "longblob"
                | "geometry" | "point" | "linestring" | "polygon" | "multipoint"
                | "multilinestring" | "multipolygon" | "geometrycollection" | "geography" | "bit")
            {
                return Err(bad_request(format!("{name} has an unsupported type for masking")));
            }
            if matches!(rule.rule.as_str(), "hash" | "fake")
                && !matches!(column.data_type.to_lowercase().as_str(), "char" | "varchar" | "text" | "tinytext" | "mediumtext" | "longtext" | "json" | "enum" | "set")
            {
                return Err(bad_request(format!("{name} requires a text-compatible column for hash/fake masks")));
            }
        }
        if !input.acknowledge_unmasked_sensitive {
            for table in &input.tables {
                for column in &table.columns {
                    let name = format!("{}.{}", table.name, column.name);
                    if sensitive(&column.name) && rules.get(&name).is_none_or(|rule| rule.rule == "preserve") {
                        return Err(bad_request(format!("{name} is sensitive-looking and remains unmasked; explicit acknowledgment is required")));
                    }
                }
            }
        }
        if !input.allow_fk_breaking {
            let mut relations: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
            for relation in &input.relations {
                relations.entry(relation.relation.clone()).or_default()
                    .insert(format!("{}.{}", relation.table, relation.column), "preserve".into());
            }
            for rule in &input.rules {
                if let Some(relation) = &rule.relation {
                    let signature = match rule.rule.as_str() {
                        "constant" => format!("constant:{}", rule.value.clone().unwrap_or(Value::Null)),
                        "fake" => format!("fake:{}", generator_alias(rule.generator.as_deref().unwrap_or(""))),
                        other => other.into(),
                    };
                    relations.entry(relation.clone()).or_default()
                        .insert(format!("{}.{}", rule.table, rule.column), signature);
                }
            }
            for (relation, columns) in relations {
                let mut signatures = columns.values();
                let Some(first) = signatures.next() else { continue };
                if signatures.any(|signature| signature != first) {
                    return Err(constraint(format!("foreign-key relation {relation} has different mask rules; relational equality would break")));
                }
            }
        }
        Ok(Self {
            seed: input.seed.clone(),
            allow_fk_breaking: input.allow_fk_breaking,
            max_unique_keys: input.max_unique_keys,
            tables,
            rules,
        })
    }

    pub(crate) fn apply_batch(
        &self,
        rows: &[RefreshMaskRowInput],
        committed_scope: &RefreshCommittedScopeInput,
        seen: &mut HashSet<String>,
    ) -> Result<RefreshMaskBatchResponse, crate::apperror::AppError> {
        let started = Instant::now();
        if rows.len() > MAX_MASK_BATCH_ROWS {
            return Err(bad_request("refresh mask batch exceeds the 10000-row limit"));
        }
        let mut output = Vec::with_capacity(rows.len());
        let mut masked_cells = 0_u64;
        for row in rows {
            let table = self.tables.get(&row.table).ok_or_else(|| bad_request(format!("{} has no catalog table", row.table)))?;
            for column in &table.columns {
                if generated(column) && row.values.contains_key(&column.name) {
                    return Err(constraint(format!("{}: generated columns must not be inserted ({})", table.name, column.name)));
                }
            }
            let mut values = Map::new();
            for column in &table.columns {
                let name = format!("{}.{}", table.name, column.name);
                let source = row.values.get(&column.name).unwrap_or(&Value::Null);
                let scope = self.rules.get(&name).and_then(|rule| rule.relation.as_ref())
                    .filter(|_| !self.allow_fk_breaking)
                    .map(|relation| format!("relation:{relation}"))
                    .unwrap_or_else(|| format!("column:{name}"));
                let masked = match self.rules.get(&name) {
                    Some(rule) => {
                        let value = mask_value(&self.seed, &scope, rule, column, source)?;
                        masked_cells += 1;
                        value
                    }
                    None => source.clone(),
                };
                if masked.as_str().is_some_and(|text| text.len() > MAX_MASK_TEXT_BYTES) {
                    return Err(bad_request(format!("{name} mask output exceeds the 1 MiB text limit")));
                }
                values.insert(column.name.clone(), masked);
            }
            for index in &table.indexes {
                if !index.unique && index.name != "PRIMARY" {
                    continue;
                }
                if !index.columns.iter().any(|column| self.rules.get(&format!("{}.{}", table.name, column)).is_some_and(|rule| rule.rule != "preserve")) {
                    continue;
                }
                let mut parts = Vec::new();
                let mut has_null = false;
                for name in &index.columns {
                    let column = table.columns.iter().find(|column| &column.name == name)
                        .ok_or_else(|| bad_request(format!("{}.{} has no catalog metadata", table.name, name)))?;
                    let value = values.get(name).ok_or_else(|| bad_request(format!("{}.{} is missing from the outbound row", table.name, name)))?;
                    has_null |= value.is_null();
                    parts.push(canonical_column(column, value)?);
                }
                if has_null {
                    continue;
                }
                let key = format!("{}\0{}\0{}", table.name, index.name, parts.join("\u{1}"));
                if seen.contains(&key) {
                    return Err(constraint(format!(
                        "{}: masked values collide on unique index {} ({}); committed_rows={} in_flight_rows={}",
                        table.name, index.name, index.columns.join(", "),
                        committed_scope.committed_rows, committed_scope.in_flight_rows,
                    )));
                }
                if seen.len() >= self.max_unique_keys {
                    return Err(constraint(format!(
                        "{}: unique collision tracking exceeds its key cap; committed_rows={} in_flight_rows={}",
                        table.name, committed_scope.committed_rows, committed_scope.in_flight_rows,
                    )));
                }
                seen.insert(key);
            }
            output.push(RefreshMaskRowInput { table: row.table.clone(), values });
        }
        Ok(RefreshMaskBatchResponse {
            accepted_rows: output.len() as u64,
            rows: output,
            masked_cells,
            unique_keys: seen.len(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }
}

#[tauri::command]
pub async fn refresh_mask_apply(input: RefreshMaskBatchInput) -> Result<RefreshMaskBatchResponse, crate::apperror::AppError> {
    tokio::task::spawn_blocking(move || {
        if input.rows.len() > MAX_MASK_BATCH_ROWS {
            return Err(bad_request("refresh mask batch exceeds the 10000-row limit"));
        }
        let prepared = PreparedRefreshMask::prepare(&input)?;
        let mut seen = HashSet::new();
        prepared.apply_batch(&input.rows, &input.committed_scope, &mut seen)
    })
    .await
    .map_err(|e| crate::apperror::AppError::local(format!("refresh mask worker failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn spec_round_trip_is_atomic_and_replaces_the_previous_good_file() {
        let dir = std::env::temp_dir().join(format!("txui-refresh-spec-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let path = dir.join("refresh.json");
        assert_eq!(refresh_spec_save(path.clone(), "{\"version\":1}\n".into()).await.unwrap(), 14);
        assert_eq!(refresh_spec_load(path.clone()).await.unwrap(), "{\"version\":1}\n");
        refresh_spec_save(path.clone(), "{\"version\":1,\"seed\":\"new\"}\n".into()).await.unwrap();
        assert_eq!(refresh_spec_load(path.clone()).await.unwrap(), "{\"version\":1,\"seed\":\"new\"}\n");
        let leftovers = std::fs::read_dir(&dir).unwrap().filter(|entry| {
            entry.as_ref().unwrap().file_name().to_str()
                .is_some_and(|name| name.contains(".txui-tmp-"))
        }).count();
        assert_eq!(leftovers, 0);
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[tokio::test]
    async fn oversized_or_invalid_utf8_specs_are_refused_without_side_effects() {
        let dir = std::env::temp_dir().join(format!("txui-refresh-spec-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let path = dir.join("refresh.json");
        let oversized = "x".repeat(MAX_REFRESH_SPEC_BYTES + 1);
        let error = refresh_spec_save(path.clone(), oversized).await.expect_err("oversized save");
        assert!(error.message.contains("2 MiB"));
        assert!(!path.exists());
        tokio::fs::write(&path, [0xff, 0xfe]).await.unwrap();
        let error = refresh_spec_load(path).await.expect_err("invalid UTF-8");
        assert!(error.message.contains("UTF-8"));
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    fn mask_column(name: &str, data_type: &str) -> RefreshMaskColumnInput {
        RefreshMaskColumnInput {
            name: name.into(), data_type: data_type.into(),
            collation: Some("utf8mb4_0900_ai_ci".into()),
            char_max_len: Some(64), generation_expression: None, extra: String::new(),
        }
    }

    fn mask_table() -> RefreshMaskTableInput {
        let mut computed = mask_column("computed", "varchar");
        computed.generation_expression = Some("concat(`full_name`,'!')".into());
        computed.extra = "STORED GENERATED".into();
        RefreshMaskTableInput {
            name: "source.parents".into(),
            columns: vec![
                mask_column("id", "varchar"),
                mask_column("email", "varchar"),
                mask_column("full_name", "varchar"),
                mask_column("code", "varchar"),
                mask_column("amount", "decimal"),
                mask_column("payload", "varbinary"),
                computed,
            ],
            indexes: vec![
                RefreshMaskIndexInput { name: "PRIMARY".into(), unique: true, columns: vec!["id".into()] },
                RefreshMaskIndexInput { name: "uq_email".into(), unique: true, columns: vec!["email".into()] },
                RefreshMaskIndexInput { name: "uq_amount".into(), unique: true, columns: vec!["amount".into()] },
            ],
        }
    }

    fn mask_rule(table: &str, column: &str, rule: &str, generator: Option<&str>, value: Option<Value>) -> RefreshMaskRuleInput {
        RefreshMaskRuleInput {
            table: table.into(), column: column.into(), rule: rule.into(),
            generator: generator.map(Into::into), value, relation: None,
        }
    }

    fn mask_row(table: &str, values: &[(&str, Value)]) -> RefreshMaskRowInput {
        RefreshMaskRowInput {
            table: table.into(),
            values: values.iter().map(|(name, value)| (name.to_string(), value.clone())).collect(),
        }
    }

    fn mask_input(rules: Vec<RefreshMaskRuleInput>, rows: Vec<RefreshMaskRowInput>) -> RefreshMaskBatchInput {
        RefreshMaskBatchInput {
            seed: "refresh-v1".into(), rules, tables: vec![mask_table()], relations: vec![], rows,
            allow_fk_breaking: false, acknowledge_unmasked_sensitive: true,
            committed_scope: RefreshCommittedScopeInput { committed_rows: 1, in_flight_rows: 1 },
            max_unique_keys: 1000,
        }
    }

    #[tokio::test]
    async fn mask_batch_is_deterministic_and_preserves_format_and_scalars() {
        let input = mask_input(
            vec![
                mask_rule("source.parents", "email", "hash", None, None),
                mask_rule("source.parents", "full_name", "fake", Some("person.full_name"), None),
                mask_rule("source.parents", "code", "fake", Some("format"), None),
            ],
            vec![
                mask_row("source.parents", &[("id", Value::String("p1".into())), ("email", Value::String("a@example.test".into())), ("full_name", Value::String("First Last".into())), ("code", Value::String("Ab-19".into())), ("amount", Value::String("1.00".into())), ("payload", Value::String("binary-source".into()))]),
                mask_row("source.parents", &[("id", Value::String("p2".into())), ("email", Value::String("b@example.test".into())), ("full_name", Value::String("First Last".into())), ("code", Value::String("Ab-19".into())), ("amount", Value::String("2.00".into())), ("payload", Value::String("binary-source".into()))]),
            ],
        );
        let first = refresh_mask_apply(input.clone()).await.unwrap();
        let second = refresh_mask_apply(input).await.unwrap();
        assert_eq!(first.accepted_rows, 2);
        assert_eq!(first.masked_cells, 6);
        assert_eq!(first.unique_keys, 2);
        assert_eq!(first.rows[0].values["email"].as_str().unwrap().len(), 64);
        assert_eq!(first.rows[0].values["full_name"], second.rows[0].values["full_name"]);
        assert!(first.rows[0].values["full_name"].as_str().unwrap().contains(' '));
        assert_eq!(first.rows[0].values["code"], second.rows[0].values["code"]);
        assert_eq!(first.rows[0].values["code"].as_str().unwrap().len(), 5);
        assert_eq!(first.rows[0].values["payload"], Value::String("binary-source".into()));
        assert_eq!(first.rows[0].values["amount"], Value::String("1.00".into()));
    }

    #[tokio::test]
    async fn mask_collision_errors_never_include_raw_or_masked_values() {
        let planted = "private@example.test";
        let error = refresh_mask_apply(mask_input(
            vec![mask_rule("source.parents", "email", "hash", None, None)],
            vec![
                mask_row("source.parents", &[("id", Value::String("p1".into())), ("email", Value::String(planted.into()))]),
                mask_row("source.parents", &[("id", Value::String("p2".into())), ("email", Value::String(planted.into()))]),
            ],
        )).await.expect_err("duplicate masked email");
        assert_eq!(error.code, crate::apperror::ErrorCode::Constraint);
        assert!(error.message.contains("committed_rows=1 in_flight_rows=1"));
        assert!(!format!("{error:?}").contains(planted));
        assert!(!error.message.contains("committed_rows=0"));
    }

    #[tokio::test]
    async fn mask_decimal_generated_and_cap_failures_keep_scope_without_values() {
        let decimal_error = refresh_mask_apply(mask_input(
            vec![mask_rule("source.parents", "amount", "constant", None, Some(serde_json::json!(1.0)))],
            vec![
                mask_row("source.parents", &[("id", Value::String("p1".into())), ("amount", Value::String("1.00".into()))]),
                mask_row("source.parents", &[("id", Value::String("p2".into())), ("amount", Value::String("1.0".into()))]),
            ],
        )).await.expect_err("exact decimal collision");
        assert!(decimal_error.message.contains("uq_amount"));
        assert!(!decimal_error.message.contains("1.00"));

        let generated_error = refresh_mask_apply(mask_input(
            vec![],
            vec![mask_row("source.parents", &[("computed", Value::String("raw-generated".into()))])],
        )).await.expect_err("generated insert");
        assert!(!generated_error.message.contains("raw-generated"));

        let mut capped = mask_input(
            vec![mask_rule("source.parents", "email", "hash", None, None)],
            vec![
                mask_row("source.parents", &[("id", Value::String("p1".into())), ("email", Value::String("one@example.test".into()))]),
                mask_row("source.parents", &[("id", Value::String("p2".into())), ("email", Value::String("two@example.test".into()))]),
            ],
        );
        capped.max_unique_keys = 1;
        let cap_error = refresh_mask_apply(capped).await.expect_err("unique key cap");
        assert!(cap_error.message.contains("committed_rows=1 in_flight_rows=1"));
        assert!(!cap_error.message.contains("one@example.test"));
        assert!(!cap_error.message.contains("two@example.test"));
    }

    #[tokio::test]
    async fn mask_backend_enforces_fk_and_sensitive_guards() {
        let mut input = mask_input(
            vec![mask_rule("source.children", "parent_id", "hash", None, None)],
            vec![],
        );
        input.tables.push(RefreshMaskTableInput {
            name: "source.children".into(),
            columns: vec![mask_column("parent_id", "varchar")],
            indexes: vec![],
        });
        input.rules[0].relation = Some("fk-parent:1".into());
        input.relations = vec![
            RefreshMaskRelationInput { relation: "fk-parent:1".into(), table: "source.parents".into(), column: "id".into() },
            RefreshMaskRelationInput { relation: "fk-parent:1".into(), table: "source.children".into(), column: "parent_id".into() },
        ];
        let error = refresh_mask_apply(input.clone()).await.expect_err("implicit preserve parent");
        assert!(error.message.contains("relational equality would break"));
        input.allow_fk_breaking = true;
        assert_eq!(refresh_mask_apply(input).await.unwrap().accepted_rows, 0);

        let mut sensitive = mask_input(vec![], vec![]);
        sensitive.acknowledge_unmasked_sensitive = false;
        let error = refresh_mask_apply(sensitive).await.expect_err("unacknowledged sensitive columns");
        assert!(error.message.contains("explicit acknowledgment"));
    }

    fn preflight_input(source: Uuid, target: Uuid, source_connection: Uuid, target_connection: Uuid) -> RefreshPreflightInput {
        RefreshPreflightInput {
            source_session_id: source, target_session_id: target,
            source_connection_id: source_connection, target_connection_id: target_connection,
            spec_sha256: "a".repeat(64), production_confirmation: None,
            tables: vec![RefreshPreflightTable { source_schema: "source".into(), target_schema: "target".into(), table: "items".into() }],
        }
    }

    async fn preflight_state(source_read_only: bool, target_read_only: bool, production: bool) -> (crate::state::AppState, RefreshPreflightInput) {
        let history = crate::history::open_in_memory().await.unwrap();
        let state = crate::state::AppState::new(history, std::env::temp_dir(), std::collections::HashMap::new());
        let source = Uuid::new_v4();
        let target = Uuid::new_v4();
        let source_connection = Uuid::new_v4();
        let target_connection = Uuid::new_v4();
        let pool = sqlx::mysql::MySqlPoolOptions::new().connect_lazy("mysql://127.0.0.1:1/unused").unwrap();
        let mut source_config = crate::db::types::ConnectionConfig::new(crate::db::types::Engine::Mysql, "source");
        source_config.id = source_connection;
        source_config.read_only = source_read_only;
        let mut target_config = crate::db::types::ConnectionConfig::new(crate::db::types::Engine::Mysql, "target");
        target_config.id = target_connection;
        target_config.read_only = target_read_only;
        if production {
            target_config.environment = Some("prod".into());
            target_config.prod_allow_ddl = true;
        }
        state.sessions.write().await.insert(source, std::sync::Arc::new(crate::db::types::LiveSession::Mysql(pool.clone())));
        state.sessions.write().await.insert(target, std::sync::Arc::new(crate::db::types::LiveSession::Mysql(pool)));
        state.session_meta.write().await.insert(source, crate::state::SessionGuard::from_config(&source_config));
        state.session_meta.write().await.insert(target, crate::state::SessionGuard::from_config(&target_config));
        state.session_starts.write().await.insert(source, crate::commands::audit::session_start(&source_config));
        state.session_starts.write().await.insert(target, crate::commands::audit::session_start(&target_config));
        (state, preflight_input(source, target, source_connection, target_connection))
    }

    #[tokio::test]
    async fn preflight_refuses_unsafe_sessions_before_any_table_read() {
        let (state, input) = preflight_state(true, false, false).await;
        let mut same = input.clone();
        same.target_session_id = same.source_session_id;
        assert!(preflight_inner(same, &state).await.is_err());

        let mut source_write = input.clone();
        source_write.source_session_id = Uuid::new_v4();
        assert!(preflight_inner(source_write, &state).await.is_err());

        let mut wrong_connection = input.clone();
        wrong_connection.target_connection_id = Uuid::new_v4();
        assert!(preflight_inner(wrong_connection, &state).await.is_err());

        let (state, input) = preflight_state(false, true, false).await;
        assert!(preflight_inner(input, &state).await.is_err());

        let (state, input) = preflight_state(false, false, false).await;
        assert!(preflight_inner(input, &state).await.is_err());

        let (state, mut input) = preflight_state(true, false, true).await;
        assert!(preflight_inner(input.clone(), &state).await.is_err());
        input.production_confirmation = Some("I understand — production".into());
        let error = preflight_inner(input, &state).await.expect_err("no database");
        assert!(!error.message.contains("production"));
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp mysql@8.4 or mariadb@11.8"]
    async fn dbctl_mysql_refresh_preflight_empty_and_refusals() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::mysql::MySqlPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
        let source_schema = format!("txui_refresh_source_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let target_schema = format!("txui_refresh_target_{}", &Uuid::new_v4().simple().to_string()[..8]);
        for schema in [&source_schema, &target_schema] {
            crate::db::mysql::execute(&pool, &format!("CREATE DATABASE `{schema}`")).await.unwrap();
            crate::db::mysql::execute(&pool, &format!("CREATE TABLE `{schema}`.`items` (id INT PRIMARY KEY)")).await.unwrap();
        }
        let history = crate::history::open_in_memory().await.unwrap();
        let state = crate::state::AppState::new(history, std::env::temp_dir(), std::collections::HashMap::new());
        let source = Uuid::new_v4();
        let target = Uuid::new_v4();
        let source_connection = Uuid::new_v4();
        let target_connection = Uuid::new_v4();
        let mut source_config = crate::db::types::ConnectionConfig::new(crate::db::types::Engine::Mysql, "source");
        source_config.id = source_connection;
        source_config.read_only = true;
        let mut target_config = crate::db::types::ConnectionConfig::new(crate::db::types::Engine::Mysql, "target");
        target_config.id = target_connection;
        target_config.environment = Some("prod".into());
        target_config.prod_allow_ddl = true;
        state.sessions.write().await.insert(source, std::sync::Arc::new(crate::db::types::LiveSession::Mysql(pool.clone())));
        state.sessions.write().await.insert(target, std::sync::Arc::new(crate::db::types::LiveSession::Mysql(pool.clone())));
        state.session_meta.write().await.insert(source, crate::state::SessionGuard::from_config(&source_config));
        state.session_meta.write().await.insert(target, crate::state::SessionGuard::from_config(&target_config));
        state.session_starts.write().await.insert(source, crate::commands::audit::session_start(&source_config));
        state.session_starts.write().await.insert(target, crate::commands::audit::session_start(&target_config));
        let mut input = preflight_input(source, target, source_connection, target_connection);
        input.tables = vec![RefreshPreflightTable { source_schema: source_schema.clone(), target_schema: target_schema.clone(), table: "items".into() }];
        input.production_confirmation = Some("I understand — production".into());
        let response = preflight_inner(input.clone(), &state).await.unwrap();
        assert!(response.ok);
        assert!(response.tables[0].empty);

        crate::db::mysql::execute(&pool, &format!("INSERT INTO `{target_schema}`.`items` VALUES (1)")).await.unwrap();
        let error = preflight_inner(input.clone(), &state).await.expect_err("non-empty target");
        assert!(error.message.contains("not empty"));
        crate::db::mysql::execute(&pool, &format!("DELETE FROM `{target_schema}`.`items`")).await.unwrap();
        assert!(preflight_inner(input.clone(), &state).await.is_ok());

        let remaining: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM `{target_schema}`.`items`")).into_sql_str())
            .fetch_one(&pool).await.unwrap();
        assert_eq!(remaining, 0);
        for schema in [&source_schema, &target_schema] {
            crate::db::mysql::execute(&pool, &format!("DROP DATABASE `{schema}`")).await.unwrap();
        }
        pool.close().await;
    }

    pub(super) async fn refresh_live_node(args: &[String], input: Option<serde_json::Value>) -> serde_json::Value {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut command = tokio::process::Command::new("node");
        command
            .arg(root.join("dev/refresh_catalog_live.mjs"))
            .args(args)
            .current_dir(root)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if input.is_some() {
            command.stdin(std::process::Stdio::piped());
        }
        let mut child = command.spawn().unwrap();
        if let Some(input) = input {
            tokio::io::AsyncWriteExt::write_all(child.stdin.as_mut().unwrap(), input.to_string().as_bytes()).await.unwrap();
            drop(child.stdin.take());
        }
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success(), "refresh live proof failed: {}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).unwrap()
    }

    #[tokio::test]
    #[ignore = "requires dbctl tmp mysql@8.4 or mariadb@11.8 and node"]
    async fn dbctl_mysql_refresh_catalog_graph_and_compatibility() {
        let url = std::env::var("DATABASE_URL").expect("run through dbctl tmp");
        let pool = sqlx::mysql::MySqlPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
        let suffix = &Uuid::new_v4().simple().to_string()[..8];
        let source = format!("txui_refresh_source_{suffix}");
        let target = format!("txui_refresh_target_{suffix}");
        for schema in [&source, &target] {
            crate::db::mysql::execute(&pool, &format!("CREATE DATABASE `{schema}`")).await.unwrap();
            for sql in [
                "CREATE TABLE parents (id INT NOT NULL, seq INT NOT NULL, code VARCHAR(20) NOT NULL, computed VARCHAR(21) GENERATED ALWAYS AS (CONCAT(code,'!')) STORED, PRIMARY KEY(id,seq), UNIQUE KEY uq_code(code)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                "CREATE TABLE children (id INT PRIMARY KEY, parent_id INT NULL, parent_seq INT NOT NULL, self_parent INT NULL, created_on DATE NOT NULL, CONSTRAINT fk_composite FOREIGN KEY(parent_id,parent_seq) REFERENCES parents(id,seq), CONSTRAINT fk_self FOREIGN KEY(self_parent) REFERENCES children(id)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                "CREATE TABLE cyc_a (id INT PRIMARY KEY, b_id INT NULL) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                "CREATE TABLE cyc_b (id INT PRIMARY KEY, a_id INT NULL) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                "ALTER TABLE cyc_a ADD CONSTRAINT fk_a_b FOREIGN KEY(b_id) REFERENCES cyc_b(id)",
                "ALTER TABLE cyc_b ADD CONSTRAINT fk_b_a FOREIGN KEY(a_id) REFERENCES cyc_a(id)",
                "CREATE TABLE no_key (id INT NOT NULL, note VARCHAR(40) NULL) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
            ] {
                let qualified = if sql.starts_with("CREATE TABLE ") {
                    sql.replacen("CREATE TABLE ", &format!("CREATE TABLE `{schema}`."), 1)
                } else {
                    sql.replacen("ALTER TABLE ", &format!("ALTER TABLE `{schema}`."), 1)
                };
                crate::db::mysql::execute(&pool, &qualified).await.unwrap();
            }
        }
        let request = refresh_live_node(&["--queries".into(), source.clone(), target.clone()], None).await;
        let mut grids = Vec::new();
        for query in request["queries"].as_array().unwrap() {
            let sql = query["sql"].as_str().unwrap();
            let result = crate::db::mysql::execute(&pool, sql).await.unwrap();
            assert!(!result.truncated, "catalog query was truncated: {sql}");
            grids.push(serde_json::json!({
                "sessionId": query["sessionId"],
                "sql": sql,
                "grid": {
                    "columns": result.columns.iter().map(|column| &column.name).collect::<Vec<_>>(),
                    "rows": result.rows,
                    "truncated": result.truncated,
                },
            }));
        }
        let evidence = refresh_live_node(&[], Some(serde_json::json!({
            "spec": request["spec"], "grids": grids,
        }))).await;
        assert_eq!(evidence["sourceTables"], 5);
        assert_eq!(evidence["targetTables"], 5);
        assert_eq!(evidence["foreignKeys"], 4);
        assert_eq!(evidence["selfReferences"], 1);
        assert_eq!(evidence["cycles"], 2);
        assert_eq!(evidence["generatedColumns"], 1);
        assert_eq!(evidence["missingKeyBlocked"], true);
        assert_eq!(evidence["incompatibleTargetBlocked"], true);
        assert_eq!(evidence["metadataQueries"], 12);
        assert_eq!(evidence["executionPlanExecutable"], true);
        let explain_sql = evidence["explainSql"].as_str().unwrap();
        assert!(!explain_sql.contains("OFFSET"));
        let explain = crate::db::mysql::execute(&pool, &format!("EXPLAIN {explain_sql}")).await.unwrap();
        assert!(!explain.rows.is_empty(), "EXPLAIN returned no plan rows");
        for schema in [&source, &target] {
            crate::db::mysql::execute(&pool, &format!("DROP DATABASE `{schema}`")).await.unwrap();
        }
        pool.close().await;
    }
}
