/**
 * Multi-tab query editor. Each tab has its own SQL buffer, result, and error.
 * The HistoryPanel is shown via a toggle button.
 */
import { lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { QueryResult, Session } from '../types';
import { PanelIcon } from './panelIcons';

// CodeMirror (~260 kB) loads on demand, not at cold start
const SqlEditor = lazy(() =>
  import('./SqlEditor').then(m => ({ default: m.SqlEditor })));
const QueryStorePanel = lazy(() =>
  import('./QueryStorePanel').then(m => ({ default: m.QueryStorePanel })));
// Every tool panel below loads on the first open of its tab, not at cold
// start — otherwise the entry chunk carries ~40 panels nobody may ever open.
// React.lazy caches the resolved module, so once loaded a panel stays mounted
// for its tab's life exactly as a static import would.
const HistoryPanel = lazy(() => import('./HistoryPanel').then(m => ({ default: m.HistoryPanel })));
const IncidentTimelinePanel = lazy(() => import('./IncidentTimelinePanel').then(m => ({ default: m.IncidentTimelinePanel })));
const ProcessListPanel = lazy(() => import('./ProcessListPanel').then(m => ({ default: m.ProcessListPanel })));
const ServerInfoPanel = lazy(() => import('./ServerInfoPanel').then(m => ({ default: m.ServerInfoPanel })));
const WatchPanel = lazy(() => import('./WatchPanel').then(m => ({ default: m.WatchPanel })));
const LocksPanel = lazy(() => import('./LocksPanel').then(m => ({ default: m.LocksPanel })));
const UsersPanel = lazy(() => import('./UsersPanel').then(m => ({ default: m.UsersPanel })));
const ReplicationPanel = lazy(() => import('./ReplicationPanel').then(m => ({ default: m.ReplicationPanel })));
const DbaViewsPanel = lazy(() => import('./DbaViewsPanel').then(m => ({ default: m.DbaViewsPanel })));
const TunerPanel = lazy(() => import('./TunerPanel').then(m => ({ default: m.TunerPanel })));
const RoutinePanel = lazy(() => import('./RoutinePanel').then(m => ({ default: m.RoutinePanel })));
const TxShellPanel = lazy(() => import('./TxShellPanel').then(m => ({ default: m.TxShellPanel })));
import { describeAge, type Snapshot } from '../utils/backups';
const FindPanel = lazy(() => import('./FindPanel').then(m => ({ default: m.FindPanel })));
import type { FindScope } from './FindPanel';
import type { CompareScope } from './ComparePanel';
const ColumnProfilePanel = lazy(() => import('./ColumnProfilePanel').then(m => ({ default: m.ColumnProfilePanel })));
const SequencePanel = lazy(() => import('./SequencePanel').then(m => ({ default: m.SequencePanel })));
const TypePanel = lazy(() => import('./TypePanel').then(m => ({ default: m.TypePanel })));
const ViewPanel = lazy(() => import('./ViewPanel').then(m => ({ default: m.ViewPanel })));
const DictionaryPanel = lazy(() => import('./DictionaryPanel').then(m => ({ default: m.DictionaryPanel })));
import { useServerFlavor } from '../store/serverFlavors';
import { capabilities } from '../utils/serverFlavor';
const TableDesigner = lazy(() => import('./TableDesigner').then(m => ({ default: m.TableDesigner })));
const ComparePanel = lazy(() => import('./ComparePanel').then(m => ({ default: m.ComparePanel })));
const PgListenPanel = lazy(() => import('./PgListenPanel').then(m => ({ default: m.PgListenPanel })));
const StmtStatsPanel = lazy(() => import('./StmtStatsPanel').then(m => ({ default: m.StmtStatsPanel })));
const PgWorkloadPanel = lazy(() => import('./PgWorkloadPanel').then(m => ({ default: m.PgWorkloadPanel })));
const BinlogPanel = lazy(() => import('./BinlogPanel').then(m => ({ default: m.BinlogPanel })));
const SlowLogPanel = lazy(() => import('./SlowLogPanel').then(m => ({ default: m.SlowLogPanel })));
const MaintenancePanel = lazy(() => import('./MaintenancePanel').then(m => ({ default: m.MaintenancePanel })));
const VacuumBloatPanel = lazy(() => import('./VacuumBloatPanel').then(m => ({ default: m.VacuumBloatPanel })));
const DocumenterPanel = lazy(() => import('./DocumenterPanel').then(m => ({ default: m.DocumenterPanel })));
const FleetPanel = lazy(() => import('./FleetPanel').then(m => ({ default: m.FleetPanel })));
const GaleraClusterPanel = lazy(() => import('./GaleraClusterPanel').then(m => ({ default: m.GaleraClusterPanel })));
const BufferHistory = lazy(() => import('./BufferHistory').then(m => ({ default: m.BufferHistory })));
const ErDiagram = lazy(() => import('./ErDiagram').then(m => ({ default: m.ErDiagram })));
import { DbScopeBar } from './DbScopeBar';
const DataGenPanel = lazy(() => import('./DataGenPanel').then(m => ({ default: m.DataGenPanel })));
const PlaygroundPanel = lazy(() => import('./PlaygroundPanel').then(m => ({ default: m.PlaygroundPanel })));
import type { KillContext, StatementRun } from './SqlEditor';
const CsvImportPanel = lazy(() => import('./CsvImportPanel').then(m => ({ default: m.CsvImportPanel })));
const SqlScriptPanel = lazy(() => import('./SqlScriptPanel').then(m => ({ default: m.SqlScriptPanel })));
const SqlQualityPanel = lazy(() => import('./SqlQualityPanel').then(m => ({ default: m.SqlQualityPanel })));
const MigrationPanel = lazy(() => import('./MigrationPanel').then(m => ({ default: m.MigrationPanel })));
const EnvironmentRefreshPanel = lazy(() => import('./EnvironmentRefreshPanel').then(m => ({ default: m.EnvironmentRefreshPanel })));
const QueryLabPanel = lazy(() => import('./QueryLabPanel').then(m => ({ default: m.QueryLabPanel })));
import { SchemaStore } from '../store/schema';
import type { AiMode } from './AiAssistModal';
import { useSchemaCompletions } from '../hooks/useSchemaCompletions';
import { buildAiSchemaContext } from '../utils/aiSchema';
import { useResizable } from '../hooks/useResizable';
import { engineGapReason } from '../utils/engineGaps';
import { stmtRunsToRuns } from '../utils/runMarkers';
import type { AliasDef } from '../utils/aliasExpand';
import { substituteVariables } from '../utils/sqlVars';
import { can } from '../utils/engineCaps';
import { PLUGIN_MENU } from '../utils/pluginMenu';
import type { PluginMenuItem } from '../utils/pluginMenu';
import { errorDisplay } from '../utils/appError';
import { OPEN_MIGRATION_EVENT, parseMigrationHandoff } from '../utils/operationHandoff';
import type { MigrationHandoff } from '../utils/operationHandoff';
import { OPEN_GENERATE_INSTEAD_EVENT, parseGenerateInsteadHandoff } from '../utils/refreshGenerate';
import type { GenerateInsteadHandoff } from '../utils/refreshGenerate';
import { aiHasKey } from '../utils/aiClient';
import { aiKeyRequired } from '../utils/aiProviders';
import { alertDialog } from '../utils/appDialog';
import { findVirtualTables } from '../utils/sqlContext';
import { findAliases } from '../utils/sqlAlias';
import type { DiagContext } from '../utils/sqlDiagnostics';
import type { VarValue } from '../utils/sqlVars';
const SavedQueriesPanel = lazy(() => import('./SavedQueriesPanel').then(m => ({ default: m.SavedQueriesPanel })));
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { type ChProgressEvent } from '../utils/chProgress';
import { addLog, dropLog, setLogSink, setSessionLabel, useSessionLogNonEmpty } from '../store/logStore';
import { forgetCursor, setCursorPos } from '../store/cursorStore';
import { setChProgress, pruneChProgress } from '../store/chProgressStore';
import { ErrorBoundary } from './ErrorBoundary';
import { useQueryRunner } from '../hooks/useQueryRunner';
import { ConnectionsStore } from '../store/connections';
import type { ConnectionConfig } from '../types';
import { getPref, PREFS, usePreference } from '../store/preferences';
import { tabStyle } from '../utils/tabStyle';
import { stopSessionRuns } from '../store/playgroundRuns';
import { TabVisibleProvider } from '../store/TabVisibleProvider';
import { forgetKillPickerState } from '../store/killPickerState';
import { loadBuffers } from '../utils/bufferStore';
import { getStoredHistory } from '../utils/editorHistoryStore';
import { dirName, tabLabelFor, type Eol } from '../utils/sqlFile';
import type { StoredBuffer, StoredEditorState } from '../utils/bufferStore';
import * as tabModel from '../utils/tabModel';
import {
  clearSessionActivities, clearTabActivities, getActivities,
  panelTabKey, sqlTabKey, useActivityVersion } from '../store/tabActivity';
import type { TabActivity } from '../store/tabActivity';
import { shortcuts } from '../utils/platform';
import { explainVerdict } from '../utils/explainable';
import type { FastGridApi } from './FastGrid';
import { useSessionPrivileges } from '../store/sessionPrivileges';
import { useDuckdbSpatial } from '../store/duckdbSpatial';
import { privilegeTip } from '../utils/privileges';
import type { Capability } from '../utils/privileges';
import type {
  AiModalState, DiagCounts, PeekDdlState, PreflightState, QueryTab,
  RunMenuState, ScriptErrorChoice, ScriptErrorRequest, TabMenuState,
  VarPromptState, WriteAskState,
} from './queryTabs/types';
import { useTransactionState } from './queryTabs/useTransactionState';
import { useSqlFileSync } from './queryTabs/useSqlFileSync';
import { useBufferLifecycle } from './queryTabs/useBufferLifecycle';
import { EditorToolbar } from './queryTabs/EditorToolbar';
import {
  OutlineWithCaret, QueryErrorBanner, QueryStatusBar, ResultPane,
} from './queryTabs/ResultPane';
import { TabModals } from './queryTabs/TabModals';

export type {
  QueryTab, ScriptErrorChoice, ScriptErrorRequest, ScriptLine,
} from './queryTabs/types';

/** Shortcut labels for this platform — see utils/platform. */
const SC = shortcuts();

/**
 * The privilege each plugin needs from the *connected role*, where it needs
 * one. Panels absent from this map need nothing beyond being able to connect.
 *
 * This exists in one place, consulted by both the menu item and the
 * keyboard shortcut, for the reason spelled out in utils/engineCaps.ts: the
 * previous generation of this gating lived in two lists that drifted, so a
 * panel could be deliberately withheld and still openable by shortcut.
 */
/**
 * The engine capability each plugin needs, mirroring the conditions the plugin
 * menu renders its items under (utils/pluginMenu.ts `when`). Panels absent
 * from this map work everywhere.
 *
 * One table rather than the menu's conditions repeated: that duplication
 * is the exact shape `utils/engineCaps.ts` was written to end, and the Tools
 * menu would otherwise have been a third copy.
 */
/**
 * The engine gate for the OTHER ways a panel opens — the Tools menu, the
 * command palette, the native menu. It must agree with `pluginMenu`'s `when`
 * for every panel, or the same panel opens from one entry point and is refused
 * from another, which reads as a bug in whichever one the user tried second.
 * `tests/toolsMenu.test.ts` compares the two.
 */
const PANEL_ENGINE_CAP: Record<string, Parameters<typeof can>[1] | undefined> = {
  processes:   'processList',
  serverinfo:  'serverInfo',
  replication: 'replication',
  routines:    'routines',
  // 'find' carries no gate: the files scope works on every engine, including
  // offline, so the panel is always worth opening — the scopes the engine
  // cannot serve are greyed inside it (components/FindPanel.tsx). 'compare'
  // is the same shape: the schema, results and scripts modes work everywhere,
  // only the data mode is engine-gated inside (components/ComparePanel.tsx).
  // 'watch' too: Metrics runs any query on any engine; the PostgreSQL-only
  // Wait profile is gated inside components/WatchPanel.tsx.
  // 'maintenance', not 'sqlDba': SQLite has maintenance (VACUUM, integrity
  // check, ANALYZE) without the catalog-driven DBA panels, so gating this on
  // sqlDba refused it from the palette and the native menu while the menu bar
  // offered it — the same panel, opening from one place and not another.
  maintenance: 'maintenance',
  documenter:  'documenter',
  fleet:       'fleet',
  playground:  'playground',
  locks:       'lockWaits',
  sequences:   'sequences',
  stmtstats:   'stmtStats',
  pgworkload:  'pgWorkload',
  querystore:  'queryStore',
  users:       'userAdmin',
  tuner:       'tuner',
  erdiagram:   'erDiagram',
  datagen:     'dataGen',
  csvimport:   'csvImport',
  sqlscript:   'sqlScript',
  migration:   'migrationCockpit',
  refresh:     'environmentRefresh',
  quality:     'sqlQuality',
  querylab:    'queryLab',
  txshell:     'sql',
  views:       'sql',
};

/** Menu groups whose dropdown stays anchored to the button's RIGHT edge: they
    sit at the window's right edge, so opening under the word's first letter
    would push the list off-screen. Every other menu opens under its "A". */
const RIGHT_ANCHORED_MENUS = new Set(['findcompare', 'sql']);

const PANEL_PRIVILEGE: Record<string, Capability | undefined> = {
  // pg_stat_activity / SHOW PROCESSLIST show only your own work without it,
  // so both of these panels degrade to a mirror. Thread Progress explains the
  // same limitation inside its dialog rather than blocking own-thread watches.
  processes:   'processlist-all',
  locks:       'processlist-all',
  replication: 'replication',
  dbaviews:    'stats-views',
  tuner:       'stats-views',
  users:       'user-admin',
};

/**
 * Plugin panels, as tabs: label shown in the tab bar. The icon is derived
 * from the panel id itself — <PanelIcon panel={id}> (components/panelIcons)
 * — so there is no icon field here to keep in sync. tests/pluginMenu.test.ts
 * and tests/toolsMenu.test.ts parse this table with a regex: keep the
 * `const PANEL_META … = {` header and the two-space `  panelId: { … }` shape.
 */
interface PanelCtx {
  session: Session;
  openSessions?: Session[];
  currentDb: string;
  dbList: string[];
  changeDb: (db: string) => void;
  refreshDbList: () => void;
  tabs: QueryTab[];
  tabsRef: React.MutableRefObject<QueryTab[]>;
  activeIdRef: React.MutableRefObject<number | null>;
  liveSql: (t: QueryTab) => string;
  handleHistorySelect: (sql: string) => void;
  currentEditorSql: () => string;
  focusSqlTab: () => number;
  insertIntoEditor: (sql: string, tabId?: number) => void;
  onExplain: (sql: string) => void;
  routineTarget: { schema: string; name: string; kind: string; table?: string } | null;
  clearRoutineTarget: () => void;
  designTarget: { schema: string; table: string | null } | null;
  sequenceTarget: { schema: string; name: string } | null;
  clearSequenceTarget: () => void;
  typeTarget: { schema: string; name: string; kind: string } | null;
  clearTypeTarget: () => void;
  viewTarget: { schema: string; name: string; kind: string } | null;
  clearViewTarget: () => void;
  dictionaryTarget: { schema: string; name: string } | null;
  clearDictionaryTarget: () => void;
  findScope: FindScope | null;
  clearFindScope: () => void;
  compareScope: CompareScope | null;
  clearCompareScope: () => void;
  migrationHandoff: { id: number; handoff: MigrationHandoff } | null;
  datagenHandoff: { id: number; handoff: GenerateInsteadHandoff } | null;
}

/**
 * Wrap a schema-scoped panel with the in-panel database selector: picking
 * another database runs `changeDb` (backend `set_session_db`), and the new
 * `currentDb` flows back into the panel's `schema` prop. Panels that
 * re-query when `schema` changes need nothing more; panels that read it only
 * on mount get `key={c.currentDb}` on the panel element so a database switch
 * remounts them onto the new schema.
 */
function withDbScope(c: PanelCtx, panel: React.ReactNode): React.ReactNode {
  return (
    <div className="db-scope-wrap">
      <DbScopeBar sessionId={c.session.sessionId} engine={c.session.engine}
        dbList={c.dbList} currentDb={c.currentDb} onChange={c.changeDb} onRefresh={c.refreshDbList} />
      {panel}
    </div>
  );
}

const PANEL_META: Record<string, {
  label: string;
  /** WP-16 16.1: the panel's renderer — the old 40-case switch, one entry
   *  per panel, reading component-scope values through `c`. */
  render: (c: PanelCtx, close: () => void) => React.ReactNode;
}> = {
  processes: {
    label: 'Processes',
    render: (c, close) =>
      <ProcessListPanel session={c.session} onClose={close} />,
  },
  replication: {
    label: 'Replication',
    render: (c, close) =>
      <ReplicationPanel sessionId={c.session.sessionId} connectionId={c.session.connectionId}
          engine={c.session.engine} connectionName={c.session.connectionName}
          environment={c.session.environment} readOnly={c.session.readOnly} onClose={close} />,
  },
  dbaviews: {
    label: 'DBA views',
    render: (c, close) =>
      <DbaViewsPanel sessionId={c.session.sessionId} engine={c.session.engine} onClose={close} />,
  },
  tuner: {
    label: 'Tuner',
    render: (c, close) =>
      <TunerPanel sessionId={c.session.sessionId} engine={c.session.engine}
          environment={c.session.environment} onClose={close} />,
  },
  routines: {
    label: 'Routines',
    render: (c, close) => withDbScope(c,
      <RoutinePanel sessionId={c.session.sessionId} connectionId={c.session.connectionId}
          engine={c.session.engine}
          schema={c.currentDb || null} environment={c.session.environment}
          readOnly={c.session.readOnly} target={c.routineTarget}
          onTargetConsumed={c.clearRoutineTarget} onClose={close} />),
  },
  txshell: {
    label: 'TxShell',
    render: (c, close) =>
      <TxShellPanel session={c.session} openSessions={c.openSessions ?? [c.session]}
        onExplain={c.onExplain} onClose={close} />,
  },
  find: {
    label: 'Find',
    render: (c, close) => withDbScope(c,
      <FindPanel
          key={c.currentDb}
          session={c.session}
          schema={c.currentDb || null}
          scope={c.findScope ?? undefined}
          onScopeConsumed={c.clearFindScope}
          // Every open buffer, so a script you have not saved is searched too.
          // Plugin tabs hold a panel, not SQL, so they are not scripts.
          buffers={c.tabs.filter(t => !t.panel && t.sql.trim())
            .map(t => ({ id: String(t.id), label: t.label, sql: c.liveSql(t) }))}
          initialDir={(() => {
            // Start where the file in front of you lives — that is almost
            // always the folder the question is about.
            const cur = c.tabsRef.current.find(t => t.id === c.activeIdRef.current);
            return cur?.file ? dirName(cur.file.path) : undefined;
          })()}
          onClose={close} />),
  },
  colprofile: {
    label: 'Column profile',
    render: (c, close) => withDbScope(c,
      <ColumnProfilePanel key={c.currentDb} session={c.session} schema={c.currentDb || null} onClose={close} />),
  },
  sequences: {
    label: 'Sequences',
    render: (c, close) => withDbScope(c,
      <SequencePanel key={c.currentDb} session={c.session} schema={c.currentDb || null}
          target={c.sequenceTarget} onTargetConsumed={c.clearSequenceTarget} onClose={close} />),
  },
  types: {
    label: 'Types',
    render: (c, close) => withDbScope(c,
      <TypePanel key={c.currentDb} session={c.session} schema={c.currentDb || null}
          target={c.typeTarget} onTargetConsumed={c.clearTypeTarget} onClose={close} />),
  },
  views: {
    label: 'Views',
    render: (c, close) => withDbScope(c,
      <ViewPanel key={c.currentDb} session={c.session} schema={c.currentDb || null}
          target={c.viewTarget} onTargetConsumed={c.clearViewTarget} onClose={close} />),
  },
  dictionary: {
    label: 'Dictionary',
    render: (c, close) => withDbScope(c,
      <DictionaryPanel key={c.currentDb} session={c.session} schema={c.currentDb || null}
          target={c.dictionaryTarget} onTargetConsumed={c.clearDictionaryTarget} onClose={close} />),
  },
  designer: {
    label: 'Table designer',
    render: (c, close) => withDbScope(c,
      <TableDesigner
          session={c.session}
          schema={c.designTarget?.schema ?? c.currentDb ?? ''}
          table={c.designTarget?.table ?? undefined}
          onClose={close} />),
  },
  compare: {
    label: 'Compare',
    render: (c, close) =>
      <ComparePanel
          session={c.session}
          openSessions={c.openSessions ?? [c.session]}
          schema={c.currentDb || null}
          // Every tab that currently holds a result — a panel tab holds none.
          results={c.tabs.filter(t => t.result).map(t => ({
            id: t.id, label: t.label, result: t.result!,
          }))}
          dbList={c.dbList}
          currentDb={c.currentDb}
          onChangeDb={c.changeDb}
          onRefreshDb={c.refreshDbList}
          scope={c.compareScope ?? undefined}
          onScopeConsumed={c.clearCompareScope}
          onClose={close} />,
  },
  pglisten: {
    label: 'Listen / Notify',
    render: (c, close) =>
      <PgListenPanel session={c.session} onClose={close} />,
  },
  stmtstats: {
    label: 'Statement statistics',
    render: (c, close) =>
      <StmtStatsPanel session={c.session} onClose={close} />,
  },
  pgworkload: {
    label: 'PostgreSQL Workload',
    render: (c, close) =>
      <PgWorkloadPanel session={c.session} onClose={close} />,
  },
  binlog: {
    label: 'Binary logs',
    render: (c, close) =>
      <BinlogPanel session={c.session} onClose={close} />,
  },
  slowlog: {
    label: 'Slow-log analyzer',
    render: (c, close) =>
      <SlowLogPanel session={c.session} onClose={close} />,
  },
  maintenance: {
    label: 'Maintenance',
    render: (c, close) => withDbScope(c,
      <MaintenancePanel session={c.session} schema={c.currentDb || null} onClose={close} />),
  },
  vacuum: {
    label: 'Vacuum & Bloat',
    render: (c, close) =>
      <Suspense fallback={null}><VacuumBloatPanel session={c.session} onClose={close} /></Suspense>,
  },
  documenter: {
    label: 'Documenter',
    render: (c, close) => withDbScope(c,
      <DocumenterPanel session={c.session} schema={c.currentDb || null} onClose={close} />),
  },
  fleet: {
    label: 'Fleet',
    render: (_c, close) =>
      <FleetPanel onClose={close} />,
  },
  cluster: {
    label: 'Galera cluster',
    // Cross-connection like Fleet: the session ctx pre-selects the current
    // connection's folder-mates in the node picker and receives the cluster
    // kill's log lines (attributed to the row's node by name).
    render: (c, close) =>
      <GaleraClusterPanel currentConnectionId={c.session.connectionId}
          sessionId={c.session.sessionId} onClose={close} />,
  },
  erdiagram: {
    label: 'ER diagram',
    render: (c, close) =>
      <ErDiagram sessionId={c.session.sessionId} connectionId={c.session.connectionId} engine={c.session.engine} onClose={close} />,
  },
  datagen: {
    label: 'Data generator',
    render: (c, close) => withDbScope(c,
      <DataGenPanel key={c.currentDb} sessionId={c.session.sessionId} engine={c.session.engine}
          environment={c.session.environment} readOnly={c.session.readOnly}
          connectionName={c.session.connectionName} schema={c.currentDb || null} onClose={close}
          generateInstead={c.datagenHandoff}
          onSchemaChanged={() => window.dispatchEvent(new CustomEvent('dbgui:schema-changed'))} />),
  },
  csvimport: {
    label: 'CSV import',
    render: (c, close) =>
      <CsvImportPanel sessionId={c.session.sessionId} engine={c.session.engine}
          environment={c.session.environment} readOnly={c.session.readOnly} onClose={close}
          onSchemaChanged={() => window.dispatchEvent(new CustomEvent('dbgui:schema-changed'))} />,
  },
  sqlscript: {
    label: 'SQL script',
    render: (c, close) => withDbScope(c,
      <SqlScriptPanel session={c.session} schema={c.currentDb || null} onClose={close}
        onSchemaChanged={() => window.dispatchEvent(new CustomEvent('dbgui:schema-changed'))} />),
  },
  migration: {
    label: 'Migration Cockpit',
    render: (c, close) => withDbScope(c,
      <MigrationPanel key={c.migrationHandoff?.id ?? 'manual'} session={c.session} openSessions={c.openSessions ?? [c.session]}
        schema={c.currentDb || null} initialSql={c.migrationHandoff?.handoff.sql ?? ''}
        initialOrigin={c.migrationHandoff?.handoff.origin ?? 'editor'}
        initialEvidence={c.migrationHandoff?.handoff.labEvidence ?? null} onClose={close} />),
  },
  refresh: {
    label: 'Safe Environment Refresh',
    render: (c, close) => <EnvironmentRefreshPanel session={c.session} openSessions={c.openSessions ?? [c.session]} onClose={close} />,
  },
  playground: {
    label: 'Playground',
    render: (c, close) =>
      <PlaygroundPanel session={c.session} onClose={close} />,
  },
  quality: {
    label: 'SQL Quality',
    render: (c, close) =>
      <SqlQualityPanel session={c.session} onClose={close} />,
  },
  querylab: {
    label: 'Query Optimization Lab',
    render: (c, close) => <QueryLabPanel session={c.session} schema={c.currentDb || null} onClose={close} />,
  },
  serverinfo: {
    label: 'Server',
    render: (c, close) =>
      <ServerInfoPanel sessionId={c.session.sessionId} engine={c.session.engine} onClose={close} />,
  },
  watch: {
    label: 'Watch',
    render: (c, close) =>
      <WatchPanel session={c.session} onClose={close} />,
  },
  locks: {
    label: 'Locks & Deadlocks',
    render: (c, close) =>
      <LocksPanel session={c.session} onClose={close} />,
  },
  querystore: {
    label: 'Query Store',
    render: (c, close) =>
      <Suspense fallback={null}><QueryStorePanel session={c.session} onClose={close} /></Suspense>,
  },
  users: {
    label: 'Users',
    render: (c, close) =>
      <UsersPanel sessionId={c.session.sessionId} engine={c.session.engine} onClose={close} />,
  },
  saved: {
    label: 'Saved',
    render: (c, close) =>
      <SavedQueriesPanel currentSql={c.currentEditorSql()}
          onInsert={sql => { const id = c.focusSqlTab(); c.insertIntoEditor(sql, id); }}
          onClose={close} />,
  },
  history: {
    label: 'History',
    render: (c, close) =>
      <HistoryPanel connectionId={c.session.connectionId}
          onSelect={c.handleHistorySelect} onClose={close} />,
  },
  timeline: {
    label: 'Incident timeline',
    render: (c, close) =>
      <IncidentTimelinePanel session={c.session} onClose={close} />,
  },
};

let _tabCounter = 1;

/** Next tab id from the shared sequence (SQL tabs and plugin tabs share it). */
function nextTabId(): number { return _tabCounter++; }

const pad2 = (n: number) => String(n).padStart(2, '0');

/**
 * A plugin tab: same shape as a SQL tab, `panel` decides what it renders.
 * The id is passed in and is STABLE per panel (see `idForPanel`), which makes
 * opening idempotent — two clicks in one tick can only ever mean one tab.
 */
function newPanelTab(panel: string, id: number): QueryTab {
  const meta = PANEL_META[panel];
  // The label is the NAME only. The icon is rendered separately, in a
  // fixed-width slot (<PanelIcon> — inline SVG, components/panelIcons.tsx),
  // because baked into the string it shifts every label after it and a row
  // of tabs never lines up. It also kept the icon inside the rename box
  // when you renamed a plugin tab.
  return { ...newTab(meta ? meta.label : panel), id, panel };
}

/**
 * A stable buffer id, minted once per tab and carried across restarts. Prefers
 * the platform UUID; the fallback keeps it working in any environment.
 */
function newBid(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `b-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
  }
}

function newTab(label?: string): QueryTab {
  return {
    id: _tabCounter++, bid: newBid(), label: label ?? pad2(_tabCounter - 1),
    sql: '', result: null, resultSql: null, scriptResults: null, scriptBase: 0, stmtRuns: {}, explain: null,
    autoPlans: {}, planRuns: [],
    browsers: [], activeBrowser: 0, browserGraphics: false, view: 'grid', error: null, errorLocation: null, running: false,
    autoLimited: null, prodCap: null,
  };
}

interface Props {
  session: Session;
  /** Every open session — TxShell writes to another one by name. */
  openSessions?: Session[];
  isActive?: boolean;
  externalMigrationHandoff?: { id: number; handoff: MigrationHandoff } | null;
  insertTextRef?: React.MutableRefObject<((text: string) => void) | null>;
}

export const QueryTabs = memo(function QueryTabs({
  session, openSessions, isActive, externalMigrationHandoff, insertTextRef,
}: Props) {
  // Restore whatever you were writing last time on this connection (utils/bufferStore).
  // One read, used by both initialisers below (it was parsed twice).
  const restoredRef = useRef<StoredBuffer[] | null>(null);
  if (restoredRef.current === null) restoredRef.current = loadBuffers(session.connectionId);

  const editorStatesRef = useRef(new Map<string, StoredEditorState>());
  const restoredPanelIds = useRef(new Set<number>());
  const [refreshedPanels, setRefreshedPanels] = useState<Set<number>>(() => new Set());
  // One tab id per panel name, allocated on first use and reused afterwards.
  const panelIds = useRef(new Map<string, number>());
  const [migrationHandoff, setMigrationHandoff] = useState<{ id: number; handoff: MigrationHandoff } | null>(null);
  const [datagenHandoff, setDatagenHandoff] = useState<{ id: number; handoff: GenerateInsteadHandoff } | null>(null);
  const [tabs, setTabs] = useState<QueryTab[]>(() => {
    const saved = restoredRef.current ?? [];
    if (saved.length === 0) return [newTab('01')];
    return saved.map(b => {
      if (b.panel && PANEL_META[b.panel]) {
        const id = nextTabId();
        panelIds.current.set(b.panel, id);
        restoredPanelIds.current.add(id);
        return { ...newPanelTab(b.panel, id), label: b.label, color: b.color };
      }
      // Unknown historical panel ids become inert SQL tabs rather than running
      // an arbitrary panel name supplied by localStorage.
      const tab = {
        ...newTab(b.label), sql: b.sql, color: b.color, view: b.view ?? 'grid' as const,
        ...(b.bid ? { bid: b.bid } : {}),
      };
      if (b.editor) editorStatesRef.current.set(tab.bid, b.editor);
      return tab;
    });
  });
  const tabsRef = useRef(tabs);
  useEffect(() => { tabsRef.current = tabs; }, [tabs]);
  // `null` when every tab is closed: a connected session may have zero tabs —
  // the tab bar (and its "+" and menus) stays, and the next tab is "01".
  const [activeId, setActiveId] = useState<number | null>(() => {
    const idx = (restoredRef.current ?? []).findIndex(b => b.active);
    return tabs[idx >= 0 ? idx : 0]?.id ?? 1;
  });
  const activeIdRef = useRef(activeId);
  useEffect(() => { activeIdRef.current = activeId; }, [activeId]);
  const activeTab = tabs.find(t => t.id === activeId) ?? tabs[0];
  const idForPanel = useCallback((panel: string) => {
    let id = panelIds.current.get(panel);
    if (id === undefined) { id = nextTabId(); panelIds.current.set(panel, id); }
    return id;
  }, []);

  /**
   * Commit a structural change (add / close / reorder) to the tab list.
   *
   * The updater runs against React's CURRENT state, never against a snapshot:
   * the 250 ms SQL-sync also uses a functional update, so committing a
   * pre-computed array would silently roll it back. `patchTab` and this helper
   * refresh `tabsRef` inside their updaters, before the UI can offer another
   * run; `activeIdRef` is refreshed here for back-to-back structural actions.
   */
  const commitTabs = useCallback(
    (update: (prev: QueryTab[]) => QueryTab[], nextActive?: number | null) => {
      setTabs(prev => {
        const next = update(prev);
        tabsRef.current = next;
        return next;
      });
      if (nextActive !== undefined) { activeIdRef.current = nextActive; setActiveId(nextActive); }
    }, []);

  /**
   * a per-render helper would be rebuilt on every render, so anything that
   * depends on it is rebuilt too — and a focus listener that re-subscribes
   * every render is a listener that misses events. `setTabs` is stable, so
   * this equivalent has no dependencies.
   */
  const patchTab = useCallback((id: number, patch: Partial<QueryTab>) => {
    const clean = Object.fromEntries(
      Object.entries(patch).filter(([, v]) => v !== undefined)) as Partial<QueryTab>;
    if ('error' in clean && !('errorLocation' in clean)) clean.errorLocation = null;
    setTabs(prev => {
      const next = prev.map(t => (t.id === id ? { ...t, ...clean } : t));
      tabsRef.current = next;
      return next;
    });
  }, []);

  // Full connection config (log_dir, prod hard-limit flags, autocommit) — fetched once.
  const [connCfg, setConnCfg] = useState<ConnectionConfig | null>(null);
  const manualCommit = connCfg?.autocommit === false;

  const {
    sqlRefs, undoHistRef, rememberEditorState, rememberHistory,
    marksFor, historyOpen, setHistoryOpen, historyRef, recordVersion,
    handleSqlChange, flushSql, liveSql,
  } = useBufferLifecycle({
    session, isActive: !!isActive, tabs, activeId, activeTabId: activeTab?.id,
    tabsRef, activeIdRef, editorStatesRef, setTabs,
  });

  const {
    snapshots, recoverOpen, recoverNow, openRecover, setRecoverOpen,
    encodings, saveActiveRef, rememberRecentRef, reopenWithEncoding,
  } = useSqlFileSync({ session, tabsRef, activeIdRef, sqlRefs, patchTab });

  const {
    txOpen, txOpenRef, txBusy, serverAutocommit, txCtl, beginTx, endTx,
  } = useTransactionState({
    sessionId: session.sessionId,
    engine: session.engine,
    manualCommit,
  });


  // ── `kill …` / `killall` popup ────────────────────────────────────────────
  // The editor reports the command being typed; the picker takes over ↑↓⏎⇥
  // while the editor keeps focus. Esc dismisses THIS exact command (so it
  // doesn't pop straight back on the next keystroke) until the text changes.
  const [killCtx, setKillCtx] = useState<KillContext | null>(null);
  const killReplaceRef = useRef<((text: string) => void) | null>(null);
  const killDismissedRef = useRef<string | null>(null);
  const killSig = (c: KillContext) => `${c.trigger.kind}|${c.trigger.mode}|${c.trigger.filter}`;
  const handleKillContext = useCallback((ctx: KillContext | null) => {
    if (!ctx) { killDismissedRef.current = null; setKillCtx(null); return; }
    if (killDismissedRef.current === killSig(ctx)) return;
    killDismissedRef.current = null;
    // The popup is anchored ONCE, where it opened. Re-anchoring on every
    // keystroke made it hop around the screen while you typed a filter; the
    // only thing that may move it afterwards is the user, by dragging it.
    setKillCtx(prev => prev
      ? { trigger: ctx.trigger, anchor: prev.anchor }
      : ctx);
  }, []);
  const closeKillPicker = useCallback(() => {
    setKillCtx(prev => { if (prev) killDismissedRef.current = killSig(prev); return null; });
  }, []);
  // Another tab in front means the caret we anchored to is gone.
  useEffect(() => { setKillCtx(null); killDismissedRef.current = null; }, [activeId]);

  // `tabId` on the deferred-run states pins the run to the tab that launched it,
  // so approving a modal after switching tabs (⌘T) can't retarget the write.
  // `from` is the statement's buffer offset — the gutter marker needs it after
  // the modal round-trip exactly as an immediate run does.
  const [writeAsk, setWriteAsk] = useState<WriteAskState | null>(null);
  /** A script held at the gate: the verdict, and the SQL to run if approved. */
  const [preflight, setPreflight] = useState<PreflightState | null>(null);
  // A mid-script failure parks here until the user answers; `resolve` is the
  // executeSql loop waiting on the promise. Tracked in a ref and tied to its
  // tabId so closing/cancelling the tab, unmounting the session, or a second
  // tab hitting an error resolves the paused coroutine with 'stop' cleanly.
  const [scriptAsk, setScriptAskState] = useState<ScriptErrorRequest | null>(null);
  const scriptAskRef = useRef<ScriptErrorRequest | null>(null);
  const dismissScriptAsk = useCallback((forTabId?: number) => {
    const cur = scriptAskRef.current;
    if (!cur) return;
    if (forTabId !== undefined && cur.tabId !== forTabId) return;
    scriptAskRef.current = null;
    setScriptAskState(null);
    cur.resolve('stop');
  }, []);
  const setScriptAsk = useCallback((next: ScriptErrorRequest | null) => {
    if (!next) return;
    const prev = scriptAskRef.current;
    let settled = false;
    const entry: ScriptErrorRequest = {
      ...next,
      resolve: (choice: ScriptErrorChoice) => {
        if (settled) return;
        settled = true;
        if (scriptAskRef.current === entry) {
          scriptAskRef.current = null;
          setScriptAskState(null);
        }
        next.resolve(choice);
      },
    };
    scriptAskRef.current = entry;
    setScriptAskState(entry);
    if (prev) prev.resolve('stop');
  }, []);
  const [varPrompt, setVarPrompt] = useState<VarPromptState | null>(null);
  // Quick Definition: peek an object's DDL inline (⌘Y from the editor).
  const [peekDdl, setPeekDdl] = useState<PeekDdlState | null>(null);
  // AI assistant modal (⌘I generate / explain / fix).
  const [aiModal, setAiModal] = useState<AiModalState | null>(null);
  const [aiConfigured, setAiConfigured] = useState<boolean | null>(null);
  useEffect(() => {
    let cancelled = false;
    let seq = 0;
    const check = () => {
      const current = ++seq;
      setAiConfigured(null);
      if (!aiKeyRequired(getPref(PREFS.aiProvider), getPref(PREFS.aiBaseUrl))) {
        setAiConfigured(true);
        return;
      }
      aiHasKey().then(has => {
        if (!cancelled && current === seq) setAiConfigured(has);
      }).catch(() => {
        if (!cancelled && current === seq) setAiConfigured(false);
      });
    };
    check();
    window.addEventListener('dbgui:prefs-changed', check);
    window.addEventListener('dbgui:ai-config-changed', check);
    return () => {
      cancelled = true;
      window.removeEventListener('dbgui:prefs-changed', check);
      window.removeEventListener('dbgui:ai-config-changed', check);
    };
  }, []);
  const aiUnavailableReason = aiConfigured === true ? undefined
    : aiConfigured === null ? 'Checking the AI assistant configuration…'
      : 'AI assistant is not configured. Open Settings → AI to choose a provider and save an API key.';
  const openAiAssistant = useCallback((mode: AiMode, sql?: string, error?: string) => {
    if (aiConfigured !== true) return;
    setAiModal({ mode, sql, error });
  }, [aiConfigured]);
  const [columnCandidates, setColumnCandidates] = useState<string[]>([]);
  // MySQL optimizer-trace viewer (pretty-printed JSON).
  const [traceJson, setTraceJson] = useState<string | null>(null);
  const [renaming, setRenaming] = useState<number | null>(null);
  const [tabMenu, setTabMenu] = useState<TabMenuState | null>(null);
  /** The Run button's caret menu (Run script — no result tabs). */
  const [runMenu, setRunMenu] = useState<RunMenuState | null>(null);
  // Reflected on the toolbar's wrap button; the editor owns the actual state
  // and broadcasts a prefs-changed event when it flips.
  const [editorWrap] = usePreference(PREFS.editorWrap);
  /** Which table the designer should open — set by the diagram or the tree. */
  const [designTarget, setDesignTarget] = useState<{ schema: string; table: string | null } | null>(null);
  /** Which routine the routine editor should open — set by the schema tree.
      `table` is carried for PostgreSQL triggers, which are named per-table. */
  const [routineTarget, setRoutineTarget] = useState<{ schema: string; name: string; kind: string; table?: string } | null>(null);
  /** Which sequence the sequence editor should open — set by the schema tree. */
  const [sequenceTarget, setSequenceTarget] = useState<{ schema: string; name: string } | null>(null);
  /** Which type the type editor should open — set by the schema tree. */
  const [typeTarget, setTypeTarget] = useState<{ schema: string; name: string; kind: string } | null>(null);
  /** Which view/matview the view editor should open — set by the schema tree. */
  const [viewTarget, setViewTarget] = useState<{ schema: string; name: string; kind: string } | null>(null);
  /** Which dictionary the dictionary editor should open — set by the schema tree. */
  const [dictionaryTarget, setDictionaryTarget] = useState<{ schema: string; name: string } | null>(null);
  /** Which scope the Find panel should open on — set by a scope-carrying open. */
  const [findScope, setFindScope] = useState<FindScope | null>(null);
  /** Which mode the Compare panel should open on — set by a scope-carrying open. */
  const [compareScope, setCompareScope] = useState<CompareScope | null>(null);
  // Stable so the panels' consume effects don't re-fire on every parent render.
  const clearRoutineTarget = useCallback(() => setRoutineTarget(null), []);
  const clearSequenceTarget = useCallback(() => setSequenceTarget(null), []);
  const clearTypeTarget = useCallback(() => setTypeTarget(null), []);
  const clearViewTarget = useCallback(() => setViewTarget(null), []);
  const clearDictionaryTarget = useCallback(() => setDictionaryTarget(null), []);
  const clearFindScope = useCallback(() => setFindScope(null), []);
  const clearCompareScope = useCallback(() => setCompareScope(null), []);
  /**
   * `togglePanel` is declared below the listener effect, so the listener
   * reaches it through a ref rather than the binding, which is still in its
   * temporal dead zone when the effect body is created.
   */
  const togglePanelRef = useRef<((panel: string) => void) | null>(null);
  const [showInvisibles, setShowInvisibles] = usePreference(PREFS.editorInvisibles);
  const [editorZoom, setEditorZoom] = usePreference(PREFS.editorZoom);
  /** ±10 from the keyboard, 0 resets. Clamped so the text stays legible. */

  // ── Tab reordering ──────────────────────────────────────────────────────
  const dragTabRef = useRef<number | null>(null);
  const [dragOverId, setDragOverId] = useState<number | null>(null);

  /**
   * Move `from` to sit where `to` currently is.
   *
   * Pinned tabs are held at the front afterwards, so dropping an ordinary tab
   * before a pinned one cannot quietly unpin it by position.
   */
  const moveTab = useCallback((from: number, to: number) => {
    setTabs(prev => {
      const src = prev.findIndex(t => t.id === from);
      const dst = prev.findIndex(t => t.id === to);
      if (src < 0 || dst < 0) return prev;
      const next = [...prev];
      const [moved] = next.splice(src, 1);
      next.splice(dst, 0, moved);
      const pinned = next.filter(t => t.pinned);
      const rest = next.filter(t => !t.pinned);
      return [...pinned, ...rest];
    });
  }, []);

  // ── Plugin menu bar ──────────────────────────────────────────────────────
  //
  // The dropdowns at the right end of the tab bar (Activity, Insights, Server,
  // Schema, Data, Find & Compare, SQL — grouping in utils/pluginMenu.ts). Menubar conventions: click
  // a title to open, and while one is open, hovering another title switches
  // to it. `right`/`top` anchor the open list with position:fixed because
  // .qtab-bar clips overflow (overflow-x: auto), which would cut a normally
  // positioned dropdown off at the bar's 34 px.
  const [openMenu, setOpenMenu] = useState<{
    id: string; top: number; left?: number; right?: number;
  } | null>(null);
  const menuBarRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!openMenu) return;
    const onDown = (e: MouseEvent) => {
      if (!menuBarRef.current?.contains(e.target as Node)) setOpenMenu(null);
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') setOpenMenu(null); };
    document.addEventListener('mousedown', onDown);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDown);
      document.removeEventListener('keydown', onKey);
    };
  }, [openMenu]);
  /** Open a menu anchored to its title button (click, or hover-switch). */
  const openMenuAt = (id: string, el: HTMLElement) => {
    const r = el.getBoundingClientRect();
    // The dropdown opens under the START of the menu word — its left edge at
    // the button's left edge. The last two menus sit at the window's right
    // edge, where that would push the list off-screen, so they stay anchored
    // to the button's right edge and open leftward.
    setOpenMenu(RIGHT_ANCHORED_MENUS.has(id)
      ? { id, right: window.innerWidth - r.right, top: r.bottom + 2 }
      : { id, left: r.left, top: r.bottom + 2 });
  };

  /**
   * Open a plugin panel, or focus the tab that already holds it — the
   * "open-or-focus dance" the schema tree's edit-X events all share (WP-16
   * 16.1). Reads through refs, so it is safe to call from the stable
   * global-shortcut listeners.
   */
  const openOrFocusPanel = useCallback((panel: string) => {
    const existing = tabsRef.current.find(t => t.panel === panel);
    if (existing) setActiveId(existing.id);
    else togglePanelRef.current?.(panel);
  }, []);

  const bumpZoom = useCallback((delta: number) => {
    setEditorZoom(delta === 0 ? 100 : Math.max(50, Math.min(300, editorZoom + delta)));
  }, [editorZoom, setEditorZoom]);


  // A Parquet file has no query engine at all: no EXPLAIN, no transactions,
  // no sessions. SQLite is a real SQL engine but an in-process one, so it has
  // no server-side anything either — no processlist, no server settings.


  // Processlist + kill: MySQL threads, PG backends, Redis clients
  // (CLIENT LIST / CLIENT KILL), ClickHouse system.processes.
  const supportsProcesses = can(session.engine, 'processList');
  /**
   * What the *role* may do, probed once per session (store/sessionPrivileges).
   * The engine says whether a panel exists at all; this says whether this
   * account can use the one that does.
   */
  const privs = useSessionPrivileges(session.sessionId, session.engine);
  // DuckDB only: whether the `spatial` extension is loaded on this session
  // (the toolbar's 🌐 affordance runs INSTALL/LOAD). Gates the ST_*
  // completions and explains itself when the one-time download fails.
  const duckdbSpatial = useDuckdbSpatial(session.sessionId);
  // Panels that are genuinely SQL-only (tuner rule sets, replication
  // topology, ANALYZE, locks, GRANTs, saved SQL, the playground).
  const supportsSqlDba = can(session.engine, 'sqlDba');
  // MySQL and MariaDB do not accept the same statements, so completion has to
  // know which one this is. Probed once per session and cached. The whole
  // flavour object is kept: menu gates (Sequences) read its capabilities too.
  const serverFlavor = useServerFlavor(session.sessionId, session.engine, session.connectionId);
  const editorFlavor = serverFlavor.flavor;
  // Every engine has a settings + status view now: MySQL SHOW VARIABLES/STATUS,
  // PostgreSQL pg_settings/pg_stat_database, Redis CONFIG GET / INFO,
  // ClickHouse system.settings / system.metrics.
  const supportsServerInfo = can(session.engine, 'serverInfo');
  // ── Default-database "roulette": editor queries run against this DB ────────
  // MySQL USEs it, PostgreSQL sets search_path, ClickHouse sends it as a
  // request parameter (there is no USE over the HTTP interface).
  const supportsDbSelect = can(session.engine, 'databaseSelect');
  const [dbList, setDbList] = useState<string[]>([]);
  const [currentDb, setCurrentDb] = useState('');
  const dbListRequest = useRef(0);
  const refreshDbList = useCallback(async () => {
    const request = ++dbListRequest.current;
    try {
      const nodes = await SchemaStore.listSchema(session.sessionId);
      if (request !== dbListRequest.current) return;
      setDbList(nodes.filter(n => n.kind === 'database' || n.kind === 'schema').map(n => n.name));
    } catch { /* keep the last usable list if a refresh fails */ }
  }, [session.sessionId]);
  // Read inside callbacks that must not re-create on every database switch.
  const currentDbRef = useRef(currentDb);
  useEffect(() => { currentDbRef.current = currentDb; }, [currentDb]);
  useEffect(() => {
    if (!supportsDbSelect) return;
    invoke<QueryResult>('monitor_query', {
      sessionId: session.sessionId,
      sql: session.engine === 'mysql' ? 'SELECT DATABASE()'
         : session.engine === 'clickhouse' ? 'SELECT currentDatabase()'
         : 'SELECT current_schema()',
    }).then(r => setCurrentDb(String(r.rows[0]?.[0] ?? '') === 'null' ? '' : String(r.rows[0]?.[0] ?? '')))
      .catch(() => {});
    void refreshDbList();
  }, [session.sessionId, session.engine, supportsDbSelect, refreshDbList]);

  const changeDb = useCallback(async (db: string) => {
    try {
      await invoke('set_session_db', { sessionId: session.sessionId, db: db || null });
      setCurrentDb(db);
      return true;
    } catch (e) {
      await alertDialog(errorDisplay(e));
      return false;
    }
  }, [session.sessionId]);

  const {
    completions, getColumns, getFks, getSchemaTables,
    getServerVariables, getIndexedColumns, getRoutineSignature,
  } = useSchemaCompletions(session, currentDb);
  const getAiSchemaContext = useCallback((text: string) => buildAiSchemaContext({
    text, currentDb, relations: completions, getColumns, getIndexedColumns, getFks,
  }), [currentDb, completions, getColumns, getIndexedColumns, getFks]);
  // ── Editor / result vertical split ───────────────────────────────────────
  // The user is the master: either pane may be dragged to near-total
  // dominance. The only reserve is SPLIT_MIN px so the collapsed pane's strip
  // (editor first line / result tab bar) stays visible and clickable — plus
  // the fixed chrome (editor toolbar, drag handle, status bar) which is
  // measured live off the active tab's wrap, so the cap tracks window resizes
  // and font scaling instead of being a hardcoded pixel cage.
  const SPLIT_MIN = 32;
  const [splitMax, setSplitMax] = useState(0); // px available to the editor pane
  const splitRORef = useRef<ResizeObserver | null>(null);
  const splitWrapRef = useCallback((el: HTMLDivElement | null) => {
    splitRORef.current?.disconnect();
    splitRORef.current = null;
    if (!el) return;
    const update = () => {
      const toolbar = el.querySelector<HTMLElement>(':scope > .editor-toolbar');
      const statusbar = el.querySelector<HTMLElement>(':scope > .qtab-statusbar');
      const chrome = (toolbar?.offsetHeight ?? 0) + 5 /* .v-resizer */
        + (statusbar?.offsetHeight ?? 0) + SPLIT_MIN;
      setSplitMax(Math.max(SPLIT_MIN, el.clientHeight - chrome));
    };
    update();
    const ro = new ResizeObserver(update);
    ro.observe(el);
    splitRORef.current = ro;
  }, [SPLIT_MIN]);
  const [editorH, dragEditor] = useResizable('dbgui.editorH', 220, SPLIT_MIN, splitMax || 5000, 'y');
  // A persisted height from a larger window must not squash the result pane
  // after a resize — clamp what we render; the stored value is untouched and
  // becomes valid again when the window grows.
  const effEditorH = splitMax > 0 ? Math.min(editorH, splitMax) : editorH;

  // ── Default row limit (SELECT without LIMIT gets capped) ───────────────────
  const [defaultLimit, setDefaultLimitState] = useState<number>(() => {
    const raw = Number(localStorage.getItem('dbgui.defaultLimit'));
    return Number.isFinite(raw) && raw >= 0 ? raw : 1000;
  });
  const defaultLimitRef = useRef(defaultLimit);
  useEffect(() => { defaultLimitRef.current = defaultLimit; }, [defaultLimit]);
  // The status-bar LIMIT choice is a deliberate per-session override — it wins
  // over the prod row cap (which is why the cap is "soft").
  const limitTouchedRef = useRef(false);
  const setDefaultLimit = (n: number) => {
    limitTouchedRef.current = true;
    setDefaultLimitState(n);
    try { localStorage.setItem('dbgui.defaultLimit', String(n)); } catch { /* quota */ }
  };

  // ── Per-session activity log (📓 Log tab, store-backed) ────────────────────
  // The log CONTENT is consumed only by the leaf LogView component, which
  // subscribes itself — QueryTabs must not re-render per log line (WP-06).
  // Here only the cheap 0↔1 "has anything been logged" signal is read.
  const sid = session.sessionId;
  const sessionLogNonEmpty = useSessionLogNonEmpty(sid);
  /**
   * The active result grid, so the 🗺 Map can select the row a point came
   * from. One ref rather than one per tab: only the visible grid can be
   * driven, and only the visible map can drive it.
   */
  const gridApiRef = useRef<FastGridApi | null>(null);
  // Scope lives HERE (not in LogView) because the view unmounts on result-tab
  // switches and the chosen scope must survive that.
  const [logScope, setLogScope] = useState<'session' | 'run'>('session');
  // Auto-open the Log view once per session; log the disconnect on the way out
  // (before dropLog wipes the buffer, so the server-log sink still sees it).
  useEffect(() => {
    setTabs(prev => prev.map((t, i) => i === 0 ? { ...t, view: 'log' } : t));
    return () => {
      addLog(sid, { level: 'info', action: 'DISCONNECT',
        detail: `Disconnected from ${session.connectionName}`,
        line: `Disconnected from ${session.connectionName}` });
      dropLog(sid);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sid]);
  // Seed the CONNECT line + wire the server-log sink once the config arrives.
  useEffect(() => {
    let alive = true;
    ConnectionsStore.list()
      .then(list => list.find(c => c.id === session.connectionId) ?? null)
      .catch(() => null)
      .then(cfg => {
        if (!alive) return;
        setConnCfg(cfg);
        // Server log to directory: every canonical line is mirrored to
        // <log_dir>/<connection>.log by the backend — fire-and-forget.
        // Registered BEFORE the CONNECT line so it, too, lands in the file.
        if (getPref(PREFS.serverLog) && cfg?.log_dir) {
          setLogSink(sid, line => {
            invoke('append_server_log', { connectionId: session.connectionId, lines: [line] })
              .catch(() => {});
          });
        }
        // Name this session before the CONNECT line is written, so the very
        // first entry in the joined view already says which connection it is.
        setSessionLabel(sid, session.connectionName);
        const target = session.scratch
          ? 'duckdb :memory: — scratch, nothing persists'
          : cfg?.socket_path
            ? `${session.engine} ${cfg.socket_path}`
            : `${session.engine} ${cfg?.host ?? ''}${cfg?.port != null ? `:${cfg.port}` : ''}`;
        addLog(sid, { level: 'ok', action: 'CONNECT',
          detail: `Connected to ${session.connectionName} (${target})`,
          line: `Connected to ${session.connectionName} (${target})` });
      });
    return () => { alive = false; setLogSink(sid, null); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sid]);

  // ── Command aliases (saved queries invoked by name + params) ──────────────
  const aliasesRef = useRef<Map<string, AliasDef>>(new Map());
  useEffect(() => {
    const load = () =>
      invoke<{ name: string; sql: string }[]>('list_saved_queries')
        .then(list => {
          aliasesRef.current = new Map(
            list.map(q => [q.name.toLowerCase(), { name: q.name, sql: q.sql }]));
        })
        .catch(() => {});
    load();
    window.addEventListener('dbgui:saved-queries-changed', load);
    return () => window.removeEventListener('dbgui:saved-queries-changed', load);
  }, []);

  // One insert handle per SQL tab. Plugin tabs are tabs now, so "send this SQL
  // to the editor" has to name a target editor instead of assuming the active
  // one — `lastSqlTabRef` remembers the SQL tab you came from.
  const insertRefs = useRef<Map<number, React.MutableRefObject<((text: string) => void) | null>>>(new Map());
  const insertRefFor = (id: number) => {
    let ref = insertRefs.current.get(id);
    if (!ref) { ref = { current: null }; insertRefs.current.set(id, ref); }
    return ref;
  };
  const lastSqlTabRef = useRef<number>(0);
  /** Push text into a SQL tab's editor (default: the last SQL tab in focus). */
  const insertIntoEditor = useCallback((text: string, tabId?: number) => {
    const id = tabId ?? lastSqlTabRef.current;
    insertRefs.current.get(id)?.current?.(text);
  }, []);
  /** Focus the SQL tab a plugin should hand its SQL to, creating one if needed. */
  const focusSqlTab = useCallback((): number => {
    const target = tabModel.sqlTabTarget(tabsRef.current, lastSqlTabRef.current);
    if (target) {
      activeIdRef.current = target.id;
      setActiveId(target.id);
      return target.id;
    }
    const tab = newTab(tabModel.nextSqlLabel(tabsRef.current));
    commitTabs(prev => tabModel.addTab(prev, tab).tabs, tab.id);
    return tab.id;
  }, [commitTabs]);

  // Connect parent ref → the editor of the SQL tab in focus
  useEffect(() => {
    if (!insertTextRef) return;
    insertTextRef.current = (text) => insertIntoEditor(text);
  }, [insertTextRef, insertIntoEditor]);

  useEffect(() => {
    if (!activeTab?.error) { setColumnCandidates([]); return; }
    let cancelled = false;
    const virtualColumns = [...findVirtualTables(activeTab.sql).values()].flatMap(v => v.columns);
    Promise.all(completions.slice(0, 6).map(relation =>
      getColumns(relation.label).catch(() => [] as typeof completions),
    )).then(groups => {
      if (cancelled) return;
      const names = groups.flatMap(group => group.map(column => column.label));
      setColumnCandidates([...new Set([...virtualColumns, ...names])]);
    });
    return () => { cancelled = true; };
  }, [activeTab?.error, activeTab?.sql, completions, getColumns]);

  /**
   * Live ClickHouse read progress, per tab. Fed by the backend's
   * `dbgui:ch-progress` event (rows/bytes/percent from `X-ClickHouse-Progress`
   * headers + `system.processes`) while a query runs. Written into the
   * ch-progress store (store/chProgressStore) rather than root state — the
   * event fires every ~200 ms for the whole run, and a root setState
   * re-rendered every mounted tab and grid for the duration. Only the
   * ChProgressBadge leaf subscribes.
   */
  useEffect(() => {
    if (session.engine !== 'clickhouse') return;
    const un = listen<ChProgressEvent>('dbgui:ch-progress', e => {
      const p = e.payload;
      if (p.sessionId !== session.sessionId) return;
      setChProgress(p);
    });
    return () => { un.then(f => f()); };
  }, [session.engine, session.sessionId]);
  // Drop a tab's progress once it is no longer running, so a finished query
  // does not leave a stale figure next to an idle tab.
  useEffect(() => {
    if (session.engine !== 'clickhouse') return;
    pruneChProgress(session.sessionId, new Set(tabs.filter(t => t.running).map(t => t.id)));
  }, [session.engine, session.sessionId, tabs]);

  /** Which plugin tab is in front (null when a SQL tab is). */
  const activePanel = activeTab?.panel ?? null;
  /** Menu items show two states: a tab exists (`open`) and it is in front (`active`). */
  const openPanels = useMemo(
    () => new Set(tabs.filter(t => t.panel).map(t => t.panel as string)), [tabs]);

  /**
   * Does this session's engine offer the menu item at all? The `when` table
   * (utils/pluginMenu.ts) as one predicate — the conditions the icon buttons
   * used to render under inline.
   */
  const menuItemVisible = (it: PluginMenuItem) => {
    // A REGISTERED gap stays on the menu, greyed, with its reason — the house
    // rule for anything a user has cause to expect and would otherwise think
    // was missing or broken (utils/engineGaps.ts). Everything else keeps the
    // filtering: nobody needs an ER diagram greyed on Redis.
    if (engineGapReason(session.engine, it.panel)) return true;
    if (!it.when) return true;
    if (it.when === 'mysql') return session.engine === 'mysql';
    if (it.when === 'postgres') return session.engine === 'postgres';
    if (it.when === 'clickhouse') return session.engine === 'clickhouse';
    // The static `sequences` cap says "this engine family can have them"; for
    // the mysql engine the runtime flavour decides — plain MySQL has none,
    // MariaDB ≥ 10.3 does. Until the probe lands the UNKNOWN flavour yields
    // false, and the cache's re-render reveals the item on MariaDB.
    if (it.when === 'sequences' && session.engine === 'mysql') {
      return capabilities(serverFlavor).sequences;
    }
    return can(session.engine, it.when);
  };

  // Disconnecting takes the whole workspace away, so a Playground run would be
  // left with nothing to manage it — stop it here (closing its TAB does not).
  useEffect(() => () => {
    dismissScriptAsk();
    stopSessionRuns(session.sessionId);
    clearSessionActivities(session.sessionId);
    forgetKillPickerState(session.sessionId);
  }, [session.sessionId, dismissScriptAsk]);

  const activityKeyOf = useCallback((tab: QueryTab) => tab.panel
    ? panelTabKey(session.sessionId, tab.panel)
    : sqlTabKey(session.sessionId, tab.id), [session.sessionId]);

  /**
   * Release a closed tab's per-tab memory. It deliberately does NOT clear the
   * activity registry: "Close, keep running" means the work is still running and
   * the disconnect guard must still see it. Only the *Kill & close* branch
   * clears, after the work has actually been stopped.
   */
  const forgetTabRefs = useCallback((tab: QueryTab | undefined) => {
    if (!tab || tab.panel) return;
    sqlRefs.current.delete(tab.id);
    insertRefs.current.delete(tab.id);
    forgetCursor(tab.id);
  }, [sqlRefs]);

  /**
   * Keep only the tabs `keep` accepts — "Close other tabs" / "Close tabs to
   * the right".
   *
   * Same rules as the single-tab close, minus the dialog it cannot show:
   * a tab with running work stays OPEN (the guarded close would have asked,
   * and a bulk close cannot, so the safe answer is "not now") and the session
   * log names how many stayed; each closed tab's per-tab memory goes through
   * `forgetTabRefs`; and when the active tab is among the closed, the newest
   * survivor takes over — the same convention `tabModel.closeTab` uses (the
   * active id only moves when the closed tab was the active one, to the last
   * remaining tab).
   *
   * Emptying the list is fine: closing every tab no longer disconnects the
   * instance — the session stays up with zero tabs, and "+" starts a fresh
   * "01".
   */
  const closeMany = useCallback((keep: (t: QueryTab, i: number) => boolean) => {
    const prev = tabsRef.current;
    const removed = prev.filter((t, i) => !keep(t, i));
    const busy = removed.filter(t => getActivities(activityKeyOf(t)).length > 0);
    const closing = removed.filter(t => !busy.some(b => b.id === t.id));
    if (closing.length === 0) return;
    const closingIds = new Set(closing.map(t => t.id));
    for (const t of closing) {
      dismissScriptAsk(t.id);
      forgetTabRefs(t);
    }
    const surviving = prev.filter(t => !closingIds.has(t.id));
    const active = activeIdRef.current;
    const nextActive = active !== null && closingIds.has(active)
      ? (surviving.length > 0 ? surviving[surviving.length - 1].id : null)
      : active;
    commitTabs(cur => cur.filter(t => !closingIds.has(t.id)), nextActive);
    if (busy.length > 0) {
      addLog(session.sessionId, { level: 'info', action: 'TAB',
        detail: `${busy.length} tab(s) with running work stayed open: `
          + busy.map(t => t.label).join(', ') });
    }
  }, [activityKeyOf, commitTabs, dismissScriptAsk, forgetTabRefs, session.sessionId]);

  // Re-render when any tab's running work changes (tab bar shows ⟳ per tab).
  const activityVersion = useActivityVersion();
  const tabIsBusy = useCallback((tab: QueryTab) => {
    void activityVersion;   // subscription: recompute whenever the registry moves
    return getActivities(activityKeyOf(tab)).length > 0;
  }, [activityVersion, activityKeyOf]);

  // Remember which SQL tab to hand a plugin's SQL to.
  useEffect(() => {
    if (activeTab && !activeTab.panel) lastSqlTabRef.current = activeTab.id;
  }, [activeTab]);

  const addTab = useCallback(() => {
    // Numbered from the OPEN SQL tabs, not a global counter: with zero tabs
    // the next one is "01" again (utils/tabModel.nextSqlLabel).
    const tab = newTab(tabModel.nextSqlLabel(tabsRef.current));
    // a plugin tab in front never swallows the new tab (tests/tabModel.test.ts)
    commitTabs(prev => tabModel.addTab(prev, tab).tabs, tab.id);
  }, [commitTabs]);




  /**
   * Close a tab for real — no questions. `closeTabById` is the guarded entry
   * point everything else uses.
   */
  const forceCloseTab = useCallback((id: number) => {
    // Decision in utils/tabModel (pure, tested); this only performs it.
    // Closing the last tab is ordinary now: the session stays connected with
    // zero tabs, and the active id goes null until the next tab opens.
    dismissScriptAsk(id);
    const next = tabModel.closeTab(tabsRef.current, activeIdRef.current, id);
    // Only the ids matter from the decision; the list itself is filtered live.
    forgetTabRefs(tabsRef.current.find(t => t.id === id));
    commitTabs(prev => prev.filter(t => t.id !== id), next.activeId);
  }, [commitTabs, dismissScriptAsk, forgetTabRefs]);


  /**
   * Everything that is running in a tab, ready for the close window. A tab
   * being the last one adds nothing: the session's open transaction belongs
   * to the connection, which a tab close no longer takes away.
   */
  const closeBlockers = useCallback((tab: QueryTab): TabActivity[] =>
    [...getActivities(activityKeyOf(tab))], [activityKeyOf]);

  // The dialog stores WHICH tab is being closed; the activity list is re-read
  // on every render (subscribed via `activityVersion`), so work that finishes
  // while the window is open disappears from it — and the window then offers a
  // plain close instead of pretending there is still something to kill.
  const [closeAsk, setCloseAsk] = useState<{ tab: QueryTab } | null>(null);
  const closeAskActivities = useMemo(
    () => closeAsk ? closeBlockers(closeAsk.tab) : [],
    // activityVersion is the subscription that makes this live
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [closeAsk, closeBlockers, activityVersion]);

  /**
   * The guarded close: if the tab has live server-side work, ask first (kill it,
   * leave it running, or cancel) instead of dropping it silently.
   */
  const closeTabById = useCallback((id: number) => {
    const tab = tabsRef.current.find(t => t.id === id);
    if (!tab) return;
    const activities = closeBlockers(tab);
    if (tabModel.closeGuard(activities).ask) {
      setCloseAsk({ tab });
      return;
    }
    forceCloseTab(id);
  }, [closeBlockers, forceCloseTab]);

  /**
   * Open (or focus) a plugin tab. Choosing the menu item of the panel you are
   * already looking at closes that tab — the old toggle feel, without the old
   * modality: any other click just switches to it, and "+" still adds SQL tabs.
   */
  const togglePanel = useCallback((panel: string) => {
    flushSql();
    const decision = tabModel.panelToggle(tabsRef.current, activeIdRef.current, panel);
    if (decision.action === 'close') { closeTabById(decision.id); return; }
    if (decision.action === 'focus') {
      activeIdRef.current = decision.id;
      setActiveId(decision.id);
      return;
    }
    // One id per panel, so the updater can dedupe by id and still point
    // `activeId` at the right tab — `tabsRef` may not have caught up with a
    // click from the same tick (functional updates run at render time).
    const id = idForPanel(panel);
    commitTabs(
      prev => prev.some(t => t.id === id)
        ? prev
        : tabModel.addTab(prev, newPanelTab(panel, id)).tabs,
      id);
  }, [flushSql, closeTabById, commitTabs, idForPanel]);
  useEffect(() => { togglePanelRef.current = togglePanel; }, [togglePanel]);
  const focusPanel = useCallback((panel: string) => {
    flushSql();
    const reveal = (id: number) => {
      restoredPanelIds.current.delete(id);
      setRefreshedPanels(current => new Set(current).add(id));
      activeIdRef.current = id;
      setActiveId(id);
    };
    const decision = tabModel.panelToggle(tabsRef.current, activeIdRef.current, panel);
    if (decision.action === 'create') {
      const id = idForPanel(panel);
      commitTabs(prev => prev.some(t => t.id === id) ? prev : tabModel.addTab(prev, newPanelTab(panel, id)).tabs, id);
      reveal(id);
      return;
    }
    reveal(decision.id);
  }, [flushSql, commitTabs, idForPanel]);

  /**
   * Why this panel is unusable for *this* role, or null when it is usable.
   *
   * `unknown` privileges read as usable — see utils/privileges.ts: greying a
   * panel the user can in fact open is worse than the error it replaces.
   */
  const panelBlocked = useCallback((panel: string): string | null => {
    // Two independent reasons a panel may be unusable, and they read the same
    // way: the ENGINE cannot offer it in a shape this panel can draw
    // (engineGaps), or this ROLE may not use it (privileges). The engine reason
    // comes first because it does not change with a grant.
    const gap = engineGapReason(session.engine, panel);
    if (gap) return gap;
    const cap = PANEL_PRIVILEGE[panel];
    return cap ? privilegeTip(privs, cap, PANEL_META[panel]?.label ?? panel) : null;
  }, [privs, session.engine]);

  function closeTab(id: number, e: React.MouseEvent) {
    e.stopPropagation();
    closeTabById(id);
  }

  // WP-14 14.8: the volatile values the global-shortcut listeners read,
  // mirrored into a ref (in an effect, never during render) so the listener
  // effect below keeps an empty dependency list.
  const listenerEnvRef = useRef({
    isActive: !!isActive, activeId, closeTabById, addTab, commitTabs, flushSql,
    togglePanel, focusPanel, changeDb, focusSqlTab, insertIntoEditor, supportsProcesses,
    supportsSqlDba, supportsServerInfo, panelBlocked,
    engine: session.engine, sessionId: session.sessionId,
    serverFlavor,
  });
  useEffect(() => {
    listenerEnvRef.current = {
      isActive: !!isActive, activeId, closeTabById, addTab, commitTabs, flushSql,
      togglePanel, focusPanel, changeDb, focusSqlTab, insertIntoEditor, supportsProcesses,
      supportsSqlDba, supportsServerInfo, panelBlocked,
      engine: session.engine, sessionId: session.sessionId,
      serverFlavor,
    };
  });


  // Global-shortcut events (⌘T / ⌘W / palette) — only the active session
  // responds. WP-14 14.8: the handlers read every volatile value through
  // listenerEnvRef, so this effect's dep list is EMPTY — a tab switch or a
  // privilege load used to tear down and re-add all ~35 listeners. The
  // isActive gate moved from "don't attach" into the `on` wrapper, so the
  // set of listeners never changes while the component lives.
  useEffect(() => {
    const env = () => listenerEnvRef.current;
    const un: Array<() => void> = [];
    const on = (name: string, fn: (e: Event) => void) => {
      const guarded = (e: Event) => { if (env().isActive) fn(e); };
      window.addEventListener(name, guarded);
      un.push(() => window.removeEventListener(name, guarded));
    };
    const onNewTab = () => env().addTab();
    // No tabs → nothing to close (activeId is null); ⌘W is a no-op then.
    const onCloseTab = () => { const id = env().activeId; if (id !== null) env().closeTabById(id); };
    const onMigration = (event: Event) => {
      try {
        const handoff = parseMigrationHandoff((event as CustomEvent<unknown>).detail);
        if (handoff.targetConnectionId) return;
        if (handoff.engine !== env().engine) throw new Error(`handoff is for ${handoff.engine}, not this ${env().engine} session`);
        void (async () => {
          if (handoff.database && !await env().changeDb(handoff.database)) return;
          setMigrationHandoff(current => ({ id: (current?.id ?? 0) + 1, handoff }));
          env().focusPanel('migration');
        })();
      } catch (error) {
        const message = errorDisplay(error);
        addLog(env().sessionId, {
          level: 'err', action: 'MIGRATION', detail: message,
          line: `Migration handoff refused: ${message}`,
        });
      }
    };
    on(OPEN_MIGRATION_EVENT, onMigration);
    on('dbgui:migration-handoff', onMigration);

    /**
     * File → Open SQL File…
     *
     * A new tab named after the file, holding its text. Deliberately not
     * "replace what is in the current tab": opening a file must never be able
     * to discard work the user has not saved anywhere.
     */
    /**
     * File → Open. The path is kept this time — that one omission was the
     * root of Save-in-place, dirty state, change detection and recents all
     * being impossible.
     */
    const onOpenSqlFile = (e: Event) => {
      const d = (e as CustomEvent<{
        path: string; sql: string; encoding: string; eol: Eol; mtimeMs: number;
      }>).detail;
      if (!d) return;
      // Already open? Focus it rather than opening a second copy that will
      // fight the first one on save.
      const existing = tabsRef.current.find(t => t.file?.path === d.path);
      if (existing) { setActiveId(existing.id); return; }
      const tab: QueryTab = {
        ...newTab(tabLabelFor(d.path)),
        sql: d.sql,
        file: {
          path: d.path, encoding: d.encoding, eol: d.eol,
          mtimeMs: d.mtimeMs, savedText: d.sql,
        },
      };
      sqlRefs.current.set(tab.id, d.sql);
      env().commitTabs(prev => tabModel.addTab(prev, tab).tabs, tab.id);
      rememberRecentRef.current(d.path);
    };

    /** File → Save. Writes back to the bound path, or asks for one. */
    const onSaveSql = () => { void saveActiveRef.current(false); };
    /** File → Save As. Always asks, and rebinds the tab to the new path. */
    const onSaveSqlAs = () => { void saveActiveRef.current(true); };

    /**
     * File → Export Results…
     *
     * Re-dispatched to the active grid rather than serialized here: the grid
     * is the only thing that knows what is currently displayed — filtered,
     * sorted, one browser tab of several — and exporting the underlying result
     * instead would quietly hand over different data than the screen shows.
     */
    const onExportResults = () => {
      window.dispatchEvent(new CustomEvent('dbgui:grid-export',
        { detail: { tabId: activeIdRef.current } }));
    };
    const onToggleHistory = () => env().togglePanel('history');
    /**
     * The Tools menu's generic opener.
     *
     * Every plugin, by id, through the same gates the bar applies: a panel the
     * engine does not have is not opened (`PANEL_ENGINE_CAP`), and one this
     * role cannot use is not opened either — silently, because the menu item
     * that led here has already been clicked and an error box would be the
     * second surprise rather than the first explanation. The plugin menu shows
     * the reason on hover; this is the same decision, not a new one.
     */
    const onTogglePanelById = (e: Event) => {
      const d = (e as CustomEvent<{
        panel: string; scope?: FindScope | CompareScope;
      }>).detail;
      const panel = d?.panel;
      if (!panel || !PANEL_META[panel]) return;
      const cap = PANEL_ENGINE_CAP[panel];
      if (cap && !can(env().engine, cap)) return;
      if (env().panelBlocked(panel)) return;
      // Runtime flavour gate the static cap cannot express: the mysql engine
      // only has sequences on MariaDB ≥ 10.3, which the native Tools menu
      // cannot know. SequencePanel's own flavour branch stays as the
      // last-resort explanation.
      if (panel === 'sequences' && env().engine === 'mysql'
          && !capabilities(env().serverFlavor).sequences) return;
      // A scope-carrying open ("find usages of this column") asks to LOOK at
      // something, not to toggle — open-or-focus, like the editors' targets,
      // so it can never close the panel it means to show.
      if (panel === 'find' && d?.scope) {
        setFindScope(d.scope as FindScope);
        openOrFocusPanel(panel);
        return;
      }
      // Same dance for a mode-carrying Compare open.
      if (panel === 'compare' && d?.scope) {
        setCompareScope(d.scope as CompareScope);
        openOrFocusPanel(panel);
        return;
      }
      env().togglePanel(panel);
    };
    const onToggleProcesses = () => { if (env().supportsProcesses && !env().panelBlocked('processes')) env().togglePanel('processes'); };
    const onToggleServerInfo = () => { if (env().supportsServerInfo) env().togglePanel('serverinfo'); };
    const onToggleWatch = () => env().togglePanel('watch');
    const onToggleLocks = () => { if (!env().panelBlocked('locks')) env().togglePanel('locks'); };
    const onToggleUsers = () => { if (!env().panelBlocked('users')) env().togglePanel('users'); };
    const onToggleReplication = () => { if (env().supportsSqlDba && !env().panelBlocked('replication')) env().togglePanel('replication'); };
    // Redis has its own curated view set (see utils/dbaViews.ts).
    const onToggleDbaViews = () => { if (!env().panelBlocked('dbaviews')) env().togglePanel('dbaviews'); };
    const onToggleTuner = () => { if (can(env().engine, 'tuner') && !env().panelBlocked('tuner')) env().togglePanel('tuner'); };
    const onToggleErDiagram = () => { if (can(env().engine, 'erDiagram')) env().togglePanel('erdiagram'); };
    const onToggleDataGen = () => { if (can(env().engine, 'dataGen')) env().togglePanel('datagen'); };
    const onGenerateInstead = (e: Event) => {
      let handoff: GenerateInsteadHandoff;
      try { handoff = parseGenerateInsteadHandoff((e as CustomEvent<unknown>).detail); }
      catch { return; }
      if (handoff.targetSessionId !== session.sessionId || handoff.targetConnectionId !== session.connectionId) return;
      if (!can(env().engine, 'dataGen') || env().panelBlocked('datagen')) return;
      setDatagenHandoff(current => ({ id: (current?.id ?? 0) + 1, handoff }));
      env().focusPanel('datagen');
    };
    const onToggleSaved = () => env().togglePanel('saved');
    const onToggleCsvImport = () => { if (can(env().engine, 'csvImport')) env().togglePanel('csvimport'); };
    const onToggleQuality = () => { if (can(env().engine, 'sqlQuality')) env().togglePanel('quality'); };
    const onTogglePlayground = () => { if (env().supportsSqlDba) env().togglePanel('playground'); };
    const onInsertSql = (e: Event) => {
      const sql = (e as CustomEvent<{ sql: string }>).detail?.sql;
      if (sql) { const id = env().focusSqlTab(); env().insertIntoEditor(sql, id); }
    };
    // Object explorer "Browse data": opens as a RESULT tab — editor stays.
    // The equivalent SELECT is written into the editor for consistency.
    const onBrowseTable = (e: Event) => {
      const d = (e as CustomEvent<{ table: string; kind?: 'table' | 'view' }>).detail;
      if (!d?.table) return;
      // Result browsers only render on SQL tabs. A browse fired while a PLUGIN
      // tab is active (ER diagram double-click / "Browse table") would land on
      // the panel tab, which never renders `browsers` — nothing would happen.
      // Hand it to the SQL tab in focus instead, creating one if none exists.
      const active = tabsRef.current.find(t => t.id === activeIdRef.current);
      const targetId = active && !active.panel ? active.id : env().focusSqlTab();
      // Open a NEW result browser (Result 1..N); if already open, just activate it.
      setTabs(prev => prev.map(t => {
        if (t.id !== targetId) return t;
        const idx = t.browsers.indexOf(d.table);
        const browsers = idx >= 0 ? t.browsers : [...t.browsers, d.table];
        return { ...t, browsers, activeBrowser: idx >= 0 ? idx : browsers.length - 1, browserGraphics: false, view: 'browser' };
      }));
      addLog(env().sessionId, { level: 'info', action: 'BROWSE', detail: d.table });
      // …and, when the preference is on, run SHOW CREATE and drop its OUTPUT
      // (the backtick-quoted CREATE statement) into the editor — newline before,
      // newline + caret after.
      if (getPref(PREFS.showCreateOnBrowse)) {
        SchemaStore.getDdl(env().sessionId, d.table)
          .then(ddl => { if (ddl) env().insertIntoEditor(`\n${ddl.trim()}\n`, targetId); })
          .catch(() => { /* DDL fetch is best-effort */ });
      }
    };
    on('dbgui:new-tab', onNewTab);
    const onDesignTable = (e: Event) => {
      const d = (e as CustomEvent<{ schema: string; table: string | null }>).detail;
      if (!d) return;
      setDesignTarget(d);
      // Focus the designer tab if it is already open, otherwise open it.
      // `panelToggle` would *close* an open one, which is the wrong response
      // to "design this table".
      openOrFocusPanel('designer');
    };
    on('dbgui:design-table', onDesignTable);
    // Same open-or-focus dance as design-table, for the routine and sequence
    // editors: the schema tree fires these to jump straight into editing one.
    const onEditRoutine = (e: Event) => {
      const d = (e as CustomEvent<{ schema: string; name: string; kind: string }>).detail;
      if (!d) return;
      setRoutineTarget(d);
      openOrFocusPanel('routines');
    };
    on('dbgui:edit-routine', onEditRoutine);
    const onEditSequence = (e: Event) => {
      const d = (e as CustomEvent<{ schema: string; name: string }>).detail;
      if (!d) return;
      setSequenceTarget(d);
      openOrFocusPanel('sequences');
    };
    on('dbgui:edit-sequence', onEditSequence);
    // Same open-or-focus dance again, for the type editor and for a
    // PostgreSQL trigger (which the type/routine tree fires straight into).
    const onEditType = (e: Event) => {
      const d = (e as CustomEvent<{ schema: string; name: string; kind: string }>).detail;
      if (!d) return;
      setTypeTarget(d);
      openOrFocusPanel('types');
    };
    on('dbgui:edit-type', onEditType);
    // Same open-or-focus dance for the view editor: the tree fires this with
    // `kind` = 'view' | 'matview' to jump straight into editing one.
    const onEditView = (e: Event) => {
      const d = (e as CustomEvent<{ schema: string; name: string; kind: string }>).detail;
      if (!d) return;
      setViewTarget(d);
      openOrFocusPanel('views');
    };
    on('dbgui:edit-view', onEditView);
    // Same open-or-focus dance for the dictionary editor (ClickHouse): the tree
    // fires this with `{schema, name}` to jump straight into editing one.
    const onEditDictionary = (e: Event) => {
      const d = (e as CustomEvent<{ schema: string; name: string }>).detail;
      if (!d) return;
      setDictionaryTarget(d);
      openOrFocusPanel('dictionary');
    };
    on('dbgui:edit-dictionary', onEditDictionary);
    const onEditTrigger = (e: Event) => {
      const d = (e as CustomEvent<{ schema: string; table: string; name: string }>).detail;
      if (!d) return;
      // The routine editor handles triggers; a PG trigger needs its table too.
      setRoutineTarget({ schema: d.schema, name: d.name, kind: 'trigger', table: d.table });
      openOrFocusPanel('routines');
    };
    on('dbgui:edit-trigger', onEditTrigger);
    on('dbgui:open-sql-file', onOpenSqlFile);
    on('dbgui:save-sql', onSaveSql);
    on('dbgui:save-sql-as', onSaveSqlAs);
    on('dbgui:export-results', onExportResults);
    on('dbgui:close-tab', onCloseTab);
    on('dbgui:toggle-history', onToggleHistory);
    on('dbgui:toggle-panel', onTogglePanelById);
    on('dbgui:toggle-processes', onToggleProcesses);
    on('dbgui:toggle-serverinfo', onToggleServerInfo);
    on('dbgui:toggle-watch', onToggleWatch);
    on('dbgui:toggle-locks', onToggleLocks);
    on('dbgui:toggle-users', onToggleUsers);
    on('dbgui:toggle-replication', onToggleReplication);
    on('dbgui:toggle-dbaviews', onToggleDbaViews);
    on('dbgui:toggle-tuner', onToggleTuner);
    on('dbgui:toggle-erdiagram', onToggleErDiagram);
    on('dbgui:toggle-datagen', onToggleDataGen);
    // Registered outside `on()` (which gates on `env().isActive`): a cross-session
    // Environment Refresh handoff dispatches from the active source session while
    // targeting a second session (`handoff.targetSessionId`), and App.tsx focuses
    // the target session asynchronously on the same event.
    window.addEventListener(OPEN_GENERATE_INSTEAD_EVENT, onGenerateInstead);
    un.push(() => window.removeEventListener(OPEN_GENERATE_INSTEAD_EVENT, onGenerateInstead));
    on('dbgui:toggle-saved', onToggleSaved);
    on('dbgui:toggle-csvimport', onToggleCsvImport);
    on('dbgui:toggle-quality', onToggleQuality);
    on('dbgui:toggle-playground', onTogglePlayground);
    on('dbgui:insert-sql', onInsertSql);
    on('dbgui:browse-table', onBrowseTable);
    return () => { un.forEach(f => f()); };
  }, [openOrFocusPanel, rememberRecentRef, saveActiveRef, session.connectionId, session.sessionId, sqlRefs]);

  // Connected DB user — captured once per session, stamped into the audit log
  // and forwarded to DataBrowser.
  const dbUserRef = useRef('');
  const [dbUser, setDbUser] = useState('');
  const [charset, setCharset] = useState('');
  /** The outline pane beside the editor — remembered, like every other pane. */
  const [outlineOpen, setOutlineOpen] = useState<boolean>(
    () => localStorage.getItem('dbgui.outlineOpen') === '1');
  const toggleOutline = useCallback(() => setOutlineOpen(v => {
    try { localStorage.setItem('dbgui.outlineOpen', v ? '0' : '1'); } catch { /* quota */ }
    return !v;
  }), []);
  useEffect(() => {
    let cancelled = false;
    const sql = session.engine === 'mysql' ? 'SELECT CURRENT_USER()'
      : session.engine === 'postgres' ? 'SELECT current_user'
      : null;
    if (!sql) {
      dbUserRef.current = session.engine;
      queueMicrotask(() => { if (!cancelled) setDbUser(session.engine); });
      return () => { cancelled = true; };
    }
    invoke<QueryResult>('monitor_query', { sessionId: session.sessionId, sql })
      .then(r => {
        if (cancelled) return;
        const user = String(r.rows[0]?.[0] ?? '');
        dbUserRef.current = user;
        setDbUser(user);
      })
      .catch(() => {
        if (cancelled) return;
        dbUserRef.current = '';
        setDbUser('');
      });
    return () => { cancelled = true; };
  }, [session.sessionId, session.engine]);
  // Result character set — shown in the result meta bar (RazorSQL-style).
  useEffect(() => {
    const sql = session.engine === 'mysql' ? "SELECT @@character_set_client"
      : session.engine === 'postgres' ? 'SHOW client_encoding'
      : null;
    if (!sql) return;
    invoke<QueryResult>('monitor_query', { sessionId: session.sessionId, sql })
      .then(r => setCharset(String(r.rows[0]?.[0] ?? '')))
      .catch(() => {});
  }, [session.sessionId, session.engine]);

  // ── The run engine ───────────────────────────────────────────────────────
  // executeOne / executeSql / runQuery and their private helpers live in
  // hooks/useQueryRunner (WP-16 16.1 step 4). The modals stay here: the hook
  // defers to them through the setters below and the modal handlers call
  // executeSql to continue.
  const { runQuery, executeSql } = useQueryRunner({
    // No tabs → no editor → nothing can call runQuery; the 0 is inert.
    session, sid, activeTabId: activeTab?.id ?? 0, currentDb, connCfg,
    supportsDbSelect, txOpen,
    tabsRef, txOpenRef, currentDbRef, dbUserRef,
    defaultLimitRef, limitTouchedRef, aliasesRef,
    patchTab, liveSql, beginTx, endTx, recordVersion,
    setScriptAsk, dismissScriptAsk, setWriteAsk, setVarPrompt, setPreflight,
  });

  /**
   * A derived query — the map's "View in WGS 84" action and the result
   * grid's "⬡ View as geo" (SQL Server udt columns). The derived SQL opens
   * in a NEW tab (the original buffer and result stay untouched, and the
   * generated text is right there to read), then runs through the normal
   * execute path. The log line says plainly that the query is derived — a
   * statement the user did not write must never read as one they did.
   */
  const runDerivedQuery = useCallback((sql: string, label: string) => {
    const t: QueryTab = { ...newTab(label), sql };
    sqlRefs.current.set(t.id, sql);
    commitTabs(prev => tabModel.addTab(prev, t).tabs, t.id);
    addLog(sid, { level: 'info', action: 'QUERY',
      detail: `derived query (${label})`,
      line: `▸ derived query (${label}) — generated from the result's query, not written by hand` });
    void executeSql(sql, t.id);
  }, [executeSql, commitTabs, sid, sqlRefs]);

  const handleVarRun = useCallback((values: Record<string, VarValue>) => {
    const prompt = varPrompt;
    setVarPrompt(null);
    // Substitution rewrites the text; the offset is what still finds the
    // statement in the buffer for the gutter marker.
    if (prompt) executeSql(substituteVariables(prompt.sql, values, session.engine), prompt.tabId, prompt.from, prompt.noResults);
  }, [varPrompt, executeSql, session.engine]);

  const runExplain = useCallback(async (sql: string, analyze = false, mode?: string, targetTabId?: number) => {
    const tabId = targetTabId ?? activeTab?.id;
    if (!sql.trim() || !can(session.engine, 'sql') || tabId === undefined) return;
    // Refuse here rather than letting the server complain about a statement
    // the user did not write: `EXPLAIN CREATE TABLE …` comes back as a syntax
    // error quoting their DDL, with nothing to say that DDL simply has no plan.
    const verdict = explainVerdict(sql, session.engine);
    if (!verdict.ok) {
      patchTab(tabId, { error: verdict.reason ?? 'This statement cannot be explained.' });
      return;
    }
    try {
      const res = await invoke<{ format: string; engine: string; content: string }>('explain_query', {
        sessionId: session.sessionId,
        sql,
        analyze,
        db: currentDb || null,
        mode: mode ?? null,
      });
      patchTab(tabId, {
        explain: { ...res, analyzed: analyze, sql, mode: mode ?? undefined, at: Date.now() },
        view: 'plan',
        error: null,
      });
    } catch (err) {
      patchTab(tabId, { error: errorDisplay(err) });
    }
  }, [activeTab?.id, session, currentDb, patchTab]);

  // The gutter run-marker context menu (SqlEditor) asks to re-run / explain
  // exactly ONE statement. These listeners live here rather than in the big
  // dbgui:* block above because that block is defined before runQuery /
  // runExplain exist. `from` is the statement's doc offset — passing it
  // through runQuery is what pins the fresh gutter marker onto the same
  // statement (see executeSql's statementIndexAt resolution).
  useEffect(() => {
    const onRunStatement = (e: Event) => {
      const d = (e as CustomEvent<{ sql: string; from?: number }>).detail;
      if (d?.sql?.trim()) void runQuery(d.sql, d.from);
    };
    const onExplainStatement = (e: Event) => {
      const d = (e as CustomEvent<{ sql: string }>).detail;
      if (d?.sql?.trim()) void runExplain(d.sql);
    };
    window.addEventListener('dbgui:run-statement', onRunStatement);
    window.addEventListener('dbgui:explain-statement', onExplainStatement);
    return () => {
      window.removeEventListener('dbgui:run-statement', onRunStatement);
      window.removeEventListener('dbgui:explain-statement', onExplainStatement);
    };
  }, [runQuery, runExplain]);

  // "Open plan" (gutter badge click / marker menu): the auto-EXPLAIN plan is
  // already cached on the tab — this just puts it in front. The click came
  // from the visible editor, so the ACTIVE session's active tab owns it —
  // every session's QueryTabs is mounted, and without the isActive guard each
  // one would answer the event.
  useEffect(() => {
    if (!isActive) return;
    const onOpenPlan = (e: Event) => {
      const d = (e as CustomEvent<{ idx: number }>).detail;
      const id = activeTab?.id;
      if (d == null || id === undefined) return;
      const t = tabsRef.current.find(x => x.id === id);
      const plan = t?.autoPlans[d.idx];
      if (t && plan) patchTab(t.id, { explain: plan, view: 'plan' });
    };
    window.addEventListener('dbgui:open-plan', onOpenPlan);
    return () => window.removeEventListener('dbgui:open-plan', onOpenPlan);
  }, [activeTab?.id, isActive, patchTab]);

  // A plan handed over by a PANEL rather than produced by a run — Query Store
  // keeps the XML of every plan a query has ever had, and looking at the two
  // side by side is the whole point of finding a regression. It lands in the
  // same viewer an EXPLAIN does, because it is the same document.
  useEffect(() => {
    if (!isActive) return;
    const onShowPlan = (e: Event) => {
      const d = (e as CustomEvent<{ format: string; engine: string; content: string }>).detail;
      const id = activeTab?.id;
      if (!d?.content || id === undefined) return;
      patchTab(id, {
        // `analyzed: false` — a stored plan carries estimates, not the
        // measurements an EXPLAIN ANALYZE would have.
        explain: { ...d, analyzed: false, sql: '', at: Date.now() },
        view: 'plan',
        error: null,
      });
    };
    window.addEventListener('dbgui:show-plan', onShowPlan);
    return () => window.removeEventListener('dbgui:show-plan', onShowPlan);
  }, [activeTab?.id, isActive, patchTab]);

  /**
   * Context for the live diagnostics: the loaded object names, whatever column
   * and index metadata is already cached, the CTEs of the current buffer, and
   * whether a default database is selected. Column/index data is only used when
   * it is ALREADY there — the diagnostics stay quiet rather than guess, and the
   * caches fill up as completion and hovers touch the tables anyway.
   */
  const diagCacheRef = useRef<{ columns: Map<string, Set<string>>; indexed: Map<string, Set<string>> }>(
    { columns: new Map(), indexed: new Map() });
  const diagInflightRef = useRef<Set<string>>(new Set());
  const diagIdxInflightRef = useRef<Set<string>>(new Set());
  const [diagCounts, setDiagCounts] = useState<DiagCounts>({ errors: 0, warnings: 0, infos: 0 });

  const buildDiagContext = useCallback((doc: string): DiagContext => {
    const objects = new Set<string>();
    for (const c of completions) {
      if (c.kind === 'schema') continue;
      objects.add(c.label.toLowerCase());
      if (c.apply && c.apply.includes('.')) objects.add(c.apply.replace(/[`"]/g, '').toLowerCase());
    }
    // The document belongs to the editor that asked — using the ACTIVE tab's
    // text would mis-read CTEs and aliases for every other (restored) buffer.
    const virtual = new Set([...findVirtualTables(doc).keys()]);
    // Warm the caches for the tables in scope (async, used by the NEXT pass).
    for (const table of new Set(findAliases(doc).values())) {
      const key = table.replace(/[`"]/g, '').toLowerCase();
      // `inflight` marks "asked, not answered" so a failed lookup is retried on
      // the next pass instead of leaving the table permanently unchecked — an
      // empty Set in `columns` means "known to have no columns", which is what
      // silences the checks, and must only come from a real answer.
      if (!diagCacheRef.current.columns.has(key) && !diagInflightRef.current.has(key)) {
        diagInflightRef.current.add(key);
        getColumns(table)
          .then(cols => diagCacheRef.current.columns.set(key,
            new Set(cols.map(c => c.label.toLowerCase()))))
          .catch(() => {})
          .finally(() => diagInflightRef.current.delete(key));
      }
      if (!diagCacheRef.current.indexed.has(key) && !diagIdxInflightRef.current.has(key)) {
        diagIdxInflightRef.current.add(key);
        getIndexedColumns(table)
          .then(set => diagCacheRef.current.indexed.set(key, set))
          .catch(() => {})
          .finally(() => diagIdxInflightRef.current.delete(key));
      }
    }
    return {
      objects,
      columns: diagCacheRef.current.columns,
      indexed: diagCacheRef.current.indexed,
      hasDefaultDb: !supportsDbSelect || currentDb !== '',
      virtual,
      // Gates the dialect-sensitive checks (not-in-GROUP-BY only fires where
      // the server enforces it). diagnose() reads ctx.engine when no explicit
      // 4th argument is passed, so both editor call sites pick this up as-is.
      engine: session.engine,
    };
  }, [completions, getColumns, getIndexedColumns, supportsDbSelect, currentDb, session.engine]);

  const explainTriggerRef = useRef<(() => void) | null>(null);
  // The active editor wires this so the toolbar Run button runs exactly what
  // ⌘↵ runs — the selection, or the statement at the caret — instead of the
  // whole buffer (liveSql).
  const runTriggerRef = useRef<(() => void) | null>(null);
  const runBareTriggerRef = useRef<(() => void) | null>(null);

  async function cancelQuery() {
    if (!activeTab) return;
    dismissScriptAsk(activeTab.id);
    await invoke('cancel_query', {
      sessionId: session.sessionId,
      tabId: activeTab.id,
    }).catch(() => {});
  }

  const deliveredMigrationRef = useRef(0);
  useEffect(() => {
    if (!externalMigrationHandoff || externalMigrationHandoff.id === deliveredMigrationRef.current) return;
    deliveredMigrationRef.current = externalMigrationHandoff.id;
    window.dispatchEvent(new CustomEvent('dbgui:migration-handoff', {
      detail: externalMigrationHandoff.handoff,
    }));
  }, [externalMigrationHandoff]);

  /**
   * A plugin tab handing SQL to the editor: focus a SQL tab (create one if the
   * user closed them all) and push the text into THAT editor. The plugin tab
   * stays open in the bar — it is a tab, not a modal.
   */
  function handleHistorySelect(sql: string) {
    const id = focusSqlTab();
    patchTab(id, { sql });
    insertIntoEditor(sql, id);
  }

  /**
   * One gutter source for every run mode. Single and script execution both
   * write `stmtRuns`; `scriptResults` is only for grids/logs and can never
   * restore an older marker. Memoised per tab so unrelated renders do not
   * dispatch a fresh marker array into the editor.
   */
  const runMarkerCache = useRef<Map<number, { src: unknown; runs: StatementRun[] }>>(new Map());
  const statementRunsFor = (tab: QueryTab): StatementRun[] | undefined => {
    const hit = runMarkerCache.current.get(tab.id);
    if (hit && hit.src === tab.stmtRuns) return hit.runs;
    const runs = stmtRunsToRuns(tab.stmtRuns);
    if (!runs) { runMarkerCache.current.delete(tab.id); return undefined; }
    runMarkerCache.current.set(tab.id, { src: tab.stmtRuns, runs });
    return runs;
  };

  /** Live text of the SQL tab a plugin should read from (⭐ "save current"). */
  const currentEditorSql = (): string => {
    const t = tabsRef.current.find(x => x.id === lastSqlTabRef.current && !x.panel);
    return t ? liveSql(t) : '';
  };

  /**
   * The plugin panels. Each one lives in its own tab: `onClose` closes THAT tab
   * (nothing else), and the panel stays mounted while the tab exists, so its
   * state survives switching away — the same rule as Result tabs.
   */
  /**
   * Per-tab panel elements, cached on the inputs that actually feed the
   * panel's props (WP-14 14.4). Returning the CACHED element identity lets
   * React bail out of reconciling that whole subtree — every mounted panel
   * used to be re-reconciled (with fresh inline closures) on every QueryTabs
   * render. The handlers the panels capture are useCallback+ref-stable, so a
   * cached element's closures never go stale; the DATA inputs are the cache
   * key, so a currentDb / target / session change re-renders exactly the
   * panels that show it. `tabs` keys only the panels whose props derive from
   * it (saved / compare / find).
   */
  const panelElemCache = useRef<Map<number, { deps: unknown[]; el: React.ReactNode }>>(new Map());
  function panelFor(tab: QueryTab): React.ReactNode {
    const deps: unknown[] = [
      tab.panel, session, openSessions, currentDb, dbList,
      routineTarget, sequenceTarget, typeTarget, viewTarget, dictionaryTarget, designTarget,
      findScope, compareScope, migrationHandoff, datagenHandoff,
      (tab.panel === 'saved' || tab.panel === 'compare' || tab.panel === 'find') ? tabs : null,
    ];
    const hit = panelElemCache.current.get(tab.id);
    if (hit && hit.deps.length === deps.length && hit.deps.every((d, i) => d === deps[i])) {
      return hit.el;
    }
    const el = renderPanel(tab);
    panelElemCache.current.set(tab.id, { deps, el });
    // Closed tabs leave entries behind — prune occasionally.
    if (panelElemCache.current.size > tabs.length + 8) {
      const live = new Set(tabs.map(t => t.id));
      for (const id of [...panelElemCache.current.keys()]) {
        if (!live.has(id)) panelElemCache.current.delete(id);
      }
    }
    return el;
  }

  function renderPanel(tab: QueryTab) {
    const close = () => closeTabById(tab.id);
    const meta = tab.panel ? PANEL_META[tab.panel] : undefined;
    if (!meta) return <div className="mx-empty">Unknown panel “{tab.panel}”.</div>;
    const c: PanelCtx = {
      session, openSessions, currentDb, dbList, changeDb, refreshDbList, tabs, tabsRef, activeIdRef, liveSql,
      handleHistorySelect, currentEditorSql, focusSqlTab, insertIntoEditor,
      onExplain: (sql: string) => {
        const id = focusSqlTab();
        insertIntoEditor(sql, id);
        void runExplain(sql, false, undefined, id);
      },
      routineTarget, clearRoutineTarget, designTarget,
      sequenceTarget, clearSequenceTarget, typeTarget, clearTypeTarget,
      viewTarget, clearViewTarget, dictionaryTarget, clearDictionaryTarget,
      findScope, clearFindScope, compareScope, clearCompareScope, migrationHandoff, datagenHandoff,
    };
    return meta.render(c, close);
  }

  return (
    <div className="query-tabs-container">
      {/* Tab bar */}
      <div className="qtab-bar">
        {tabs.map(t => (
          <div
            key={t.id}
            className={`qtab ${t.id === activeId ? 'active' : ''} ${t.panel ? 'qtab-plugin' : ''}`
              + `${t.pinned ? ' qtab-pinned' : ''}${dragOverId === t.id ? ' qtab-dropzone' : ''}`}
            style={tabStyle({ color: t.color ?? null }, t.id === activeId)}
            // A pinned tab does not move, and nothing lands on it — pinning is
            // "keep this where it is" and reordering around it would undo that.
            draggable={!t.pinned}
            onDragStart={e => { dragTabRef.current = t.id; e.dataTransfer.effectAllowed = 'move'; }}
            onDragOver={e => {
              if (dragTabRef.current === null || t.pinned) return;
              e.preventDefault();
              setDragOverId(t.id);
            }}
            onDragLeave={() => setDragOverId(cur => (cur === t.id ? null : cur))}
            onDrop={e => {
              e.preventDefault();
              const from = dragTabRef.current;
              dragTabRef.current = null;
              setDragOverId(null);
              if (from !== null && from !== t.id) moveTab(from, t.id);
            }}
            onDragEnd={() => { dragTabRef.current = null; setDragOverId(null); }}
            onClick={() => setActiveId(t.id)}
            onDoubleClick={() => { setActiveId(t.id); setRenaming(t.id); }}
            onContextMenu={e => { e.preventDefault(); setTabMenu({ x: e.clientX, y: e.clientY, id: t.id }); }}
          >
            {renaming === t.id ? (
              <input
                className="qtab-rename"
                autoFocus
                defaultValue={t.label}
                onBlur={e => { patchTab(t.id, { label: e.target.value.trim() || t.label }); setRenaming(null); }}
                onKeyDown={e => {
                  if (e.key === 'Enter') { patchTab(t.id, { label: (e.target as HTMLInputElement).value.trim() || t.label }); setRenaming(null); }
                  if (e.key === 'Escape') setRenaming(null);
                }}
                onClick={e => e.stopPropagation()}
              />
            ) : (
              <span className="qtab-label" title={t.file?.path}>
                {t.panel && PANEL_META[t.panel] && (
                  <span className="icon-slot"><PanelIcon panel={t.panel} size={13} /></span>
                )}
                {/* A bound file is worth saying so: the tab is a document now,
                    not a scratch buffer, and ⌘S will write to a real path. */}
                {t.file && <span className="qtab-file" title={t.file.path}>📄</span>}
                {t.readOnly && <span className="qtab-ro" title="Read-only document">🔒</span>}
                {t.label}
                {/* Dirty means *differs from disk*, not *has text in it*. */}
                {t.dirty
                  && <span className="qtab-dirty" title="Unsaved changes">●</span>}
              </span>
            )}
            {(t.running || tabIsBusy(t)) && <span className="qtab-spinner">⟳</span>}
            <button
              className="qtab-close"
              title={t.panel === 'playground'
                ? 'Close this tab — spawned threads keep running'
                : 'Close tab'}
              onClick={e => closeTab(t.id, e)}
            >×</button>
          </div>
        ))}
        <button className="qtab-add" onClick={addTab} title="New tab">+</button>
        <div style={{ flex: 1 }} />
        {/*
          The plugin menu bar. Every panel, grouped (utils/pluginMenu.ts),
          icon + name per item — the row of bare glyphs this replaced needed
          a week of hover-to-learn. Engine gates hide an item the session
          cannot use (`menuItemVisible`); role gates grey it with the reason
          on hover (`panelBlocked`), never `disabled`, or the hover that
          carries the reason would not fire. An open panel's item is marked
          (● in front, ✓ behind), and the group title lights up while one of
          its panels is the tab in front.
        */}
        <div className="pmenu-bar" ref={menuBarRef}>
          {PLUGIN_MENU.map(g => {
            const items = g.items.filter(menuItemVisible);
            if (items.length === 0) return null;   // nothing this engine offers — no empty shell
            const isOpen = openMenu?.id === g.id;
            const hasActive = items.some(it => it.panel === activePanel);
            return (
              <div key={g.id} className={`pmenu${isOpen ? ' open' : ''}`}>
                <button
                  className={`pmenu-title${isOpen ? ' open' : ''}${hasActive ? ' active' : ''}`}
                  onClick={e => isOpen ? setOpenMenu(null) : openMenuAt(g.id, e.currentTarget)}
                  onMouseEnter={e => { if (openMenu && !isOpen) openMenuAt(g.id, e.currentTarget); }}
                >{g.label}<span className="pmenu-caret">▾</span></button>
                {isOpen && openMenu && (
                  <div className="pmenu-list" style={{ top: openMenu.top, left: openMenu.left, right: openMenu.right }}>
                    {items.map(it => {
                      const meta = PANEL_META[it.panel];
                      if (!meta) return null;
                      const blocked = panelBlocked(it.panel);
                      const tip = it.panel === 'dbaviews' && session.engine === 'redis'
                        ? 'DBA views (INFO / CLIENT LIST / SLOWLOG / MEMORY)' : it.tip;
                      const isOpenPanel = openPanels.has(it.panel);
                      return (
                        <button
                          key={it.panel}
                          className={`pmenu-item${isOpenPanel ? ' open' : ''}`
                            + `${activePanel === it.panel ? ' active' : ''}${blocked ? ' unavail' : ''}`}
                          data-tip={blocked ?? tip}
                          aria-disabled={blocked ? true : undefined}
                          onClick={() => { if (blocked) return; setOpenMenu(null); togglePanel(it.panel); }}
                        >
                          <span className="pmenu-item-icon"><PanelIcon panel={it.panel} size={14} /></span>
                          <span className="pmenu-item-label">{it.label}</span>
                          {isOpenPanel && (
                            <span className="pmenu-item-state">{activePanel === it.panel ? '●' : '✓'}</span>
                          )}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      </div>

      <div className="qtab-body">
        {/* Every tab stays mounted, inactive ones hidden — CodeMirror state,
            panel state, grids and scroll positions all survive switching. */}
        {tabs.length === 0 && (
          /* Zero tabs is a calm, connected state — the bar above still carries
             "+" and the plugin menus; this is just the empty workspace. */
          <div className="qtab-empty">
            No tabs open — <b>+</b> or {SC.newTab} starts one. The connection stays up.
          </div>
        )}
        {tabs.map(tab => tab.panel ? (
          <div
            key={tab.id}
            className="qtab-panel-wrap"
            style={{ display: tab.id === activeId ? 'flex' : 'none' }}
          >
            {restoredPanelIds.current.has(tab.id) && !refreshedPanels.has(tab.id) ? (
              <div className="mx-empty" role="status">
                <strong>{tab.label}</strong>
                <p>Restored without loading data or starting background activity.</p>
                <button type="button" className="primary" onClick={() => {
                  setRefreshedPanels(current => new Set(current).add(tab.id));
                }}>Refresh</button>
              </div>
            ) : (
              /* Once refreshed, a panel stays mounted for its whole life. The
                 visibility context stops polling whenever its tab is hidden. */
              <TabVisibleProvider value={tab.id === activeId}>
                <ErrorBoundary key={tab.id} inline panelTitle={tab.label}>
                  <Suspense fallback={null}>{panelFor(tab)}</Suspense>
                </ErrorBoundary>
              </TabVisibleProvider>
            )}
          </div>
        ) : (
          <div
            key={tab.id}
            className="qtab-editor-wrap"
            style={{ display: tab.id === activeId ? 'flex' : 'none' }}
            ref={tab.id === activeId ? splitWrapRef : undefined}
          >
            <EditorToolbar
              session={session}
              tab={tab}
              activeId={activeId}
              supportsDbSelect={supportsDbSelect}
              dbList={dbList}
              currentDb={currentDb}
              onChangeDb={changeDb}
              onRefreshDbList={() => { void refreshDbList(); }}
              editorWrap={editorWrap}
              outlineOpen={outlineOpen}
              historyOpen={historyOpen}
              onToggleOutline={toggleOutline}
              onToggleHistory={() => setHistoryOpen(v => !v)}
              onExplainNow={() => explainTriggerRef.current?.()}
              duckdbSpatial={duckdbSpatial}
              onCancel={cancelQuery}
              onRun={() => (runTriggerRef.current ?? (() => runQuery(liveSql(tab))))()}
              onOpenRunMenu={(x, y, tabId) => setRunMenu({ x, y, tabId })}
              txOpen={txOpen}
              txBusy={txBusy}
              manualCommit={manualCommit}
              serverAutocommit={serverAutocommit}
              txCtl={txCtl}
              onBeginTx={() => { void beginTx(); }}
              onEndTx={cmd => { void endTx(cmd); }}
            />

            {/* Environment tint: the editor frame carries the session's
                environment colors (prod red, test amber — the .env-* chips'
                palette) so the danger signal is on the thing you type into,
                not only on the workspace chrome. Dev/unknown stay untinted. */}
            <div className={`cm-host cm-host-row${
              session.environment === 'prod' ? ' editor-env-prod'
                : session.environment === 'test' ? ' editor-env-test' : ''
            }`} style={{ flex: `0 0 ${effEditorH}px` }}>
              <Suspense fallback={null}>
              <SqlEditor
                tabId={tab.id}
                active={tab.id === activeId && !!isActive}
                engine={session.engine}
                flavor={editorFlavor}
                duckdbSpatial={duckdbSpatial.status === 'on'}
                initialValue={tab.sql}
                initialHistory={getStoredHistory(undoHistRef.current, tab.bid)}
                onHistoryChange={h => rememberHistory(tab.bid, h)}
                initialEditorState={editorStatesRef.current.get(tab.bid)}
                onEditorStateChange={state => rememberEditorState(tab.bid, state)}
                schemaCompletions={completions}
                getColumns={getColumns}
                getFks={getFks}
                getServerVariables={getServerVariables}
                getSchemaTables={getSchemaTables}
                onRun={runQuery}
                onExplain={runExplain}
                onChange={sql => handleSqlChange(tab.id, sql)}
                onCursor={tab.id === activeId ? (pos => setCursorPos(tab.id, pos)) : undefined}
                insertTextRef={insertRefFor(tab.id)}
                explainNowRef={tab.id === activeId ? explainTriggerRef : undefined}
                runNowRef={tab.id === activeId ? runTriggerRef : undefined}
                runBareNowRef={tab.id === activeId ? runBareTriggerRef : undefined}
                onKillContext={tab.id === activeId && supportsProcesses ? handleKillContext : undefined}
                diagContext={session.engine === 'redis' ? undefined : buildDiagContext}
                onDiagnostics={tab.id === activeId ? setDiagCounts : undefined}
                statementRuns={statementRunsFor(tab)}
                showInvisibles={showInvisibles}
                readOnly={!!tab.readOnly || tab.running}
                restoreFocusOnEditable={!tab.readOnly}
                zoom={editorZoom}
                onZoom={bumpZoom}
                bookmarks={marksFor(tab.id).map(b => b.line)}
                getRoutineSignature={session.engine === 'redis' ? undefined : getRoutineSignature}
                onRenameReport={entries => entries.forEach(e => addLog(session.sessionId, {
                  level: e.level, action: 'RENAME', detail: e.line, line: e.line,
                }))}
                onOpenObject={name => window.dispatchEvent(new CustomEvent('dbgui:browse-table', {
                  detail: { table: name.replace(/[`"]/g, '') },
                }))}
                onOpenDatabase={name => { void changeDb(name); }}
                onPeekObject={name => {
                  const t = name.replace(/[`"]/g, '');
                  SchemaStore.getDdl(session.sessionId, t)
                    .then(sql => setPeekDdl({ title: t, sql }))
                    .catch(() => { /* object not resolvable — no peek */ });
                }}
                onAiAssist={openAiAssistant}
                aiUnavailableReason={aiUnavailableReason}
                onOptimizerTrace={sql => {
                  if (!sql.trim()) return;
                  invoke<string>('optimizer_trace', { sessionId: session.sessionId, sql, db: currentDb || null })
                    .then(t => { try { setTraceJson(JSON.stringify(JSON.parse(t), null, 2)); } catch { setTraceJson(t); } })
                    .catch(e => setTraceJson(`-- optimizer trace failed\n${errorDisplay(e)}`));
                }}
                killReplaceRef={tab.id === activeId ? killReplaceRef : undefined}
                placeholder={
                  session.engine === 'redis'
                    ? 'PING  /  GET key  /  HGETALL hash'
                    : `SELECT *  FROM  table  LIMIT 100;   — ${SC.run} to run, ${SC.format} to format`
                }
              />
              </Suspense>
              {historyOpen && (
                <Suspense fallback={null}>
                <BufferHistory
                  versions={historyRef.current.get(tab.id) ?? []}
                  current={tab.sql}
                  onRestore={text => {
                    // The buffer being replaced is itself worth a version —
                    // otherwise restoring loses whatever you were about to undo.
                    recordVersion(tab.id, tab.sql, 'manual');
                    patchTab(tab.id, { sql: text });
                    window.dispatchEvent(new CustomEvent('dbgui:replace-sql',
                      { detail: { sql: text, tabId: tab.id } }));
                    setHistoryOpen(false);
                  }}
                  onClose={() => setHistoryOpen(false)}
                />
                </Suspense>
              )}
              {outlineOpen && (
                <Suspense fallback={null}>
                <OutlineWithCaret
                  tabId={tab.id}
                  sql={tab.sql}
                  bookmarks={marksFor(tab.id).map(b => b.line)}
                  onGoto={(from, to) => window.dispatchEvent(
                    new CustomEvent('dbgui:goto-range', { detail: { from, to } }))}
                  onClose={toggleOutline}
                />
                </Suspense>
              )}
            </div>
            <div className="v-resizer" onMouseDown={dragEditor} title="Drag to resize editor" />

            <QueryErrorBanner
              tab={tab}
              tables={completions.map(relation => relation.label)}
              columns={columnCandidates}
              aiUnavailableReason={aiUnavailableReason}
              onDismiss={() => patchTab(tab.id, { error: null })}
              onFixWithAi={err => openAiAssistant('fix', currentEditorSql(), err)}
            />

            {(tab.result || tab.scriptResults || tab.explain || tab.browsers.length > 0 || sessionLogNonEmpty) && (
              <ResultPane
                tab={tab}
                session={session}
                sid={sid}
                charset={charset}
                dbUser={dbUser}
                txOpen={txOpen}
                logScope={logScope}
                onLogScope={setLogScope}
                gridApiRef={gridApiRef}
                aiUnavailableReason={aiUnavailableReason}
                patchTab={patchTab}
                setTabs={setTabs}
                onRunDerived={runDerivedQuery}
                onRunExplain={runExplain}
                onOpenAiAssistant={openAiAssistant}
                onBeginTx={beginTx}
                onEndTx={endTx}
              />
            )}

            {/* Bottom status bar: default row-limit control + cap indicator */}
            {session.engine !== 'redis' && (
              <QueryStatusBar
                tab={tab}
                isActiveTab={tab.id === activeId}
                defaultLimit={defaultLimit}
                onSetDefaultLimit={setDefaultLimit}
                encodings={encodings}
                onReopenWithEncoding={(id, enc) => { void reopenWithEncoding(id, enc); }}
                onChangeEol={(id, eol) => {
                  const target = tabsRef.current.find(t => t.id === id);
                  if (target?.file) patchTab(id, { file: { ...target.file, eol } });
                }}
                diagCounts={diagCounts}
              />
            )}
          </div>
        ))}
      </div>

      <TabModals
        session={session}
        preflight={preflight}
        onCancelPreflight={() => setPreflight(null)}
        onRunPreflight={({ sql, tabId, from, noResults }) => {
          setPreflight(null);
          // Straight to execution: the pre-flight *is* the confirmation,
          // and running it again would ask the same question twice.
          executeSql(sql, tabId, from, noResults);
        }}
        varPrompt={varPrompt}
        onRunVars={handleVarRun}
        onCancelVars={() => setVarPrompt(null)}
        peekDdl={peekDdl}
        onClosePeekDdl={() => setPeekDdl(null)}
        onInsertSql={sql => insertIntoEditor(sql, focusSqlTab())}
        traceJson={traceJson}
        onCloseTrace={() => setTraceJson(null)}
        aiModal={aiModal}
        getAiSchemaContext={getAiSchemaContext}
        onCloseAi={() => setAiModal(null)}
        recoverOpen={recoverOpen}
        recoverNow={recoverNow}
        snapshots={snapshots}
        onCloseRecover={() => setRecoverOpen(false)}
        onOpenRecovered={(snap: Snapshot) => {
          const t: QueryTab = {
            ...newTab(`${snap.label} @${describeAge(snap.at, Date.now())}`),
            sql: snap.text,
          };
          sqlRefs.current.set(t.id, snap.text);
          commitTabs(prev => tabModel.addTab(prev, t).tabs, t.id);
          setRecoverOpen(false);
        }}
        runMenu={runMenu}
        onCloseRunMenu={() => setRunMenu(null)}
        onRunBareScript={tabId => {
          const t = tabsRef.current.find(x => x.id === tabId);
          setRunMenu(null);
          // Route through the active editor's F9 command so a selection
          // runs the selection, exactly like the key; the whole buffer is
          // only the fallback when no editor owns the trigger.
          if (t) (runBareTriggerRef.current
            ?? (() => runQuery(liveSql(t), undefined, { noResults: true })))();
        }}
        tabMenu={tabMenu}
        tabMenuTab={tabMenu ? tabs.find(t => t.id === tabMenu.id) : undefined}
        showInvisibles={showInvisibles}
        editorZoom={editorZoom}
        onCloseTabMenu={() => setTabMenu(null)}
        onStartRename={id => setRenaming(id)}
        onToggleReadOnly={id => {
          const cur = tabsRef.current.find(t => t.id === id)?.readOnly;
          patchTab(id, { readOnly: !cur });
        }}
        onToggleInvisibles={() => setShowInvisibles(!showInvisibles)}
        onResetZoom={() => setEditorZoom(100)}
        onTogglePin={id => {
          const cur = tabsRef.current.find(t => t.id === id)?.pinned;
          patchTab(id, { pinned: !cur });
          // Re-sort so a newly pinned tab moves to the front immediately.
          setTabs(prev => [...prev.filter(t => t.pinned || (t.id === id && !cur)),
                           ...prev.filter(t => !(t.pinned || (t.id === id && !cur)))]);
        }}
        onOpenRecover={openRecover}
        onDuplicateTab={id => {
          const src = tabsRef.current.find(t => t.id === id);
          if (!src) return;
          const copy: QueryTab = {
            ...newTab(`${src.label} copy`),
            sql: sqlRefs.current.get(src.id) ?? src.sql ?? '',
            color: src.color,
            // Deliberately not the file binding: two tabs saving to one
            // path would race, and the copy is a scratch fork.
          };
          sqlRefs.current.set(copy.id, copy.sql);
          commitTabs(prev => tabModel.addTab(prev, copy).tabs, copy.id);
        }}
        onCloseOtherTabs={id => closeMany(t => t.id !== id)}
        onCloseTabsToRight={id => {
          const idx = tabsRef.current.findIndex(t => t.id === id);
          closeMany((_, i) => i <= idx);
        }}
        onSetTabColor={(id, color) => patchTab(id, { color })}
        writeAsk={writeAsk}
        onCancelWriteAsk={() => setWriteAsk(null)}
        onApproveWriteAsk={({ sql, tabId, from, noResults }, vars) => {
          setWriteAsk(null);
          // Past the guard: variables still get their prompt.
          if (vars.length > 0) setVarPrompt({ vars, sql, tabId, from, noResults });
          else executeSql(sql, tabId, from, noResults);
        }}
        scriptAsk={scriptAsk}
        closeAsk={closeAsk}
        closeAskActivities={closeAskActivities}
        onCancelCloseAsk={() => setCloseAsk(null)}
        onCloseKeepRunning={() => {
          if (!closeAsk) return;
          const { tab } = closeAsk;
          const left = closeAskActivities;
          addLog(session.sessionId, { level: 'info', action: 'TAB',
            detail: left.length === 0
              ? `closed “${tab.label}”`
              : `closed “${tab.label}” — ${left.length} activity(ies) left running: `
                + left.map(a => a.label).join(', ') });
          setCloseAsk(null);
          forceCloseTab(tab.id);
        }}
        onKillAndClose={async () => {
          if (!closeAsk) return;
          const { tab } = closeAsk;
          const doomed = closeAskActivities;
          setCloseAsk(null);
          for (const a of doomed) {
            try { await a.kill?.(); } catch { /* best-effort: closing anyway */ }
          }
          // Stopped for real → drop every activity this tab registered
          // (a panel's own id too, not just a SQL tab's 'query').
          clearTabActivities(activityKeyOf(tab));
          addLog(session.sessionId, { level: doomed.length ? 'warn' : 'info', action: 'TAB',
            detail: doomed.length === 0
              ? `closed “${tab.label}” — its work had already finished`
              : `closed “${tab.label}” and stopped: ${doomed.map(a => a.label
                + (a.threads?.length ? ` (threads ${a.threads.map(t => `#${t}`).join(',')})` : '')).join(', ')}` });
          forceCloseTab(tab.id);
        }}
        killCtx={killCtx}
        supportsProcesses={supportsProcesses}
        activePanel={activePanel}
        onInsertKillIds={text => { killReplaceRef.current?.(text); closeKillPicker(); }}
        onCloseKillPicker={closeKillPicker}
      />
    </div>
  );
});