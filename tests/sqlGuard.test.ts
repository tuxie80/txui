/**
 * Prod hard-limit guards (src/utils/sqlGuard.ts): isDangerousDdl must mirror
 * is_dangerous_ddl in src-tauri/src/sqlguard.rs exactly — blanked SQL,
 * per-`;`-statement first word ∈ drop/truncate/alter/rename/grant/revoke —
 * and isUnfilteredWrite stays in parity with the Rust port for the
 * single-statement cases the server enforces.
 */
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { isDangerousDdl, isDmlStatement, isReadFamilyStatement, isUnfilteredWrite, isWriteStatement } from '../src/utils/sqlGuard.ts';

interface SqlGuardVector {
  readonly id: string;
  readonly engine: string | null;
  readonly sql: string;
  readonly is_write: boolean;
  readonly is_dangerous_ddl: boolean;
  readonly is_unfiltered_write: boolean;
}

interface SqlGuardVectorFile {
  readonly version: number;
  readonly vectors: readonly SqlGuardVector[];
}

const ROOT = fileURLToPath(new URL('..', import.meta.url));

test('each destructive keyword is caught', () => {
  assert.ok(isDangerousDdl('DROP TABLE t'));
  assert.ok(isDangerousDdl('truncate t'));
  assert.ok(isDangerousDdl('ALTER TABLE t ADD COLUMN c INT'));
  assert.ok(isDangerousDdl('RENAME TABLE a TO b'));
  assert.ok(isDangerousDdl("GRANT ALL ON *.* TO 'u'@'%'"));
  assert.ok(isDangerousDdl("REVOKE ALL ON db.* FROM 'u'@'%'"));
});

test('a later statement in a script is caught', () => {
  assert.ok(isDangerousDdl('select 1; drop table t'));
  assert.ok(isDangerousDdl('SELECT 1;\n  GRANT SELECT ON db.* TO u'));
});

test('leading comments do not hide the keyword', () => {
  assert.ok(isDangerousDdl('/* x */ DROP TABLE t'));
  assert.ok(isDangerousDdl('-- note\nTRUNCATE t'));
});

test('lookalikes in strings and comments are ignored', () => {
  assert.ok(!isDangerousDdl("SELECT 'drop table t'"));
  assert.ok(!isDangerousDdl('-- drop table t\nSELECT 1'));
  assert.ok(!isDangerousDdl('/* alter table t */ SELECT 1'));
  assert.ok(!isDangerousDdl('SELECT `grant` FROM t'));
});

test('prefix lookalikes and non-destructive statements pass', () => {
  assert.ok(!isDangerousDdl('SELECT * FROM t'));
  assert.ok(!isDangerousDdl('SELECT dropper FROM t'));
  assert.ok(!isDangerousDdl('CREATE TABLE t (id INT)'));
  assert.ok(!isDangerousDdl('CREATE OR REPLACE VIEW v AS SELECT 1'));
  assert.ok(!isDangerousDdl('INSERT INTO t VALUES (1)'));
  assert.ok(!isDangerousDdl('UPDATE t SET a=1 WHERE id=2'));
});

test('DROP inside a procedure body is not flagged at statement level', () => {
  // One statement: first word is CREATE — the body is not inspected.
  assert.ok(!isDangerousDdl('CREATE PROCEDURE p() BEGIN DROP INDEX i ON t; END'));
  // …but a bare DROP after a real separator IS a statement of its own.
  assert.ok(isDangerousDdl('CREATE PROCEDURE p() BEGIN SELECT 1; DROP TABLE t; END'));
});

test('unfiltered-write parity with the server guard', () => {
  assert.ok(isUnfilteredWrite('UPDATE t SET a=1'));
  assert.ok(isUnfilteredWrite('DELETE FROM t'));
  assert.ok(isUnfilteredWrite('delete from t;'));
  assert.ok(isUnfilteredWrite('WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d'));
  assert.ok(isUnfilteredWrite("UPDATE t SET note='where was I'")); // where in a string doesn't count
  assert.ok(!isUnfilteredWrite('UPDATE t SET a=1 WHERE id=2'));
  assert.ok(!isUnfilteredWrite('DELETE FROM t WHERE id IN (SELECT id FROM s)'));
  assert.ok(!isUnfilteredWrite('SELECT * FROM t'));
  assert.ok(!isUnfilteredWrite('INSERT INTO t VALUES (1)'));
  assert.ok(!isUnfilteredWrite('SELECT somewhere FROM t'));
});

test('isDmlStatement: row-modifying DML only, no DDL/DCL/admin', () => {
  assert.ok(isDmlStatement('UPDATE t SET a=1'));
  assert.ok(isDmlStatement('DELETE FROM t WHERE id=1'));
  assert.ok(isDmlStatement('INSERT INTO t VALUES (1)'));
  assert.ok(isDmlStatement('replace into t values (1)'));
  assert.ok(isDmlStatement('WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d'));
  assert.ok(!isDmlStatement('CREATE TABLE t (id INT)'));
  assert.ok(!isDmlStatement('DROP TABLE t'));
  assert.ok(!isDmlStatement('SET GLOBAL super_read_only=OFF'));
  assert.ok(!isDmlStatement('GRANT ALL ON *.* TO u'));
  assert.ok(!isDmlStatement('SELECT * FROM t'));
});

test('isReadFamilyStatement: read-family keywords, writes excluded', () => {
  assert.ok(isReadFamilyStatement('SELECT 1'));
  assert.ok(isReadFamilyStatement('  -- c\n select 1'));
  assert.ok(isReadFamilyStatement('WITH x AS (SELECT 1) SELECT * FROM x'));
  assert.ok(isReadFamilyStatement('SHOW WARNINGS'));
  assert.ok(isReadFamilyStatement('DESCRIBE t'));
  assert.ok(isReadFamilyStatement('EXPLAIN SELECT 1'));
  assert.ok(!isReadFamilyStatement('WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d'));
  assert.ok(!isReadFamilyStatement('EXPLAIN ANALYZE DELETE FROM t'));
  assert.ok(!isReadFamilyStatement('SET GLOBAL super_read_only=OFF'));
  assert.ok(!isReadFamilyStatement('UPDATE t SET a=1'));
});

// ── PostgreSQL parity (mirrors sqlguard::pg_tests in Rust) ────────────────
// These statements all change server state but were previously classified as
// reads, so a read-only PostgreSQL connection accepted them.

test('isWriteStatement: COPY direction decides', () => {
  assert.ok(isWriteStatement("COPY t FROM '/tmp/x.csv' WITH (FORMAT csv)"));
  assert.ok(isWriteStatement('COPY t (a,b) FROM STDIN'));
  assert.ok(!isWriteStatement("COPY t TO '/tmp/x.csv' WITH (FORMAT csv)"));
  // the FROM here lives inside the subquery — must not read as a load
  assert.ok(!isWriteStatement('COPY (SELECT * FROM t) TO STDOUT'));
});

test('isWriteStatement: anonymous DO block and PREPARE payload', () => {
  assert.ok(isWriteStatement('DO $$ BEGIN DELETE FROM t; END $$'));
  assert.ok(isWriteStatement('PREPARE w AS INSERT INTO t VALUES (1)'));
  assert.ok(!isWriteStatement('PREPARE r AS SELECT * FROM t WHERE id = $1'));
  assert.ok(isWriteStatement('EXECUTE w(1)'));
});

test('isWriteStatement: SELECT INTO creates a table', () => {
  assert.ok(isWriteStatement('SELECT * INTO backup FROM orders'));
  assert.ok(!isWriteStatement('SELECT * FROM orders'));
});

test('isWriteStatement: storage and catalog commands', () => {
  assert.ok(isWriteStatement('VACUUM FULL orders'));
  assert.ok(isWriteStatement('CLUSTER orders USING idx'));
  assert.ok(isWriteStatement('REINDEX TABLE orders'));
  assert.ok(isWriteStatement('REFRESH MATERIALIZED VIEW mv'));
  assert.ok(isWriteStatement("COMMENT ON TABLE t IS 'x'"));
  assert.ok(isWriteStatement('LOCK TABLE t IN ACCESS EXCLUSIVE MODE'));
});

test('isWriteStatement: EXPLAIN ANALYZE is still a read', () => {
  assert.ok(!isWriteStatement('EXPLAIN ANALYZE SELECT * FROM t'));
  assert.ok(!isWriteStatement('EXPLAIN (ANALYZE, BUFFERS) SELECT * FROM t'));
  assert.ok(isWriteStatement('EXPLAIN ANALYZE DELETE FROM t'));
});

test('isDangerousDdl: heavy-lock maintenance blocked on prod, online variants allowed', () => {
  assert.ok(isDangerousDdl('VACUUM FULL orders'));
  assert.ok(!isDangerousDdl('VACUUM orders'));
  assert.ok(!isDangerousDdl('ANALYZE orders'));
  assert.ok(isDangerousDdl('CLUSTER orders USING idx'));
  assert.ok(isDangerousDdl('REINDEX TABLE orders'));
  assert.ok(!isDangerousDdl('REINDEX INDEX CONCURRENTLY idx'));
  assert.ok(isDangerousDdl('REFRESH MATERIALIZED VIEW mv'));
  assert.ok(!isDangerousDdl('REFRESH MATERIALIZED VIEW CONCURRENTLY mv'));
  assert.ok(!isDangerousDdl('COPY t TO STDOUT'));
});

// ── SQL Server (T-SQL) parity (mirrors sqlguard::tsql_tests in Rust) ───────
// MERGE / TRUNCATE TABLE / DROP TABLE ride the engine-agnostic keywords;
// BULK INSERT is the one new write verb, and `SELECT … INTO t` — T-SQL's
// table-creating SELECT — is the existing select+into rule.

test('isWriteStatement: T-SQL writes are caught', () => {
  assert.ok(isWriteStatement('MERGE INTO target USING src ON target.id = src.id WHEN MATCHED THEN UPDATE SET v = src.v'));
  assert.ok(isWriteStatement('TRUNCATE TABLE t'));
  assert.ok(isWriteStatement("BULK INSERT t FROM 'C:\\data\\rows.csv' WITH (FIELDTERMINATOR = ',')"));
  assert.ok(isWriteStatement('DROP TABLE t'));
  // pre-2016 has no IF EXISTS — detection is the same either way
  assert.ok(isWriteStatement('DROP TABLE IF EXISTS t'));
});

test('isWriteStatement: SELECT INTO is a write in T-SQL, temp tables included', () => {
  assert.ok(isWriteStatement('SELECT * INTO backup FROM orders'));
  assert.ok(isWriteStatement('SELECT id INTO #tmp FROM t'));
  assert.ok(!isWriteStatement('SELECT * FROM orders'));
  assert.ok(!isWriteStatement('SELECT id, name FROM t WHERE id IN (1,2)'));
});

test('isWriteStatement: T-SQL reads stay reads', () => {
  assert.ok(!isWriteStatement('SELECT TOP 10 * FROM t'));
  assert.ok(!isWriteStatement('SELECT * FROM t CROSS APPLY (SELECT 1) x'));
  assert.ok(!isWriteStatement('SELECT * FROM t WITH (NOLOCK)'));
  assert.ok(!isWriteStatement("DBCC SHOW_STATISTICS('t', 'i')")); // read-only DBCC
});

test('isWriteStatement: a bracketed [into] identifier is a known, safe false positive', () => {
  // blank() does not strip […] quoting; blocking a read is the safe direction
  // (documented in sqlguard.rs's tsql_tests).
  assert.ok(isWriteStatement('SELECT * FROM [into]'));
});

test('T-SQL prod hard limits and DML classification', () => {
  assert.ok(isDangerousDdl('DROP TABLE t'));
  assert.ok(isDangerousDdl('TRUNCATE TABLE t'));
  assert.ok(isDangerousDdl('ALTER TABLE t ADD c int'));
  assert.ok(!isDangerousDdl('MERGE INTO t USING s ON 1=0 WHEN NOT MATCHED THEN INSERT VALUES (1)'));
  assert.ok(isUnfilteredWrite('UPDATE t SET v = 1'));
  assert.ok(!isUnfilteredWrite('UPDATE t SET v = 1 WHERE id = 2'));
  // BULK INSERT loads rows — DML for the "N rows affected" log line.
  assert.ok(isDmlStatement("BULK INSERT t FROM 'x.csv'"));
});

// ── WP-01 guard-hardening regressions (2026-08 review) — each case asserts a
// bypass is blocked AND its legitimate neighbor still passes; mirrors
// sqlguard::guard_bypass_tests in Rust.

test('versioned comments cannot smuggle writes', () => {
  assert.ok(isWriteStatement('/*!50000 DELETE FROM t*/'));
  assert.ok(isUnfilteredWrite('/*!50000 DELETE FROM t*/'));
  assert.ok(isWriteStatement('/*! DROP TABLE x */'));
  assert.ok(isDangerousDdl('/*! DROP TABLE x */'));
  // legitimate neighbors: plain comments stay comments, hints stay reads
  assert.ok(!isWriteStatement('SELECT 1 /* comment */'));
  assert.ok(!isWriteStatement('/* delete from t */ SELECT 1'));
  assert.ok(!isWriteStatement('SELECT /*+ MAX_EXECUTION_TIME(1000) */ 1'));
  assert.ok(!isWriteStatement('SELECT /*!40001 SQL_NO_CACHE */ * FROM t'));
});

test('statement-leading admin verbs are writes', () => {
  assert.ok(isWriteStatement('SHUTDOWN'));
  assert.ok(isWriteStatement('PURGE BINARY LOGS BEFORE NOW()'));
  assert.ok(isWriteStatement("CHANGE REPLICATION SOURCE TO SOURCE_HOST='h'"));
  assert.ok(isWriteStatement('STOP REPLICA'));
  assert.ok(isWriteStatement('START REPLICA'));
  assert.ok(isWriteStatement("INSTALL PLUGIN x SONAME 'x.so'"));
  assert.ok(isWriteStatement('UNINSTALL PLUGIN x'));
  assert.ok(isWriteStatement('SET PERSIST max_connections = 1'));
  assert.ok(isWriteStatement('SET PERSIST_ONLY max_connections = 1'));
  // legitimate neighbors keep their classification
  assert.ok(!isWriteStatement('START TRANSACTION'));
  assert.ok(!isWriteStatement('START TRANSACTION READ ONLY'));
  assert.ok(!isWriteStatement('SET SESSION x = 1'));
  assert.ok(isWriteStatement('SET GLOBAL max_connections = 1'));
  assert.ok(!isWriteStatement('SELECT shutdown FROM t'));   // column, not verb
});

test('WHERE must sit at the write verb\'s own paren depth', () => {
  assert.ok(isUnfilteredWrite('WITH x AS (SELECT 1 WHERE true) DELETE FROM t'));
  assert.ok(!isUnfilteredWrite('WITH x AS (SELECT 1) DELETE FROM t WHERE id IN (SELECT * FROM x)'));
  assert.ok(!isUnfilteredWrite('DELETE FROM t USING u WHERE t.id=u.id'));
  assert.ok(!isUnfilteredWrite('DELETE FROM t WHERE EXISTS(SELECT 1)'));
  // a subquery WHERE does not excuse the outer write either
  assert.ok(isUnfilteredWrite('UPDATE t SET a=(SELECT max(x) FROM s WHERE s.id=1)'));
  // a data-modifying CTE is judged by the WHERE inside its own parens
  assert.ok(isUnfilteredWrite('WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d'));
  assert.ok(!isUnfilteredWrite('WITH d AS (DELETE FROM t WHERE id=1 RETURNING *) SELECT * FROM d'));
});

test('T-SQL EXEC runs an invisible body — a write', () => {
  assert.ok(isWriteStatement("EXEC('DELETE FROM t')"));
  assert.ok(isWriteStatement("EXEC sp_executesql N'DROP TABLE t'"));
  assert.ok(!isWriteStatement('SELECT exec_count FROM stats'));
});

// ── Engine-blindness probes (2026-10 audit) — each payload is classified the
// way the named engine actually parses it; mirrors sqlguard::dialect_tests in
// Rust. The server side is authoritative; these keep the pre-flight honest.

test('nested block comments cannot smuggle writes (PG/T-SQL)', () => {
  for (const engine of ['postgres', 'sqlserver']) {
    assert.ok(isWriteStatement('/* a /* b */ c */ DROP TABLE t', engine), engine);
    // a balanced nested comment is still just a comment
    assert.ok(!isWriteStatement('/* a /* b */ c */ SELECT 1', engine), engine);
  }
  // MySQL does NOT nest — the DROP after the first */ is live SQL
  assert.ok(isWriteStatement('/* /* */ DROP TABLE t -- */', 'mysql'));
  // versioned comments still expose their body (existing behavior)
  assert.ok(isWriteStatement('/*!50000 DELETE FROM t*/', 'mysql'));
});

test('a backslash is a string escape only where the engine says so', () => {
  const payload = String.raw`'x\'; DROP TABLE t; --'`;
  for (const engine of ['postgres', 'sqlserver', 'sqlite', 'duckdb']) {
    assert.ok(isWriteStatement(payload, engine), engine);
  }
  // MySQL/ClickHouse: it really is one long string literal
  assert.ok(!isWriteStatement(payload, 'mysql'));
  assert.ok(!isWriteStatement(payload, 'clickhouse'));
});

test('# is a line comment only on MySQL-family engines', () => {
  // PG: `#` is the XOR operator — the statement after it is real
  assert.ok(isWriteStatement('SELECT 1 # 2; DROP TABLE t', 'postgres'));
  // T-SQL: `#tmp` is a temp table — the WHERE survives blanking
  assert.ok(!isUnfilteredWrite('DELETE FROM #tmp WHERE id=1', 'sqlserver'));
  assert.ok(isUnfilteredWrite('DELETE FROM #tmp', 'sqlserver'));
  // MySQL: `#` really does comment out the rest of the line
  assert.ok(!isWriteStatement('SELECT 1 # ; DROP TABLE t', 'mysql'));
});

test('dollar-quoted bodies blank only where the engine has them', () => {
  // PG: the `where` is string content — no excuse for the missing WHERE
  assert.ok(isUnfilteredWrite('UPDATE t SET body = $$ where $$', 'postgres'));
  assert.ok(!isWriteStatement('SELECT $$ into $$ FROM t', 'postgres'));
  // MySQL: `$a$` is identifier text; the DROP between two of them is live
  assert.ok(isWriteStatement('SELECT 1 $a$; DROP TABLE t; SELECT 1 $a$', 'mysql'));
  assert.ok(!isWriteStatement('SELECT $a$ FROM t', 'mysql'));
});

test('PG SET of the driver read-only backstop is a write', () => {
  assert.ok(isWriteStatement('SET default_transaction_read_only = off', 'postgres'));
  assert.ok(isWriteStatement('SET transaction_read_only = on', 'postgres'));
  assert.ok(isWriteStatement('SET SESSION default_transaction_read_only TO off', 'postgres'));
  assert.ok(isWriteStatement('set local transaction_read_only = on', 'postgres'));
  assert.ok(isWriteStatement('SET  SESSION   transaction_read_only=off', 'postgres'));
  // ordinary session settings stay reads
  assert.ok(!isWriteStatement("SET work_mem = '64MB'", 'postgres'));
  assert.ok(!isWriteStatement('SET SESSION statement_timeout = 1000', 'postgres'));
  // PG-only rule — other engines have no such backstop here
  assert.ok(!isWriteStatement("SET SESSION sql_mode = 'x'", 'mysql'));
});

// The flip spellings that hide from blanked text (mirrors
// pg_set_readonly_quoted_and_characteristics_spelling_is_a_write in
// sqlguard.rs): a QUOTED GUC name is erased by blanking, and SET SESSION
// CHARACTERISTICS never names the GUC at all.
test('PG read-only backstop flip via quoted/dotted GUC or CHARACTERISTICS is a write', () => {
  const writes = [
    // quoted GUC names — GUC lookup is case-insensitive even quoted
    'SET "transaction_read_only" = off',
    'SET "TRANSACTION_READ_ONLY" = off',
    'SET SESSION "default_transaction_read_only" TO \'off\'',
    'set local "transaction_read_only" = on',
    // dotted spellings — a custom placeholder is not the real GUC, but
    // doubt blocks (safe side)
    'SET foo."transaction_read_only" = off',
    'SET "foo".transaction_read_only = off',
    'SET "foo"."default_transaction_read_only" = off',
    // SET SESSION CHARACTERISTICS AS TRANSACTION … READ WRITE
    'SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE',
    'set session characteristics as transaction read write',
    'SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL SERIALIZABLE, READ WRITE',
    'SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE, DEFERRABLE',
    // behind comments and stacked behind a read
    'SET /* x */ SESSION CHARACTERISTICS AS TRANSACTION READ WRITE',
    '-- lead\nSET "transaction_read_only" = off',
    'SELECT 1; SET "transaction_read_only" = off',
    'SELECT 1; SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE',
  ];
  for (const sql of writes) assert.ok(isWriteStatement(sql, 'postgres'), sql);
});

test('PG read-only backstop neighbors stay reads', () => {
  const reads = [
    'SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY',
    'SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL SERIALIZABLE',
    'SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL READ COMMITTED',
    'SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY, DEFERRABLE',
    'SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY',
    'SET search_path = public',
    'SET "search_path" = \'read write\'',   // quoted GUC, value names the words
    'SET "my ext"."read write" = \'x\'',    // quoted custom GUC named like the mode
    "SET TIME ZONE 'UTC'",
    "SELECT 'SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE'",
    'SELECT 1 -- SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE',
    "SET work_mem = '64MB'",
    'SET SESSION statement_timeout = 1000',
  ];
  for (const sql of reads) assert.ok(!isWriteStatement(sql, 'postgres'), sql);
  // non-PG engines never take this branch
  assert.ok(!isWriteStatement('SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE', 'mysql'));
  assert.ok(!isWriteStatement('SET "transaction_read_only" = off', 'mysql'));
});

// ── TS↔RS divergence fixes ──────────────────────────────────────────────────

test('isWriteStatement splits on ; — a write behind a leading SELECT', () => {
  assert.ok(isWriteStatement('SELECT 1; UPDATE t SET a=1 WHERE id=2'));
  assert.ok(isWriteStatement('SELECT 1; DROP TABLE t'));
  assert.ok(!isWriteStatement('SELECT 1; SELECT 2'));
  assert.ok(!isWriteStatement("SELECT '; DROP TABLE t'"));   // inside a string
  assert.ok(!isWriteStatement('SELECT 1 -- ; DROP TABLE t')); // inside a comment
  assert.ok(!isReadFamilyStatement('SELECT 1; UPDATE t SET a=1 WHERE id=2'));
});

test('keyword sync: ClickHouse detach/attach/exchange/system + cleanup', () => {
  assert.ok(isWriteStatement('DETACH TABLE t'));
  assert.ok(isWriteStatement('ATTACH TABLE t'));
  assert.ok(isWriteStatement('EXCHANGE TABLES a AND b'));
  assert.ok(isWriteStatement('SYSTEM SHUTDOWN'));
  assert.ok(isWriteStatement('CLEANUP'));
  // …and the dangerous-DDL border learned detach/exchange + the SYSTEM half
  assert.ok(isDangerousDdl('DETACH TABLE t'));
  assert.ok(isDangerousDdl('EXCHANGE TABLES a AND b'));
  assert.ok(!isDangerousDdl('ATTACH TABLE t'));
  assert.ok(isDangerousDdl('SYSTEM SHUTDOWN'));
  assert.ok(!isDangerousDdl('SYSTEM FLUSH LOGS'));
  // reads stay reads
  assert.ok(!isWriteStatement('SELECT detach FROM t'));
  assert.ok(!isWriteStatement('SELECT * FROM system_config'));
});

test('EXPLAIN strips ALL option words before re-testing', () => {
  assert.ok(isWriteStatement('EXPLAIN ANALYZE VERBOSE DELETE FROM t'));
  assert.ok(isWriteStatement('EXPLAIN (ANALYZE, BUFFERS) UPDATE t SET a=1'));
  assert.ok(isWriteStatement('EXPLAIN FORMAT JSON DELETE FROM t'));
  assert.ok(!isWriteStatement('EXPLAIN ANALYZE VERBOSE SELECT * FROM t'));
  assert.ok(!isWriteStatement('EXPLAIN (ANALYZE, BUFFERS) SELECT * FROM t'));
});

test('H1: PostgreSQL E\'...\' / e\'...\' C-escape string literals are lexed like PG', () => {
  const bypass = String.raw`SELECT E'\''; SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE; DROP TABLE t; --'`;
  assert.ok(isWriteStatement(bypass, 'postgres'));
  assert.ok(isDangerousDdl(bypass, 'postgres'));
  assert.ok(isWriteStatement(String.raw`SELECT e'\\'; DROP TABLE t; --'`, 'postgres'));
  assert.ok(isUnfilteredWrite(String.raw`UPDATE t SET note = E'it\'s WHERE id = 1'`, 'postgres'));
  assert.ok(!isUnfilteredWrite(String.raw`UPDATE t SET note = E'it\'s' WHERE id = 1`, 'postgres'));
  assert.ok(!isWriteStatement(String.raw`SELECT E'it\'s; DROP TABLE t'`, 'postgres'));
  // Plain '...' on PG still does NOT backslash-escape.
  assert.ok(isWriteStatement(String.raw`'x\'; DROP TABLE t; --'`, 'postgres'));
});

test('H2: CTE SELECT ... INTO is caught across engines', () => {
  const sql = 'WITH c AS (SELECT 1 AS a) SELECT a INTO rogue_copy FROM c';
  for (const engine of ['postgres', 'sqlserver', 'duckdb', undefined]) {
    assert.ok(isWriteStatement(sql, engine), `missed CTE SELECT INTO on ${engine}`);
  }
  assert.ok(isWriteStatement('WITH c AS (SELECT 1 AS a) SELECT a INTO #tmp FROM c', 'sqlserver'));
  assert.ok(!isWriteStatement('WITH c AS (SELECT 1 AS a) SELECT a FROM c', 'postgres'));
});

test('H2: T-SQL semicolon-less batches and control-flow prefixes are guarded', () => {
  for (const sql of [
    'SELECT 1\nDELETE FROM dbo.orders',
    '(SELECT 1)\nDELETE FROM dbo.orders',
    'IF 1 = 1 DROP TABLE dbo.orders',
    "IF OBJECT_ID('dbo.orders', 'U') IS NOT NULL TRUNCATE TABLE dbo.orders",
    'DECLARE @x INT = 1\nDELETE FROM dbo.orders',
    'WHILE @i < 10 UPDATE dbo.orders SET a = 1',
    "BEGIN EXEC sp_executesql N'DELETE FROM dbo.orders' END",
    'SELECT 1\nDENY SELECT ON dbo.orders TO public',
    "SELECT 1\nBACKUP DATABASE shop TO DISK = 'x.bak'",
    "SELECT 1\nRESTORE DATABASE shop FROM DISK = 'x.bak'",
    'SELECT 1\nRECONFIGURE WITH OVERRIDE',
    'SELECT 1\nDBCC FREEPROCCACHE',
    'DECLARE @x INT = 1\nSELECT @x INTO #tmp',
  ]) {
    assert.ok(isWriteStatement(sql, 'sqlserver'), `SqlServer write missed: ${sql}`);
  }

  for (const ddl of [
    'IF 1 = 1 DROP TABLE dbo.orders',
    'SELECT 1\nTRUNCATE TABLE dbo.orders',
    'DECLARE @x INT = 1\nALTER TABLE dbo.orders DROP COLUMN c',
    'SELECT 1\nDENY SELECT ON dbo.orders TO public',
    "SELECT 1\nRESTORE DATABASE shop FROM DISK = 'x.bak'",
    'CREATE OR ALTER PROCEDURE dbo.p AS SELECT 1',
  ]) {
    assert.ok(isDangerousDdl(ddl, 'sqlserver'), `SqlServer dangerous DDL missed: ${ddl}`);
  }
  assert.ok(!isDangerousDdl('CREATE PROCEDURE dbo.p AS BEGIN DROP TABLE #tmp END', 'sqlserver'));

  for (const unfilt of [
    'DECLARE @x INT = 1\nDELETE FROM dbo.orders',
    'IF 1 = 1 UPDATE dbo.orders SET a = 1',
    'SELECT 1\nDELETE FROM dbo.orders',
    'DELETE FROM dbo.orders\nSELECT 1 WHERE 1 = 1',
    'UPDATE dbo.orders SET a = 1\nUPDATE dbo.orders SET b = 2 WHERE id = 1',
    'UPDATE dbo.orders SET [where] = 1',
  ]) {
    assert.ok(isUnfilteredWrite(unfilt, 'sqlserver'), `SqlServer unfiltered missed: ${unfilt}`);
  }
  assert.ok(!isUnfilteredWrite('DECLARE @x INT = 1\nDELETE FROM dbo.orders WHERE id = @x', 'sqlserver'));
  assert.ok(!isUnfilteredWrite(
    'MERGE INTO dbo.t USING dbo.s ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v WHEN NOT MATCHED BY SOURCE THEN DELETE',
    'sqlserver',
  ));
  assert.ok(!isUnfilteredWrite(
    "IF OBJECT_ID('dbo.c') IS NULL CREATE TABLE dbo.c (pid INT REFERENCES dbo.p(id) ON DELETE CASCADE)",
    'sqlserver',
  ));

  // Pure T-SQL read batches, bracketed identifiers, @vars, #temp names,
  // OFFSET/FETCH pagination and MERGE JOIN hints stay reads.
  for (const readSql of [
    'DECLARE @x INT = 1\nSELECT @x',
    'SET NOCOUNT ON\nSELECT * FROM dbo.orders ORDER BY id OFFSET 0 ROWS FETCH NEXT 50 ROWS ONLY',
    'SELECT * FROM dbo.a INNER MERGE JOIN dbo.b ON a.id = b.id OPTION (MERGE JOIN)',
    "DBCC SHOW_STATISTICS('dbo.orders', 'PK_orders')",
    'SELECT [update], [delete], [drop], [into] FROM [create]',
    'DECLARE @update INT = 1, @drop INT = 2\nSELECT @update + @drop FROM #delete',
  ]) {
    assert.ok(!isWriteStatement(readSql, 'sqlserver'), `false positive on T-SQL read: ${readSql}`);
    assert.ok(!isDangerousDdl(readSql, 'sqlserver'), `false DDL on T-SQL read: ${readSql}`);
    assert.ok(!isUnfilteredWrite(readSql, 'sqlserver'), `false unfiltered on T-SQL read: ${readSql}`);
  }
});

// ── Cross-tier conformance vectors (shared with src-tauri/tests/sqlguard_conformance.rs)

test('shared sqlguard-vectors.json conformance fixture matches TS guard 100%', () => {
  const fixturePath = join(ROOT, 'tests/fixtures/sqlguard-vectors.json');
  const parsed = JSON.parse(readFileSync(fixturePath, 'utf8')) as SqlGuardVectorFile;
  assert.equal(parsed.version, 1);
  assert.ok(parsed.vectors.length >= 50, `expected >= 50 vectors, got ${parsed.vectors.length}`);

  const seenIds = new Set<string>();
  const seenEngines = new Set<string | null>();

  for (const vec of parsed.vectors) {
    assert.ok(!seenIds.has(vec.id), `duplicate vector id: ${vec.id}`);
    seenIds.add(vec.id);
    seenEngines.add(vec.engine);

    const engine = vec.engine ?? undefined;
    const label = `[${vec.id}] (engine=${String(vec.engine)}) sql=${JSON.stringify(vec.sql)}`;
    assert.equal(isWriteStatement(vec.sql, engine), vec.is_write, `isWriteStatement mismatch for ${label}`);
    assert.equal(isDangerousDdl(vec.sql, engine), vec.is_dangerous_ddl, `isDangerousDdl mismatch for ${label}`);
    assert.equal(isUnfilteredWrite(vec.sql, engine), vec.is_unfiltered_write, `isUnfilteredWrite mismatch for ${label}`);
  }

  for (const requiredEngine of ['mysql', 'postgres', 'sqlite', 'clickhouse', 'duckdb', 'sqlserver', 'parquet', null]) {
    assert.ok(seenEngines.has(requiredEngine), `conformance fixture missing coverage for engine=${String(requiredEngine)}`);
  }
});
