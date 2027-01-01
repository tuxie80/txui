/**
 * Per-tab SQL editor toolbar: default-DB selector, session badge, editor
 * actions (wrap/format/explain/outline/history/DuckDB spatial), Run/Cancel
 * split control with ClickHouse live progress, and manual TX controls.
 */
import { memo } from 'react';
import type { Session } from '../../types';
import { MenuSelect } from '../MenuSelect';
import { EngineLogo } from '../engineLogos';
import { useChProgress } from '../../store/chProgressStore';
import { formatChProgress } from '../../utils/chProgress';
import { enableDuckdbSpatial, type useDuckdbSpatial } from '../../store/duckdbSpatial';
import type { txControls } from '../../utils/txUi';
import { shortcuts } from '../../utils/platform';
import type { QueryTab } from './types';

const SC = shortcuts();

/** Live ClickHouse read progress next to Cancel — subscribes to the
 *  ch-progress store so the backend's 200 ms samples re-render this span,
 *  never the workspace (same pattern as CursorBadge). */
const ChProgressBadge = memo(function ChProgressBadge({
  sessionId,
  tabId,
}: {
  sessionId: string;
  tabId: number;
}) {
  const p = useChProgress(sessionId, tabId);
  if (!p) return null;
  return (
    <span
      className="ch-progress"
      style={{ marginRight: 8, fontVariantNumeric: 'tabular-nums', opacity: 0.85, fontSize: '0.85em' }}
      title="ClickHouse live query progress — rows and bytes read (percent when the total is known)"
    >
      {formatChProgress(p)}
    </span>
  );
});

export interface EditorToolbarProps {
  session: Session;
  tab: QueryTab;
  activeId: number | null;
  supportsDbSelect: boolean;
  dbList: string[];
  currentDb: string;
  onChangeDb: (db: string) => void;
  onRefreshDbList: () => void;
  editorWrap: boolean;
  outlineOpen: boolean;
  historyOpen: boolean;
  onToggleOutline: () => void;
  onToggleHistory: () => void;
  onExplainNow: () => void;
  duckdbSpatial: ReturnType<typeof useDuckdbSpatial>;
  onCancel: () => void;
  onRun: () => void;
  onOpenRunMenu: (x: number, y: number, tabId: number) => void;
  txOpen: boolean;
  txBusy: boolean;
  manualCommit: boolean;
  serverAutocommit: boolean | null;
  txCtl: ReturnType<typeof txControls>;
  onBeginTx: () => void;
  onEndTx: (cmd: 'commit_transaction' | 'rollback_transaction') => void;
}

export const EditorToolbar = memo(function EditorToolbar({
  session,
  tab,
  activeId,
  supportsDbSelect,
  dbList,
  currentDb,
  onChangeDb,
  onRefreshDbList,
  editorWrap,
  outlineOpen,
  historyOpen,
  onToggleOutline,
  onToggleHistory,
  onExplainNow,
  duckdbSpatial,
  onCancel,
  onRun,
  onOpenRunMenu,
  txOpen,
  txBusy,
  manualCommit,
  serverAutocommit,
  txCtl,
  onBeginTx,
  onEndTx,
}: EditorToolbarProps) {
  return (
    <div className="editor-toolbar">
      {supportsDbSelect && (
        /* In-DOM dropdown (MenuSelect), not a native select: the
           native popup is an OS-toolkit menu — GTK-fonted and
           unthemeable on Linux, subtly different on every desktop.
           This one is the same pixels everywhere. */
        <MenuSelect
          className="db-roulette"
          title="Default database for editor queries (unqualified names resolve here)"
          value={currentDb}
          options={[{ value: '', label: '— no default DB —' },
            ...dbList.map(d => ({ value: d, label: d }))]}
          onChange={onChangeDb}
          onOpen={onRefreshDbList}
        />
      )}
      {/* Identity, then actions as icons. The old row spelled out
          "⌘↵ run statement/selection · ⌘⇧↵ run all (script) · ⌘⇧F
          format" on every tab forever — a keyboard reference that
          stopped being news after the first day and pushed the actual
          controls off the edge. The shortcuts now live in the tooltips,
          where they are still one hover away. */}
      <span className="session-badge" title={`${session.connectionName} · ${session.engine}`}>
        <EngineLogo engine={session.engine} size={13} title={false} />
        {session.connectionName}
      </span>
      <button
        className={`toolbar-btn icon-only${editorWrap ? ' toolbar-btn-on' : ''}`}
        title={`Word wrap — ${editorWrap ? 'on' : 'off'} (${SC.wrap})`}
        aria-pressed={editorWrap}
        onClick={() => window.dispatchEvent(new CustomEvent('dbgui:toggle-wrap'))}
      >⏎</button>
      {session.engine !== 'redis' && (
        <button
          className="toolbar-btn icon-only"
          title={`Format SQL (${SC.format})`}
          onClick={() => window.dispatchEvent(new CustomEvent('dbgui:format-sql', { detail: { tabId: activeId } }))}
          disabled={!tab.sql.trim()}
        >{/* Was ⌘ — a glyph that names a key most of the world does
             not have, on a button that formats SQL. The pilcrow reads
             as "tidy the text" everywhere. */}¶</button>
      )}
      {session.engine !== 'redis' && (
        <button
          className="toolbar-btn icon-only"
          title={`Explain statement at cursor (${SC.explain})`}
          onClick={onExplainNow}
          disabled={!tab.sql.trim() || tab.running}
        >🔬</button>
      )}
      {session.engine !== 'redis' && (
        <button
          className={`toolbar-btn icon-only${outlineOpen ? ' active' : ''}`}
          title="Outline — the statements in this script"
          onClick={onToggleOutline}
        >☰</button>
      )}
      <button
        className={`toolbar-btn icon-only${historyOpen ? ' active' : ''}`}
        title="Local history — earlier versions of this buffer"
        onClick={onToggleHistory}
      >🕰</button>
      {/* DuckDB spatial — on-demand INSTALL/LOAD of the extension
          (owner decision: never bundled). GEOMETRY itself is core and
          reads offline; this unlocks ST_*, ST_Read and GeoParquet
          COPY. A failed one-time download greys the button with the
          reason on hover — shown, greyed and explained, never hidden
          and never `disabled` (a disabled element fires no hover). */}
      {session.engine === 'duckdb' && (
        duckdbSpatial.status === 'failed' ? (
          <span className="unavail" style={{ display: 'contents' }}
            data-tip={duckdbSpatial.network
              ? `Spatial functions unavailable — enabling them downloads the extension once from DuckDB's extension repository, and that failed: ${duckdbSpatial.reason}. Reconnect (with network) to retry; everything else, including reading GEOMETRY columns, works without it.`
              : `Spatial extension failed to load: ${duckdbSpatial.reason}. Reconnect to retry.`}>
            <button className="toolbar-btn icon-only" tabIndex={-1}>🌐</button>
          </span>
        ) : (
          <button
            className={`toolbar-btn icon-only${duckdbSpatial.status === 'on' ? ' toolbar-btn-on' : ''}`}
            title={duckdbSpatial.status === 'on'
              ? 'Spatial extension loaded on this session — ST_* functions, ST_Read (shapefiles/GeoJSON) and GeoParquet writing via COPY (SELECT …) TO (FORMAT PARQUET) are available'
              : duckdbSpatial.status === 'enabling'
                ? 'Enabling the spatial extension… (INSTALL downloads once from DuckDB\'s extension repository)'
                : 'Enable spatial functions — ST_*, ST_Read, GeoParquet. One-time download from DuckDB\'s extension repository; afterwards LOAD works offline'}
            aria-pressed={duckdbSpatial.status === 'on'}
            onClick={() => enableDuckdbSpatial(session.sessionId, session.connectionName)}
          >{duckdbSpatial.status === 'enabling' ? '…' : '🌐'}</button>
        )
      )}
      {tab.running ? (
        <>
          {/* ClickHouse-only live read progress. Nothing renders for
              other engines or for CH queries that finish before the
              first sample — the button alone shows the running state. */}
          <ChProgressBadge sessionId={session.sessionId} tabId={tab.id} />
          <button className="cancel-btn" onClick={onCancel}>
            ■ Cancel
          </button>
        </>
      ) : (
        <span className="run-split">
          <button
            className={`run-btn run-btn-go${txOpen ? ' run-btn-tx' : ''}`}
            onClick={onRun}
            disabled={!tab.sql.trim()}
            title={txOpen ? `Run (${SC.run}) — inside the open manual transaction` : `Run (${SC.run})`}
          >
            <span className="run-play">▶</span> Run{txOpen ? ' · tx' : ''}
          </button>
          <button
            className="run-btn run-btn-caret"
            title="More ways to run"
            aria-haspopup="menu"
            disabled={!tab.sql.trim()}
            onClick={e => {
              const r = e.currentTarget.getBoundingClientRect();
              onOpenRunMenu(r.left, r.bottom + 4, tab.id);
            }}
          >▾</button>
        </span>
      )}
      {/* Commit and Rollback are always ON SCREEN, enabled only when a
          connection is actually pinned — a button that appears the
          moment it becomes usable is a button nobody finds, and one
          that is clickable while nothing is held would settle whichever
          pooled connection it reached. `@@autocommit` rides alongside
          so the server's own view is never a guess. */}
      {session.engine !== 'redis' && (
        <span className={`tx-controls${txOpen ? ' tx-controls-open' : ''}`}>
          <button
            className={`toolbar-btn ${txOpen ? 'tx-open-btn' : 'tx-auto'}`}
            disabled={!txCtl.canBegin && !txOpen}
            title={txOpen
              ? (manualCommit
                ? 'This connection runs with autocommit OFF — a transaction is held open for the whole session. Nothing is durable until you Commit.'
                : 'Manual transaction open — statements run on one held connection until COMMIT/ROLLBACK')
              : 'Autocommit — each statement commits immediately. Click to open a manual transaction'}
            onClick={txCtl.canBegin ? onBeginTx : undefined}
          >{txBusy ? '…' : txOpen ? '● TX' : '⚡ AUTO'}</button>
          <button className="toolbar-btn tx-commit"
            title={txOpen ? 'COMMIT' : 'Nothing to commit — this connection autocommits every statement'}
            disabled={!txCtl.canSettle}
            onClick={() => onEndTx('commit_transaction')}>Commit</button>
          <button className="toolbar-btn tx-rollback"
            title={txOpen ? 'ROLLBACK' : 'Nothing to roll back — this connection autocommits every statement'}
            disabled={!txCtl.canSettle}
            onClick={() => onEndTx('rollback_transaction')}>Rollback</button>
          {serverAutocommit !== null && (
            // Compared against the CONNECTION's setting, not against
            // whether a transaction is open: `@@autocommit` reports the
            // connection's mode and stays 1 inside a plain BEGIN, so
            // comparing it to the held state would flag every ordinary
            // manual transaction as a fault.
            <span
              className={`tx-server${txCtl.mismatch ? ' tx-server-warn' : ''}`}
              title={txCtl.mismatch
                ? `This connection is set to autocommit ${manualCommit ? 'OFF' : 'ON'}, but the server reports ${serverAutocommit ? 'ON' : 'OFF'}. A SET autocommit run in the editor only reaches the one pooled connection it ran on — change it on the connection instead.`
                : `The server reports autocommit ${serverAutocommit ? 'ON' : 'OFF'} — matching this connection's setting`}
            >{txCtl.mismatch ? '⚠ ' : ''}@@autocommit={serverAutocommit ? 1 : 0}</span>
          )}
        </span>
      )}
    </div>
  );
});
