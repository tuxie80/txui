/**
 * Shared types for QueryTabs and its extracted hooks/subcomponents.
 */
import type { QueryResult } from '../../types';
import type { ExplainData } from '../ExplainView';
import type { AiMode } from '../AiAssistModal';
import type { WriteConfirmRequest } from '../WriteConfirm';
import type { StmtRunMap } from '../../utils/runMarkers';
import type { PlanRun } from '../../utils/planHistory';
import type { FileBinding } from '../../utils/sqlFile';
import type { ScriptErrorChoice } from '../../utils/scriptRun';
import type { PreflightReport } from '../../utils/preflight';

export type { ScriptErrorChoice } from '../../utils/scriptRun';

export interface ScriptLine {
  text: string;
  status: 'pending' | 'running' | 'ok' | 'error' | 'skipped';
  ms?: number;
  /** Wall-clock start (epoch ms) — the gutter marker's hover tooltip. */
  startedAt?: number;
  rows?: number | null;        // rows returned or affected
  error?: string;
  /** Kept per statement so EVERY row set gets its own Result tab, not just the
   *  last. Rows are capped at SCRIPT_KEEP_ROWS (memory across N statements). */
  result?: QueryResult;
  /** "Run script — no result tabs" dropped this statement's row set on
   *  purpose — the overview says so where the Result N link would be. */
  discarded?: boolean;
}

/** A paused script run waiting on that decision. */
export interface ScriptErrorRequest {
  /** Tab that paused on this script error, so closing/cancelling it stops cleanly. */
  tabId?: number;
  /** 1-based index of the statement that failed. */
  stmtNo: number;
  total: number;
  sql: string;
  error: string;
  /** A transaction was open when it failed — so "ignore" has consequences. */
  inTransaction?: boolean;
  /** The statement was savepointed, so ignoring it is actually safe. */
  savepointed?: boolean;
  resolve: (choice: ScriptErrorChoice) => void;
}

export interface QueryTab {
  /** Pinned tabs sort to the front and cannot be dragged out of place. */
  pinned?: boolean;
  /** Where this buffer came from, when it came from a file. See utils/sqlFile. */
  file?: FileBinding;
  /** Buffer differs from disk — computed on the 250 ms sql-sync tick (and on
   *  save/reload), never by comparing whole buffers per tab per render. */
  dirty?: boolean;
  /**
   * Document read-only, distinct from a read-only *connection*.
   *
   * Opening production DDL to read it, and being unable to fat-finger it, is
   * its own want — and it is a property of this buffer, not of the server.
   */
  readOnly?: boolean;
  id: number;
  label: string;
  color?: string;
  /** what this tab is running right now (for the close-guard window) */
  runningSql?: string;
  runStartedAt?: number;
  /**
   * Set on a PLUGIN tab (Processes, Playground, …). Plugin panels are ordinary
   * tabs — they sit in the tab bar, switch, rename, colour and close like any
   * other, and "+" keeps making new SQL tabs while they stay open. They used to
   * be modal overlays that swallowed the whole workspace.
   */
  panel?: string;
  /**
   * Stable per-buffer id, minted once and carried across restarts (persisted by
   * utils/bufferStore). Unlike `id` — a per-launch counter — this survives a
   * quit, so it is the key the persisted undo history (utils/editorHistoryStore)
   * hangs a buffer's data off.
   */
  bid: string;
  sql: string;
  result: QueryResult | null;
  /** the statement that produced `result` (write-feedback wording needs it) */
  resultSql: string | null;
  /** Exact buffer statement whose wall time accompanies `result`. */
  resultStmtIdx?: number;
  scriptResults: ScriptLine[] | null;   // multi-statement run: one line per statement
  /**
   * The BUFFER statement index the last script run started at — 0 for a
   * whole-buffer run, K for a run over a selection beginning at statement K.
   * The gutter binds markers by absolute statement index, so the run's lines
   * are shifted by this (utils/runMarkers.scriptLinesToRuns).
   */
  scriptBase: number;
  /**
   * Accumulated per-statement run outcomes for the gutter (statement index →
   * status+ms). A single ⌘↵ run updates only its own entry — other statements'
   * chips persist; a script run replaces the whole map (and drives the gutter
   * from scriptResults while it exists). The index is resolved at run time;
   * nothing here is derived from the live buffer. The editor clears markers on
   * substantive edits; token-preserving whitespace edits retain them.
   */
  stmtRuns: StmtRunMap;
  /**
   * Auto-EXPLAIN plans fetched in the background for slow statements
   * (statement index → plan). Lives on the tab so it survives gutter repaints;
   * cleared whole on any buffer edit, consistent with the run markers it is
   * keyed alongside — a plan for edited-away text is a plan for a statement
   * that no longer exists.
   */
  autoPlans: Record<number, ExplainData>;
  /**
   * This tab's plan history (utils/planHistory PlanRun), fed by every EXPLAIN
   * opened in the tab — manual runs and opened auto-EXPLAINs alike. In-memory
   * only, per tab: comparing a plan against another SESSION's run of "the same"
   * query would be comparing two servers' data.
   */
  planRuns: PlanRun[];
  /** Which script result is in front full-area — a LINE index into
   *  scriptResults (utils/scriptRun.scriptResultTabs maps tabs to lines);
   *  null = no single result picked (the Log carries the per-statement lines). */
  scriptResultView?: number | null;
  explain: ExplainData | null;
  browsers: string[];                   // open table browsers (Result 1..N)
  activeBrowser: number;                // index into browsers when view === 'browser'
  browserGraphics: boolean;             // Graphics over the active table browser
  view: 'grid' | 'plan' | 'browser' | 'log' | 'map'; // ADS-style result-area tabs
  error: string | null;
  /** Executed statement and its buffer offset, for statement-relative error positions. */
  errorLocation?: { sql: string; from: number } | null;
  running: boolean;
  autoLimited: number | null;           // default LIMIT that was auto-appended
  prodCap: number | null;               // prod row cap that replaced the default LIMIT
}

export interface DeferredRunMeta {
  tabId: number;
  from?: number;
  noResults?: boolean;
}

export type WriteAskState = WriteConfirmRequest & DeferredRunMeta;

export interface PreflightState extends DeferredRunMeta {
  report: PreflightReport;
  sql: string;
}

export interface VarPromptState extends DeferredRunMeta {
  vars: string[];
  sql: string;
}

export interface PeekDdlState {
  title: string;
  sql: string;
}

export interface AiModalState {
  mode: AiMode;
  sql?: string;
  error?: string;
}

export interface TabMenuState {
  x: number;
  y: number;
  id: number;
}

export interface RunMenuState {
  x: number;
  y: number;
  tabId: number;
}

export interface DiagCounts {
  errors: number;
  warnings: number;
  infos: number;
}
