/**
 * Shared Tauri IPC wire types and typed `invoke` wrappers.
 *
 * Centralizes command wire contracts that were previously duplicated inline
 * across components. Every field name matches what the Rust backend returns
 * or expects.
 */
import { invoke } from '@tauri-apps/api/core';
import type { Eol } from '../utils/sqlFile';
import type { SstLogSignal, SstLogSummary } from '../utils/galeraSstLog';

/** Wire shape returned by `sqlfile_open` (`crate::sqlfile::OpenedFile`). */
export interface SqlFileOpenResult {
  text: string;
  encoding: string;
  detected: boolean;
  eol: Eol;
  size: number;
  mtime_ms: number;
  /** Compatibility alias preserved for existing file-binding callers. */
  mtimeMs: number;
  lossy: boolean;
}

/** Open a SQL file on disk, decoding with `encoding` if specified or detecting it. */
export function sqlfileOpen(path: string, encoding?: string): Promise<SqlFileOpenResult> {
  return invoke<SqlFileOpenResult>(
    'sqlfile_open',
    encoding === undefined ? { path } : { path, encoding },
  );
}

/** Wire shape returned by `sqlfile_save` and `sqlfile_stat` (`crate::sqlfile::FileStat`). */
export interface SqlFileStat {
  size: number;
  mtime_ms: number;
  /** Compatibility alias preserved for existing file-binding callers. */
  mtimeMs: number;
}

export interface SqlFileSaveArgs {
  path: string;
  text: string;
  encoding: string;
  eol: Eol;
  expectedMtimeMs?: number | null;
}

/** Save a SQL file on disk with encoding, line endings, and optional mtime check. */
export function sqlfileSave(args: SqlFileSaveArgs): Promise<SqlFileStat> {
  return invoke<SqlFileStat>('sqlfile_save', {
    path: args.path,
    text: args.text,
    encoding: args.encoding,
    eol: args.eol,
    expectedMtimeMs: args.expectedMtimeMs ?? null,
  });
}

/** Read a SQL file's size and mtime, or `null` when it no longer exists. */
export function sqlfileStat(path: string): Promise<SqlFileStat | null> {
  return invoke<SqlFileStat | null>('sqlfile_stat', { path });
}

/** Encoding labels offered by the backend (`crate::sqlfile::ENCODINGS`). */
export function sqlfileEncodings(): Promise<string[]> {
  return invoke<string[]>('sqlfile_encodings');
}

/** One backend returned by `kill_candidates` (`commands::kill::ProcInfo`). */
export interface KillCandidate {
  id: number;
  user: string;
  host: string;
  db: string;
  /** MySQL COMMAND (Query/Sleep/…) · PG backend state (active/idle in transaction/…) */
  command: string;
  /** Seconds in the current state (MySQL TIME · PG now()-query_start) */
  time: number;
  /** MySQL STATE (thread stage) · PG wait_event_type:wait_event */
  state: string;
  info: string;
  /** Seconds the transaction has been open; -1 = no open transaction */
  trxAge: number;
  rowsLocked: number;
  trxState: string;
  blocking: number[];
  blockedBy: number[];
  isSelf: boolean;
  isSystem: boolean;
  /**
   * ClickHouse only: the server-side `query_id` the kill is addressed by.
   * `id` is then only a poll-local row number — this string is the real
   * handle, passed back to `kill_processes` as `queryIds`.
   */
  queryId?: string;
}

/** Poll server backends eligible for inspection/kill on `sessionId`. */
export function killCandidates(
  sessionId: string,
  includeIdle?: boolean,
): Promise<KillCandidate[]> {
  return invoke<KillCandidate[]>('kill_candidates', {
    sessionId,
    includeIdle,
  });
}

/** Wire shape returned by `tx_status` (`commands::query::TxStatus`). */
export interface TxStatus {
  held: boolean;
  server_autocommit?: boolean | null;
}

/** Query whether the session currently holds an open pinned transaction. */
export function txStatus(sessionId: string): Promise<TxStatus> {
  return invoke<TxStatus>('tx_status', { sessionId });
}

/** Wire shape of `galera_cluster_poll`'s Channel — mirrors `GaleraNodeEvent` in
 *  `src-tauri/src/commands/galera.rs`. */
export type GaleraNodeEvent =
  | {
      type: 'node';
      connection_id: string;
      connection_name: string;
      ok: boolean;
      error: string | null;
      status_rows: [string, string][];
      variable_rows: [string, string][];
      elapsed_ms: number;
    }
  | {
      type: 'done';
      nodes: number;
      ok_count: number;
      total_ms: number;
    };

/** Wire shape of `galera_sst_log_tail` / `galera_cluster_sst_tail`'s Channel —
 *  mirrors `SstLogEvent` in `src-tauri/src/commands/galera.rs`. */
export type SstLogEvent =
  | { type: 'started'; path: string }
  | { type: 'line'; line: string }
  | { type: 'note'; message: string }
  | { type: 'ended'; reason: string };

/** One node's running SST/IST server-log tail state: raw recent lines for the
 *  mini view, the parsed signal window (capped — summarizeSstLog re-folds it
 *  per line) and the folded summary the card renders from. */
export interface LogWatchState {
  path: string | null;
  signals: SstLogSignal[];
  summary: SstLogSummary | null;
  recent: string[];
  notes: string[];
  /** Set by the terminal `ended` event or a rejected invoke. */
  ended: string | null;
}
