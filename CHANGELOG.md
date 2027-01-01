# Changelog

All notable changes to TxUI. Format: [Keep a Changelog](https://keepachangelog.com);
this project follows semantic versioning.

## [1.7.0] - 2027-01-01

### Added

- **Cross-tier SQL write-guard conformance suite (106 vectors)** — shared `tests/fixtures/sqlguard-vectors.json` now verifies identical `is_write`, `is_dangerous_ddl`, and `is_unfiltered_write` decisions across both Rust (`sqlguard_conformance.rs`) and TypeScript (`sqlGuard.test.ts`) for all 9 engines and dialect edge cases.
- **Native Rustls TLS for Redis** — enabled `tokio-rustls-comp` on the `redis` crate so `rediss://` standalone, Cluster, and Sentinel TLS modes work end-to-end without native OpenSSL.
- **DuckDB multi-result-set execution** — multi-statement DuckDB scripts now emit independent `result_sets` with their own column schemas while enforcing global `max_rows` and 64 MiB result byte caps, matching MySQL, PostgreSQL, SQLite, and SQL Server.
- **Per-panel & per-workspace error isolation** — added inline resettable `ErrorBoundary` wrappers around each workspace and lazy tool panel so an exception in one panel can be retried without reloading the whole application.
- **GitHub Actions CI workflow** — added `.github/workflows/ci.yml` running `npm audit --audit-level=high`, ESLint, TypeScript + Vite build, Node unit tests, `cargo test`, and `cargo clippy --all-targets` on pushes and pull requests, plus a frontend lint + test gate on release builds.

### Changed

- **Backend and frontend architectural modularization** — decomposed `history.rs` (now using `PRAGMA user_version` transactional migrations, 4-connection WAL pooling, `foreign_keys = ON`, `busy_timeout`, and composite `audit_log`/`multi_run_results` indexes), `commands/history.rs`, `commands/migration.rs` (unified rehearsal/deployment runner), `commands/query_lab.rs` (unified `LabConnection` & job audit tracking), `commands/datagen.rs`, `ConnectionForm.tsx` (78 `useState` hooks consolidated into a typed `useReducer`), `SqlEditor.tsx`, and `QueryTabs.tsx`. Extracted a single canonical typed cell/JSON SHA-256 encoder (`canonical.rs`) shared by Refresh and Query Lab, a unified `MultiSetCollector` for MySQL/PostgreSQL/SQLite, a shared Galera `fan_out_nodes` helper, a typed `appEvents` bus with deterministic session-mount queuing, a centralized `src/api/tauri.ts` IPC facade, and a cached `paletteCatalog` loader (including PostgreSQL materialized views).
- **React 19 render & store performance** — memoized `GridSettingsProvider`, `FastGrid`, `QueryTabs`, `SchemaTree`, and `Sidebar`; converted `sessionPrivileges`, `serverFlavors`, and `duckdbSpatial` to leak-free per-session `useSyncExternalStore` subscriptions; stabilized `useSyncExternalStore` subscribe closures across all remaining stores; preserved `SchemaTree` state on collapse; moved `vite.config.ts` to Vite 8's `codeSplitting` with zero build deprecation warnings.
- **Cross-platform test portability** — fixed Windows `fileURLToPath` path handling across 13 test files, CRLF parsing in `changelog.ts`/`sync_version.mjs`, 21 locale-dependent number-formatting assertions, clean-clone handling of gitignored local docs, and Windows MSVC ComCtl32 v6 manifest linking for Rust integration tests.

### Fixed

- **Database driver & execution correctness** — fixed MongoDB `SslMode::Preferred` falling back to plaintext (`tls = false`) instead of retrying TLS; fixed ClickHouse `statement_timeout_secs = Some(0)` staying explicitly unbounded instead of clamping to 1 second; preserved secondary `result_sets` metadata in `stream_result_pages` headers; added `FORMAT JSON` to PostgreSQL measured `EXPLAIN` in Query Lab; allowed `migration_rehearsal_cleanup` to clean orphaned scratches after disconnect/restart via verified `session_id`; clamped parallel `datagen` writers to `pool_max - 1` so default 4-connection pools never starve; fixed DuckDB Quack tokens containing `"; "`; fixed Parquet `cell_cmp` total ordering on `"NaN"` (preventing release aborts) and symlink-safe dataset walks; reset Parquet cancel flags before `browse_table`; honored `include_idle` on PostgreSQL and SQL Server `kill_candidates`; preserved `r.truncated` in `multi_exec` and applied `query_deadline` to `panel_query` and `multi_exec`; fixed DST fall-back row loss in `incident_timeline`; and gracefully closed one-shot `ping`/`probe` pools.
- **Concurrency, async runtime & memory bounds** — stopped holding the global `tx_conns` write lock across pool acquisition and network I/O; switched `TxConnMap` to `Mutex<Option<TxConn>>` for deterministic pool-safe teardown; moved SQL Server `explain_xml` and `kill_candidates` onto dedicated `aux_connect` connections; enforced 64 MiB `MAX_RESULT_BYTES` uniformly across SQLite, DuckDB, MongoDB, Redis, and Parquet; capped `replay_cache` to 8 recordings and bounded `ensure_series` against live-appended rows; registered Refresh source/target server kill handles and hoisted mask preparation + hashing onto `spawn_blocking`; offloaded sync crypto, storage, Parquet `run_guarded`, Replay ZSTD decode, large ClickHouse JSON decoding, Query Lab rewrite hashing, and history fingerprinting onto `spawn_blocking`; fixed `pglisten` registration races, `ch_kills` cleanup, `galera_adopt_members` rollback, and `galera_consistency_check` full-scan timeouts.
- **Frontend lifecycle & multi-session isolation** — fixed the `<StrictMode>` `onDragDropEvent` listener leak in `App.tsx`, scoped ClickHouse progress pruning and `dbgui:reveal-object` by `sessionId`, gated bookmark shortcuts by `isActive`, retried `hydrateFolderMeta` after Safe Vault unlock, moved render-body `invoke`/ref writes into `useEffect`, and evicted per-session `DataGenPanel` and `cursorStore` entries on close.

### Security

- **SQL & Redis guard hardening** — closed five `sqlguard` bypasses in both Rust and TypeScript: MariaDB `/*M!...*/` executable comments, MySQL `--` non-whitespace comment syntax, PostgreSQL/DuckDB identifier-attached and digit-leading `$tag$` dollar quotes, PostgreSQL `SET TRANSACTION`/`BEGIN`/`START TRANSACTION READ WRITE` and `set_config` read-only escapes, and T-SQL `CREATE`-prefixed batch prod-border bypasses; added MySQL `BINLOG`, ClickHouse `RESTORE`/`BACKUP`/`UNDROP`, DuckDB `EXPORT`/`CHECKPOINT`/`COPY ... TO`, `COPY ... TO PROGRAM`, `EXPLAIN ANALYZE` unfiltered DML, and PostgreSQL `DO $$` guards; failed closed when a live session lacks guard metadata; tightened `redisguard` + `redisWrite.ts` (`PUBLISH`/`SPUBLISH`, `MEMORY PURGE`, `AUTH`/`HELLO`/`SELECT`/`QUIT`, `FUNCTION RESTORE`, `CLUSTER` destructive ops, `CLIENT PAUSE`/`KILL`, `SAVE`).
- **Import, secret-pinning, SSH, IAM, AI & credential boundaries** — hardened `ConnectionConfig::sanitize_import()` (`init_sql`, local key/cert paths, `trust_server_cert`, `enable_cleartext_plugin`, `prod_allow_*`, read-only overrides), `ssh_secret_pin_matches()` (`ssh_jump`, `ssh_accept_new_host`, `ssh_key_path`), `db_secret_pin_matches()` (`ssl_ca_path`, `extra_params`, `init_sql`, `enable_cleartext_plugin`), `valid_session_param`, and `init_sql` read-only/prod enforcement; fixed ClickHouse `set_session_db` SQL injection via bound parameters; validated identifiers and `CREATE TABLE` DDL in `datagen`, `csv_import`, `query_lab`, and `refresh` (`sqlparser` AST); fixed `ssh_host_key_probe` option injection (`--` + post-unbracket check) and pinned SSH `-L` forwards to `127.0.0.1:`; validated Google OAuth `token_uri` (`https://` + host allowlist + no redirects) and `gsheets` `spreadsheet_id`; blocked link-local and cloud-metadata SSRF (`169.254.0.0/16`, `fe80::/10`, `fd00:ec2::254`, `metadata.google.internal`) in `ai_complete`; hardened `password_exec`, `dump.rs`, `connimport.rs`, `importconv.rs` (ZIP/dimension/size caps), `sqlscript.rs` (4 GiB uncompressed cap), `srvlog.rs` (Windows reserved names & serialized rotation), and `secretstore` (plain-mode mutex, unique `0o600` temp files, `Zeroizing` secret buffers).
- **Dependency security audit cleared** — resolved all 9 fixable RustSec/OSV crate advisories (`calamine 0.41`, `serde_json 1.0.158`, `jsonwebtoken 12` with `rust_crypto`, `zbus 5.19.3`, `zvariant 5.15.3`) and all 6 `npm audit` vulnerabilities (`vite 8.4.6`, `cross-spawn 7.1.2`, `minimatch 11.0.33`, `js-yaml 4.3.3`, `semver` → 0 vulnerabilities).

## [1.6.1] - 2026-11-27

### Changed

- **Pinned Rust toolchain upgraded to 1.100.0 and zero-warning Clippy baseline** — `rust-toolchain.toml` now pins Rust `1.100.0` across macOS, Windows and Linux (keeping bundled SQLite locked at `3.54.1` via `Cargo.lock`), and all 106 library and test `cargo clippy --all-targets` lints have been cleared so `cargo clippy --all-targets -- -D warnings` passes cleanly on all targets.
- **DuckDB `json` extension is statically linked and local extension auto-install is disabled** — `duckdb-rs` now compiles with `features = ["bundled", "parquet", "json"]` and sets `autoinstall_known_extensions = false` on local `:memory:`, `.duckdb` and Parquet dataset sessions across macOS, Windows and Linux. `VARIANT` decoding and Parquet dataset JSON exports work completely offline with zero outbound extension downloads, while explicit `quack` loading on remote Quack connections remains unchanged.

### Fixed

- **Script transaction tracking, failure handling and savepoint rollback** — `QueryTabs` now updates `txOpenRef` synchronously inside `setTxMode` instead of waiting for a passive effect, fixing false `could not open a transaction` errors on `BEGIN`, preserving PostgreSQL per-statement savepoints inside explicit script transactions, and preventing false `NOT COMMITTED` summaries after `COMMIT`. `beginTx` and `endTx` now return explicit outcomes routed through `scriptErrorMode` (`stop` / `ask` / `ignore`) so failed `BEGIN` statements never continue in autocommit and failed `COMMIT` statements are reported as errors. `txEffect` strips leading comments/literals and excludes `ROLLBACK [WORK|TRANSACTION] TO [SAVEPOINT]` and `AND CHAIN` from transaction-ending statements.
- **MySQL manual-commit connections always restore `autocommit = 1` before returning to the pool** — ending a manual transaction (or failing during `BEGIN` after `SET SESSION autocommit = 0`) now restores `SET SESSION autocommit = 1` before returning the connection to `MySqlPool`, or closes/detaches the physical connection if `COMMIT`/`ROLLBACK` or the reset failed without implicitly committing an aborted rollback.
- **Non-tab `tabId: 0` queries no longer spuriously cancel one another** — `execute_query` now mints a unique per-invocation cancel key when `tabId == 0`, and `race_query` / `panel_query` only treat an explicit `Ok(())` cancel signal (never a dropped `oneshot::Sender`) as user cancellation.
- **Sidebar Reconnect, session close actions and `scriptAsk` lifecycle** — `App.tsx` now reads and updates `activeSessionRef` and `replayInfoRef` synchronously during `dbgui:reconnect` and `closeSession` so reconnected workspaces stay active (`isActive={true}` for shortcuts, panel toggles and Command Palette). `File → Close Connection` and tab context-menu `Disconnect` now route through `handleCloseSession` (`CloseTabConfirm`), `duplicateSession` preserves `filePath` for file-backed engines, `duplicate_connection` copies stored SSH passwords alongside DB passwords, and closing or cancelling a tab paused at `ScriptErrorDialog` resolves `scriptAsk` cleanly.
- **Cross-session Safe Operations handoffs, stale-spec guards and MariaDB `time_window` predicates** — `dbgui:generate-instead` now focuses the target session in `App.tsx` and delivers cleanly to inactive target `QueryTabs` instances without double-opening. `QueryLabPanel` validates `spec_sha256` on `captureBaseline`, `captureHypopg` and all active-evidence selectors, registers running Lab jobs in `tabActivity`, and issues best-effort server-side `KILL QUERY` / `pg_cancel_backend` before `cleanup_scratch` on cancel or timeout. `EnvironmentRefreshPanel` formats `CONVERT_TZ` UTC instants without ISO `'T'`/`'Z'` so MariaDB `time_window` policies match MySQL, validates `source.readOnly` / `!target.readOnly` up front in the UI, revokes confirmation when an endpoint disconnects, and registers `tabActivity` across source/target sessions with unconditional `finally` cleanup across Refresh, Migration Cockpit and SQL Script Runner.
- **Engine-aware SQL splitting, bind variables, `FETCH FIRST` limits and `INSERT` export** — `sqlSplit`, `sqlVars` and `queryLabSpec` now honor per-engine `#` comment, `\` / PostgreSQL `E'...'` escape, `$tag$` dollar-quote, `[...]` bracketed identifier, PostgreSQL array-slice (`arr[1:n]`) and `jsonb` `?`/`?|`/`?&` rules across PostgreSQL, SQL Server, SQLite, DuckDB and MySQL. `useQueryRunner` filters trailing comment-only chunks after `;` so MySQL and ClickHouse never fail with `Query was empty`, `applyDefaultLimit` recognizes SQL-standard `FETCH FIRST` / `FETCH NEXT`, and `toInsertStatements` quotes dotted `schema.table` names per segment and emits `1`/`0` boolean literals on SQL Server.
- **FastGrid zero-row selection, staged cell edits, SqlEditor jumps and schema-completion caches** — `FastGrid` and `ResultGrid` guard `⌘A`, `Shift+Enter` and selection aggregates when zero rows are displayed and clamp selection when filtered rows shrink; staged cell edits preserve `''` versus `null` and serialize JSON objects cleanly. `SqlEditor` gates `dbgui:goto-line-number` and `dbgui:goto-range` to the active/target tab and verifies document identity across async refactorings (`formatDocument`, `expandStarCommand`, `renameSymbolCommand`). `useSchemaCompletions` clears `indexCache`, `routineCache` (keyed by current database) and `varsCache` on refresh and DB switches without caching transient rejections.
- **Multi-byte UTF-8 and bounds safety, SSH cleanup and UI scaling** — fixed non-ASCII UTF-8 byte-offset slicing in ClickHouse `parse_mv_target`, MySQL/Redis Tuner query truncation, CSV timestamp preview and Datagen `cardExpiry`, plus `id <= 0` cursor pagination and bounds clamping in Dolphie replay. `SshTunnel` now sets `kill_on_drop(true)`, kills timed-out child processes and cleans up `0700` `SSH_ASKPASS` helper scripts via an RAII drop guard on macOS, Windows and Linux. Converted remaining bare HTML `font-size` rules in `App.css` and `tooltip.ts` to `--font-scale`, fixed `.unavail` hover tooltips on Process List, SQL Quality and AI actions, switched `smoke.ts` to portable `write_text_file`, and restored a swallowed `#[tokio::test]` attribute in `connections.rs`.

### Security

- **SQL write-guard parity and server-side safety-border hardening** — both `sqlguard.rs` and `sqlGuard.ts` now parse PostgreSQL `E'...'` escape strings, `WITH ... SELECT INTO` table creation, and SQL Server semicolon-less batches and `IF`/`ELSE`/`WHILE`/`BEGIN`/`DECLARE` prefixes identically. `tx_exec`, `optimizer_trace`, `explain_with_warnings`, `pg_copy_export`, `query_lab::validate_input`, `pg_notify`, `run_dump_tool`, `playground_spawn` (including SQL Server SSH tunnel routing and `has_open_transaction`) and `save_routine` now enforce session read-only, single-statement and production hard-limit guards before any execution or restore.
- **Migration rehearsal/deployment binding and identifier/literal hardening** — `migration_rehearsal_clone` strictly validates foreign-key `ON DELETE` / `ON UPDATE` actions (quoting PostgreSQL column lists), and `migration_scratch` persists the rehearsed `sql_sha256` with a unique `rehearsal_run_key` claim on `migration_deployment` so deployments match the exact rehearsed SQL once. ClickHouse browser metadata/value-counts now escape backslashes before quotes and build `WHERE` clauses structurally instead of slicing rendered SQL, and Datagen quotes `table` identifiers across all engines.
- **Safe Vault lock teardown and stored-secret endpoint pinning** — **Settings → Security → Lock now** (`vault_lock`) now closes all active database sessions and SSH tunnels, clears in-memory connection configurations, zeroizes cached `password_exec` tokens, and returns the UI to the unlock gate. Ad-hoc connection tests/database listings, Galera member polling and `ai_complete` now pin stored `secretstore` credentials to matching saved endpoints without following HTTP redirects or sending API keys over non-loopback plaintext HTTP.

## [1.6.0] - 2026-11-25

### Added

- **Native, session-scoped SQL runner for MySQL/MariaDB** — Data → SQL script accepts `.sql`, `.sql.gz`, `.sql.zst`, `.sql.xz`, `.sql.bz2`, `.sql.lz4`, `.zip`, `.tar.gz`, `.tar.xz` and `.tar.zst`, with exactly one SQL member required inside archives. It validates the complete local source before any write (compression/checksums/frame structure, incremental UTF-8, MySQL statement boundaries and `DELIMITER`, client-command rejection, statement limits and read-only/prod guards), then executes a second bounded streaming pass sequentially on one dedicated physical connection. XZ and Zstd decoder memory is capped, and LZ4 receives independent truncation/end-marker validation. No external client, shell, decompressed temporary file or second SSH tunnel is used on macOS, Windows or Linux; an already connected SSH-backed session reuses its existing tunnel. The panel exposes source/uncompressed bytes, statement counts and source lines, per-statement timing/outcome, rows affected, backend id and final status. Cancellation reaches the running statement; failures and cancellation state plainly that committed work is not rolled back.
- **Exact Safe Environment Refresh verification** — the existing MySQL/MariaDB executor verifies selected/committed/target counts and explicit FK orphans, then re-reads each committed batch and compares canonical key-ordered masked rows with typed, length-delimited SHA-256 chunk/final hashes. NULL, empty, decimal scale and raw binary remain distinct; duplicate keys and non-exact JSON numbers fail closed. Generated/float/unknown columns are reported unverified, and the panel separates verified, partial, disabled and failed coverage. Live MySQL 8.4 and MariaDB 11.8 tests include clean copies and deliberate content/count/FK mutations.
- **Refresh reports and guarded datagen handoff** — Export report .md writes deterministic Markdown with spec/catalog hashes, cutoff semantics, requested/closure/final counts, masks, committed scope, throughput and verification coverage/failures without seeds, constants, credentials, row values or terminal error prose. Generate instead validates a versioned payload for the exact target session, maps safe constant/fake/preserve generators, refuses source-dependent or relationally unsafe masks, and populates the existing datagen editor for review only. Wrong-session/tampered events and handoffs into active runs are rejected; nothing generates or inserts automatically.
- **Mixed-policy Refresh is proven end to end** — a disposable MySQL 8.4/MariaDB 11.8 fixture combines full countries, last-7-day orders, last-24-hour events, a soft customer limit, an audit sample and predicate-filtered notes. It commits 11 requested + 2 FK-closure = 13 rows with exact content/count/FK verification and the correct older order/customer. The real-Chromium gate completes the same panel journey on Ayu Dark/Light at 1600×1000 and 1100×760, then repeats after full reload with explicit inert-panel revival and zero automatic execution.
- **Query Optimization Lab experiment contracts** — a read-only editor now validates versioned experiments with one SELECT/read-only WITH statement, database, concrete named parameters, index/rewrite/setting candidates, bounded warmup/repetition/timeout/threshold settings, evidence requirements and scratch identity. Writes, multi-statements, unresolved parameters, unsupported engines and unsafe modes fail before invocation. Estimate mode is plan/cost only; measured mode requires timing and an exact writable non-production scratch target, with result equality for rewrites. Validation resolves safe SQL locally but performs no database action; baseline capture remains Q1.2.
- **Guarded Query Lab baselines** — `query_lab_baseline` captures plain estimated plans and optional measured plans on one dedicated connection. Measured plans are always labelled EXECUTED QUERY, timeouts use dialect-specific guards plus a client deadline, previous timeout state is restored and the connection closes on every exit. Responses include engine/version, backend ID, relevant settings and explicit cache observations without cache-control claims. Live estimated, measured, timeout and write-refusal tests pass on MySQL 8.4, MariaDB 11.8 and PostgreSQL 18; mounted estimate/executed rendering and cleanup evidence are covered too.
- **Incompatible Query Lab evidence contracts** — hypothetical indexes are restricted to PostgreSQL plan/cost evidence, while only real scratch indexes may produce measured runtime. Frontend and Rust both reject estimate+real and measured+hypothetical before acquisition. Baseline responses and the panel expose index evidence mode and comparison policy, preventing hypothetical runtime claims.
- **PostgreSQL HypoPG candidate estimates** — Query Lab now runs the complete hypothetical-index lifecycle on one detached connection: initial reset, plain baseline/candidate EXPLAIN, final reset, timeout restoration and close. Costs, deltas, created/used indexes, verdict and cleanup are visible; lower cost is an improvement verdict only when the planner actually uses the candidate. No query execution or measured runtime is involved. Disposable PostgreSQL 18 + HypoPG 1.4.5 tests prove six failure paths with no leftover definitions and concurrent-Lab isolation.
- **Real-index Query Lab candidates on Migration scratch** — measured index experiments bind an active Migration scratch by run key, exact identity and generated name. TxUI executes baseline and candidate read-only queries on one detached connection, creates only a generated scratch index, reports lock-wait-plus-rebuild wall time and actual usage, then drops the index, restores timeout, closes and invokes Migration cleanup after success, error or cancellation. Identity mismatches neither execute nor clean an unverified scratch; cleanup failures remain visible for retry. Live MySQL 8.4, MariaDB 11.8 and PostgreSQL 18 matrices pass, and the mounted journey proves selection, execution labels and cleanup. Structure-only clones do not justify a production-runtime verdict.
- **Canonical Query Lab rewrite correctness** — measured rewrites execute both read-only queries and compare complete typed results with strict ordered columns and explicit ordered/multiset row policy. Duplicates, NULL versus empty, exact decimals and PostgreSQL BYTEA are handled; lossy floats, ambiguous MySQL binary, truncation and over-budget results return `unverified`, never equality. Evidence contains metadata, observed counts and SHA-256 only. Live MySQL 8.4, MariaDB 11.8 and PostgreSQL 18 matrices pass equality, differences, order, budgets, cancellation and cleanup.

- **Bounded alternating Query Lab benchmarks** — equal rewrite candidates can run 0–10 warmups and 1–30 repetitions per side with alternating baseline/candidate order. Statements are fully drained without retaining result rows, with server/client deadlines and between-run/in-flight cancellation. Raw pair timings, arrays, median/p95/min/max, hashes and cleanup are visible; invalid results never reach timing and no verdict is inferred. Live MySQL 8.4, MariaDB 11.8 and PostgreSQL 18 matrices pass.

- **Noise-aware Query Lab verdicts** — raw baseline samples now define a baseline-on-baseline noise floor. Improved/regressed requires a median delta beyond both noise and the configured threshold with at least three matched pairs and equal hashes; index candidates must actually be used. Tiny/noisy deltas and one-shot index evidence stay inconclusive, while mismatched results are invalid. Pure statistics and mounted verdicts are covered without extra queries or a new command.

- **Query Lab runtime/plan correlation** — HypoPG and real-index results now correlate optional runtime with plan diff, cardinality errors, buffers and spill flags using the existing PostgreSQL/MySQL/MariaDB parsers. Missing metrics say not available rather than zero, measured/estimated mixing is refused, HypoPG planning time is not runtime, and timing-only benchmarks declare the gap. Pure dialect fixtures and the complete mounted journey pass.

- **Deterministic Query Lab reports** — Export report .md now includes exact mode, correctness, noise verdict, raw timing arrays and per-pair order, plan correlation, scratch/index lifecycle, cache caveats and SQL artifacts without timestamps, credentials or result rows. Golden and 30-pair/long-SQL tests pass, mounted exports inspect the real payload, and real Chromium verifies the complete report workflow on Ayu Dark/Light at 1600×1000 and 1100×760.

- **Guarded Query Lab → Migration handoff** — Create migration now emits only a used index artifact or an equal rewrite with strict `labEvidence` and an exact artifact hash. Migration Cockpit treats it as informational only and independently refuses hash mismatches before catalog/preflight; no target or proof phase is carried. Pure SQL/tamper tests and mounted event coverage prove the contract.

- **Complete live Query Lab journey** — a disposable PostgreSQL fixture now proves baseline, used and losing HypoPG candidates, three real scratch measurements with lower candidate median, invalid rewrite refusal and independent Migration preflight, with complete cleanup. Real measured plans expose optional microseconds to avoid false ties. Pure journey checks prove winning evidence enters `draft`, noisy evidence stays inconclusive and invalid rewrites are refused.

### Changed

- **Every-plugin interaction sweep** — `dev/panel_interactions.mjs` now opens every available plugin across the fixture engines and exercises each visible enabled button, text field, textarea, checkbox, radio and multi-option select from a fresh panel state. Clicks require observable mocked/native-plugin or DOM effects, edited values must stick, and browser errors or dead controls fail the run. The real-Chromium suite uses only Tauri mocks; deeper post-action workflows remain covered by their named interaction and live-database journeys.

- **One-command Safe Operations live verification** — `dev/safe_operations_live.sh` runs all 52 Migration Cockpit, Environment Refresh and Query Optimization Lab dbctl tests on tiny auto-destroyed MySQL 8.4, MariaDB 11.8 and PostgreSQL 18 fixtures, including the complete HypoPG journey. Real SELECT-only roles now prove zero unintended writes and honest cleanup failures under database privilege denial. Serial fixture execution prevents interference, per-group and exact 52-test summaries expose failures, and a repository contract test prevents live tests from silently escaping the matrix. The packaged smoke also checks the exact result column and value returned through the real backend.

- **Safe Operations workspaces are usable at real desktop sizes** — Migration Cockpit guides Review → Rehearsal → Deploy & verify, and Query Optimization Lab uses Query → Candidates → Run & evidence. Safe Environment Refresh now keeps Setup, Tables & masks and Review & run together in one scrolling window with independently collapsible sections; advanced limits, logs, JSON and proof details stay collapsed until needed. All three panels have responsive layouts, aligned full-size form controls and normally sized action buttons. Section changes preserve mounted form state and proof. Refresh is exercised in Ayu Dark/Light at 1600×1000 and 1100×760 with scrolling, overflow, control-size, collapse/reopen and screenshot checks.

- **External Dump / Restore is temporarily hidden** — its sidebar button and command-palette action are commented out until that workflow is properly tested. The implementation remains available in the repository; new MySQL/MariaDB script restores use the native session plugin instead.

### Fixed

- **Safe Operations workflow, editing and layout polish across Migration Cockpit, Environment Refresh and Query Lab** — shared `.op-panel` styles now reset inherited `.row-actions` padding/borders/backgrounds, align right-side toolbar actions and `×` cleanly at compact widths, and space stacked textarea labels cleanly on macOS, Windows and Linux. Migration Cockpit keeps Review findings visible until you click **Continue to Rehearsal**, restricts rehearsal sessions to the same connection required by native cloning, updates preflight status once deployment starts, and explains blocked controls with hoverable `.unavail` tooltips. Environment Refresh preserves input focus while editing table policies and mask rules, lets you edit multi-line schema mappings without fighting cursor resets, consumes target-empty preflight once a run starts, and reports `ETA 0 s (completed)` when finished. Query Optimization Lab adds explicit active-candidate selection so execution, reports and migration handoffs stay matched to the selected candidate, fixes parameter rename/add collisions, adds an explicit mode-evidence helper and local validation on entering Run & evidence, labels spec-only `setting` candidates honestly, separates proof action buttons, and formats percentage deltas cleanly. Verified with `renderSmoke.test.ts`, the MySQL/PostgreSQL panel interaction sweep, and Ayu Dark/Light Chromium harnesses at `1600×1000` and `1100×760`.

- **Refresh names the actual next action** — Run Refresh no longer always says to run target-empty preflight when catalog analysis, row-set planning or mask safety is the real blocker. Unavailable workflow buttons remain hoverable and focusable with the same reason enforced by their handlers, preflight explains its read-only behavior, and the optional Rust masking sample is no longer presented as mandatory. Real Chromium checks every blocked state through a complete run plus disclosure state preservation and a clean browser console.

- **Refresh identifies the actual missing target schema location** — catalog errors now name the selected source/target connection and explain that mapped schemas and matching empty tables must exist before Refresh; the Setup section states this before analysis. A same-name `nyc_taxi => nyc_taxi` regression proves that galera1 is read as source and mariadb118 as target without crossing sessions.

- **PostgreSQL deadlock counters never render NaN** — malformed or non-numeric counter values now display an em dash instead of leaking `NaN` into React, for both live and stored snapshots. The Locks & Deadlocks Chromium sweep passes with a clean browser console.

- **Query Lab names keep focus while typing** — parameter names and candidate IDs no longer act as their own React keys, so editing them does not remount the input after the first change. The every-plugin Chromium sweep reproduces the detached input and now passes the complete Query Optimization Lab control set.

- **Refresh preserves DECIMAL values and raw binary bytes** — verification exposed MySQL interpreting a hexadecimal DECIMAL string as its integer byte value (for example, synthetic `1.00` becoming `825110576.00`). Refresh now validates and emits exact numeric DECIMAL literals, and binary values carry an internal raw-byte envelope so non-UTF-8 payloads are copied and compared as bytes rather than ambiguous text. Clean and planted-mutation live tests pass on MySQL 8.4 and MariaDB 11.8.

### Security

- **Rust dependency audit cleared across all lockfiles** — upgraded `cookie` `0.18.2` → `0.18.3` (`RUSTSEC-2026-0594`), `url` `2.5.8` → `2.5.9` (`RUSTSEC-2026-0592`), and `parquet`/`arrow-*` `60.1.0` → `60.2.0` (`RUSTSEC-2026-0595` / `CVE-2026-125651`, preserving one unified Arrow `60.2.0` tree with `duckdb 1.20000.1`) in `src-tauri`, and refreshed the vendored `libduckdb-sys` and `sqlx-sqlite` lockfiles (`rustls`, `rustls-webpki`, `webpki-roots`, `arrow*`, `rustix`, `libsqlite3-sys`, `url`, `event-listener`, `spin`). `cargo audit` now reports zero vulnerabilities across all three Rust lockfiles on macOS, Windows and Linux.

- **CVE-2026-111497 / Broccoli2Shell is fixed in 1.6.0** — `libduckdb-sys` 1.20000.1 is vendored with upstream DuckDB PR #27791 applied verbatim to its Brotli decoder, and DuckDB's Parquet extension is statically linked so this patched decoder is always used without an extension download. Regression coverage checks the patched source and native `BLOCK_SWITCH` path, proves Parquet is statically linked, and round-trips a real Brotli-compressed Parquet file. All three desktops ship the patched binary; TxUI 1.5.3 and earlier binaries remain affected and should upgrade.

## [1.5.3] - 2026-11-04

### Added

- **Persistent, clickable statement-run proofs** — gutter timing tooltips ignore the ordinary tooltip timeout and remain open until the pointer leaves. Clicking a finished green or red marker copies its timestamp with three fractional-second digits, exact SQL, outcome and duration, with exact statement identity even when several fragments share one physical line. The existing plan badge keeps its separate action.
- **MySQL fork and cloud-platform metadata** — detection now distinguishes the SQL fork (MySQL/MariaDB/Percona) from Cloud SQL, AWS RDS, Aurora and AliSQL using server version/comment plus connection evidence. Hidden detected fields persist after probing, reset on edits/imports, and Server Info shows the label, including Aurora's own release version. `docs/MYSQL_FLAVORS.md` records current coverage and the remaining vendor-specific SQL and cloud-API workflows.

### Changed

- **Automatic update checks are opt-in** — TxUI no longer contacts the release service after launch or on a schedule by default. Settings → Updates adds a disabled-by-default automatic-check switch; when enabled, the first check runs one minute after launch and subsequent checks run every six hours. Check now remains available for an explicit manual check.
- **Editor bar cursor is thinner and configurable** — the default is now 1px instead of 2.5px. Settings → Editor offers 1, 1.5, 2, 2.5 and 3px widths, applying live to every editor; 2.5px preserves the previous appearance.

### Fixed

- **Cell drag-selection no longer resets on the first update** — memoize the laid-out column array passed to FastGrid so selection updates do not look like a new result. Single-result grids and every result-set tab preserve the drag origin and selected values; covered by mounted regressions and real Chromium pointer drags.
- **Selections survive result-set switching** — every result grid stays mounted with its own state, hiding only inactive panes while the external grid API follows the active one. Switching Result 1 → Result 2 → Result 1 preserves each selection and its values.
- **Hover tooltips no longer last forever or hide under the toolbar** — shared mouse-hover tips hide after 1 second by default and restore adopted native titles. Editor diagnostics and identifier hovers now prefer the space below the target, so first-line hints such as full-table-scan warnings and database details are not clipped by the editor toolbar. Settings → Appearance offers display times from 1 to 10 seconds.
- **Database roulettes refresh when opened** — the editor and schema-scoped panel selectors re-read the root schema on every open, so databases created after connection appear without reconnecting. Stale responses cannot overwrite a newer refresh. Database/schema names now resolve as databases during hover navigation: F12, Mod-L and command-click select the default database instead of incorrectly opening the table browser and failing with ERROR 1046. Mod-L adds a Mac-friendly alternative to F12 while table browsing stays unchanged. Qualified table names retain stable hover metadata after the default database changes, so selecting a database no longer makes table tooltips disappear.
- **Graphics follows the active result** — double-clicking a table exposes Graphics even when no SQL result exists. With both SQL and browsed-table results open, Graphics visualizes the active dataset instead of silently substituting the last SQL result; both entry points share one controlled browser-Graphics state.
- **Settings and connection-form layout fixes** — the Settings dialog fits its content up to the viewport height, top-anchored so tab changes do not re-center it, and its header drags like the connection editor. Clicking another tab or non-editing control clears stale text selection while inputs keep theirs. Editor preferences are split into four purpose-based secondary tabs — Visuals, Editing, Results and Execution — so every control fits without one long scrolling page or reserved blank space. Update-check results stay inline beside Check now. Cloud SQL IAM credential controls and the compact color palette retain their geometry. Both dialogs have compact outer/action spacing, Advanced groups size to their content, and a shared bottom-right handle resizes both dimensions within viewport bounds.
- **Query failures stay compact, dismissible and AI availability is honest** — server errors, actionable guidance and diagnostic actions use separate bounded regions instead of crushing the message into a viewport-height vertical strip. Go to error now translates the server's statement-relative line/position through the executed statement's buffer offset, so an error on line 7 no longer jumps to line 1. Fix with AI sits beside Go to error and Copy diagnostics, and a top-right × dismisses the panel. Fix with AI, editor AI commands and plan explanation share a live configuration check: when a required key is missing they stay visible but greyed with Settings → AI guidance and refuse activation. Saving or clearing a key updates every action immediately; local keyless providers remain available.
- **Statement gutter timings persist correctly across every run mode** — each single run carries its caret/selection anchor through CodeMirror's edit reconciliation instead of always using the statement's first line. Invisible skipped placeholders no longer overwrite a visible red or green result when several semicolon-separated fragments share one physical line, so running `State\nsystem user;` no longer hides the earlier `Host;` timing on the preceding line. Script and multi-line selection runs share one accumulator instead of wiping earlier outcomes: unrelated timings survive, the latest finished run wins, and statements skipped after a stop keep their previous marker.
- **Core UI interactions now have a real-browser release gate** — `dev/core_interactions.sh` drives single-cell and rectangular pointer selection, verifies highlighted and copied values across result switching, refreshes database options on open, checks Graphics for table-only and mixed SQL/browser results, verifies opt-in update scheduling, measures Settings tab fit, IAM geometry, palette size and Advanced layout, exercises pointer-driven Settings and connection-form resizing, reproduces compact syntax errors and AI availability transitions, and cleans up its Vite server and Chromium processes.

### Security

- **CVE-2026-111497 / Broccoli2Shell remains open in this release** — TxUI 1.5.3 still bundles DuckDB 2.0 with Brotli 1.1.0 and without the upstream `BLOCK_SWITCH` fix. DuckDB PR #27791 has now merged upstream, but that fix is not incorporated into this TxUI binary. Do not open untrusted Brotli-compressed Parquet through DuckDB or Parquet datasets: a malicious file could crash TxUI, corrupt memory or potentially execute code with the user's permissions. Re-encode with a patched tool to Snappy or Zstandard. Direct single-file Parquet inspection uses the safe Rust decoder and is unaffected; ordinary database connections and Rust HTTP clients do not expose this decoder. Updating Node.js, macOS, Homebrew or system Brotli protects local tooling only and does not repair the bundled binary. Details: [Broccoli2Shell advisory](https://broccoli2shell.com), [DuckDB PR #27791](https://github.com/duckdb/duckdb/pull/27791), [upstream Brotli fix](https://github.com/google/brotli/commit/0ed4268).

## [1.5.2] - 2026-11-02

### Added

- **Layered DDL and index-progress monitoring** — recognize the MySQL, MariaDB, PostgreSQL and SQL Server index/ALTER/maintenance dialect variants and report native phases, waits, worker stages, retries, final observed statistics and copyable diagnostics without inventing percentages. MariaDB exposes stage/current-stage/overall progress directly through `information_schema.PROCESSLIST` even with Performance Schema off; optional Performance Schema detail still merges when available. SQL Server combines resumable-operation percentages, online-index Extended Events and explicitly labelled per-operator estimates with request waits, CPU, I/O, DOP and memory. Ordinary offline or unreported operations remain honestly indeterminate.
- **Resumable online SQL Server rebuilds** — Maintenance can run eligible indexes with `ONLINE = ON, RESUMABLE = ON`, after checking server version/edition and refusing XML, disabled, filtered and legacy-LOB clustered indexes before execution.
- **MariaDB vector-index plan analysis and operation guidance** — measured plans identify vector indexes that avoid filesorts and explain missing bare distance ordering, LIMIT or matching vector indexes. Watch notes cover system versioning, UCA collation compatibility, row/page compression, rebuild and space-reclamation behavior, storage-engine-specific repair, and why `DATA_FREE` is not a universal fragmentation measurement.
- **Cloud SQL read-replica index watching and divergence counts** — `CALL mysql.addSecondaryIdxOnReplica(...)` is recognized as a replica-index control operation and watched through `mysql.cloudsql_replica_idx_status`, including queued, running, completed and failed jobs, retries, errors and ordinary InnoDB stages when a worker thread exists. Non-Cloud SQL instances disable the optional feed after one probe. Fleet index comparison now shows present/missing server counts alongside the existing direction: replica-only is informational for Cloud SQL, while primary-present indexes missing from a replica remain failover errors.
- **Complete multi-result-set browsing** — MySQL/MariaDB/Percona, PostgreSQL, SQLite and SQL Server preserve additional row sets, including identical column shapes, with per-set metadata and streamed-page identity. Row and 64 MiB limits remain global across all sets.
- **Persistent result-column layouts and actionable errors** — result headers support pin-left, hide, reorder and reset without breaking source-column mapping. Missing/ambiguous names, permissions, timeouts and syntax positions now offer deterministic next steps, object reveal, safe insertion and copyable diagnostics.
- **Guided SSH host-key enrollment** — the connection form scans public host keys without credentials, displays SHA256 fingerprints for independent comparison, and writes only the explicitly confirmed key to OpenSSH `known_hosts`. Host/port and key data are revalidated; IPv6 and OpenSSH security-key algorithms are supported; Unix permissions are 0700/0600 and Windows uses the per-user profile ACL. Automatic TOFU remains a separate opt-in on macOS, Windows and Linux with the OpenSSH client installed.
- **Safe workspace restoration** — SQL buffers now restore caret/main selection, scrolling, folds and active result view alongside the existing persisted split size. Plugin tabs return inert until explicit Refresh; no result rows, SQL execution, polling or jobs are restored automatically.
- **Tiny live watcher matrix** — auto-destroyed dbctl instances cover MySQL, Percona, MariaDB, PostgreSQL and DuckDB 2, including real lock waits, InnoDB stages, restricted-account visibility, multi-result sets, MariaDB native progress with Performance Schema off, vector indexes and compression. SQL Server has separate live multi-result and index-metadata checks.

### Fixed

- **Bound monitoring, process output, result memory and activity logs** — monitor queries share row caps, deadlines, cancellation and transaction-connection handling. MySQL/PostgreSQL/SQL Server decoded results and ClickHouse HTTP bodies have 64 MiB ceilings. OS/password-command output is bounded and timed-out children are killed. Server activity logs cap UTF-8 lines at 64 KiB and rotate at 16 MiB with one backup.
- **Identical-shaped result sets no longer merge** — MySQL, PostgreSQL and SQLite use end-of-set boundaries instead of relying only on column metadata, so repeated shapes remain independent.
- **Cross-platform checks no longer exhaust disk space** — the branch-build harness excludes `src-tauri/target` from its source copy instead of copying and then deleting it, copies only required frontend fixture assets, and one combined exit trap removes both locks and temporary work trees on success or failure.

### Security

- **SSH first-contact trust and import sanitization** — unknown hosts are refused by default, automatic TOFU is an explicit per-connection choice across tunnels/dumps/Galera tails, and changed known-host keys remain rejected. Plain, encrypted and vault imports strip password commands, auto-connect, server-log paths and imported SSH trust; the Security panel reports sanitized entries.
- **Dependency override** — `minimatch@^10.2.2` is pinned to `^11.0.1` and the lockfile is refreshed.
- **CVE-2026-111497 / Broccoli2Shell remains open in this release** — TxUI 1.5.2 still bundles DuckDB 2.0 with Brotli 1.1.0 and without the upstream `BLOCK_SWITCH` fix; the relevant DuckDB fix has not been incorporated. Do not open untrusted Brotli-compressed Parquet through DuckDB or Parquet datasets: a malicious file could crash TxUI, corrupt memory or potentially execute code with the user's permissions. Re-encode with a patched tool to Snappy or Zstandard. Direct single-file Parquet inspection uses the safe Rust decoder and is unaffected; ordinary database connections and Rust HTTP clients do not expose this decoder. Updating Node.js, macOS, Homebrew or system Brotli protects local tooling only and does not repair the bundled binary. Details: [Broccoli2Shell advisory](https://broccoli2shell.com), [DuckDB PR #27791](https://github.com/duckdb/duckdb/pull/27791), [upstream Brotli fix](https://github.com/google/brotli/commit/0ed4268).

## [1.5.1] - 2026-11-01

### Added

- **Branch-aware self-updates** — automatic patch/minor updates stay inside the current major branch, while a newer major remains available through an explicit **Upgrade to X.Y.Z** button. Update notices remain visible alongside branch downloads, and the download indicator keeps a stable width as percentages change.
- **Accessible documentation navigation and media** — every heading has a direct URL, every screenshot opens full-size in a new tab with a left click or the right-click menu, and the help theme switch selects matching Ayu Dark or Ayu Light captures. The website and help now use the TxUI penguin `.ico` favicon, and the README leads with a full-workspace Ayu Dark capture.
- **TxUI Mono and user-selectable code font** — a new OFL derivative of Victor Mono provides corrected Regular 400 metadata and stronger SQL punctuation. Settings → Appearance lets users choose the code/data font, with TxUI Mono as the default and existing alternatives retained. The derivative, modification notes and permitted use are documented in `FONT-LICENSES.md`.
- **Schema-grounded AI with provider presets** — Anthropic, Kimi, OpenAI, Ollama, LM Studio and custom endpoints share one tested completion path with editable presets and a connection test. Generate/explain/fix SQL and interpret execution plans using referenced-table types, keys, indexes, FKs, raw plan evidence and deterministic findings. The exact bounded metadata context is visible; no rows are sent. Hosted keys use the active secret store, local OpenAI-compatible servers may be keyless, and requests have real cancellation plus a 60-second timeout. AI SQL is reviewed, never auto-run. Provider and privacy behavior is portable across macOS, Windows and Linux.
- **Complete TxShell meta commands** — `\c`, `\explain`, `\watch`, `\ps`, `\kill` and `\tx` now use the existing session, plan, process, guarded-kill and pinned-transaction infrastructure. Watch is read-only, replaces its latest grid, avoids overlapping ticks and stops on errors or subsequent commands. A contract test prevents registered-but-unwired help entries. No new OS-specific dependency or platform exception was introduced.

### Fixed

- **TxShell inserts are transactional and destination-correct** — MySQL, PostgreSQL and SQL Server batches now use the shared pinned-connection transaction path instead of independent pooled `BEGIN`/INSERT/`COMMIT` calls. Existing manual transactions are joined without being committed, destination engine/connection metadata drives execution and audit, and other engines report possible partial application instead of promising atomicity. The Rust `diff` registry exclusion is also classified, restoring conformance.
- **TxShell result grids are visibly populated** — the bounded shell grid now uses a column flex layout, preventing the toolbar from rendering while the row viewport has zero height.
- **Updates install only the selected target** — the backend checks the requested version/channel manifest and rejects a different offer instead of allowing a second latest-release check to install an unselected major. Automatic-major preference now takes precedence when enabled; otherwise branch updates proceed without hiding the major offer.
- **Complete, readable help coverage** — all 37 tool panels render with concise summaries and key actions, every guide uses structured workflows, and all screenshots have both Ayu variants. The screenshot suite now includes populated MySQL DDL progress and PostgreSQL Workload examples.
- **Quoted system-table lint and spellcheck suppression** — `contenteditable` editors now receive explicit spellcheck/autocorrect suppression, and quoted qualified identifiers keep their names during diagnostics. `SELECT * FROM \`mysql\`.\`innodb_table_stats\` LIMIT 100` no longer marks the first backtick as an unknown table; useful full-scan/LIMIT hints remain intact.
- **Every script result opens as it completes** — each row-producing statement now opens its own grid instead of only selecting Result 1 at the end. Earlier results stay available, the newest result remains selected, and the existing 5,000-row-per-statement cap and virtualized grid bound rendering cost.
- **Updater cancellation is real** — Cancel now stops the backend download before installation instead of merely hiding progress. The 100% state changes to “installing,” when interruption is no longer offered, and another update cannot silently start while one is active.
- **AI completion and key-store failures stay visible** — multi-part provider responses are joined completely, output-limit truncation is rejected instead of returning partial SQL, and API keys are reported saved or cleared only after the active secret store confirms the change.
- **TxShell preserves values and transaction state** — INSERT execution no longer splits SQL on semicolon-newline text inside quoted values, and failed COMMITs retain open-transaction handling for rollback or an honest unknown-state warning. Parenthesized `IN (…)` filters work, and `head`/`tail` reject fractional row counts.

## [1.5.0] - 2026-10-31

### Added

- **DuckDB 2.0 and Quack remote connections** — the embedded engine upgrades to DuckDB 2.0 with VARIANT/untyped-NULL normalization and legacy-storage preservation. The same engine connects to Quack servers with token authentication, optional certificate-fingerprint pinning, schema/completion reuse, health probes, remote cancellation and driver-enforced read-only behavior. DuckDB files can also be created explicitly from the connection form without weakening missing-file or overwrite checks.
- **Redis Cluster and Sentinel connectivity** — real MOVED/ASK routing, cluster-wide key scans and counts, slot-aware key operations, Sentinel master discovery, verified roles, and rediscovery after failover without replaying the failed command.
- **PostgreSQL Workload** — manual baseline/after investigations correlate statement deltas, optionally sampled waits, and retained long-query/deadlock/failed-statement incidents in one time window, with editor/timeline drill-downs and no always-on collector.
- **SQL Quality Change review** — a third analysis mode builds sequential/final table models for MySQL/MariaDB/PostgreSQL migrations, reporting narrowing, nullability, index/FK, destructive-rewrite, cascade and lock/rebuild findings with source positions. Unsupported syntax is reported rather than treated as safe.
- **TxShell result diff and command substitution** — compare a pipeline with an explicitly selected captured result using typed keys and column-name alignment; execute nested TxShell pipelines through `$(…)` with scalar/TSV conversion, nesting and output limits.
- **Allowlisted ClickHouse session settings** — `extra_params` now applies `max_threads`, block-size and external-aggregation/sort settings on every request, including `readonly=1`; unsupported/protected keys fail explicitly instead of being silently ignored.

### Changed

- **TypeScript 7** — the native Go compiler passes strict checks and production builds without source changes; cached project typechecks are about 9× faster locally. The TypeScript 6 API remains side-by-side through Microsoft's documented aliases so typescript-eslint retains full coverage.
- **Calamine 0.37** — spreadsheet imports move to the current parser and the Zip 2.4.2 compatibility workaround is removed.
- **Arrow/Parquet 60.1** — the app and DuckDB now share one Arrow line, removing the duplicate Arrow 58 stack. Page-index APIs, metadata lookups, map-schema validation and real-fixture coverage are updated; pushdown, nested/NULL decoding, GeoParquet and streaming behavior remain covered by release tests and a repeatable benchmark.
- **Compatible dependency refresh** — updated CodeMirror, React, Tauri, Vite, Playwright, MongoDB, rustls, Tokio and other compatible packages. React Hooks lint 7.1.1 was rejected after it introduced 119 new errors in the existing codebase. DuckDB and Rust toolchain migrations remain separate decisions.

### Fixed

- **Statement timing proofs survive unrelated edits** — typing a new command or inserting a statement no longer clears existing status chips and durations. Only deleting or rewriting a statement removes its marker; unaffected statements keep their outcome and measured time even when they move to different line numbers.
- **Result headers and gutter markers show the same wall time for the same statement** — the result summary no longer reports only backend execution + fetch time, and a later query cannot inherit statement zero's duration. Results are bound to the exact executed statement index, with a latest-completed-run fallback for restored tabs. The tooltip breaks out backend execution, fetching and UI overhead separately.

## [1.4.3] - 2026-10-28

### Fixed

- **MySQL thread progress stays scoped to the watched statement** — current
  ALTER worker stages are correlated by statement thread and event, so another
  connection or statement can no longer leak into the phase table. Stage
  identity now includes the thread ID as well as the event ID, preventing
  same-event workers from overwriting one another.
- **The split editor follows execution locks live** — starting a run makes both
  editor panes read-only, and completion restores editing in the split pane as
  well as the primary one.
- **Statement timing markers invalidate conservatively** — formatting between
  SQL tokens still preserves measured times, but whitespace inserted inside a
  token, literal, quoted identifier or comment now clears stale markers.
- **The Cloud SQL IAM checkbox is aligned and clearly labeled** — the main
  Connection tab control no longer stretches or loses its layout to a long
  label.
- **macOS quarantine recovery instructions are explicit** — manual DMG users
  are told to copy TxUI to Applications rather than move it to Trash, then
  either approve it through Finder or clear its quarantine attributes in
  Terminal.

## [1.4.2] - 2026-10-26

### Added

- **On-demand thread progress in Processes** — enter any process/thread ID (or
  prefill the selected row) to watch full SQL and ALTER metadata. The phase
  table combines current and history stages for the current statement and
  lists all seven documented InnoDB phases for ALTER TABLE and CREATE INDEX.
  Every EVENT_ID is independent: overlapping and same-name phases can pause
  and resume separately. Running uses a spinner + percentage (no progress bar),
  done is green, pending/not-run phases remain visible, and ≥30 s without
  completed-work progress marks **paused?** until work resumes. Each row shows
  work counters, percentage, elapsed, estimated remaining and total time.
  Overall ETA uses the longest active phase ETA, never a sum or an invented
  overall percentage. The first poll is immediate; subsequent refreshes default
  to **10 s** (0.5/1/2/5/10 selectable). Completion leaves final observed statistics and
  writes one summary to the session log. PostgreSQL and SQL Server progress
  remain supported. Missing MySQL performance_schema setup is diagnosed, with
  a confirmed, audited, guarded action to enable instruments and consumers.

- **Configurable editor caret** — Settings → Editor offers bar, block and
  underline shapes with a live 0–100% opacity slider (80% default), and an
  independent optional border color (either can be invisible), blinking on/off and a 200–5000 ms
  blink-cycle slider. Changes apply live to primary and split editors.

### Changed

- **Result-cell copying is semicolon-delimited CSV** — right-click → Copy,
  `Mod+C`, `Mod+X` and native clipboard actions all use the same properly quoted
  serializer, with optional headers and no padding between columns.
- **Watch now contains Metrics and PostgreSQL Wait profile only** — the old
  Statement editor/runner, kill/EXPLAIN watchdog and static pinned-thread page
  were replaced by the read-only Processes progress dialog.
- **Connection placeholders are visibly muted** rather than looking like
  entered values.
- **The default accent is the website's electric blue** — TxUI Dark and all
  hard-coded accent tints now use `#4da8ff` (hover `#2388e8`) instead of the
  previous blue-violet; alternative named themes are unchanged.

### Fixed

- **Underline cursor is visible** — it now spans character width with a transparent vertical edge instead of collapsing to zero width; its selected color and opacity apply to the underline.
- **Thread progress no longer drops background ALTER workers or delays its first poll** — the full current-stage feed supplements watched-thread history, preserving NULL-conn_id rows and their origin; the first request fires directly on Watch.
- **A running editor is locked against edits and re-entry** — Enter/F9 cannot start a second run and reset the active timer or result state; completion restores editing, focus/caret and the normal result log.
- **Finished statement times survive blank-line edits** — whitespace-only changes move markers with their statements without clearing or changing the recorded duration; substantive SQL edits still invalidate them.
- **FastGrid drag selection no longer competes with native text selection** — vertical drags copy only the selected column's cells, not whole rows.
- **Grid mouse selection now focuses the grid**, so `Command+C` on macOS reaches its semicolon-CSV copy handler. Multi-cell rectangles no longer draw a separate outline around the initial anchor cell.

- **Accepted Cloud SQL proxy IAM no longer emits sqlx's cleartext warning** — the explicitly accepted non-TLS token handshake suppresses only that module's warning; errors and other connection warnings remain visible.
- **MySQL Cloud SQL IAM works from the main Connection tab** — the IAM checkbox
  and optional credential path are immediately accessible, and IAM now enables
  the required `mysql_clear_password` client plugin automatically instead of
  depending on an unrelated Advanced option. Verified through TxUI's gcloud ADC
  login path against a live Cloud SQL MySQL instance.

## [1.4.1] - 2026-10-19

### Fixed

- **Find and Compare panels crashed the whole UI** — opening either from the
  Find & Compare menu hit "Too many re-renders" and took the app to the
  error boundary, on every engine. The render-phase scope adjustment
  compared the raw prop (`undefined` when idle) with its `null`-seeded
  state, so the condition never settled and React aborted the tree.
  FindPanel, ComparePanel and WatchPanel (same shared pattern) now
  normalize `undefined` → `null` before comparing.
- **Stale picker data on fast schema switches** — the schema/table/column
  fetch effects in FindUsages, Column profile, Data compare, Views, Types,
  Sequences, Dictionary and Routines had no alive-guard, so a slow response
  for the previous schema could land after the fast one and permanently
  show the wrong objects until re-picked. Every fetch effect now carries
  the WriteConfirm alive-flag cleanup.
- **Mid-drag unmount left `user-select: none` stuck app-wide** — closing a
  tab during a split drag (useResizable) never reverted the body styles,
  so text became unselectable everywhere until the next full drag. The
  hook now tears down listeners and restores styles on unmount; the same
  ref-tracked cleanup covers FastGrid's column resize and the ER diagram's
  note drag.
- **Column-signature guards could miss a real change** — MapView and
  Result diff keyed their reset guards on `join('\x01')` signatures;
  replaced with `JSON.stringify` so no separator byte can collide.
- **Long-query unpin could silently no-op** if a future caller passed
  `pinnedThread` without `onUnpin` — the panel now keeps its seen-guard
  satisfied on unpin.
- **Redis browser: a null `redis_scan` response would have thrown inside a
  state updater** (render error → error boundary). The payload is now read
  in the guarded path, so a bad response lands as an inline error bar.

### Testing

- **`dev/panel_smoke.mjs`** — opens every plugins-menu panel on every
  fixture engine (88 panels) and asserts no error boundary, no page errors,
  no console errors. This is the harness that catches the crash class that
  shipped in 1.4.0.

## [1.4.0] - 2026-10-18

### Fixed — CRITICAL: the editor was unusable in the packaged app (1.3.0 regression)

- **The 1.3.0 CSP blocked CodeMirror's runtime-injected styles.** 1.3.0 added
  a strict production CSP with `style-src 'self' 'unsafe-inline'` — but Tauri
  silently appends `'nonce-…'` + hash sources to `style-src`/`script-src`
  when serving bundled assets, and per the CSP spec a nonce source makes
  browsers **ignore `'unsafe-inline'`**. CodeMirror injects all of its styles
  (theme, layout, caret, selection, minimap) as runtime `<style>` elements,
  so in the packaged app — macOS AND Windows — the editor rendered
  completely unstyled: invisible text, invisible caret, clicks landing on
  the gutter layer, no minimap. Dev builds never showed it (Vite serves
  without the nonce machinery), which is why every pre-release check was
  green. Fixed by excluding `style-src` from Tauri's CSP asset modification
  (`dangerousDisableAssetCspModification: ["style-src"]`; `script-src` keeps
  the nonce hardening), verified live in a release build with an
  instrumented probe (15 CSP violations → 0, editor styled and editable).
  **New gates so this class can never ship again**: `tests/cspGuard.test.ts`
  pins the config invariant, and `dev/release_smoke.sh` boots the actual
  packaged `.app` with an in-app self-test (`src/utils/smoke.ts`: editor
  mounts styled, typing lands, SELECT 42 renders a grid through the real
  backend, zero CSP violations) — now a mandatory release-checklist step.
- **Auto-connect did nothing when the connections sidebar was hidden** — the
  sidebar owns the connect event and was unmounted entirely; it now stays
  mounted (visually hidden) so auto-connect, the status machine and the
  ping machinery stay alive.
- **Passwordless MySQL accounts could never connect** — the backend sent an
  empty-string password which sqlx scrambles, so the server answered "using
  password: YES" and rejected truly password-free accounts (local dev root).
  The password is now only set when non-empty.

### Added — data generator, next generation (uniqueness beyond a single fresh run)

- **Cross-run continuation**: a unique run against a populated table now
  continues past the rows already there instead of colliding with them. The
  panel/TxShell probe the target's row count (new `resolve_unique_offset`
  command, 181 registered) and every row-index-driven uniqueness form starts
  at `i + count` — the int/decimal scramble, the zero-padded string tag (its
  width grows to fit), and the server path's sequence/email/username row
  numbers — identically in the TS engine, the Rust writer and the generated
  SQL. Collision-free by construction against rows the generator itself wrote
  with the same seed and range (the occupied permutation slots are exactly
  `0..count`); an empty table produces byte-identical values to before, and a
  probe that cannot answer keeps the old behavior with an honest per-column
  note. `uniqueRowReason` now counts existing rows against the range capacity.
- **Composite uniqueness groups** (`unique (tenant_id, seq)`): unique-checked
  columns sharing a group name (a per-column field beside the `uniq`
  checkbox) are unique as a **combination** — the `fkGroup` lead/member
  precedent applied to uniqueness. Exactly one member anchors (the widest
  uniqueness domain, e.g. the sequence in `(tenant_id, seq)` — never the
  low-cardinality one, whatever the column order) and the others generate
  freely, so member distributions and the seeded RNG stream are untouched.
  A single-member group, a flag-off member, or a group nothing can anchor is
  a named config error in the panel, in `\generate` spec parsing, and in the
  Rust writer before a row is written; the server path wraps the anchor and
  passes members through.

### Added — connection manager: steal-list features (wave 5)

- **Password command** (`password_exec`, pgAdmin's generic hook): a
  per-connection command whose stdout becomes the password, with
  `%HOST%`/`%PORT%`/`%USER%`/`%DATABASE%` placeholders and an optional TTL
  re-run — one field that covers AWS RDS IAM, Vault, 1Password CLI and any
  corporate token broker, on every engine. Resolved at connect/test/diagnose
  time, never logged, never silently falls back when it fails.
- **Encrypted connection export**: alongside the secrets-free default, an
  opt-in passphrase-protected export (Argon2id + AES-256-GCM, the vault's
  parameters) that includes passwords; import detects the envelope and
  prompts. Connections become shareable/backup-able without plaintext.
- **Local service discovery**: "Scan this machine" probes the usual ports
  (3306/5432/6379/8123/27017/1433, bounded < 2 s) and offers one-click
  pre-filled connections for what's actually running.
- **Database picker**: a Fetch button beside the database field lists the
  server's databases (tunneled connections included; stored-secret fallback)
  — free text still wins.
- **Copy SSL/SSH settings from another connection** (same engine, secrets
  never copied) — cert bundles and bastions are per-organization, not
  per-server.
- **Database visibility filter**: per-connection list of databases to show,
  applied at the schema listing so shared-hosting servers with hundreds of
  databases introspect only what you kept (MySQL/ClickHouse/MongoDB/SQL
  Server; PG/Redis/file engines greyed with the reason).
- **Keyboard navigation** in the connection list (arrows + Enter, type to
  filter); pool stats (in use/idle/total) in the connection's health detail;
  connection events now land in the canonical session log.

### Added — connection manager: staged diagnostics, cancellable connect, health (waves 3+4)

- **Staged connection diagnostics** — nobody else does this. Both Test
  buttons and the failed-connect panel now run `connect_test_staged`:
  **DNS → TCP → SSH tunnel → TLS → auth → version probe**, each stage with
  ok/fail/skipped + milliseconds + detail, short-circuiting on the first
  failure and saying exactly *which* stage broke and why (negotiated TLS
  cipher reported for MySQL/PG; honest "scheme/probe" notes where a driver
  exposes no handshake split). A failed connect is one click (**Diagnose**)
  from the answer.
- **Cancellable connect**: the connecting badge gains a ✕ (`cancel_connect`)
  — a 300 s connect timeout no longer means a 300 s wait; late-arriving
  pools/tunnels are reaped automatically.
- **Connection health**: a dropped session now shows an amber
  **unreachable** chip (the green dot used to stay green) — driven by the
  30 s ping and by a new backend **SSH-tunnel liveness watch**
  (`conn:tunnel-lost` event, never fired on deliberate close). Clicking the
  chip runs the staged diagnosis. Context menu gains **Reconnect**: sessions
  are reopened first (a failed reopen keeps the old session alive) and open
  tabs rebind to the new session in place.
- **Warm session pools** (min_connections=1): the first query after a minute
  idle no longer pays a full re-dial + session setup; playground/ephemeral
  pools stay cold.
- **GCP IAM sessions self-heal**: an `Access denied` from an expired IAM
  token now triggers one automatic re-mint + retry instead of a cryptic
  failure an hour into the session.
- New `session_pool_stats` command (176 registered) exposes pool
  size/idle/in-use for the health surface.

### Fixed — connection manager (deep-dive remediation, waves 1+2)

**Backend correctness** (plan: `docs/plans/plan-connections.md`):

- **Sidebar Test now honours SSH tunnels** — it used to dial the DB host
  directly, reporting a false failure on every tunneled connection; both
  Test buttons now share one tunnel-aware core.
- **SSH tunnel bring-up no longer races**: the fixed 500 ms settle is
  replaced by polling the local forward port until it accepts (or ssh exits),
  bounded by the connect timeout — kills spurious "connection refused" on
  slow MFA/bastion links.
- **GCP IAM token mint is bounded** (a wedged OAuth endpoint could hang a
  connect forever) and **ClickHouse connect actually dials** (`SELECT 1`
  probe — the sidebar no longer shows "connected" on a dead host; plus a
  read timeout so a stalled socket can't hang a query forever).
- **Deadline-abandoned connects clean up after themselves** — a new
  `close_orphaned_connection` command (173 registered) closes the pool +
  tunnel that arrive after the UI stops waiting.
- **`Preferred` TLS mode now means try-TLS-then-plain on Redis and
  MongoDB** (matching MySQL) instead of TLS-or-fail — stock local instances
  connect with default settings again.
- **SQLite gets a 5 s busy timeout** (no more instant `SQLITE_BUSY`);
  **Parquet Stop actually stops** (cancel flag between record batches);
  **SQL Server / DuckDB latency probes no longer queue behind a running
  query** (auxiliary connection); **MongoDB self-signed TLS** is reachable
  via the trust option (the SQL Server `trust_server_cert` precedent).
- Latent release-mode panics in the SSH askpass path converted to errors.

**Frontend correctness**:

- Ports validated (1–65535, blank SSH port no longer becomes 0), file
  engines require a file path, Redis database # clamped to 0–15 —
  all before save/test, not at connect time.
- Testing a saved connection after editing now uses the **stored** password
  when the field is blank (previously a guaranteed false auth failure), and
  the form's Test honours the app-wide timeout.
- Double-click while connecting no longer opens a second pool; in-flight
  status survives a connection-list reload.
- SSH/SSL sections are greyed with a reason for file engines.
- Auto-connect failures get the same red dot, notification and expandable
  error detail (with **Retry** / **Edit connection**) as manual connects;
  editing or deleting a connection with open sessions now says so.
- Context menu gains **Copy as URL** (secrets-free).

### Added — data generator, next generation (phase 5 + synthesis-lite)

- **Mimic existing data** (synthesis-lite): one button in fill-existing-table
  mode profiles each column server-side (min/max, approx distinct, null %,
  length stats, top-8 values with frequencies — over a bounded 100k-row
  sample, per-column tolerant) and pre-fills the generator form to reproduce
  the data's **shape, never its values** (observed values cross over only as
  category labels of low-cardinality columns; free text is never carried).
  MySQL / PostgreSQL / SQLite / SQL Server; other engines grey the button
  with the reason. Pre-fills only — never auto-runs. New command
  `datagen_profile_table` (172 registered commands).
- **Generator presets**: save a column's generator + params as a named
  preset and apply it to any column from a picker next to the generator
  dropdown. Capturing strips the FK *address* (`fkTable`/`fkColumn`) so a
  preset never silently points at another schema's parent; the FK shape
  (distribution, null %) is kept. Persisted globally (localStorage).
- **User schema kits**: import a kit JSON file (⤒ Import kit JSON… in the
  kit picker) — validated against the generator registry and the kit's own
  table graph with **every** problem listed (not just the first), clamped
  with warnings, persisted and listed alongside the bundled kits.
- **TxShell `\generate`**: headless entry into the same Rust pipeline —
  `\generate <spec.json>` or inline quoted JSON; seed defaults to 1 so
  scripts are reproducible; same read-only/prod guards, audit logging, and
  live progress (one transcript line updated in place) as the panel.

### Added — data generator, next generation (phase 4: correlated rows & relational truth)

- **Correlated personas.** The per-row locale pick now drives street shape,
  coordinates (per-locale bounding box), currency and timezone alongside
  names/phones/postcodes — a Czech row is Czech all the way across.
  Fixed-locale server-side runs emit the same coherence in SQL; the mixed
  locale falls back honestly.
- **Cross-column formulas.** New `formula` generator referencing earlier
  columns of the same row (`total = price * qty`, full-name concatenation, …)
  — a safe parsed expression grammar (no `eval`, whitelisted functions,
  NULL-propagating), validated before a run starts, with an SQL-expressible
  subset so formulas survive the server-side path (base columns computed once
  under aliases — no double-draw) and anything else falls back to the
  row-by-row engine with a named reason. Bit-identical TS/Rust evaluation.
- **FK correctness++.** Composite foreign keys pick one shared parent
  **tuple** (correlation by construction, correlated NULLs); self-referencing
  FKs (`manager_id`, demoed in the HR kit) point at strictly earlier ids;
  table dependency cycles are detected and **refused with a readable cycle
  report** instead of silently generating in a wrong order.
- **FK pool ceiling gone.** Parent pools grew 10k → 100k, and beyond that a
  seeded keyed-hash server-side subsample (`ORDER BY MD5(…)`) keeps same-seed
  determinism — no silent cap, zipf skew intact.

### Fixed — data generator

- Kit FK pool loads double-quoted already-quoted identifiers, so **every**
  whole-database kit run with FKs failed on MySQL/PostgreSQL/SQL Server
  (latent since the initial import; no live kit test existed on those
  engines). Quoting is now normalized exactly once.
- TS `street` generator disagreed with the Rust writer's draw order; aligned
  (TS-side street values change for a given seed — deliberate).

### Added — data generator, next generation (phase 3 batch 2: identifiers)

- **Twenty new generators** (106 → **126 total**), all seeded-deterministic
  and bit-identical between the TS engine and the Rust writer: **ABA routing
  number** (checksum-valid), **IBAN formats for DE/FR/ES/PL** (the existing
  IBAN generator gains them; CZ/GB/JP output unchanged for the same seed),
  **US SSN** (real area/group rules), **PL PESEL**, **DE Steuer-ID**, **FR
  NIR** (mainland departments), **ES DNI/NIE**, **VAT ids for DE / FR / ES /
  PL** and **US EIN** (real campus prefixes), **license plates for DE / UK /
  JP / US**, a coherent **airport generator** (50 real IATA codes with their
  coordinates: `JFK (40.6413, -73.7781)`), **hex/RGB/HSL colors**, and
  **avatar initials** drawn from the same seeded name pools. Check-digit
  generators keep the `valid: false` negative toggle; every one is pinned by
  reference vectors (official MOD-97 IBAN examples, PESEL 44051401359, DNI
  12345678Z, ABA 021000021, …) verified in both languages, and
  `suggestGenerator` maps `ssn`/`pesel`/`vat`/`ein`/`routing`/`iban`/`plate`/
  `airport`/`color`/`initials` column names to them. New picker group:
  **Colors**.

### Added — data generator, next generation (phase 2: scale)

- **The row ceiling is gone.** Single-table runs accept any count up to
  10¹⁵ (parser guard), with new ladder rungs at **10 billion, 100 billion
  and 1 trillion rows** and kit scales up to 100×. Above 1 billion rows a
  typed confirmation ("type the exact row count") states the cost before it
  runs: rows, ≈bytes (new PiB rung), an ETA range from measured server-path
  rates, and the chunk-commit semantics.
- **Honest chunked server runs.** The server-side path (MySQL / PostgreSQL /
  SQL Server) already committed chunk by chunk; now every chunk logs its own
  timed line to the session log, progress shows `chunk M/K` with a humanized
  ETA, and Cancel/failure report exactly how many chunks (and rows) are
  committed in the table. Statement strings are built lazily, so a
  trillion-row plan no longer materialises ~a gigabyte of SQL up front.
- **Parallel writers on the row-by-row engine** (`writers` 1–8, default 1 —
  wire-compatible): each writer gets its own pooled connection, adaptive
  batch size and per-chunk transaction, taking rows `i mod writers` from one
  identical seeded stream — generated values are bit-identical at any writer
  count (proven by tests). One cancel fans out to all writers; a writer
  failure stops the run at statement boundaries and reports per-writer
  committed counts. SQL Server keeps its single pinned connection.
- **u64-scale hardening:** rate math that could wrap (and, with
  `panic=abort`, crash the backend) on multi-billion-row runs now saturates.
- Documented refusals, with reasons in the code: `LOAD DATA LOCAL INFILE`
  (the tier it would serve is already ~1.5 s at measured rates; sqlx can't
  stream local-infile) and per-chunk server-side determinism (PG `setseed()`
  is unreliable on pooled sessions; MySQL `RAND(N)` would clone every chunk).

### Added — data generator, next generation (phase 0/1/3.1)

Plan: `docs/plans/plan-datagen-nextgen.md` (DbSchema / Redgate / dbForge /
Mockaroo / Faker competitive research inside).

- **Eleven new identifier generators** (94 → 106 total), all seeded-deterministic
  and bit-identical between the TS engine and the Rust writer: **UUID v7** and
  **ULID** (time-ordered — +1 ms per row from a base epoch, so generated ids
  sort in row order), **nanoID**, **IMEI** (Luhn, real RBI prefixes), **VIN**
  (ISO 3779 check digit, real WMIs), **ISIN** (Luhn over expanded digits),
  **DOI**, **Bitcoin address** (true base58check with an inline double-SHA-256,
  proven against the known all-zero-hash160 address), **Ethereum address**,
  and coherent **card expiry (MM/YY)** + **CVV** (4 digits for Amex) pairing
  the existing card generator. Every check-digit generator keeps the
  `valid: false` toggle for negative testing, and `suggestGenerator` maps
  `imei`/`vin`/`isin`/`cvv`/`expiry`/`btc`… column names to them.
- **Uniqueness by construction, on every path.** The old `unique` flag was a
  row-index suffix applied only by the Rust writer (the TS preview dropped it,
  the server-side path ignored it). Now: numeric uniques use a **multiplicative
  scramble** of the row index into the range (`min + ((a·i + b) mod m)`, a
  coprime chosen per range — O(1), stateless, bijective) implemented
  identically in TS, Rust and SQL (`MOD` over the row source), so a
  billion-row server-side run keeps uniqueness; string uniques get a
  **zero-padded, sortable suffix** (`.000042` before the `@` for emails,
  left-edge truncation kept for VARCHAR(n)); a generator that cannot guarantee
  uniqueness (bool, 7-value httpStatus, a cycle shorter than the run) says so
  in a greyed per-column note on the preview step instead of shipping
  duplicates silently. Drift-guarded: a test extracts the scramble constants
  from both tiers and compares them.
- **New `cycle` generator** — round-robin over a list or a stepped range,
  optional jitter; SQL-expressible, so it survives the server path.
- **Path parity fixes:** the Rust `sequence` generator honors `step` (TS
  always did); the TS preview applies the same uniqueness tags as the insert
  (preview ≡ insert, byte-for-byte); the panel finally passes the PostgreSQL
  server version to the planner, so `gen_random_uuid()` columns are offered
  the fast server path on PG ≥ 13 instead of never; the planner's SQLite arm
  is removed from `shouldUseServer` (no SQLite writer exists — a capability
  that can only half-work is a bug, not a feature).

### Added — geospatial leftovers (2026-10-18)

- **SQL Server "⬡ View as text (WKT)"**: the second derived-query toolbar
  action the 1.3.0 docs already advertised — wraps each udt column with
  `ToString()` instead of `STAsBinary()` (same gate, same new-tab derived
  path, greyed with the reason when unwrappable). Readable WKT text, and the
  mode that also covers hierarchyid columns, which have no STAsBinary.

### Fixed — security

- **PostgreSQL read-only enforcement bypasses closed**: the server-side
  guard (and its client mirror, kept in sync) now judges `SET` on the raw
  statement — `SET "transaction_read_only" = off` (quoted/dotted GUC names
  survived the old blanked-text check) and `SET SESSION CHARACTERISTICS AS
  TRANSACTION READ WRITE` (never names the GUC) can no longer flip a
  read-only pool back to writable. `READ ONLY`, `ISOLATION LEVEL`,
  `DEFERRABLE` and lookalike words inside strings/comments stay allowed;
  MySQL/MariaDB are unaffected per the 2026-10-15 owner decision.
- Copy-all confirmation now names the save-to-file alternative explicitly.

## [1.3.0] - 2026-10-17

### Added — geospatial, end to end

- **Geometry is now a first-class citizen: grid badges, cell mini-maps, and a
  real map view.** What used to be a wall of hex in a cell is decoded,
  labelled `⬡ Polygon · 4326`, previewed in the cell viewer, and drawn on a
  vendored 55 KiB Natural Earth basemap (`src/assets/basemap.json`, canvas,
  no tiles, no network). MapView gained a geometry-first mode with hover
  hit-testing; FastGrid badges are header-sniffs (WeakMap-cached), never full
  parses. **Portability: pure canvas — identical on all three desktops.**
- **Decoders for every wire shape the fleet actually emits.** Plain/extended
  WKB, PostGIS EWKB, MySQL's SRID-prefixed framing (now with the **axis swap**
  — MySQL stores geographic SRIDs lat-first per EPSG; 4326/4269/4258 are
  swapped to lon/lat for display, projected SRIDs never touched), GeoPackage
  `GP`-magic blobs, and SpatiaLite GaiaBinary (uncompressed classes only;
  compressed encodings honestly return null rather than decode wrong).
- **GeoParquet, read and write.** The Parquet engine parses the `geo` footer
  (CRS 3-way: absent = CRS84, null = unknown, PROJJSON honoured), labels
  columns `GEOMETRY · GeoParquet WKB`, and ships the footer **bbox through
  `QueryResult.geo_bbox`** so the map opens fit to the whole file — including
  partitioned datasets (union of member footers) — not to page one of the
  rows. New command **`duckdb_export_geoparquet`** writes real GeoParquet 1.1
  server-side via `COPY … (FORMAT PARQUET)` (sqlguard read-guard, write-once
  paths, spatial probed server-side); the Copy/Export menu entry is
  greyed-with-reason when spatial is off. Verified by reopening the produced
  file through the Parquet engine. The entry also appears in **DuckDB
  data-browser tabs** — the export SQL is rebuilt from the browse target,
  filters and sort *without* the page's `LIMIT/OFFSET`, so the whole filtered
  browse exports, not the visible page. The COPY reports over a Tauri
  `Channel` (`validating → running → progress{bytes_written} → done/error`,
  file size polled every 250 ms, surfaced in the status-bar running-tasks
  indicator) — honest liveness, no fake row percentages: duckdb-rs exposes
  no query-progress API. The export still re-runs the statement.
- **DuckDB spatial support.** GEOMETRY columns labelled via logical type; new
  command **`duckdb_enable_spatial`** (LOAD first — free and offline when
  cached — INSTALL only if absent; `networkError` classifies download
  failures); 58 `ST_*` completions gated on the spatial state so they appear
  only when they would run.
- **PostgreSQL/PostGIS: "View in WGS 84".** A projected geometry result gets
  a button that opens a `ST_Transform(..., 4326)` **derived query in a new
  tab** — the original SQL is wrapped verbatim, quoted per identifier, and
  refused with a named reason for anything it cannot wrap safely (multiple
  statements, non-SELECT families, ambiguous column names). Live-verified
  against PostGIS 3.6 / PG 17. SchemaTree badges spatial columns with SRID
  and GiST/no-index from `geometry_columns`/`geography_columns`.
- **MongoDB GeoJSON and ClickHouse geo arrays on the map.** Strict RFC 7946
  GeoJSON detection (objects and JSON strings) and ClickHouse
  `Point`/`Ring`/`Polygon`/`MultiPolygon` decoding gated solely on the
  server-reported `type_name`. `Feature`/`FeatureCollection` wrappers are
  unwrapped: a Feature draws its `geometry` (properties ignored — the
  Geometry struct has no slot), a FeatureCollection draws as a
  GeometryCollection; a Feature nesting a Feature is invalid and refused.
- **Redis "view as geo".** New command **`redis_geo_points`** (capped at
  5,000 members, GEOPOS in batches, missing coordinates counted honestly) and
  a `⬡ View as geo` toggle in the Redis browser with its own graticule
  scatter canvas. The UI carries the caveat the server does not: GEOPOS
  decodes *any* zset score as a geohash, so a leaderboard answers with edge
  coordinates — detection stays user-initiated.
- **SQL Server "⬡ View as geo".** A result with geometry/geography UDT
  columns (the `<udt: N bytes>` placeholders) gets a result-toolbar button
  that wraps them as `STAsBinary()` hex via `buildUdtDerivedQuery` (pure,
  29 tests) — feeding the existing WKB stack — with T-SQL-legal wrapping
  (TOP/OPTION/ORDER BY handled, `wkt` fallback for hierarchyid). The derived
  query opens **in a new tab** through the same honestly-logged derived-query
  path as PG's WGS 84 button; the button is greyed-with-reason (never
  hidden) when the statement can't be wrapped. **Live-verified against a
  SQL Server 2022 container: the full MSSQL live suite — 29 tests across
  driver, tuner, datagen, playground, import, routines, watch and quality —
  is green**, including the derived-query shape the button emits. tiberius
  is now **vendored**
  (`src-tauri/vendor/tiberius/`) with UDT and sql_variant panic guards.

Two new Tauri commands — **171 total**. Frontend 4,746 tests, backend 866.

### Fixed

- MySQL geographic columns displayed transposed (lat/lon swapped) — see the
  axis swap above.
- The grid badge now recognises GeoPackage and GaiaBinary containers, not
  just bare WKB/EWKB headers.
- A Parquet dataset mixing GeoParquet members with bare-BLOB members (or a
  `geo` footer missing `geometry_types`) failed with raw DuckDB engine prose
  at query time. `friendly_dataset_error` now matches that error family and
  answers with a named, actionable message — query the members separately or
  rewrite the plain files with GeoParquet metadata — keeping the raw engine
  text in the error chain.
- A geometry-only result (one numeric column plus the geometry, e.g.
  `SELECT id, name, geom …`) opened the Graphics tab on a chart of nothing:
  the map/chart default gate counted only numeric columns. `mappableResult`
  (`utils/geoDetect.ts`, pure + tested) now also honours a decodable geometry
  column, so such results open on the map.
- First live contact with a real SQL Server 2022 found the vendored
  tiberius UDT guard mis-framing **hierarchyid** values: SQL Server streams
  *every* UDT value as PLP (u64 length prefix) regardless of the declared
  max length, so taking the fixed-size u16 path for hierarchyid (maxlen 892)
  desynced the token stream and any raw `SELECT` over a
  geometry/geography/hierarchyid column died with `invalid token type 0`.
  The vendored `var_len.rs` UDT arm now always takes the PLP path
  (matching SqlClient on TDS 7.2+); NULL UDTs still ride the PLP-null
  sentinel, and the failure mode for anything unforeseen stays a clean
  per-query error, never a `panic=abort`.

### Security — the architecture-audit round (2026-10-15)

A five-pass principal-architect audit (drivers, concurrency, frontend, SQL
guard, security paths — full findings: `docs/plans/audit-arch-2026-10-15.md`,
progress: `docs/plans/audit-fix-progress.md`) found the write-guard — the
product's core safety promise — had real holes on specific engines. All
closed:

- **The guard is now dialect-aware.** `sqlguard::blank` blanked comments and
  strings identically for every engine, which made three bypasses possible:
  `/* a /* b */ c */ DROP TABLE t` (PG/T-SQL nested comments — on SQL
  Server, where the driver has NO read-only switch, the guard is the only
  enforcement), `'x\'; DROP TABLE t; --'` (backslash treated as an escape on
  engines where it isn't one), and `SELECT 1 # 2; DROP TABLE t` (`#` treated
  as a MySQL comment — on PG it's an operator). `sqlguard.rs` gained a
  `Dialect` (`is_write_for`/`is_dangerous_ddl_for`/`is_unfiltered_write_for`),
  the engine is threaded through every enforcement call site (state,
  multi-exec, duckdb export, quality), and the TS pre-flight mirror accepts
  the engine too. MySQL versioned comments stay exposed; a new drift test
  (`tests/sqlGuardDrift.test.ts`) diffs the TS and Rust keyword vocabularies
  so they cannot silently part again. The TS pre-flight also split-
  statements now, knows the ClickHouse keyword set, handles dollar-quotes,
  and loops EXPLAIN options — the prod dialog can no longer be skipped by a
  multi-statement buffer.
- **`explain_query` was unguarded.** With `analyze=true` it EXECUTES the
  statement (EXPLAIN ANALYZE / STATISTICS XML) — on a read-only SQL Server
  session an unguarded invoke ran writes; prod hard limits were bypassed on
  every engine. It now goes through `guard_statement` like its sibling
  `explain_analyze_guarded`.
- **`pg_copy_export` statement stacking closed.** sqlx's COPY uses the
  simple query protocol, so a crafted `source` could stack a DELETE past the
  COPY. The source is now shape-validated (single statement, balanced
  parens, read-family first keyword) AND guard-checked; prod limits apply.
- **The PG read-only backstop can no longer be flipped through the guard** —
  `SET [SESSION] default_transaction_read_only = off` is now classified as a
  write on PG sessions (the driver-level backstop the pools set at connect).
- **PG `debug_routine` gets the prod/read-only gate** its MySQL twin always
  had (`debug_gate`, factored — BEGIN…ROLLBACK is not side-effect free:
  `nextval()` survives).
- **SSH option injection closed** — `ssh_user`/`ssh_host` are validated
  (`validate_endpoint`, no leading `-`, character allowlist) and `--` ends
  option parsing, so a malicious imported config can't smuggle
  `-oProxyCommand=…` into argv.
- **Vault KDF parameters are clamped before authentication** — a tampered
  vault header can no longer force a multi-GiB Argon2 allocation at unlock;
  the AEAD tag still authenticates the original header values.
- **Debug builds no longer hex-dump the stored password** into the session
  log/audit on connect failure — a first/last-byte fingerprint keeps the
  diagnostic (stray whitespace, encoding) without the secret.
- **Dump/restore argv is validated.** `run_dump_tool` still spawns only
  allowlisted binaries with passwords in env, but the resolved argv must now
  also prove it talks to the session's OWN server: host/port/user flags must
  match the (possibly SSH-tunnelled) endpoint, password flags, option files
  and socket re-points are rejected outright, unknown flags fail closed, and
  libpq conninfo strings (`-d "host=…"`, `postgres://…`) are refused — a
  renderer-supplied `-h attacker.example` can no longer ship the connection's
  credentials to a foreign server.
- **A strict Content-Security-Policy.** Production webview:
  `script-src 'self'` (the splash's inline fallback script moved to
  `public/splash-fallback.js`), `img-src` allows only the opt-in OSM tile
  host, `connect-src` self + Tauri IPC, object/base-uri/frame-ancestors/
  form-action `none`; a looser `devCsp` keeps Vite HMR working. There was no
  live XSS sink (grep-verified) — this keeps it that way. Render-verified
  headless: `dev/csp_check.mjs` builds a production bundle with mocked IPC,
  serves it with the exact CSP string, and boots the app in Chromium —
  shell and workspace render with zero violations.
- **SSH first-contact host keys are surfaced, not silent.** `accept-new`
  stays (the GUI default), but OpenSSH's "Permanently added …" line is now
  caught from the tunnel's stderr, written to the audit log, and shown as a
  warn line in the session log.

### Added — deferred audit items

- **Big results stream.** An editor result over 5,000 rows no longer crosses
  the webview boundary as one giant JSON payload: `execute_query` pages it
  over a Tauri Channel (5k-row pages, header first with full metadata +
  total row count) and the grid renders pages as they arrive. Cancel is
  checked per page; history, session-log lines, warnings and the truncated
  notice are reassembled byte-identical. Engine decode loops untouched —
  the seam is the command layer. Panel/multi-exec/watch paths are unchanged
  (already capped/small).
- **Copy of huge results asks first.** Full-result ⌘C / Copy-menu copies
  above 10,000 rows confirm before serializing ("Copy 87,234 rows?");
  `write_binary_file` takes base64 instead of a JSON number array (~7x
  memory amplification on xlsx exports gone). App quit closes sessions
  concurrently (worst case ~5 s total, not N×5 s).

### Fixed — the rest of the audit round

- **SQL Server no longer double-executes a write after a connection drop.**
  The reconnect-retry path is ambiguous (the server may have committed
  before dying); only guard-classified reads are retried now — a write
  reconnects but answers "outcome unknown, NOT retried".
- **Cancel/kill races closed.** The spawned `KILL`/`pg_cancel_backend` now
  verifies a statement fingerprint against the processlist before firing, so
  a recycled pooled connection can't take an innocent query down;
  multi-exec and Galera timeouts FIRE the registered server-side kill
  instead of abandoning the statement; a `begin_transaction` race that could
  return a pooled connection with an open transaction (and `autocommit=0`)
  is now serialized under one lock.
- **Ephemeral sessions stopped leaking.** Multi-exec, Galera polls/kills and
  consistency checks share one `open_ephemeral_session` /
  `teardown_ephemeral_session` pair that cleans every registry
  (`session_starts`, `session_dbs`, catalogs, kill handles — fired, not
  dropped) and no longer floods `audit_log` with unmatched `connect` rows
  per poll per node; `audit_log` gained a 100k retention cap (SQLite
  trigger, amortized) and the query_history prune no longer runs an O(cap)
  delete per insert. Duplicate `pg_listen_start` tokens abort the old
  listener instead of orphaning it; the replay cache sweeps superseded
  generations of a growing recording; shutdown cancels in-flight work and
  dump child processes are `kill_on_drop`.
- **Drivers:** `ping()` (the Test button) honors the connect timeout on
  MySQL/PG/Redis; multi-result-set batches no longer decode later sets
  against the first set's column metadata (fabricated NULLs / dropped
  columns via `CALL proc()`); ClickHouse `esc()` escapes backslash first
  (injection into the app's own metadata queries) and a truncated response
  body is an error, not a fake empty success; Parquet dataset open moved off
  the async runtime (`spawn_blocking`); Redis reports the actual server
  error text and renders binary values as hex instead of lossy UTF-8; MySQL
  `TIME` keeps sign and microseconds; closing a DuckDB session interrupts
  its in-flight query; vault unlock/create/change-password run Argon2id off
  the runtime worker.
- **Frontend performance:** cursor position, ClickHouse progress and
  split-drag sizes moved out of the workspace root into leaf-subscribed
  stores / rAF-coalesced commits (every keystroke no longer re-renders every
  mounted tab); the signature/kill-context analyzers are debounced instead
  of flattening the whole document per keystroke; overlapping runs on one
  tab are sequenced by a generation counter (Cancel can no longer vanish
  mid-run); map pan/zoom repaints once per frame; find-in-results caps
  cells scanned (honestly labelled) and searches JSON cells.
- **Utils:** `mssqlUdt`'s `OFFSET 0 ROWS` legaliser can't be swallowed by a
  trailing `--` comment; the custom-delimiter splitter is ordered
  defensively (with the `DELIMITER $$` contract pinned); `groupOrderClauses`
  lost its O(n²) slicing; `quoteTable` quotes every dot-separated part;
  sqlLint's LIKE check runs on the blanked copy (no more comment/string
  false positives); mssqlPlan's tag regex is linear on malformed input.
- **Six shipped features were dead at the IPC boundary** (the audit's one
  unresolved anomaly — confirmed empirically, then fixed). `execute_query`
  requires `connectionId`/`engine` (history attribution + engine-aware
  handling), but TxShell's runner, the Type/Dictionary/View/Sequence object
  panels' DDL actions, the SchemaTree extension picker and the mini
  QueryEditor called it without them — and TxShell passed `tabId: null`,
  TableDesigner's Apply `tabId: -1`, into a `u64`. Serde rejects all of that
  before the SQL runs, so every one of those features died on a generic
  invoke error. All call sites now pass the full arg set (TxShell's silently
  ignored `limit` arg became the real `maxRows`), and the contract is pinned
  on both halves: `ipc_arg_tests` in `commands/query.rs` drives Tauri's real
  per-arg parsing through a mock-runtime IPC round-trip (missing arg →
  rejected naming the arg; `null`/`-1` → rejected; full set → passes), and
  `tests/invokeArgs.test.ts` diffs EVERY `#[tauri::command]`'s required args
  against EVERY `invoke('…', { … })` object literal in `src/` — a missing
  arg is now a red `npm test`, not a support ticket.

### Added — the engine-completeness round (2026-10-16)

A full sweep of every engine against every feature the shell advertises
(findings + per-item fix log: `docs/plans/engine-completeness-2026-10-16.md`)
— what the geo wave was for display, this round is for reach: a menu entry
that opens a panel that can never work is a bug, and several existed.

- **SQL Server's schema tree grew the three object groups it was missing:**
  **Sequences** (with a synthesized `CREATE SEQUENCE` for *View DDL*),
  **Routines** (procedures and functions; CLR excluded — there is no source
  to edit) and **table Triggers**. The frontend needed no changes — the
  context menus, edit events and drop paths were all kind-gated, not
  engine-gated. Live-verified on the SQL Server 2022 container (suite now
  29 tests).
- **SQL Server panels self-enumerate their schemas.** Routines,
  Maintenance, Documenter and Find-in-database took their schema from the
  default-database picker — which SQL Server deliberately has no arm for
  (three-part names, never `USE`) — so all four opened to "Select a database
  first" forever. Each now lists `sys.schemas` itself with an in-panel
  picker defaulting to `dbo` (`utils/schemaPick.ts`), and Documenter's
  capability gate checks the right flag (`documenter`, not `sqlDba`). A new
  conformance test (`tests/panelInputs.test.ts`) fails if any schema-fed
  panel reachable on a no-database-select engine lacks a self-supply
  mechanism.
- **ClickHouse CSV import.** The wizard's engine-generic batched-INSERT path
  now covers CH: literal quoting mirrors the driver's `esc()` (backslash
  first — never `''` doubling, which CH would silently concatenate), no
  transaction wrap (a failed import says plainly which batches stayed),
  `TRUNCATE TABLE` for replace, upsert refused with the reason (no conflict
  clause exists; ReplacingMergeTree dedupes at merge time), and new tables
  get real CH types plus `ENGINE = MergeTree ORDER BY tuple()`.
- **ClickHouse Monitor presets** — four DBA presets over `system.metrics`,
  `system.asynchronous_metrics` and `system.processes`.
- **Redis browser: a Console tab and a database strip.** The console mounts
  the mini query editor against `redis_command` — read-only sessions get a
  banner and the server-side redisguard refusal, never a client-side guess.
  The strip shows `db0…dbN` chips with key counts and the current database
  highlighted; Sentinel hides it, and `redis::databaseSelect` is a
  registered gap (there is no reconnect machinery — not invented here).
- **SQLite ER diagrams.** The ER panel speaks SQLite now:
  `pragma_database_list` for the schema axis, `pragma_table_xinfo` for
  columns (generated columns included, hidden internals out),
  `pragma_foreign_key_list` for edges — composite FKs grouped by their
  shared id, a columnless `REFERENCES t` coalesced to t's first PK column —
  with FTS5 shadow tables excluded. Verified verbatim against real SQLite.
- **MariaDB-named dump tools.** `mariadb-dump` / `mariadb` join the
  allowlist, the keg scan and the tool specs alongside their mysql twins.
- **PostgreSQL COPY import asks about the header.** *Import via COPY…* now
  prompts header yes/no (`HEADER true` under `FORMAT text` — PG ≥ 15, and
  the error says so below), and is gated to real tables.
- **MongoDB results get the map.** Both grids (Find and Aggregate) gained
  the lazy 📈 Graphics toggle, so GeoJSON pipelines draw like everything
  else.
- **Multi-exec pre-flights Redis writes.** Redis targets in fleet execution
  classify through `utils/redisWrite.ts` — a pure mirror of redisguard's
  baseline vocabulary, drift-guarded by a test that extracts the Rust
  constants — so the read-only block and the prod confirmation fire for
  Redis fleets too (the backend refusal already existed; this closes the UX
  gap).

### Fixed — the engine-completeness round (2026-10-16)

- **MariaDB: guarded EXPLAIN ANALYZE works, and failures stop lying.** The
  quality probe ran MySQL's syntax on MariaDB (`EXPLAIN ANALYZE` is a syntax
  error there; the measured plan is `ANALYZE FORMAT=JSON`) and its catch-all
  then reported the syntax error as a *query timeout* — a fabricated verdict
  in an exported report. The backend now probes `VERSION()` and picks the
  right flavor (and `max_statement_time` vs `max_execution_time`); the
  fabricated-timeout catch-all is replaced by real timeout detection (MySQL
  3024 / MariaDB 1969 / PG) with an honest "(failed)" otherwise, and the
  panel checkbox reads "ANALYZE FORMAT=JSON" on MariaDB.
- **PostgreSQL trigger edits save.** `save_routine` discarded the frontend's
  `DROP TRIGGER IF EXISTS` on PG (a comment claimed it was empty — it never
  was), so every edit to an existing trigger failed 42710 while the DDL
  preview showed the DROP that never ran. Drop-then-create now runs, with
  the original restored if the create fails.
- **Vendored tiberius: two more panic sites disarmed** (an unknown token
  type and an off-spec `Intn` length now return protocol errors — with
  `panic=abort` a panic is a whole-backend crash), and the vendored crate's
  own test suite compiles and runs again (119 tests).
- **ClickHouse header-progress store is bounded** (cap 128, evict
  oldest-by-sequence) — the old guard was inverted and could not grow past
  one entry, so progress lines for concurrent queries collided.
- **Redis editing stops wiping TTLs.** Saving a string now preserves the
  key's TTL (`KEPTTL` where the server has it, explicit re-set otherwise);
  TTL = 0 is refused client- and server-side (it means *delete the key* —
  the UI called it "no expiry"); the three write commands go through the
  audited path; binary values render as hex instead of lossy UTF-8 (matching
  the raw-command path); SCAN results are deduped; the key audit labels its
  sample cap honestly; and Delete / Edit-TTL / Save grey with the reason on
  read-only sessions instead of failing after the click.
- **`mongodb+srv://` round-trips.** The URL keeps its SRV marker through the
  connection form and the driver builds `mongodb+srv://host/db?tls=true` —
  no port, no localhost pinning (an SSH tunnel still wins when configured).
- **SQLite/Parquet default-database traps flipped.** Both engines reported
  `databaseSelect: true`, which lit up a picker that could never do anything
  (there is no `USE`); the caps now say false with `engineGaps` entries
  explaining why.
- **SQLite generated columns complete.** The completion cache and the
  Open-Anything sweep read `pragma_table_xinfo`, so STORED/VIRTUAL generated
  columns hint like stored ones.
- **PostgreSQL range types no longer offer "Edit type…"** — the type editor
  has no range arm, so the menu entry could only strand the user.
- **Schema Compare says why an engine vanished** instead of showing an empty
  picker.
- **Four registered commands were dead code; all four are wired.**
  `sqlite_detach` (SchemaTree → *Detach database*, refuses main/temp),
  `drop_routine` (RoutinePanel *Drop* with confirmation),
  `get_digest_snapshot` (the digest store's view button) and
  `instance_data_remove` (clearing notes/diagrams/undo stacks now forgets
  them server-side instead of resurrecting them next run). A new inverse
  test fails if any registered command has no caller and no reasoned
  exemption.
- **Docs re-aligned with code** (FEATURES, BACKEND, ARCHITECTURE, PLUGINS,
  MSSQL_DEV): the SQL Server tuner is 28 rules not 17, the live suite is 29
  tests not 26, the CH statement-timeout is a per-request setting (there is
  no session to set it on), `redis_shape.rs` shapes replies into grids (not
  "key-shape sampling"), and the plugin polling recipe shows the `usePoll`
  hook instead of the hand-rolled loop it replaced.

## [1.2.0] - 2026-10-13

### Added

- **Self-update, finally: silent check, status-bar progress, restart chip.**
  The updater returns (removed 2026-08-04 for lack of real signing keys —
  now generated, minisign, pubkey in `tauri.conf.json`, private key in
  GitHub secrets + the maintainer's password manager, never the repo). One
  polite background check 10 s after launch and every 6 h against the
  release's signed `latest.json`; a pure semver util
  (`utils/updatePolicy.ts`, fully tested) classifies the delta and two new
  Settings → Updates checkboxes gate auto-download per class — **patch/minor
  ON by default, major OFF** (a major can change behaviour, so it waits for a
  click). An allowed update downloads in the background with a **⇩ chip in
  the status bar** (percent, popover with notes link + cancel); when done it
  becomes **↻ Restart to X.Y.Z** via the process plugin's `relaunch()`. A
  disallowed class gets a passive "⇩ X.Y.Z available" chip opening the
  release page. A failed check renders nothing and retries next launch — the
  updater never opens a dialog. Backend: two new commands (`update_check`,
  `update_download_and_install` — **168 commands**), typed errors, and a
  `TXUI_UPDATE_ENDPOINT` env override for a staging manifest without
  rebuilding (https-only in release builds — the local http loop is a
  debug-build affair, and it must run from inside the built `.app`: the
  install step derives the bundle root from the executable path and would
  swap `target/debug/` itself). `bundle.createUpdaterArtifacts` is on, so
  the bundler emits the `.app.tar.gz` / `.sig` updater artifacts. The download is not abortable mid-flight: the chip's
  Cancel means "stop telling me", the install still lands for the next
  natural restart. CI: both `release.yml` copies pass the signing env to
  tauri-action, which emits `.sig` files and publishes `latest.json` into
  the same draft — **an update goes live only when the release is
  published**, the draft gate is the staging mechanism. **Portability:
  macOS (bundle swap), Windows (passive NSIS) and Linux AppImage
  auto-install; a deb/rpm install is owned by the package manager and gets
  the notify-only chip instead** — the fallback is automatic on the
  backend's typed `not_updatable` error (new `ErrorCode`, wire-spelling
  tested on both sides). No `platformCaps` entry: the gap is package format,
  not OS. **Rollout note: 1.1.0 ships no updater, so 1.1.0 → 1.2.0 still
  happens via brew/curl/manual; auto-update works from the first release
  carrying it onward.**

- **One-line install: `curl -fsSL https://tuxie.eu/txui/install.sh | bash`.**
  `site/install.sh` (deployed with the site) detects the platform, resolves
  the latest release from the GitHub API (or takes a pinned version),
  downloads the right bundle and **verifies it against the release's
  `sha256sums.txt` — fetched from GitHub, not from the web host**, so a
  tampered mirror cannot slip a bad binary past it. macOS: dmg → TxUI.app in
  /Applications (~/Applications fallback) with the quarantine attribute
  removed — no right-click → Open dance on the ad-hoc-signed build. Linux
  x86-64: AppImage into ~/Applications plus a .desktop entry; `--deb`
  installs via apt instead. End-to-end tested against the real 1.1.0 release.
  The release workflow gains a trailing `checksums` job that publishes that
  `sha256sums.txt` (both release.yml copies kept identical).
- **Homebrew tap: `brew install --cask tuxie80/tap/txui`.** New repo
  `tuxie80/homebrew-tap` with the cask (universal dmg, sha256-pinned,
  Gatekeeper caveat documented); `brew upgrade` tracks future releases.
  `dev/bump_tap.sh` updates the cask from a release's checksums file and is
  now a step in the release checklist. The website gains an Install section
  with both commands. Windows stays on the NSIS/MSI download from the
  release page (a PowerShell `irm|iex` installer is the noted follow-up).

- **Rename refactoring in the 🔗 Find usages panel — previewed migration
  scripts, certain-hits-only.** "✏ Rename…" builds a deterministic script —
  drop dependents → the rename → recreate dependents — opened in an editor
  buffer, so running it goes through the normal write path (sqlguard, prod
  ack); no in-place rewrite, no second execution path, no new commands. Only
  `certain` usages are rewritten; `likely`/`possible` hits are listed with
  line numbers and never touched, and an object is dropped only when its full
  CREATE text was fetched AND the rewrite located the reference in it.
  MySQL/MariaDB: views/routines/triggers/events recreated from `SHOW CREATE`
  with quote style preserved, compound bodies wrapped in `DELIMITER //`,
  `RENAME COLUMN` gated on server version (old servers get a warning, not a
  synthesized `CHANGE COLUMN`). PostgreSQL: catalog-referenced objects
  (views, constraints, indexes, trigger bindings) follow the rename by
  themselves — verified live and listed as informational; only routine bodies
  are recreated via `pg_get_functiondef`. Pure core `utils/renameScript.ts`
  (66 tests) over a refactored shared `classifyHits()` in `utils/findUsages.ts`
  so search and rewrite can never drift. Live-verified end to end on MySQL
  8.4 and PostgreSQL 17 — including a planted `likely` hit left unchanged and
  failing loudly at call time exactly as its review item predicted. Engine
  scope: MySQL-family + PostgreSQL; other engines greyed with the reason.
  Portability: identical on all three desktops (pure util + existing query
  paths).

- **PostgreSQL plan depth: BUFFERS / WAL / SETTINGS, per-loop estimation
  error, parallel-worker findings.** EXPLAIN for PG now requests
  `(ANALYZE, BUFFERS, WAL, SETTINGS)` on both the plan view and the SQL
  Quality guarded path, with automatic fallback to the old option set on
  PG < 12. The plan view gains: a **"Worst estimate"** banner callout and a
  per-node Estimate-miss stat — now computed **per loop**, so a
  well-estimated 2000-loop inner node no longer reads as a 2500× miss;
  **parallel-worker degradation** findings (`Workers Planned` vs `Launched`
  per Gather node, critical at 0 launched) with a banner chip and a Workers
  tree column; per-node **buffer stats** (hit/read blocks + MB from storage)
  with a `disk reads` finding on self-attributable read-heavy nodes; and a
  `.plan-meta` strip rendering non-default planner settings (overrides like
  `enable_seqscan=off` highlighted) and WAL totals. Live-verified against a
  throwaway PG 17 cluster (settings captured verbatim, degraded-worker plan
  produced exactly the finding, WAL-generating INSERT plan parsed). MySQL
  explain untouched. Portability: identical everywhere.

- **Kill other sessions' ClickHouse queries through the one audited kill
  path.** `kill_processes` gains an optional `queryIds` arm: the Processes
  panel now lists ClickHouse `system.processes` rows (selectable by
  `query_id`, long-query tinting works via `elapsed`), and "Kill query" issues
  a parameter-bound `KILL QUERY … ASYNC` per id — TxUI's own in-flight queries
  are refused ("use the editor's Stop button"). "Kill connection" is greyed
  with the reason (HTTP is stateless; there is no connection to terminate).
  Audit logging, the read-only gate and outcome reporting ride the unchanged
  existing path. Live-verified against ClickHouse 26.9 (listed, killed, victim
  exited `QUERY_WAS_CANCELLED`). No new command.

- **Result charts: scatter type + explicit multi-Y series picker.**
  `ResultChart` gains a scatter plot (numeric X picker, per-point hover,
  ≤2000 points/series sampling with the stride reported) and a series-picker
  popover for line/area/scatter (checkbox list of numeric columns, remembered
  per chart type; inference remains the default). All chart math extracted to
  pure `utils/chartData.ts` (17 tests). PNG/SVG/clipboard export covers the
  new types automatically via the existing ER-export path.

- **Render-smoke harness: every component now mounts in `npm test`.**
  `dev/render-smoke/` (rolldown bundling — this repo's Vite 8 has no esbuild —
  with a programmable Tauri stub, a hand-rolled DOM shim with real event
  bubbling, canvas/ResizeObserver/CodeMirror support, prop auto-probing) plus
  `tests/renderSmoke.test.ts`: **all 120 component files mount with effects
  running, zero failures**, including the previously never-rendered surfaces
  (Map view with painted canvas, Security panel in both vault states, vault
  gate, all 9 Settings tabs clicked through, pre-flight/write-confirm,
  chart presets, native-menu event paths). Wave 6 §1 closed; CLI:
  `node dev/render_smoke.mjs`. Found zero shipping bugs — every failure was a
  fixture or shim gap.

### Changed

- **Pivot hardening**: pivot columns capped at 100 — past the cap the most
  frequent values stay columns and the rest fold into an exact-totals
  `(other)` column with an on-screen note (previously a 100k-distinct-value
  column rendered ~100k `<th>`s and froze the webview); grouped/pivoted
  results gain copy/export in all grid formats (export emits ALL groups, not
  just the 5,000 displayed); DECIMAL-string/NULL aggregate semantics pinned
  by tests. 500k rows group in ~94 ms.
- **Redis live-test seam**: `redis_browser.rs` commands factored into
  `pub(crate)` bodies (the codebase convention) so `#[ignore]`d live tests
  can drive them against standalone/cluster/sentinel fixtures via
  `TXUI_REDIS_TEST_PORT` / `_CLUSTER_PORT` / `_SENTINEL_PORT`.
- **Docs re-aligned with code**: docs/BACKLOG.md is now empty of open items
  (#6 pivot, #7 rename, #8 MySQL debugger all closed — 7 and 8 had partly
  shipped already); docs/NEXT.md Wave 3 object tree, Wave 5 SQLite/ClickHouse
  tuner + Parquet + Redis items, Wave 6 §1 and charting #3 marked done with
  verification notes.

### Fixed

- **Find-usages under-reporting**: a quoted name directly after a keyword
  (`FROM \`orders\``) misclassified as `likely` — `keywordBefore` didn't step
  over the opening quote. Now `certain` (this also feeds rename rewriting).
- **Redis Sentinel status column always blank** — live Redis 8.x Sentinel has
  no `status` field in `SENTINEL MASTERS`/`REPLICAS`; the state lives in
  `flags`. Fixed with a flags fallback, live-verified (master + replica).
- **Cluster MOVED/ASK errors classified as `Unknown`** — now typed
  `Unsupported` (a capability gap, correctly non-retryable). True
  redirect-following needs the redis crate's cluster client — a deliberate
  feature decision, reported not built.
- **Valkey misidentified as "Redis 7.2.4"** — the tuner read only
  `redis_version` (Valkey's compat baseline); it now detects
  `server_name: valkey` + `valkey_version`, reports flavor `valkey`, and does
  the EOL lookup against the valkey product. Live-verified against Valkey
  9.1.2 (the full browser/tuner/write-guard matrix is green; cluster and
  Sentinel topologies verified on Redis 8.10 — see docs/NEXT.md Wave 5).
- **Two literal NUL bytes in `utils/killAnalyze.ts`** (meant to be `\x00`
  escapes in a template literal) — replaced; the bytes blocked text tooling
  on the file.
- **Plan findings silently dropped from zero-self-time nodes** (a Gather with
  0 self time never surfaced its worker findings) and **PG buffer counts
  double-counted up the tree** (per-ancestor findings on cumulative counts;
  findings now judge self-attributable blocks). Both exposed by the new
  live PG 17 plan captures.

### Website & tooling

- **Website redesign** (tuxie.eu/txui): brand blue `#0000cd` with an orange
  contrast secondary; self-hosted Space Grotesk / Inter / JetBrains Mono
  (OFL, no CDN); the dot-particle database icon is now an ambient full-page
  background — several glyphs drifting on slow orbits, mouse-reactive — with
  every card floating over it in blurred glass; gradient buttons throughout.
  Tabbed engines/screenshots, compact layout and terminal install boxes from
  the first pass carry over.

- **Version lives in exactly one place: `package.json`.** The seven other
  carriers (`src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`,
  `src-tauri/tauri.conf.json`, the `README.md` badge, the website's
  `site/index.html` badge + footer, the newest CHANGELOG entry header, the
  AGENTS.md line) are written by `dev/sync_version.mjs` —
  `npm run version:sync -- X.Y.Z` bumps everything in one command (including
  renaming the changelog's `[Unreleased]` section with today's date and
  regenerating `docs/inventory.json`), and a bare `npm run version:sync`
  checks for drift. Enforcement: `tests/versionSync.test.ts` runs the same
  assertions on every `npm test`, so a hand-edit or a forgotten sync fails
  loudly instead of shipping quietly. **The website itself**
  (tuxie.eu/txui) gains the 1.1.0 badge and the Galera cluster suite in the
  engine and feature cards; the generated docs page already embeds the Galera
  guide, deep-dive anchors and the new screenshots.

- **Website deploy is now scripted and part of the release procedure** —
  `dev/deploy_site.sh` publishes `site/` + `docs/` to the Wedos hosting
  (tuxie.eu/txui) over plain FTP in one command; additive mirror (server-only
  files like the demo video survive), markdown sources excluded, password via
  `TXUI_DEPLOY_PASSWORD` or a hidden prompt — never the repo, never argv.
  AGENTS.md's release checklist now has the deploy as step 3, before the
  draft release is published.

## [1.1.0] - 2026-10-12

### Added

- **Kill from the cluster-wide Galera processlist — per-row, routed to the
  row's OWN node** (❖ Galera cluster panel → ▦ Processes; new
  `galera_cluster_kill` command — 166 commands). The merged process view
  merged every node's threads but offered no way to act on one: thread ids
  are node-local and the poll sessions are ephemeral. Every `user` row with a
  numeric id now gets a **Kill** button (applier/rollbacker/system rows never
  do — killing one breaks replication; the predicate is the pure, tested
  `killableRow`), which opens an inline confirm strip naming the node, thread
  id, user@host, age and query, with "Kill query N" / "Kill connection N".
  The backend takes the node's `ConnectionConfig` WHOLE (saved or ad-hoc
  "Monitor once" — the same address join the ⌁ Watch log tail uses), opens a
  short-lived session for it and issues the KILL through `do_kill_processes`
  — the factored body of `kill_processes`, so no kill bypasses the existing
  read-only and self-kill gates, and the ephemeral session is always torn
  down. Logging and audit are the Processes panel's own pieces
  (`killLogLine` + `logAudit`), attributed to the row's node by name.
  **Portability: identical on all three desktops** — one KILL over the
  existing session machinery, no shell, path or OS service anywhere, no
  `platformCaps` entry. **Engine scope: MySQL-family** — the cluster
  processlist is MySQL-only; a non-MySQL config is refused with a typed
  `unsupported` error before any connect attempt. **Privileges:** killing
  others' threads needs CONNECTION_ADMIN/SUPER — unknown-means-allowed, and a
  refusal surfaces inline as the row's outcome; read-only connections are
  refused server-side before a session is even opened; a **prod**-environment
  node additionally requires typing the thread id before the buttons arm (the
  EVICT typed-confirm precedent). Note: `kill_processes` itself still has no
  prod guard (the per-session Processes panel is unchanged by design — a
  server-side prod check there is a separate decision).

- **Galera user documentation — the feature surface finally has pages.** New
  `docs/GALERA_DEEPDIVE.md` (the whole arc: detection-by-VARIABLE, the
  per-session ❖ Galera tab, the cluster panel with write routing and per-node
  log tailing, the background watch, the tuner pack, the Playground scenarios,
  the deliberate non-features and the live-verification record) and a
  task-oriented `docs/user-guide/galera.md` with three generated screenshots
  (52 per-session tab, 53 cluster panel, 54 SST donor card) captured by the
  mock-Tauri pipeline from new wsrep fixtures in `dev/doc-fixtures.mjs` (real
  MariaDB 11.8 rows mined from `tests/fixtures/galera-status-mariadb118-*.txt`,
  with synthetic per-poll counter deltas so rates, write shares and the
  ✎ write target badge have a second poll to diff). The help-site panel sweep
  picks up the previously missing `galera-cluster` panel shot from the same
  fixtures (35/36 — only SQL Server's Query Store is unreachable under the
  mock). Getting the pipeline green surfaced and fixed two real panel bugs
  (see Fixed: the per-poll rate baseline, the StrictMode `mountedRef`) plus
  three dev-tooling breaks: the mock's `search_*` fallback returned `null`
  (HistoryPanel crashed into the full-window ErrorBoundary, silently ending
  the panel sweep mid-menu), and `shoot_userguide.mjs` still addressed the
  pre-regroup menu labels (`Monitor → Processes`, `Server → Tuner`).

- **SST/IST server-log tailing in the multi-node Galera cluster panel — the
  transfer card turns determinate on ANY node with SSH, saved or ad-hoc**
  (❖ Galera cluster panel; new `galera_cluster_sst_tail` command — 165
  commands). The per-session Galera tab's v5 "⌁ Watch server log" required a
  live `session_id` plus a SAVED `connection_id` (the SSH lookup went through
  `state.configs`), which the cluster panel's ephemeral per-poll sessions and
  ad-hoc "Monitor once" nodes could never satisfy. The new command takes the
  `ConnectionConfig` WHOLE — saved from the panel's own list, ad-hoc from the
  discovery clone (`buildAdhocConfig` spreads the seed's SSH fields and keeps
  the seed's id, which is what makes the SSH password resolve) — opens an
  ephemeral session for it, and funnels into the same shared `run_sst_tail`
  body the per-session command now calls (a behaviour-preserving refactor:
  log-path discovery, `tail -n 200 -F` over `spawn_ssh_exec`, the Channel
  event stream, the ext-job cancel). When a node's transfer card is active it
  offers **"⌁ Watch log"**; with a percentage in the log the card upgrades
  from the pulse bar to a **determinate fill** ("Receiving SST… 64%") plus the
  last raw log lines, and a **■ Stop** rides the unchanged `cancel_watched`
  oneshot. Tails auto-stop when the transfer resolves, the node leaves the
  poll or the selection, the process view takes over, or the panel unmounts.
  Honest failure by construction: a mid-SST joiner refuses TCP (live-verified
  on MariaDB 11.8 rsync SST), and that connect failure arrives as the terminal
  `ended` event rendered inline on the card — never an error the UI must
  special-case, never a hang. **Portability: identical on macOS, Windows and
  Linux** — the same mechanism as v5: the tail rides the system `ssh` client
  (`db/ssh.rs`) and `tail -F` runs remote-side, so no new client-side OS
  dependency and **no `platformCaps` entry**; the gate is on the CONNECTION
  having SSH configured, shown greyed with the reason, never hidden. **Engine
  scope: MySQL-family Galera nodes** on SSH-configured connections (MariaDB
  Galera / PXC) — non-MySQL configs are refused with a typed `unsupported`
  error before any connect attempt. **No privilege gate beyond v5's** — the
  only SQL is the `SHOW VARIABLES` log-path discovery (read-family, passes on
  read-only configs); the SSH side reuses the connection's own credentials
  (askpass env, never argv).

- **Cluster-aware write routing — the Galera cluster panel now says WHICH
  node writes should go to** (❖ Galera cluster panel; zero new probes, zero
  new Tauri commands — the ranking is the pure, unit-tested
  `utils/galeraWriteRouting.ts` over the summaries and write shares the poll
  already computes). Every poll ranks the live nodes as write targets:
  ineligible when unreachable, non-Galera, not Synced (Donor/Desynced,
  Joiner, Joined, non-Primary — an unreadable state is ineligible, never
  guessed) or mid SST/IST; eligible nodes score +2× their current write share
  (keeping writes where they already land avoids NEW cross-node conflicts)
  and pay for the slow-node signals in the panel's own warn vocabulary (flow
  control −3/−1 at the 10%/1% thresholds, apply-queue average −2 above 1.0,
  instantaneous recv/send queues −1 each above 8), ties broken by share then
  name so the ranking never flickers between polls. The recommended node's
  card head carries an **"✎ write target"** badge (its tooltip lists the
  reasons); the findings strip names the recommendation — and **warns when
  writes land dominantly (≥ half) on a node that is NOT the healthy choice**
  ("Writes land on X but Y is the healthier write target — X is flow-control
  throttled"), the multi-writer advice finally with a name on it. A new
  **"✎ Open writer"** toolbar button opens a session on the recommended node
  with a fresh query tab (the `dbgui:open-connection` drill-in choke point
  gains a `newTab` flag; App dispatches `dbgui:new-tab` once the session
  mounts) — greyed with the reason when no synced, healthy node exists, never
  hidden; ad-hoc "Monitor once" nodes rank and badge but are not open targets
  (they have no saved connection). Deliberately advisory: TxUI recommends,
  the user clicks — no silent re-routing of an existing session.
  **Portability: identical on macOS, Windows and Linux** — pure util plus
  webview wiring over the existing poll; no shell, path, key label, external
  binary or OS service; no `platformCaps` entry. **Engine scope:
  MySQL-family** — lives in the Galera cluster panel, so MariaDB Galera / PXC
  only. **No privilege gate** — reuses the poll's SHOW STATUS/VARIABLES data,
  which needs no grant (unknown-means-allowed); the only action is opening a
  session on a connection the user already saved.

- **Cluster-wide processlist — "what is every node executing right now", in
  one merged view** (❖ Galera cluster panel, "▦ Processes" toolbar toggle;
  new `galera_cluster_processlist` command — 164 commands). The toggle swaps
  the panel's main area between the node grid and the merged process table;
  while it is active the cluster poll pauses (one poll at a time — state
  clocks and rate baselines keep their last values, the same tolerance a
  failed poll already gets) and the process poll runs `SHOW FULL
  PROCESSLIST` on every selected node on the same 5 s cadence, the same
  ephemeral-session fan-out (concurrency cap, 30 s per-node timeout,
  ad-hoc "Monitor once" configs under their synthetic stable event ids) and
  the same read-only-by-construction guarantee. The backend ships raw
  columns + string rows (NULL → `""`); ALL interpretation is the pure,
  unit-tested `utils/galeraProcesslist.ts`: columns are looked up BY NAME
  because order differs across MySQL/MariaDB/Percona versions; threads
  classify as user / wsrep applier / rollbacker / system (grounded on the
  live MariaDB 11.8 processlist — "wsrep aborter idle"); identical
  normalized queries group across nodes ("×3 nodes — writeset apply" vs a
  local read on one; the probe's own SHOW FULL PROCESSLIST is excluded — it
  would always group); applier/system threads collapse per node; rows sort
  longest-running first; unreachable nodes render their error inline. The
  PROCESS-privilege reality is handled honestly: without PROCESS a fresh
  ephemeral session sees only its own thread, so the UI watches for the
  discriminating shape — ≤1 user thread AND 0 applier threads on EVERY
  answering node (an idle cluster keeps applier threads, so it never
  false-positives) — and shows an info bar with the GRANT PROCESS ON *.*
  hint instead of a confusingly empty table. KILL is deliberately not
  offered anywhere in this surface (kill_processes is session-scoped; this
  view observes) and the table footer says so. **Portability: identical on
  macOS, Windows and Linux** — one SHOW per node over the existing session
  machinery; no shell, path, key label, external binary or OS service; no
  `platformCaps` entry. **Engine scope: MySQL-family** — non-MySQL configs
  (saved or ad-hoc) are skipped with a note event, as in the cluster poll.
  **Privileges: optional, degraded mode explained in-UI** — the probe needs
  no grant (every account sees its own threads; unknown-means-allowed), and
  the missing-PROCESS shape is detected and named rather than mistaken for
  an idle cluster.

- **Galera cluster analytics bundle — four readings of the data the cluster
  poll already delivers** (❖ Galera cluster panel; zero new probes, zero new
  Tauri commands, all math in pure unit-tested utils modules).
  **Ghost-member / arbitrator awareness** (`utils/galeraGhosts.ts`): a member
  that appears in every node's `wsrep_incoming_addresses` but is matched by no
  polled or ad-hoc connection config (matched on the discovery module's
  canonical host:port, so `localhost` ≡ `127.0.0.1`) is a "ghost" — seen in
  ≥2 consecutive polls AND with every reachable node reporting
  `cluster_size == ok-nodes + ghosts` it classifies as a *likely arbitrator*
  and renders as a greyed, dashed ghost card ("answers Galera (gcomm), not
  SQL — N polls", tooltip naming garbd and its quorum vote); anything else is
  an *unknown member*, the only shape that earns a finding (info:
  "unreachable and not an arbitrator pattern — investigate"). A polled-but-
  down node is covered by its config and stays the existing unreachable
  finding, never a ghost. **Certification-conflict analytics**
  (`utils/galeraConflicts.ts`): `wsrep_local_cert_failures` (originating
  side) and `wsrep_local_bf_aborts` (victim side) become per-node RATES
  against the previous poll with consecutive-poll streaks — a per-card
  "conflicts: cert 0.3/s · bf 0.0/s" stat plus two sustained-rate (≥2 polls)
  warnings: cert failures rising on >1 node → "multi-writer hotspot", bf
  aborts concentrated on one node → "node C is the conflict victim".
  **Write-source distribution** (`utils/galeraWriteSources.ts`):
  `wsrep_replicated` deltas (parseGaleraStatus now exposes the write-set
  COUNTS beside the bytes) give each node a "writes here: 62%" card stat —
  the share of cluster-originated writes — plus a single-writer info finding
  and, only when certification failures are actually sustained, the
  multi-writer warning ("possible ≠ observed"). **Quorum advisor**
  (`utils/galeraQuorum.ts`): a compact header line, "3 nodes — survives
  losing 1" / "2 nodes — losing ANY node loses quorum" (strict majority of
  the current component), with warnings for even-sized components ("a tie
  has no majority — run an arbitrator or add a node"), elevated split-brain
  wording at size 2, and info at size 1. The #8 payoff: garbd counts toward
  `wsrep_cluster_size`, so 2 nodes + arbitrator reports 3 and correctly does
  NOT warn — and when no size is readable, classified arbitrator ghosts
  count toward the effective size. **Portability: identical on macOS,
  Windows and Linux** — pure presentation math over existing poll rows; no
  shell, path, key label, external binary or OS service; no `platformCaps`
  entry. **Engine scope: MySQL-family Galera only** — the panel's poll is
  wsrep by construction, and ad-hoc/saved non-MySQL configs are already
  skipped with a note. **No privilege gate** — everything derives from the
  `SHOW GLOBAL STATUS/VARIABLES LIKE 'wsrep%'` rows the panel already reads;
  no grant needed beyond connecting. The 3-node test fleet has no garbd, so
  ghost/arbitrator behavior is covered by constructed-snapshot unit tests
  (including the proof that a normal all-ok 3-node poll produces nothing).

- **Galera cluster auto-discovery + one-click adoption — no more hand-creating
  one saved connection per node.** The node you are connected to already knows
  its cluster mates (`wsrep_incoming_addresses`), and the Galera tab's existing
  5 s poll already reads it — discovery needed no new probe anywhere. When the
  tab (❖ Galera in the Replication panel) sees members that no saved MySQL
  connection covers, a banner offers — never forces — three actions.
  **"Add as connections"** runs the new `galera_adopt_members` command: each
  unsaved member becomes a clone of the current connection's config (fresh id,
  member's host/port, name like `db @ 127.0.0.1:3342`, folder named after the
  cluster) with BOTH secrets copied server-side to the new ids' keys
  (`dbgui:{…}` and `dbgui-ssh:{…}` — they never cross to the frontend), so the
  adopted nodes authenticate with the same credentials and SSH settings and a
  later delete cleans up the right keys; the sidebar refreshes via
  `dbgui:connections-changed` and the banner clears itself. **"Monitor once"**
  parks id-preserving ad-hoc config clones in the new in-memory
  `store/galeraAdhoc` (this app run only, deliberately not persisted) and opens
  the ❖ Galera cluster panel, which now ships them as `adhocConfigs` to
  `galera_cluster_poll`: the backend polls each through the exact same
  per-node path as a saved connection — same semaphore, 30 s timeout, cleanup
  — but uses it directly, never touching `state.configs`; the config keeps the
  seed's id (secret resolution keys on it) while its Node events carry a
  synthetic but STABLE per-member `connection_id` (RFC-4122-shaped FNV-1a hash
  of `adhoc:{seed}:{host}:{port}`), so the merge never collides with the
  seed's own node and state clocks/rate baselines survive across polls. Ad-hoc
  nodes merge as ordinary Node events — findings, split-brain detection,
  donor↔joiner pairing and the gcache math all apply — and a slim notice bar
  ("Monitoring N unsaved node(s) — Save all as connections / ×") keeps the
  state visible and offers the same adoption (which then swaps the nodes to
  their new saved ids seamlessly) or a return to saved-only. **Dismiss** hides
  the banner per connection (localStorage) until the unsaved-member count
  grows past the dismissed one. The matching is the pure, unit-tested
  `utils/galeraDiscover.ts`: `localhost` ≡ `127.0.0.1` ≡ `::1`, default port
  3306, IPv6 brackets, duplicates and 'AUTO' all fold — without that, the
  banner would offer to "discover" nodes already saved. Verified live against
  the 3-node MariaDB 11.8 cluster (3341-3343, `galera_discover_live` ignored
  test): both adopted connections open live sessions with the copied secret,
  and an id-preserving ad-hoc config polls a live node — ok, cluster
  `txui-galera`, size 3 — under its synthetic event id while `state.configs`
  gains nothing. One honest caveat that fleet exposed: it runs
  `wsrep_node_incoming_address=AUTO` (the MariaDB default), so its
  `wsrep_incoming_addresses` reads `AUTO,AUTO,AUTO` and the banner stays
  hidden there — AUTO is tolerated by design; the banner appears where real
  host:port tokens are reported (PXC, or MariaDB with the address set).
  **Portability: identical on macOS, Windows and Linux** — SHOW probes and the
  existing poll/event machinery only; no shell, path, key label, external
  binary or OS service; no `platformCaps` entry needed. **Engine scope:
  MySQL-family** — the banner only exists on the Galera tab, which itself only
  renders when `wsrep_on` is ON; non-MySQL ad-hoc configs are skipped with a
  note event, not an error. **No privilege gate** — the discovery data arrives
  on the same SHOWs the tab already runs, and adoption is a local operation on
  the connection store.

- **MySQL Group Replication (MGR) — a third topology tab in the Replication
  panel** (⟡ Group replication, beside ⇄ Async and ❖ Galera; mysql engine
  only). Detection is one tolerant three-way probe through `monitor_query`
  (`information_schema.PLUGINS WHERE PLUGIN_NAME='group_replication'`): no row
  → "Group Replication is not active on this server" (plain MySQL, and every
  MariaDB — GR is MySQL-only, and the empty state says exactly that);
  installed-but-not-ACTIVE named as its own state; ACTIVE with an empty
  members table → "plugin active, but the group is not started" with the
  `START GROUP_REPLICATION` hint. Once running, the tab polls
  `performance_schema.replication_group_members` +
  `replication_group_member_stats` + the identity SELECT every 5 s (the
  Galera tab's pause/watchdog/updated-stamp conventions) and renders the
  group block (name, single/multi-primary, local address, seeds, committed
  GTID set), a member table (host:port, PRIMARY/SECONDARY badge, state badge
  — ONLINE green / RECOVERING pulsing amber / ERROR·UNREACHABLE·OFFLINE red,
  version, "this node" from `@@server_uuid`) and per-member transaction stats
  (certified, conflicts, cert queue, applier queue = the apply-lag signal,
  applied, proposed, rollback). Pure health rules
  (`utils/groupReplication.ts`, 39 unit tests + a live-captured fixture):
  member ERROR/UNREACHABLE → crit, OFFLINE → warn, RECOVERING → info
  (provisioning, links to the clone card), single-primary with no PRIMARY →
  crit, multi-primary → info, conflicts > 0 → warn, applier queue growing or
  deep → warn. **Clone provisioning progress** (MGR's SST equivalent): while
  any member is RECOVERING the poll opportunistically reads
  `performance_schema.clone_status`/`clone_progress` (absent plugin or idle
  tables → nothing renders, the WSREP_INFO convention) and folds the seven
  documented stages into a **determinate byte-level bar** — the percentage
  Galera's SST cannot offer over SQL. Parsing is column-name-driven and
  nullable (8.4's `CHANNEL_NAME` prefix, 5.7/early-8.0 rows without
  `MEMBER_ROLE`/`MEMBER_VERSION` — unknown versions degrade, never crash).
  Zero new Tauri commands (everything through `monitor_query`). Verified live
  against a single-node MGR fixture on the my84 fleet instance
  (`dev/mgr_fixture_setup.sql` — SET PERSIST only, full teardown documented;
  `dbctl start my84` re-bootstraps the group and reports "(MGR ONLINE)";
  `dev/mgr_live.mjs` drives the real parsing/health logic against the live
  rows; `tests/fixtures/mgr-members-single.txt` is the capture). Found and
  fixed along the way: `dbctl`'s catalog still pointed my84/my97 at the brew
  formulas, and `brew services start mysql@8.4` boots the 8.4 binary against
  the WRONG datadir on the WRONG port — both are now the per-instance
  LaunchAgents the fleet actually uses.
  **Portability: identical on macOS, Windows and Linux** — performance_schema
  and information_schema reads only; no shell, path, key label, external
  binary or OS service; no `platformCaps` entry needed. **Engine scope:
  MySQL 8.0/8.4/9.x only** — MariaDB has no Group Replication (the probe
  fails softly to the honest empty state; verified live against MariaDB
  11.8). Clone progress is opportunistic: servers without the clone plugin
  render the tab without the bar. **No privilege gate** — the probe and both
  performance_schema tables are readable by any account that can query at
  all; unknown-means-allowed applies and nothing is greyed.

- **Galera consistency spot-check — proof that every node holds the same
  rows.** The ❖ Galera cluster group view gains "⇄ Spot-check table…": name a
  `schema.table` (prefilled from the current connection's default database),
  pick a sample (1k/10k/100k rows, or *full table* behind an explicit
  "I understand this reads the whole table on every node" checkbox), and every
  selected node computes the same `SUM(CRC32(CONCAT_WS('#', col…)))` +
  `COUNT(*)` over the same PK-ordered sample — ORDER BY pk LIMIT N is
  deterministic exactly when the data is identical, and `CONCAT_WS`'s
  skip-NULLs semantics are the same on every node because the expression is
  byte-identical everywhere (columns in declared order from
  information_schema; NULLs skipped, a documented choice over per-column
  COALESCE). Galera certification is synchronous, but wsrep_on=OFF drift,
  local writes and repair accidents are real — this is the DBA's verification.
  All-equal renders one green line; a difference renders a red card **naming
  the divergent node(s)** (majority vote; a 2-node tie names no villain) with
  a node-by-node rows/checksum/elapsed table, the likely causes and a copyable
  report. New command `galera_consistency_check` (161 → 162), multi_exec-shaped
  (ephemeral per-node sessions, concurrency cap 6, 30 s per-node timeout — a
  failed node is **inconclusive**, never a blocker). Guardrails: read-only by
  construction — the SQL is builder-generated (identifiers backtick-quoted,
  literals quote-doubled so NO_BACKSLASH_ESCAPES cannot break them out, the
  limit a u64) and no typed text ever executes; sample sizes are clamped
  server-side (≤1M); a table with no primary key **refuses sample mode** with
  the deterministic-sampling explanation and offers full-table instead. The
  comparison, verdict and report are the pure `utils/galeraConsistency.ts`
  (14 unit tests); 9 Rust unit tests cover the SQL builders and quoting.
  **Portability: identical on macOS, Windows and Linux** — CRC32 SQL over the
  same ephemeral-session machinery the cluster poll already uses; no shell,
  path, key label, external binary or OS service; no `platformCaps` entry
  needed. **Engine scope: any MySQL-family multi-node set** — built for Galera
  clusters (MariaDB Galera / PXC) but the check is engine-agnostic inside the
  family, so asynchronous primary/replica sets get an honest answer too.
  **Privileges: nothing beyond SELECT on the table** (information_schema
  metadata is every user's own schema view); read-only connections work.
  Live-verified 2026-10-02 against the real 3-node MariaDB 11.8 cluster
  through the actual command path (`cargo test --lib galera_consistency_live
  -- --ignored`): `galera_smoke.cc_test` (5,000 rows) read checksum
  **10690091660391** on all three nodes (8–11 ms per node, sample and full
  mode agreeing); a one-row wsrep_on=OFF drift on galera2 flipped its
  checksum to **10688636831386** while galera1/3 kept 10690091660391 — the
  divergent node named, row counts equal (a changed value, not an insert);
  after repair all three read 10690091660391 again; a no-PK table refused
  sample mode on every node with the explanation. Table dropped; cluster left
  3× Synced, size 3.

- **Background Galera cluster watch — monitor a cluster with no panel open.**
  The ❖ Galera cluster group view gains an opt-in "Watch this cluster in the
  background" toggle bound to the current node selection (the watch's identity
  IS its node set — one loop per cluster): while the app runs, the cluster's
  nodes keep polling every 30 s (15/30/60/120 configurable in the toggle's
  popover), the first feature that polls and writes history without a panel.
  The loop lives in a frontend store (`store/galeraWatch.ts`, the
  logStore/runningTasks pattern — it survives the panel unmounting); every
  decision is the pure `utils/galeraWatch.ts` round processor: per-node
  transitions diffed with the same `galeraEventsFromTransition` rules the open
  tab uses and persisted to each node's Incident timeline via
  `record_galera_event` (plus `reachability` rows once a node has failed 3+
  consecutive polls — one dropped probe is a blip, three is a down node — and
  its recovery), and an **OS notification** fires only on what is worth
  interrupting for: split-brain suspicion (merge CRIT findings, or a node's
  own state-UUID change), a member leaving, a node unreachable for 3+ polls,
  flow control crossing the critical threshold, and an SST starting/finishing
  (donor↔joiner pairing appearing/vanishing). Notifications are rate-limited
  per event key (15 min) and the same incident reported by several nodes
  collapses to one alert; the timeline keeps every transition regardless.
  Conservative by construction: off by default, opt-in per cluster; read-only
  SHOW probes on the same ephemeral per-poll sessions `galera_cluster_poll`
  already opens (works on read-only connections, no session can leak); the
  watch stops itself when every watched connection has been deleted; the off
  switch lives in the panel toggle, in the status bar's "⟳ N running" popover
  (the watch registers with the tab-activity registry, Stop button included),
  and in app shutdown. Enabled watches persist (one localStorage key) and
  resume on the next app run. No new Tauri commands. **Portability: identical
  on macOS, Windows and Linux** — SHOW probes plus the existing in-app OS
  notification plugin, no shell, path, key label, external binary or OS
  service; no `platformCaps` entry needed. **Engine scope: Galera clusters**
  (MariaDB Galera / PXC, the nodes the group view already polls). **Privileges:
  none beyond SHOW STATUS**, unknown-means-allowed — a missing wsrep key
  degrades a rule to silence. Live-verified 2026-10-02 against the real 3-node
  MariaDB 11.8 cluster (dev/galera_watch_live.mjs driving the actual round
  processor against live polls): `dbctl stop galera3` produced the size 3→2
  "a member left" timeline rows and notification on the survivors, the
  3-strikes "unreachable" row + notification, and `dbctl start galera3` the
  reachable-again recovery and 2→3 rejoin rows; a healthy cluster polls in
  silence. Cluster left 3× Synced.

- **Galera tuning advisor — a wsrep rule pack in the Server Tuner.** When the
  session is a Galera node (detected via the `wsrep_on` VARIABLE — MariaDB
  carries no STATUS row for it, verified live on 11.8), `tuner_analyze` gains
  nine checks (`src-tauri/src/tuner/galera_checks.rs`, pure rules over the
  collected maps, 19 unit tests): `galera.node_state` (non-Primary → critical;
  donor → info; Joining/Joined → warn), `galera.cluster_size` (one node →
  warn, two → advice on the missing tiebreaker), `galera.gcache_window`
  (gcache.size vs the observed average burn from `wsrep_replicated_bytes`/
  uptime — "a node down longer than ≈N min needs SST", the average-rate
  assumption stated in the finding; warn under 10 min, advice under an hour),
  `galera.slave_threads` (vs `wsrep_cert_deps_distance`: starved apply →
  advice/warn with a dynamic `SET GLOBAL wsrep_slave_threads` fix,
  overprovisioned → advice), `galera.apply_serial` (deps distance ≈ 0 under
  real write load — parallel apply has no window), `galera.flow_control`
  (paused-ratio ladder 1%/10%/50% → advice/warn/critical, `gcs.fc_limit`/
  `fc_factor` quoted, slowest-node-first advice), `galera.recv_queue` +
  `galera.recv_queue_avg` (the EWMA fires only corroborated by a non-empty
  current queue — it stays hot ~30 min after a rejoin), `galera.write_conflicts`
  (bf_aborts + cert_failures rate ≥ 60/h → warn — hot rows / multi-writer
  advice), `galera.sst_method` (rsync = donor blocked for the whole transfer,
  phrased as a TRADEOFF not an error, with wsrep_sst_donor pinning sanity;
  mysqldump → advice), and `galera.provider_options_readonly` (MariaDB:
  provider options are read-only over SQL — ERROR 1238 — so those fixes are
  config-file lines; PXC gets the `SET GLOBAL` variant). The panel renders
  them in their own **Galera Cluster** section (findings carry a `galera.` id
  prefix; their category stays a real scoring bucket, so the health-score
  math is unchanged). No new Tauri commands: the wsrep keys ride the
  collector's existing `SHOW GLOBAL VARIABLES/STATUS` probes; the collector
  adds only the provider-options parsing. **Portability: identical on macOS,
  Windows and Linux** — pure SQL probes and string math, no shell, path or OS
  dependency; no `platformCaps` entry needed. **Engine scope: MariaDB Galera +
  PXC** (any MySQL-family session with wsrep_on ON); the PXC-only paths (live
  `SET GLOBAL wsrep_provider_options` fix) are unit-tested, not live-verified —
  no PXC fixture exists. **Privileges: read-only probes, unknown-means-allowed**
  — a missing wsrep key degrades its check to silence, never to an error.
  Live-verified 2026-10-02 against the 3-node MariaDB 11.8 cluster (galera1):
  a healthy idle cluster yields only ok/info plus two legitimate advice rows
  (slave_threads=1 vs deps ≈3; 64 MiB gcache ≈ 44 min at the observed 25 KB/s
  average burn) — no false-positive warnings.

- **Galera Playground scenarios — flow-control storm + hot-row certification
  conflict.** The Playground (🎪) grows two Galera-only cards, greyed with the
  reason unless the session is a wsrep node (same `wsrep_on` VARIABLE probe as
  the Galera tab; the backend re-checks on the session's own pool before
  spawning). **🌊 Flow-control storm**: N writers loop small multi-row INSERT
  transactions (`rows per tx` ≤ 1000, optional ≤10 s pause between txs) for
  the duration — write-set pressure the peers must apply; watch recv queues
  and flow control react in the ❖ Galera tab / cluster panel. **💥 Hot-row
  certification conflict**: K writers UPDATE the same hot row(s)
  (`max(1, min(4, threads/4))`) at once; certification losers (error 1213) are
  retried by the worker and counted — retry-on-1213 is the lesson. Both run on
  their own pool under the existing playground clamps (≤64 threads, ≤600 s),
  refuse on read-only sessions and non-Galera sessions, and stay behind the
  playground's outright prod refusal. Unlike the lock table, the storm table
  `txui_playground_galera` is **dropped when the run ends** — its rows
  replicate to every peer, so leaving it would leave the mess. No new Tauri
  commands: `playground_spawn`'s spec gains `rowsPerTx`/`sleepMs` (serde
  defaults keep older payloads valid). **Portability: identical on all three
  desktops** — the scenario is SQL plus tokio timers, no OS surface; the
  greying is engine/session state, not a platform gap. **Engine scope:
  MariaDB Galera + PXC sessions only** (gated server-side); the conflict
  signature matcher (1213/deadlock/certification) is unit-tested for both
  vendors' message shapes, live-verified on MariaDB only. **Privileges:
  writes refused on read-only sessions; prod-tagged sessions refused
  outright** (the existing playground posture). Live-verified 2026-10-02
  against the 3-node MariaDB 11.8 cluster: a 4-thread/10 s/5-rows-per-tx flow
  storm replicated +137,766 write-sets (~690 MB) with peers' recv queues at 0
  — loopback applies faster than the storm generates, so no sustained FC was
  expected on the PEERS; the writer's own `wsrep_flow_control_paused_ns` grew
  3.4 ms → 1.44 s across the storms, so flow control DID throttle the writer.
  The conflict storm (8 threads, 2 hot rows, 10 s) moved
  `wsrep_local_cert_failures` 0 → 2 (`bf_aborts` stays 0 on a single node —
  brute-force aborts need a REMOTE conflicting write-set); both runs dropped
  their table. Cluster left 3× Synced.

- **Galera v5 — SSH error-log tailing: a true SST/IST percentage where SQL
  has none.** The Galera tab's transfer card (❖ Galera, Replication panel)
  gains a **⌁ Watch server log** affordance: when the connection has SSH
  configured, one click runs `tail -n 200 -F <error log>` on the DB host
  through the connection's own SSH settings and streams the lines back on a
  Channel (`galera_sst_log_tail`, commands 160 → 161 — via
  `db/ssh.rs::spawn_ssh_exec`, the sibling of the tunnel's opener: same
  askpass/jump/key machinery, `-T`, no port-forward). The card upgrades from
  the honest "no SST % over SQL" indeterminate display to a **determinate
  bar** the moment the log carries one — `Receiving IST... 64.0%
  (12,345/19,200 events)` is a real percentage on both MariaDB and PXC, and
  PXC's `[sst] progress=1` pv lines parse too — and narrates phases otherwise
  ("rsync SST started on joiner", "Transfer of InnoDB data files done",
  "Streaming the backup to joiner at …"); `WSREP_SST: [ERROR]` lines flash a
  warning without ending the watch (the SST scripts retry). The log path is
  discovered over SQL (`SHOW VARIABLES LIKE 'log_error'` — answered even on a
  wsrep_ready=OFF joiner whose port opens at all; empty → the MariaDB
  `<datadir>/<hostname>.err` fallback, relative values resolved against the
  datadir), then passed through an allowlist validator before it is
  single-quoted into the remote command — a `'` in the path is rejected
  outright, so the quoting cannot be broken out of. Parsing is pure TS
  (`utils/galeraSstLog.ts`, `parseSstLogLine`/`summarizeSstLog`), tested
  against REAL captures from the 3-node MariaDB 11.8 test cluster's error
  logs (`tests/fixtures/galera-sst-log-mariadb118.txt` — a full rsync SST,
  joiner and donor sides, plus a failed mariabackup SST's error lines).
  Cancellation rides the generic ext-job oneshot (`cancel_watched`), which
  kills the ssh child; the tail also stops when the transfer card resolves,
  when the tab hides (panels stay mounted — a hidden tail streams for
  nobody), and on panel/session close. **Portability: identical on macOS,
  Windows and Linux** — (1) the `ssh` binary is already a documented tunnel
  requirement with per-OS install hints, and `tail -F` runs REMOTE-side
  (spelled the same by GNU and BSD tail), so the feature adds no client-side
  OS dependency; (2) no new gap → **no `platformCaps` entry** — gating is on
  the CONNECTION having SSH configured, not the desktop: without SSH the
  control is greyed with "add SSH to this connection to watch the server
  log", handler guarded with the same predicate, backend refuses with a typed
  `unsupported` error; (3) the one shared `CREATE_NO_WINDOW` gate in
  `db/ssh.rs` now covers both spawn sites (tunnel + exec) so the project's
  `xplat-skip` count stays at one. **Engine scope: Galera nodes** on
  SSH-configured connections — PXC with `progress=1` gives percentages,
  MariaDB gives phases plus the real IST percentages. The SSH password path
  is unchanged (askpass env, never argv/script body — `docs/SECRETS.md`).
  ~~Multi-node panel reuse (GaleraClusterPanel) is a noted follow-up: its
  sessions are ephemeral per poll, so the tail does not fit it cheaply~~ —
  shipped 2026-10-12 (1.1.0): `galera_cluster_sst_tail` takes a full
  connection config and holds its own ephemeral session for the tail's
  duration, saved and ad-hoc nodes alike.
  localhost sshd was OFF on the dev machine (Remote Login disabled), so the
  exec path is verified by unit tests (path validation/quoting, event
  serialization), a forced-Windows-profile compile of the shared spawn gate,
  and inspection — not by an end-to-end ssh run.

- **Galera v4 — node operations + bootstrap advisor: the Galera tab's write
  side.** The per-session Galera dashboard (Replication panel, ❖ Galera tab)
  gains a **Node operations** section acting on the node you are connected
  to: **backup mode** (`SET GLOBAL wsrep_desync=ON/OFF` — reflects the polled
  variable, risk copy warns that desyncing ALL nodes leaves flow control with
  nobody to throttle), **maintenance mode** (`wsrep_reject_queries` ALL/NONE —
  ALL_KILL deliberately not a button: it kills existing connections including
  the session that would undo it), an **apply-threads stepper**
  (`wsrep_slave_threads`, clamped to the documented 1..512, hint tied to the
  apply-queue metric), **gcache freeze** and **node eviction**
  (`wsrep_provider_options` `gcache.freeze_purge_at_seqno=now` /
  `evs.evict=<uuid>`, the latter needing the word EVICT typed — the
  VacuumBloatPanel typed-confirmation pattern). Every op shows its own risk
  confirmation and is audit-logged; all run through `monitor_query`, whose
  server-side sqlguard classifies SET GLOBAL as a write — **zero new Tauri
  commands**. **Portability: identical on macOS, Windows and Linux** — SQL
  over the existing session machinery; no shell, paths, key labels or
  external binaries, no `#[cfg]` gate, no `platformCaps` entry. **Engine
  scope: Galera nodes** (MariaDB Galera / PXC), inside the mysql-engine
  Galera tab. **Privilege: SUPER** (MySQL 8's SYSTEM_VARIABLES_ADMIN also
  answers) — a new `server-admin` capability in `utils/privileges.ts` greys
  the ops with the grant to ask for when SHOW GRANTS positively denies it
  (unknown-means-allowed; without the grant the server's ERROR 1227 surfaces
  readably in the result list). Read-only sessions grey the ops naming
  read-only as the obstacle (the backend guard refuses them anyway); prod
  sessions come through the once-per-run ProdAck at open plus the per-op risk
  confirmation. The two provider-option ops are **PXC-only in practice**:
  verified live on MariaDB 11.8 (2026-10-02), `wsrep_provider_options` is
  read-only over SQL (ERROR 1238, and information_schema.SYSTEM_VARIABLES
  agrees) — a tolerant READ_ONLY probe greys them with exactly that reason
  there, while a probe failure (PXC has no such table) leaves them offered.
  Session-scope **causal reads (wsrep_sync_wait)** and **dirty reads
  (wsrep_dirty_reads)** checkboxes need no grant and no confirmation, with
  the pool caveat stated. When the poll says the node is in a **non-Primary
  component**, a **bootstrap advisor** card explains quorum loss, names the
  safe recovery (compare `wsrep_last_committed` across all former members —
  the highest wins — and run
  `SET GLOBAL wsrep_provider_options='pc.bootstrap=1'` on THAT node, shown as
  copyable SQL, deliberately NOT a button: wrong-node bootstrap loses
  transactions), mentions `mariadbd --wsrep-recover` for down nodes, and adds
  the MariaDB path (`galera_new_cluster`) when the probe says provider
  options are read-only. Live-verified against the 3-node MariaDB 11.8 test
  cluster: desync ON/OFF (state flips Donor/Desynced ↔ Synced,
  desync_count=1 accompanies), maintenance ALL (table/transaction statements
  rejected with ERROR 1047 for every account including SUPER; SET/SHOW and
  no-table SELECTs still answer — the mode stays reversible), slave_threads
  1→4→1, session toggles read back via `@@session.*`; the eviction run was
  deliberately not executed live (a real eviction needs a mysqld restart to
  rejoin) and is covered by unit tests; an all-nodes-desynced idle cluster
  still accepted a write — the cluster-wide stall needs flow-control
  pressure, and the risk copy says so honestly. Pure logic and tests in
  `utils/galeraOps.ts` (utils 212→213, pure 207→208, tests 228→229 files).

- **Galera v2 — cluster group view: ALL nodes of a cluster monitored at
  once** (owner-funded: "overall cluster monitoring, statistics and overview
  what nodes are doing"). A new **❖ Galera cluster** panel (session menu bar,
  Server group, next to Fleet — cross-connection like Fleet, so it picks
  SAVED connections, pre-selecting the current connection's folder-mates
  because the nodes of a cluster are usually already one folder). One new
  Tauri command, `galera_cluster_poll` (the count goes 158 → 159), which
  clones the multi_exec shape read-only: an ephemeral session per node
  (concurrency-capped at 6, 30 s per-node timeout), the same two wsrep SHOWs
  the single-node dashboard runs, raw rows streamed back as one event per
  node — a node that fails never fails the poll, and a node answering the
  1047 "WSREP has not yet prepared" signature — or refusing connections
  outright while a peer is Donor/Desynced, the observed rsync-SST joiner
  shape — is reported as "likely mid-SST", not as a mystery error. Everything interpretive is pure and
  unit-tested in `utils/galeraCluster.ts` (on top of `galeraStatus.ts`):
  per-node summaries with **write rates diffed between polls** (commits/s,
  replicated/received bytes/s — the "what are the nodes doing" statistics),
  and the cluster findings no single node can see — **split-brain** (same
  cluster name with differing `wsrep_cluster_state_uuid`, or two Primary
  components over disjoint `wsrep_incoming_addresses` → CRIT), cluster-size
  and membership disagreement, **donor↔joiner SST pairing with elapsed
  time** (manually desynced donors excluded), unreachable nodes, the
  slowest node (unique max on persistent apply backlog / flow control),
  mixed cluster names in the selection, and one OK finding when everything
  agrees. The UI: findings banner on top (split-brain CRIT is unmissable),
  then one card per node — state badge (Synced green / Donor amber /
  Joining pulsing), size-as-seen, FC%, queues, rates, inline SST/IST
  transfer card and gcache window, and an **Open** drill-in that connects
  to the node and lands on its own Galera tab. Poll 5 s, pause-able, hidden
  tab polls nothing; snapshots live in memory only. **Portability:
  identical on macOS, Windows and Linux** — SHOW probes over the existing
  session machinery and a webview; no shell, paths, key labels, external
  binaries or OS services, no `#[cfg]` gate, no `platformCaps` entry.
  **Engine scope: MySQL-family with wsrep** (MariaDB Galera / PXC);
  non-MySQL connections are skipped with a note event, and the picker only
  lists MySQL-family connections. **No privilege gate**: SHOW STATUS needs
  no grant (unknown-means-allowed). Read-only by construction — there is no
  write path. **Live-verified 2026-10-02 against a real 3-node MariaDB 11.8 +
  galera 26.4.27 cluster** (forced rsync SST via gcache overrun, and an IST
  rejoin — captures in `tests/fixtures/galera-status-mariadb118-*.txt`, the
  poll-by-poll record in `tests/fixtures/galera-sst-timeline.log`): a healthy
  cluster yields exactly the OK finding, and the verification corrected three
  assumptions — MariaDB 11.8 has **no `wsrep_on` STATUS row** (detection now
  probes the VARIABLE; the STATUS probe false-negatived the whole tab),
  `wsrep_incoming_addresses` lives in STATUS there (now read from both), and
  an SST donor shows `wsrep_desync=OFF` + `wsrep_desync_count=1`, so the
  count no longer reads as "backup mode" (donor pairing works on MariaDB
  donors now, not just PXC), and the `recv_queue_avg` EWMA stays >1 for
  ~30 minutes after a rejoin's catch-up, so the persistent-backlog and
  slowest-node rules now require a non-empty current queue as corroboration
  (a stale-high average on an idle node is residue, not a bottleneck).

- **Galera v1.1 — SST/IST transfer watch, a prominent card above the Galera
  dashboard the moment a node's local state leaves Synced** (still zero new
  Tauri commands — everything derives from the same two 5 s SHOW polls; the
  count stays 158). Live truth from the 2026-10-02 cluster verification: a
  MariaDB joiner mid-SST/IST refuses TCP connections entirely (its mariadbd
  opens the client port only once Synced) — the 1047 "answers SHOW, rejects
  queries" middle ground was never observed — so on the joiner itself this
  card surfaces via the poll error, while the DONOR's Donor/Desynced state
  (and, in the group view, the joiner's unreachability beside it) carries
  the transfer watch. The card, by phase: **Joining → SST** ("Receiving full
  state transfer (SST)") with elapsed time since the state was first
  observed and an animated indeterminate bar — the copy is honest: *Galera
  does not expose SST progress over SQL — elapsed time shown*; **Joined →
  catch-up** ("Transfer received — catching up on queued write-sets") with
  the recv-queue countdown ("12,340 write-sets left to apply");
  **Donor/Desynced → donor card** that disambiguates a manual desync
  (wsrep_desync=ON → "not necessarily serving a transfer") from a donated
  transfer (wsrep_desync=OFF — verified live: an rsync-SST donor shows
  exactly desync=OFF + wsrep_desync_count=1, so the count is donation
  evidence, not backup-mode evidence). **Determinate IST bar on PXC**: the four
  `wsrep_ist_*` keys give exact progress from the receive-seqno triple
  ("IST 64% — 12,345 of 19,200 events"), with the percentage-string fallback;
  MariaDB does not report these keys, so the bar is simply absent there
  (variant-dependent data, not a gated feature). **Gcache IST-window
  estimator**: "≈ 3 h 40 min of write-sets cached (gcache 128 MB) — a node
  restarted within that window rejoins by IST, not SST", from
  `wsrep_local_cached_downto` and the burn rate measured by the poll's own
  seqno samples (5 min ring buffer; counter resets and flatlines handled —
  "idle cluster: window effectively unbounded"; <2 samples → "collecting burn
  rate…"). **Health rules round 2** (all in the pure `utils/galeraStatus.ts`,
  which now takes the previous poll's snapshot for the rate rules): flow
  control by *rate* — `wsrep_flow_control_paused_ns` growing between samples
  is the primary signal (cumulative, immune to the FLUSH STATUS resets that
  leave the paused ratio stale-high; the ratio rule is the fallback and still
  serves the first sample); persistent apply backlog
  (`wsrep_local_recv_queue_avg` EWMA > 1.0) → warn; manual desync
  (`wsrep_desync_count` > 0) → info "writes on other nodes don't wait for
  it"; non-empty `wsrep_evs_evict_list` → warn "evicted nodes pending —
  cannot rejoin without a mysqld restart"; `wsrep_evs_repl_latency`
  min/avg/max parse with max > 10× avg outlier → warn "inter-node latency
  spiking"; growing `wsrep_local_bf_aborts` → info/warn "brute-force aborts
  (certification conflicts killing local transactions)". **Portability:
  identical on macOS, Windows and Linux** — the same two SHOW queries and a
  webview; no new backend, no shell, paths, external binaries or OS services,
  no `#[cfg]` gate, no `platformCaps` entry. **Engine scope: unchanged** —
  MariaDB Galera Cluster and PXC via the existing wsrep detection; the IST
  bar is PXC-only *data* (absent elsewhere, not gated). **No privilege
  changes**: SHOW STATUS needs no grant. Read-only by construction.

- **Galera cluster support (v1, read-only): a wsrep dashboard as a second
  "❖ Galera" tab of the Replication panel** on the MySQL family — MariaDB
  Galera Cluster and Percona XtraDB Cluster. Detection is one probe,
  `SHOW GLOBAL STATUS LIKE 'wsrep_on'` (the STATUS copy is the reliable one —
  it is ON only when the provider is loaded *and* active): ON starts the
  dashboard; an empty result — every non-Galera server — renders an honest
  "no wsrep provider on this server" empty state and polls nothing further,
  per the detection-inside-the-panel doctrine (no menu entry, so nothing to
  grey). Async-replication detection on the other tab is untouched: a Galera
  node can also be an async primary or replica. The dashboard polls
  `SHOW GLOBAL STATUS/VARIABLES LIKE 'wsrep%'` every 5 s (pause-able, with
  the watchdog) through the existing `monitor_query` read path — **zero new
  Tauri commands** (SHOW is read-family for the write guard; the count stays
  158) — and shows cluster identity (name, state UUID, config ID,
  Primary/Non-Primary), membership (size, incoming addresses, this node),
  node state (Synced/Donor-Desynced/Joined/Joining, ready, connected),
  replication progress (last committed, certification failures, apply/send
  queues, byte counters) and flow control, with `wsrep_flow_control_paused`
  rendered large — the single most actionable Galera signal. Parsing and the
  health rules live in the pure `utils/galeraStatus.ts` (non-Primary
  component → crit "split-brain risk"; ready/connected OFF → crit;
  Donor-Desynced → info "serving SST — expect degraded writes"; paused ratio
  >10 % → warn, >50 % → crit; apply-queue buildup → warn; missing keys on
  MariaDB-vs-PXC variants degrade a rule, never crash it). **Portability:
  identical on macOS, Windows and Linux** — two SHOW queries and a webview;
  no shell, paths, key labels, external binaries or OS services, no `#[cfg]`
  gate, no `platformCaps` entry. **Engine scope: MySQL-family only** —
  detection is by wsrep, not by flavor, so MariaDB Galera and PXC both light
  up and plain MySQL gets the empty state; the Galera tab is not offered on
  other engines. **No privilege gate**: SHOW STATUS needs no special grant
  (unknown-means-allowed). Read-only by construction — no write path exists.
  ~~Follow-ups (not v1): cluster-aware write routing, deeper SST/IST donation
  monitoring, node-management actions (write/admin operations needing the
  prod-ack plumbing).~~ All three have since shipped: node-management actions
  as v4 and deeper SST/IST donation monitoring as v5 (both 2026-10-02,
  entries above), cluster-aware write routing 2026-10-12 (1.1.0).

- **Parquet: nested columns (struct/list/map) render as real JSON.** The grid
  used to show arrow's display text for nested values — `{city: nyc, zip:
  10001}`, which is not JSON and cannot be parsed. `preview`,
  `preview_filtered` and whole-file export now decode nested columns
  recursively into JSON objects/arrays (`db/parquet.rs::cell_json`, hand-rolled
  — no arrow-json dependency — so primitive leaves keep the exact Arrow
  formatter rendering: timestamps stay ISO, decimals stay exact text). The
  grid shows them as compact JSON and the cell viewer opens them as a JSON
  tree (the MongoDB grid's viewer — no frontend change needed); a NULL struct
  and a struct whose fields are all NULL stay distinct, and NULL checks stay
  first per the row-decoding doctrine. In filtered scans a nested cell
  compares against its compact JSON, the same text the grid shows. Whole-file
  export embeds the JSON natively in ndjson and stringifies it in csv/tsv.
  The schema tree's struct expansion is unchanged — it predates this. No
  column-flattening toggle: the cell-viewer tree (with path copy) covers
  inspection, and DuckDB answers flattening-in-SQL better.
  **Portability: identical on macOS, Windows and Linux** — pure Rust over the
  arrow/parquet crates; no shell, paths, external binaries or OS services, no
  `#[cfg]` gate and no `platformCaps` entry. **Engine scope: Parquet only**;
  the connected file stays immutable (reads only).

- **Parquet: create an empty file with a schema you design.** The connection
  form's Parquet section gets a **New…** button (the SQLite precedent) opening
  a schema designer: column rows with name, a type dropdown (string / integer
  / float / boolean / date / timestamp / decimal(p,s) / binary), per-column
  nullability, and add/remove/reorder. Validation lives in the pure
  `utils/parquetSchema.ts` (unique non-empty names ≤128 chars, no control
  characters, decimal precision 1–38 with scale ≤ precision) and is enforced
  again in Rust — new command `create_parquet_file` (the count goes 157 →
  158), whose type allowlist mirrors the frontend list. The file is written by
  the same ArrowWriter settings as Export → Parquet (ZSTD, 128k-row row
  groups, `created_by = TxUI`), zero batches, so it opens as a valid empty
  file with exactly the footer schema asked for. Same rule as
  `create_sqlite_file` and `write_parquet_file`: an existing path is refused
  outright — creating over someone's file is not a thing this app does.
  **Portability: identical on macOS, Windows and Linux** — arrow/parquet
  crates plus the native save dialog; no shell, paths, external binaries or
  OS services, no `#[cfg]` gate and no `platformCaps` entry. **Engine scope:
  Parquet only**; the `writes` capability flag is deliberately unchanged —
  creating a file is a standalone action like `create_sqlite_file`, and the
  connected file stays immutable.

- **Parquet: open a folder as one partitioned dataset.** A Parquet
  connection's path may now be a **directory** (a **Folder…** picker beside
  File… in the connection form; the name defaults to the folder name).
  Opening one walks the tree for `*.parquet`/`*.parq`/`*.pq` (capped at
  10 000 files, the error names the cap), reads every footer, and collects
  hive `key=value` path segments as partition columns. `LiveSession::Parquet`
  now wraps a `ParquetSource` — `Single` keeps the pure arrow/parquet path
  byte-for-byte; `Dataset` additionally holds an in-memory DuckDB session
  with one temp view (`read_parquet(…, hive_partitioning = true,
  union_by_name = true, filename = true)`), used **only** for the row path:
  the data browser's filters and sort become real pushdown SQL instead of an
  in-memory scan, schema drift between files reads through `union_by_name`,
  and the source file rides along as a `filename` column. The 15 footer
  views keep working across the dataset — per-file views gain a leading
  `file` column (path relative to the root), FILEINFO reports file count and
  totals, HEALTH/CODECS aggregate per file; the tree names the directory and
  sums the footer row counts, `list_columns` merges the top-level schema
  first-wins with partition columns appended tagged `VARCHAR · partition`;
  whole-dataset export streams through the view's `COPY … TO`. The SQL
  editor stays refused on dataset sessions in v1 — ad-hoc SQL over Parquet
  already exists via the DuckDB `:memory:` engine (DuckDB cannot launch an
  in-memory database in read-only mode, so the view's session is an ordinary
  scratch one; no user text ever reaches it, only the browser's
  parameterised SELECTs). The view's glob re-expands per query, so files
  added after open appear in the browser automatically; footer forensics are
  from open time — reconnect to re-walk (no RESCAN verb). No new Tauri
  command (the count stays 158) and no `engineCaps` change.
  **Portability: identical on macOS, Windows and Linux** — directory walking
  is `std::fs`, the pickers are `tauri-plugin-dialog`'s native dialogs on all
  three desktops, and the bundled DuckDB already cross-builds on all three
  per `crossbuild/`; no shell, hardcoded paths, external binaries or OS
  services, no `#[cfg]` gate, no `platformCaps` entry,
  `tests/portability.test.ts` untouched. **Engine scope: Parquet only**;
  datasets stay immutable (reads + export only).

- **SQL Quality retargeted for ClickHouse — a third rulebook, not a flag.**
  The 🔍 panel now opens on ClickHouse sessions (`engineCaps.sqlQuality`
  flips to true) and runs its own pure pipeline (`utils/qualityRunCh.ts`)
  with a CH-native rule set (`utils/chQuality.ts`), following the
  PostgreSQL-parity precedent (docs/SQL_QUALITY_DEEPDIVE.md §7): the MySQL
  rules do not translate — ClickHouse has no cost optimizer, no
  rows-examined and no EXPLAIN ANALYZE — so the checks judge the evidence
  ClickHouse actually has. **Static (CH-S1–S8):** unbounded reads, SELECT *
  with the column count + approximate width once metadata resolves, FINAL,
  arrayJoin, cartesian joins, ORDER BY without LIMIT, leading-wildcard LIKE,
  function-wrapped predicate columns (fix = range on the bare column).
  **Metadata (CH-M1–M4):** `ORDER BY tuple()`, predicates that touch neither
  the partition key nor the leading key column on a large table, Distributed
  fan-out, predicates hiding the partition key in a function — read from
  `system.tables` + `system.columns`. **EXPLAIN indexes = 1 (CH-E1/E2):**
  no-pruning detection with the server's own parts/granules counts quoted
  verbatim (red when a WHERE prunes nothing). **EXPLAIN ESTIMATE (CH-T1/T2):**
  >1B-row unbounded reads, whole-table reads, and the many-small-parts smell;
  the Parts/Rows/Marks table is the "Query plan (estimated)" section.
  **EXPLAIN PIPELINE** ships as raw evidence (rules are v1.5 — no honest
  numbers attach to it yet). **system.query_log (CH-Q1):** measured history
  of the query's normalized shape (runs, avg rows / bytes / ms), with an
  honest empty state; the section degrades — never fails the run — when the
  grant is missing. The column map is a `LIMIT 0` describe over the HTTP
  JSONCompact meta (exact types + nullability), so **no new Tauri command
  was needed (the count stays 157)**; `explain_query`'s existing CH `mode`
  parameter serves all three EXPLAIN kinds. The MySQL-only checks (InnoDB
  stats, type audit, integer ceilings, EXPLAIN ANALYZE) stay visible but
  greyed, each naming the ClickHouse mechanism that answers the same
  question or saying there isn't one; schema review stays greyed with a tip
  pointing at the 💊 ClickHouse tuner. **Portability: identical on macOS,
  Windows and Linux** — pure TypeScript rules plus the HTTP driver; no
  shell, paths, external binaries or OS services, no `#[cfg]` gate and no
  `platformCaps` entry. **Engine scope: ClickHouse only** — other engines
  keep their existing pipelines. **Privilege: `system.query_log` is
  grant-gated** — the Recent-executions section reports the restriction
  in-line (unknown-means-allowed) and every other section is unaffected;
  each section degrades on its own, never the run. Live shape test:
  `TXUI_CH_PASSWORD=root cargo test --lib clickhouse_live_quality -- --ignored --nocapture`.


- **PostgreSQL object tree: logical-replication subscriptions + extended
  statistics.** The two remaining pg_catalog kinds from the object-tree plan
  now render: **Subscriptions** (PG 10+, `pg_subscription`) group at the
  connection root beside Publications, each row showing `→ publication, …`
  plus a `· disabled` marker; **Extended statistics** (PG 10+, `CREATE
  STATISTICS` objects from `pg_statistic_ext`) group per schema between RLS
  policies and Extensions, each row showing `on <table> · ndistinct,
  dependencies, …`. Both are DDL-only nodes (double-click or right-click →
  View DDL): statistics DDL comes from `pg_get_statisticsobjdef` (PG 12+, the
  supported floor), and subscription DDL is emitted with
  `CONNECTION '<conninfo withheld>'` — the conninfo is **never read**
  (`subconninfo` is not even selected), because it can embed a password and
  no tree or DDL surface may carry one. Both catalog queries ride the
  existing `unwrap_or_default` tolerance: on PG < 10, on a non-superuser
  (pg_subscription is superuser-only), or on a managed PG that restricts the
  catalog, the query fails quietly and the group simply does not appear.
  **Portability: identical on macOS, Windows and Linux** — pure sqlx queries
  plus a data-driven tree group; no shell, paths, external binaries or OS
  services, no new `#[cfg]` gate and no `platformCaps` entry. **Engine scope:
  PostgreSQL ≥ 10 only** — older servers and other engines never emit the
  node kinds, so the groups never render (unknown-means-allowed, nothing is
  greyed). **No privilege gate** — pg_statistic_ext is world-readable;
  pg_subscription is superuser-only by Postgres itself, and the
  tolerant-empty behaviour turns that restriction into "no group" rather
  than an error.

- **Cancellable VACUUM — the Vacuum & Bloat panel's one-way door is closed.**
  Every action the 🧹 panel executes (VACUUM / ANALYZE / REINDEX …
  CONCURRENTLY / VACUUM FULL / CLUSTER) now runs through a new tracked
  `run_vacuum` command instead of `monitor_query`: the statement executes on a
  connection acquired for the run alone (never the session's pinned
  transaction connection, where VACUUM cannot even run), the backend pid is
  reported up front so the panel's Now section doubles as the run's live
  progress view, and a **■ Cancel** button appears while it runs — running →
  cancelling → cancelled/done. Cancel goes through the shared
  `cancel_watched` ext-job oneshot and issues `pg_cancel_backend(pid)` from a
  second connection, so stopping a run never disturbs the session's other
  work; a cancelled run is reported as **cancelled**, not failed (results
  list, audit row and session log line all say so). The server-side guard is
  unchanged: read-only sessions are refused before anything is dialed (the
  panel greys the action with the reason, as before), and on prod the hard
  limits still reject VACUUM FULL / CLUSTER unless the connection opted in.
  **Portability: identical on macOS, Windows and Linux** — pure sqlx/Tauri
  channel code; no shell, paths, external binaries or OS services, no new
  `#[cfg]` gate and no `platformCaps` entry. **Engine scope: PostgreSQL
  only**, like the panel itself (SQLite VACUUM is not offered by this panel;
  a SQLite VACUUM cannot be cancelled mid-run regardless). **Privileges**:
  VACUUM needs table ownership (or the appropriate role) and cancel needs
  `pg_signal_backend` or ownership of the target backend — the server rejects
  otherwise and the error surfaces readably; unknown-means-allowed, nothing is
  greyed speculatively.

- **Incident timeline — one chronological per-connection view answering "what
  happened on this server between 14:00 and 14:30?"** The new panel (Insights
  menu, or Tools ▸ Insights ▸ Incident timeline) merges the events TxUI already
  captures into a single newest-first list: audit statements and
  connect/disconnect lifecycle, deadlock incidents, digest snapshots,
  multi-server runs, and long-query captures — day-grouped, with a kind badge,
  status colour and humanized duration per row, a density strip across the
  window, kind filter chips, and copy/insert-into-editor drill-in for statement
  rows. Long-query captures now persist at all: the Long query panel's watchdog
  records each threshold crossing to a new `long_query_events` store in
  history.db (100 kept per connection, deduped like the deadlock store) via a
  fire-and-forget `record_long_query_event`. The `incident_timeline` command
  does one small capped query per kind and normalizes the stores' mixed
  UTC/local timestamps to epoch ms in Rust — the frontend never parses a
  timestamp string. Honest edges, named in the panel footer: deadlocks are
  recorded only while the Locks & Deadlocks panel is open; every store is
  capped, so an empty window can mean retention, not a quiet server; and audit
  rows are keyed by connection name, so a rename orphans older rows from this
  view. **Portability: identical on macOS, Windows and Linux** — local SQLite
  reads plus a webview list; no shell, paths, external binaries or OS services,
  no new `#[cfg]` gate and no `platformCaps` entry needed. **No engine gate** —
  the data is engine-agnostic local history. **No privilege gate** — nothing is
  read from the server, so no grant is required.

- **MongoDB depth: aggregation-pipeline runner + collection stats.** The
  MongoDB workspace gains two permanent tabs beside Find. **Aggregate** runs
  read-only aggregation pipelines: one JSON CodeMirror document (an array of
  stage objects, extended JSON accepted), a stage-snippet dropdown ($match,
  $group, $sort, $limit, $skip, $project, $addFields, $unwind, $lookup,
  $count, $facet, $sample) and a limit input; results render in the shared
  JSON grid. Write stages `$out`/`$merge` are rejected client-side before any
  invoke (`utils/mongoPipeline.ts`) and again in Rust before anything reaches
  the server (`WRITE_STAGES` in `db/mongodb.rs`, drift-guarded by a test) —
  MongoDB stays structurally read-only by owner decision; a trailing `$limit`
  guard (default 500, capped at 10 000) is appended last so an unbounded
  pipeline never streams a whole collection, and allowDiskUse is on so big
  `$group`/`$sort` stages spill instead of failing. **Stats** shows collection
  stats from the `$collStats` stage (document count, size/storage, index
  sizes, operation latency) flattened into the (section, name, value) grid —
  on tab entry plus explicit Refresh only, and a view's server-side refusal is
  shown readably rather than pre-hidden. New commands: `mongo_aggregate`,
  `mongo_coll_stats`. **Portability: identical on macOS, Windows and Linux** —
  driver calls plus a webview grid; no shell, paths, external binaries or OS
  services, no new `#[cfg]` gate and no `platformCaps` entry. **No engineCaps
  flag** — both surfaces live only inside the MongoDB workspace. **No
  privilege gate** — MongoDB roles are not modelled, so unknown means allowed;
  the server's own rejection surfaces readably.

- **Galera v3a — wsrep transitions join the Incident timeline.** The Galera
  tab's 5 s poll now diffs consecutive wsrep snapshots (new pure
  `galeraEventsFromTransition` in `utils/galeraStatus.ts`) and persists every
  TRANSITION as a `galera_event` on the Incident timeline — steady state
  records nothing, the first poll only establishes the baseline. What counts
  as an event: local state changes (Synced → Donor/Desynced = "donating SST"
  or "manual desync", cause-disambiguated the same way the transfer card does
  it; → Synced = the recovery, rendered green), cluster size changes
  (shrinking = "a member left", growing = the rejoin), flow-control
  threshold crossings (one event for the highest warn/crit threshold crossed,
  in either direction) and the split-brain signals visible from one node
  (cluster state-UUID change always; a conf_id bump reported only when the
  size did NOT change with it — a routine join/leave is already the size
  event). One new Tauri command, `record_galera_event` (159 → 160), writes
  into a new `galera_events` store in history.db that mirrors the
  deadlock/long-query stores exactly (dedupe against the newest stored
  type+summary, 100 events kept per connection, UTC stamps); the invokes are
  fire-and-forget and never block the poll. The timeline panel gains a
  "galera" kind chip; events with `ok=false` (leaving Synced, member lost,
  FC rising) render as red incidents, recoveries green. **Portability:
  identical on macOS, Windows and Linux** — local SQLite writes plus SHOW
  probes over the existing session; no shell, paths, external binaries or OS
  services, no new `#[cfg]` gate and no `platformCaps` entry. **Engine:
  Galera nodes only** (the tab itself is MySQL-family + wsrep_on-detected).
  **No privilege gate** — SHOW STATUS/VARIABLES need no grant; unknown means
  allowed.

- **Galera v3b — flow-control / queue / commits sparklines.** The Galera tab
  keeps per-poll samples already (the gcache burn-rate precedent); a compact
  three-cell strip above the dashboard now charts the last ~5 minutes of
  **flow-control paused ratio** (turns amber above 1%), **apply queue**
  (amber above the warn threshold) and **commits/s** (the `wsrep_last_committed`
  rate, counter resets skipped rather than charted negative). Same data the
  numbers already show, over time; keys a build does not report just shorten
  their series. **Portability: identical on macOS, Windows and Linux** — the
  samples and the SVG live in the webview. **Engine: Galera nodes only**;
  **no privilege gate** (SHOW STATUS).

- **Galera v3c — WSREP_INFO membership table (opportunistic).** When
  MariaDB's optional WSREP_INFO plugin is installed, the Galera tab probes
  `information_schema.WSREP_MEMBERSHIP` once per session and renders the
  membership table it returns (columns reordered identity-first by pure
  `orderMembershipColumns`). The plugin is SUPER-gated and not installed by
  default, so the probe tolerates failure silently and the table is simply
  absent — variant-dependent data is omitted, never greyed. **Portability:
  identical on macOS, Windows and Linux** — one SELECT through
  `monitor_query`. **Engine: MariaDB Galera with the plugin installed**;
  privilege: needs SUPER, and unknown means allowed — a refusal renders
  nothing, not an error.

### Changed

- **Galera tab restructured into a dense card layout — no scrolling on a
  healthy Synced node at normal panel sizes.** The four full-width kv
  sections (Cluster / Membership / Node state / Replication progress) plus
  Flow control now pack side by side in a `.gal-cards` grid
  (`repeat(auto-fit, minmax(240px, 1fr))`) instead of claiming a full-width
  row each — the dead space to the right of the narrow kv tables is gone.
  Findings moved above the sparkline strip (alert surfaces first), the
  gcache IST-window note is a footer inside the Replication progress card,
  and the Cluster card's trivia (provider + version, state UUID, config ID)
  merged into one muted mono line. Two rarely-used surfaces collapse to
  one-line summaries: the WSREP_INFO membership table ("N members
  (WSREP_INFO) ▸", inside the Membership card) and Node operations (a
  summary bar carrying the live values — desync, maintenance, threads,
  sync_wait, dirty_reads — with desync-ON/maintenance-ALL highlighted even
  while collapsed). Expanding either reveals the previous content unchanged;
  every op gate, confirmation and data-tip is untouched. Pure layout — no
  feature, polling or parsing change, utils/galeraStatus.ts untouched, the
  async tab's `.repl-section` spacing untouched. **Portability: identical on
  macOS, Windows and Linux** — pure CSS grid, no new exceptions.

### Fixed

- **Galera cluster panel: per-node rates/shares only ever rendered for the
  last-answering node.** The poll handler diffed each streaming node event
  against `snapsRef` — which the previous event of the SAME round had already
  updated — so once the second event landed, the first node's rates
  (commits/s, bytes in/out, "writes here", conflict rates) were computed
  against its own fresh snapshot and read "—" until the next event; the
  settled view showed rates on exactly one card. The round now diffs against
  the previous COMPLETE round, captured once per poll. Found by the new
  documentation screenshots (the fixture cluster rendered two of three cards
  rate-less).
- **Galera cluster panel dead under StrictMode (dev builds).** The
  `mountedRef` cleanup-only effect stayed `false` after StrictMode's
  mount/unmount/mount replay, so every Channel event handler early-returned
  and the panel sat at "Polling N nodes…" forever in `cargo tauri dev` (and
  in the screenshot pipeline, which is how it surfaced). The effect now
  re-sets the flag in setup — the DumpRestorePanel idiom. MultiExec carries
  the same cleanup-only pattern; not touched here.

- **Data generator: a UNIQUE string column no longer overflows its declared
  length when the uniqueness tag grows.** Unique strings get a `_rowIdx`
  suffix (before the `@` for emails) — but the suffix was appended without
  regard for the column's size, so the Library kit's 17-char ISBN in a
  `VARCHAR(20)` fit `_99` yet overflowed at row 100, dying mid-run with
  `1406 (22001): Data too long for column 'isbn' at row 101` and zero rows
  committed. The generator now shrinks the base value's left edge (never the
  tag — uniqueness is what the tag is for; emails keep their domain intact)
  so base + tag + domain always fits the declared `VARCHAR(n)`/`CHAR(n)`.
  Regression tests run 2,500 rows through the exact library-ISBN spec and an
  email spec, asserting both the length cap and uniqueness hold.

- **Galera: a real donor no longer falls into "Unrecognized local state".**
  The v1 rules compared `wsrep_local_state_comment` against `Donor-Desynced`
  (hyphen), but the value both MariaDB and Percona actually report is
  `Donor/Desynced` (slash) — so a node donating an SST rendered as an
  unrecognized state instead of the donor notice, and the new transfer card
  would have missed it too. Both spellings are now accepted (the hyphen
  variant shows up in some UIs), with regression tests for each.

## [1.0.0] - 2026-09-19

### Fixed

- **The landing page's activity feed stamped a disconnect at the session's
  START time.** A disconnect row brackets the whole session by design
  (`started_at` = connect, `ended_at` = disconnect), and the feed showed
  `started_at` — so "Disconnected — lasted 5 min 5 s" carried the same
  timestamp as "Connected", reading as though the disconnect had happened at
  connect time. The feed now stamps a disconnect at `ended_at`, the moment it
  actually happened (`utils/welcomeFeed.ts`, regression-tested).

- **The green run-time marker no longer lands on the comment above the
  statement.** A statement preceded by a `--` comment line (a copied log line,
  say) had its statement range start at the comment, and the marker anchor
  skipped only whitespace — so running `select … limit 20000;` drew the
  `✓ · ms` chip on the comment line above it. The new pure
  `firstCodeOffset()` (`utils/sqlSplit.ts`, tested) advances the anchor past
  leading whitespace and `--` / `#` / `/* */` comments — but not past `/*+ */`
  optimizer hints or `/*! */` conditional comments, which execute server-side —
  and the gutter marker, its right-click menu, and next-statement navigation
  all anchor through it. What runs or copies is unchanged; only the line the
  chip sits on moved.
- **Sequences are no longer offered on plain MySQL.** The session plugin menu
  and Tools ▸ Schema ▸ Sequences were gated on the static `mysql` engine flag,
  which must say "ask" because MySQL and MariaDB share an engine id — so Oracle
  MySQL and CloudSQL were offered a panel their server cannot fill. Both menu
  surfaces now consult the per-session flavor probe (`serverFlavors` +
  `capabilities()`): MariaDB 10.3+ keeps Sequences, MySQL/Percona never see it.
- **"Close other tabs" / "Close tabs to the right" clean up what they close.**
  The bulk-close path filtered the tab list directly: closed tabs kept their
  editor refs until disconnect, tabs with running work were closed silently,
  and the active tab id could be left pointing at a closed tab. It now skips
  busy tabs (logging how many stayed open), releases each closed tab's refs,
  and re-targets activation to the newest surviving tab. Disconnect also drops
  the session's cached server flavor (no dead cache entries, reconnect
  re-probes) and any stale schema-scan status line.

### Changed

- **Plugin menus open under the first letter of their title, and are noticeably
  slimmer.** Every dropdown was anchored to its title button's right edge, so a
  menu's list appeared shifted left of the word that opened it. Now the list's
  left edge sits under the "A" of "Activity" for the first five menus; the last
  two (Find & Compare, SQL) keep the right-edge anchor because they sit at the
  window's right edge, where opening under the word would push the list
  off-screen. The chrome also went on a diet: popup min-width 220 → 170 px,
  tighter item/header padding, smaller icon column and caret gap.
- **The data generator follows the panel convention: actions in the toolbar,
  no bottom bar.** It was the only panel with a footer action bar; Back, the
  COPY fast-path checkbox, and the step's primary action now live in the panel
  toolbar next to the step pills, like Data Compare and friends. The column
  list and target form are correspondingly tighter (name column 200 → 160 px,
  generator select 180 → 150 px, slimmer paddings throughout). The freed
  `.dg-actions` styling survives as the shared `.row-actions` used by five
  other panels.

## [0.65.0] - 2026-09-03

**Maintenance runs you can watch.** Table upkeep used to batch every table
into one statement (`CHECK TABLE a, b, c …`) and answer in one lump; now every
table is its own statement, with a live progress line and per-table timing.

### Changed

- **Maintenance operations run one statement per table, with live progress.**
  MySQL's batched table list (`CHECK TABLE a, b, c`) returned a single lump:
  no per-table timing, no progress while it ran, a cancel that could only land
  mid-statement, and a failure buried in one row of a multi-row answer. Every
  op on every engine now emits one statement per table and the 🩹 Maintenance
  run shows it: a progress line (`7 / 47 · reporting.orders · running…`), the
  results list scrolling itself to the newest line as tables land, and **a
  milliseconds column per table** — plus the timestamped, copyable run log
  from before. Failures are per-table by construction: one bad table reads as
  one red line with the server's message, and the queue continues. Cancel
  still aborts the in-flight statement and skips the rest — now always at a
  table boundary. `statementSubject()` (pure, tested) names the table of every
  generated statement shape for the progress line. Audit gets one row per
  table too, which is the honest accounting.

_Older releases (0.64.0 and earlier) are kept in the maintainer's local full-history file, not part of this repo._

