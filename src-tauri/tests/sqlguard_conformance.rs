//! Cross-tier behavioral conformance for `sqlguard`: asserts that every shared
//! multi-dialect vector in `tests/fixtures/sqlguard-vectors.json` produces the
//! exact same `is_write_for`, `is_dangerous_ddl_for`, and
//! `is_unfiltered_write_for` verdicts in Rust as in `src/utils/sqlGuard.ts`
//! (tested by `tests/sqlGuard.test.ts`).

use std::collections::HashSet;
use std::path::PathBuf;

use app_lib::db::types::Engine;
use app_lib::sqlguard::{is_dangerous_ddl_for, is_unfiltered_write_for, is_write_for};
use serde::Deserialize;

#[derive(Deserialize)]
struct SqlGuardVectorFile {
    version: u32,
    vectors: Vec<SqlGuardVector>,
}

#[derive(Deserialize)]
struct SqlGuardVector {
    id: String,
    engine: Option<String>,
    sql: String,
    is_write: bool,
    is_dangerous_ddl: bool,
    is_unfiltered_write: bool,
}

fn load_vectors() -> SqlGuardVectorFile {
    let path: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri has a parent")
        .join("tests/fixtures/sqlguard-vectors.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    serde_json::from_str(&raw).expect("tests/fixtures/sqlguard-vectors.json is not valid JSON")
}

fn parse_engine(name: Option<&str>) -> Option<Engine> {
    match name {
        None => None,
        Some("mysql") => Some(Engine::Mysql),
        Some("postgres") => Some(Engine::Postgres),
        Some("sqlite") => Some(Engine::Sqlite),
        Some("clickhouse") => Some(Engine::Clickhouse),
        Some("duckdb") => Some(Engine::Duckdb),
        Some("sqlserver") => Some(Engine::SqlServer),
        Some("parquet") => Some(Engine::Parquet),
        Some("redis") => Some(Engine::Redis),
        Some("mongodb") => Some(Engine::MongoDb),
        Some(other) => panic!("unknown engine in sqlguard-vectors.json: {other:?}"),
    }
}

#[test]
fn sqlguard_vectors_are_populated_and_cover_all_dialects() {
    let file = load_vectors();
    assert_eq!(file.version, 1, "unexpected sqlguard-vectors.json schema version");
    assert!(
        file.vectors.len() >= 50,
        "expected at least 50 conformance vectors, got {}",
        file.vectors.len()
    );

    let mut ids = HashSet::new();
    let mut engines: HashSet<Option<String>> = HashSet::new();
    for v in &file.vectors {
        assert!(ids.insert(v.id.as_str()), "duplicate vector id: {}", v.id);
        engines.insert(v.engine.clone());
    }

    for required in [
        Some("mysql"),
        Some("postgres"),
        Some("sqlite"),
        Some("clickhouse"),
        Some("duckdb"),
        Some("sqlserver"),
        Some("parquet"),
        None,
    ] {
        let key = required.map(str::to_string);
        assert!(
            engines.contains(&key),
            "sqlguard-vectors.json missing coverage for engine {required:?}"
        );
    }
}

#[test]
fn sqlguard_matches_all_shared_conformance_vectors() {
    let file = load_vectors();
    for v in &file.vectors {
        let engine = parse_engine(v.engine.as_deref());
        assert_eq!(
            is_write_for(engine, &v.sql),
            v.is_write,
            "[{}] is_write_for({:?}, {:?}) mismatch",
            v.id,
            v.engine,
            v.sql
        );
        assert_eq!(
            is_dangerous_ddl_for(engine, &v.sql),
            v.is_dangerous_ddl,
            "[{}] is_dangerous_ddl_for({:?}, {:?}) mismatch",
            v.id,
            v.engine,
            v.sql
        );
        assert_eq!(
            is_unfiltered_write_for(engine, &v.sql),
            v.is_unfiltered_write,
            "[{}] is_unfiltered_write_for({:?}, {:?}) mismatch",
            v.id,
            v.engine,
            v.sql
        );
    }
}
