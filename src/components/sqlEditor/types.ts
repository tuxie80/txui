import type { MutableRefObject } from 'react';
import type { Engine } from '../../types';
import type { StoredEditorState } from '../../utils/bufferStore';
import type { KillTrigger } from '../../utils/killAnalyze';
import type { DiagContext } from '../../utils/sqlDiagnostics';
import type { FkEdge } from '../../utils/sqlComplete';
import type { StatementRun } from '../editorRunMarkers';

export interface SchemaCompletion {
  label: string;
  type: 'table' | 'view' | 'column' | 'keyword' | 'schema' | 'database';
  /** precise object kind for context filtering (CALL → procedures, USE → schemas, …) */
  kind?: 'table' | 'view' | 'procedure' | 'function' | 'trigger' | 'event' | 'schema';
  detail?: string;
  /** text inserted on pick when different from the label (e.g. schema-qualified) */
  apply?: string;
  /** stable schema-qualified object name, independent of the insertion text */
  qualified?: string;
  /** column is (part of) the primary key — sorted first in column contexts */
  pk?: boolean;
  /** longer explanation shown in the completion docs pane (type, path, flags) */
  info?: string;
  /**
   * Position in the unqualified-name resolution order (the chosen default
   * database on MySQL/ClickHouse; each search_path schema in path order on
   * PostgreSQL — see utils/searchPath.ts). Absent = off-path or unknown.
   * Table contexts (FROM/JOIN/INTO/…) hint only tagged entries; anything else
   * remains reachable by spelling its schema (`analytics.orders`).
   */
  scopeRank?: number;
}

export interface KillContext {
  trigger: KillTrigger;
  /** caret position in viewport coordinates */
  anchor: { x: number; y: number; lineBottom: number };
}

export interface SignatureHelpState {
  text: string;
  args: string[];
  active: number;
}

export interface RunMenuState {
  x: number;
  y: number;
  sql: string;
  from: number;
  run: StatementRun;
  /** The statement's index in the gutter enumeration — the host's autoPlans
   *  map is keyed by it, so "Open plan" passes it through. */
  idx: number;
}

export interface SqlEditorProps {
  engine: Engine;
  flavor?: 'mysql' | 'mariadb' | 'percona';
  duckdbSpatial?: boolean;
  initialValue?: string;
  initialHistory?: unknown;
  onHistoryChange?: (history: unknown) => void;
  initialEditorState?: StoredEditorState;
  onEditorStateChange?: (state: StoredEditorState) => void;
  minimap?: boolean;
  schemaCompletions: SchemaCompletion[];
  getColumns?: (table: string) => Promise<SchemaCompletion[]>;
  getFks?: (table: string) => Promise<FkEdge[]>;
  getSchemaTables?: (schema: string) => Promise<SchemaCompletion[]>;
  getServerVariables?: () => Promise<{ name: string; value: string }[]>;
  onRun: (sql: string, from?: number, opts?: { noResults?: boolean }) => void;
  onExplain?: (sql: string) => void;
  onChange?: (sql: string) => void;
  onCursor?: (pos: { line: number; col: number; selLen: number; carets: number }) => void;
  insertTextRef?: MutableRefObject<((text: string) => void) | null>;
  explainNowRef?: MutableRefObject<(() => void) | null>;
  runNowRef?: MutableRefObject<(() => void) | null>;
  runBareNowRef?: MutableRefObject<(() => void) | null>;
  tabId?: number | string;
  active?: boolean;
  placeholder?: string;
  showInvisibles?: boolean;
  readOnly?: boolean;
  restoreFocusOnEditable?: boolean;
  zoom?: number;
  onZoom?: (delta: number) => void;
  bookmarks?: number[];
  onKillContext?: (ctx: KillContext | null) => void;
  killReplaceRef?: MutableRefObject<((text: string) => void) | null>;
  onOpenObject?: (name: string) => void;
  onOpenDatabase?: (name: string) => void;
  onPeekObject?: (name: string) => void;
  onAiAssist?: (mode: 'generate' | 'explain' | 'fix', sql?: string) => void;
  aiUnavailableReason?: string;
  onOptimizerTrace?: (sql: string) => void;
  diagContext?: (doc: string) => DiagContext;
  statementRuns?: StatementRun[];
  onDiagnostics?: (d: { errors: number; warnings: number; infos: number }) => void;
  getRoutineSignature?: (name: string) => Promise<string | null>;
  onRenameReport?: (entries: { level: 'ok' | 'warn'; line: string }[]) => void;
}
