/**
 * Result area, query error banner, bottom status bar, and caret-subscribed
 * leaf widgets (OutlineWithCaret, CursorBadge, LogCount, ResultTabBar) for
 * QueryTabs.
 */
import { lazy, memo, Suspense } from 'react';
import type { Session } from '../../types';
import { ResultSetTabs } from '../ResultSetTabs';
import { LogView } from '../LogView';
import type { FastGridApi } from '../FastGrid';
import type { AiMode } from '../AiAssistModal';
import { useSessionLogCount } from '../../store/logStore';
import { useCursorPos } from '../../store/cursorStore';
import { fmtDuration } from '../../utils/fmtDuration';
import { resultKind, resultSummary, resultWallMs, resultOverheadMs } from '../../utils/resultKind';
import { scriptResultTabs } from '../../utils/scriptRun';
import { mappableResult } from '../../utils/geoDetect';
import { errorGuidance } from '../../utils/errorActions';
import { confirmDialog } from '../../utils/appDialog';
import { shortcuts } from '../../utils/platform';
import type { Eol } from '../../utils/sqlFile';
import type { DiagCounts, QueryTab } from './types';

const SqlOutline = lazy(() => import('../SqlOutline').then(m => ({ default: m.SqlOutline })));
const ExplainView = lazy(() => import('../ExplainView').then(m => ({ default: m.ExplainView })));
const GraphicsView = lazy(() => import('../GraphicsView').then(m => ({ default: m.GraphicsView })));
const DataBrowser = lazy(() => import('../DataBrowser').then(m => ({ default: m.DataBrowser })));

const SC = shortcuts();
const LIMIT_CHOICES = [100, 1000, 10000, 0]; // 0 = no limit

/**
 * Turn the editor's line/column into a document offset.
 *
 * The editor reports a caret position for the status bar, and the outline needs
 * an offset to say which statement it sits in. Counting is cheaper than asking
 * the editor for a second representation of the same thing.
 */
function caretOffset(
  doc: string, cur: { line: number; col: number } | null,
): number | undefined {
  if (!cur) return undefined;
  let offset = 0;
  let line = 1;
  while (line < cur.line && offset < doc.length) {
    const nl = doc.indexOf('\n', offset);
    if (nl === -1) break;
    offset = nl + 1;
    line++;
  }
  return Math.min(doc.length, offset + Math.max(0, cur.col - 1));
}

/** Live count badge for the 📓 Log result tab — its own component so the log
 *  subscription re-renders this span, never the whole QueryTabs tree. */
const LogCount = memo(function LogCount({ sid }: { sid: string }) {
  const n = useSessionLogCount(sid);
  return n ? <> ({n})</> : null;
});

/** Live Ln/Col badge for the status bar — subscribes to the cursor store so a
 *  caret move re-renders this span, never the whole QueryTabs tree (the
 *  LogCount pattern; the position used to be a useState on the root). */
const CursorBadge = memo(function CursorBadge({ tabId }: { tabId: number }) {
  const cursor = useCursorPos(tabId);
  if (!cursor) return null;
  return (
    <span
      className="qsb-cursor qsb-click"
      title={`Go to line   ${SC.gotoLine}`}
      onClick={() => window.dispatchEvent(new CustomEvent('dbgui:goto-line-dialog'))}
    >
      Ln {cursor.line}, Col {cursor.col}
      {cursor.selLen > 0 && ` · ${cursor.selLen} sel`}
      {cursor.carets > 1 && ` · ${cursor.carets} carets`}
    </span>
  );
});

/** The outline's caret tracking subscribes to the cursor store itself, so
 *  caret moves re-render this leaf while the outline is open. */
export const OutlineWithCaret = memo(function OutlineWithCaret({
  tabId,
  sql,
  bookmarks,
  onGoto,
  onClose,
}: {
  tabId: number;
  sql: string;
  bookmarks: number[];
  onGoto: (from: number, to: number) => void;
  onClose: () => void;
}) {
  const cursor = useCursorPos(tabId);
  return <SqlOutline sql={sql} caret={caretOffset(sql, cursor)} bookmarks={bookmarks} onGoto={onGoto} onClose={onClose} />;
});

/**
 * The result-area tab strip: Grid, per-statement script results, the
 * execution plan, Graphics, browser results and the Log. All state changes go
 * through the host's patchTab/setTabs.
 */
function ResultTabBar({ tab, sid, patchTab, setTabs }: {
  tab: QueryTab;
  sid: string;
  patchTab: (id: number, patch: Partial<QueryTab>) => void;
  setTabs: React.Dispatch<React.SetStateAction<QueryTab[]>>;
}) {
  return (
    <div className="rtab-bar">
      <button
        className={`rtab ${tab.view === 'grid' && tab.scriptResultView == null ? 'active' : ''}`}
        disabled={!tab.result}
        onClick={() => patchTab(tab.id, { view: 'grid', scriptResultView: null })}
      >Grid</button>
      {/* One Result tab per row-producing statement of a script run
          (utils/scriptRun.scriptResultTabs); row-less statements
          (writes, DDL, ANALYZE) keep their feedback line in the Log
          and never become tabs. */}
      {scriptResultTabs(tab.scriptResults ?? []).map((lineIdx, k) => {
        const line = tab.scriptResults?.[lineIdx];
        if (!line?.result) return null;
        return (
          <span key={lineIdx}
            className={`rtab rtab-result ${tab.view === 'grid' && tab.scriptResultView === lineIdx ? 'active' : ''}`}
            title={line.text.replace(/\s+/g, ' ').slice(0, 200)}
            onClick={() => patchTab(tab.id, { view: 'grid', scriptResultView: lineIdx })}>
            ▦ Result {k + 1}
            <span className="rtab-close" title="Close result"
              onClick={e => {
                e.stopPropagation();
                setTabs(prev => prev.map(t => {
                  if (t.id !== tab.id || !t.scriptResults) return t;
                  return {
                    ...t,
                    scriptResults: t.scriptResults.map((l, i) =>
                      i === lineIdx ? { ...l, result: undefined } : l),
                    scriptResultView: t.scriptResultView === lineIdx ? null : t.scriptResultView,
                  };
                }));
              }}>×</span>
          </span>
        );
      })}
      {tab.explain && (
        <span
          className={`rtab rtab-result ${tab.view === 'plan' ? 'active' : ''}`}
          onClick={() => patchTab(tab.id, { view: 'plan' })}
        >Execution Plan
          <span className="rtab-close" title="Close plan"
            onClick={e => {
              e.stopPropagation();
              setTabs(prev => prev.map(t => {
                if (t.id !== tab.id) return t;
                // Closing the plan you're looking at drops you back
                // on the grid when there is one, else the Log.
                const view = t.view === 'plan'
                  ? (t.result || t.scriptResultView != null ? 'grid' : 'log')
                  : t.view;
                return { ...t, explain: null, view };
              }));
            }}>×</span>
        </span>
      )}
      {/* Graphics belongs to the active result. A table browser keeps its own
          rows in DataBrowser; never substitute the last SQL result for them. */}
      {(tab.view === 'browser' ? tab.browsers.length > 0 : !!tab.result && tab.result.rows.length > 0) && (
        <button
          className={`rtab ${tab.view === 'map' || (tab.view === 'browser' && tab.browserGraphics) ? 'active' : ''}`}
          data-tip="Visualise this result — a map (coordinates) or a chart"
          onClick={() => patchTab(tab.id, tab.view === 'browser' ? { browserGraphics: true } : { view: 'map' })}
        >📈 Graphics</button>
      )}
      {tab.browsers.map((bt, bi) => (
        <span key={bt} className={`rtab rtab-result ${tab.view === 'browser' && tab.activeBrowser === bi ? 'active' : ''}`}
          title={bt}
          onClick={() => patchTab(tab.id, { view: 'browser', activeBrowser: bi, browserGraphics: false })}>
          ▦ Result {bi + 1}
          <span className="rtab-close" title="Close result"
            onClick={e => {
              e.stopPropagation();
              setTabs(prev => prev.map(t => {
                if (t.id !== tab.id) return t;
                const browsers = t.browsers.filter((_, i) => i !== bi);
                const activeBrowser = Math.max(0, Math.min(t.activeBrowser, browsers.length - 1));
                return { ...t, browsers, activeBrowser, view: browsers.length ? t.view : 'grid' };
              }));
            }}>×</span>
        </span>
      ))}
      <button
        className={`rtab ${tab.view === 'log' ? 'active' : ''}`}
        title="Session execution log (bound to this query tab session)"
        onClick={() => patchTab(tab.id, { view: 'log' })}
      >📓 Log<LogCount sid={sid} /></button>
    </div>
  );
}

export interface QueryErrorBannerProps {
  tab: QueryTab;
  tables: string[];
  columns: string[];
  aiUnavailableReason?: string;
  onDismiss: () => void;
  onFixWithAi: (error: string) => void;
}

export function QueryErrorBanner({
  tab,
  tables,
  columns,
  aiUnavailableReason,
  onDismiss,
  onFixWithAi,
}: QueryErrorBannerProps) {
  if (!tab.error) return null;
  const location = tab.errorLocation;
  const guide = errorGuidance(tab.error, {
    sql: location?.sql ?? tab.sql,
    tables,
    columns,
  });
  const errorGoto = guide?.goto && location
    ? { from: location.from + guide.goto.from, to: location.from + guide.goto.to }
    : guide?.goto;
  return (
    <div className="query-error">
      <div className="query-error-summary">
        <span className="query-error-msg">{tab.error}</span>
        <button className="icon-btn query-error-close" aria-label="Close error" title="Dismiss error"
          onClick={onDismiss}>×</button>
      </div>
      {guide && (
        <div className="query-error-guidance">
          <strong>{guide.title}</strong>
          <span>{guide.detail}</span>
        </div>
      )}
      <div className="query-error-actions">
        {errorGoto && (
          <button className="toolbar-btn"
            onClick={() => window.dispatchEvent(new CustomEvent('dbgui:goto-range', { detail: errorGoto }))}>
            Go to error
          </button>
        )}
        {guide?.insertSql && (
          <button className="toolbar-btn"
            onClick={() => window.dispatchEvent(new CustomEvent('dbgui:insert-sql', {
              detail: { sql: guide.insertSql, tabId: tab.id },
            }))}>
            Insert {guide.insertSql}
          </button>
        )}
        {guide?.schemaObject && (
          <button className="toolbar-btn"
            onClick={() => window.dispatchEvent(new CustomEvent('dbgui:reveal-object', {
              detail: { name: guide.schemaObject },
            }))}>
            Open object
          </button>
        )}
        <button className="toolbar-btn" onClick={() => {
          const text = `${tab.error}${guide ? `\n${guide.title}\n${guide.detail}` : ''}\n\n${tab.sql}`;
          void navigator.clipboard.writeText(text);
        }}>Copy diagnostics</button>
        <button
          className={`toolbar-btn query-error-fix${aiUnavailableReason ? ' unavail' : ''}`}
          data-tip={aiUnavailableReason ?? 'Ask the AI assistant to fix this query'}
          aria-disabled={aiUnavailableReason ? true : undefined}
          onClick={() => {
            if (aiUnavailableReason) return;
            onFixWithAi(tab.error ?? '');
          }}>
          ✦ Fix with AI
        </button>
      </div>
    </div>
  );
}

export interface ResultPaneProps {
  tab: QueryTab;
  session: Session;
  sid: string;
  charset: string;
  dbUser: string;
  txOpen: boolean;
  logScope: 'session' | 'run';
  onLogScope: (scope: 'session' | 'run') => void;
  gridApiRef: React.MutableRefObject<FastGridApi | null>;
  aiUnavailableReason?: string;
  patchTab: (id: number, patch: Partial<QueryTab>) => void;
  setTabs: React.Dispatch<React.SetStateAction<QueryTab[]>>;
  onRunDerived: (sql: string, label: string) => void;
  onRunExplain: (sql: string, analyze?: boolean, mode?: string) => void;
  onOpenAiAssistant: (mode: AiMode, sql?: string, error?: string) => void;
  onBeginTx: () => Promise<unknown>;
  onEndTx: (cmd: 'commit_transaction' | 'rollback_transaction') => Promise<unknown>;
}

export function ResultPane({
  tab,
  session,
  sid,
  charset,
  dbUser,
  txOpen,
  logScope,
  onLogScope,
  gridApiRef,
  aiUnavailableReason,
  patchTab,
  setTabs,
  onRunDerived,
  onRunExplain,
  onOpenAiAssistant,
  onBeginTx,
  onEndTx,
}: ResultPaneProps) {
  return (
    <div className="result-area">
      {/* ADS-style result tabs — Grid + Log always, others when present */}
      <ResultTabBar tab={tab} sid={sid} patchTab={patchTab} setTabs={setTabs} />

      {/* Views stay mounted while their tab exists — switching only
          toggles visibility, so nothing reloads or loses state */}
      {tab.scriptResults && tab.scriptResultView != null && tab.scriptResults[tab.scriptResultView]?.result ? (
        /* One script result, full area — picked by the Result N tabs. */
        (() => {
          const line = tab.scriptResults![tab.scriptResultView!];
          const result = line.result!;
          return (
            <div className="result-keepalive" style={{ display: tab.view === 'grid' ? undefined : 'none' }}>
              <div className="result-meta">
                <span title={line.text}>{`statement ${tab.scriptResultView! + 1}`}</span>
                {' · '}
                {line.rows !== undefined && line.rows !== null ? `${line.rows} row(s)` : ''}
                {line.ms !== undefined && ` · ${fmtDuration(line.ms)}`}
                {result.rows.length < (line.rows ?? result.rows.length)
                  && ` · first ${result.rows.length.toLocaleString()} shown`}
              </div>
              <ResultSetTabs result={result} engine={session.engine} apiOutRef={gridApiRef}
                sessionId={session.sessionId} sourceSql={line.text}
                onRunDerived={onRunDerived} />
            </div>
          );
        })()
      ) : tab.result && (
        <div className="result-keepalive" style={{ display: tab.view === 'grid' ? undefined : 'none' }}>
          <div className="result-meta">
            {tab.result.rows_affected != null
              ? `${tab.result.rows_affected} row(s) affected`
              : `${tab.result.rows.length} row(s)`}
            {' · '}
            <span title={`wall: ${resultWallMs(tab.result, tab.stmtRuns, tab.resultStmtIdx)} ms · execution: ${Math.round(tab.result.execution_ms)} ms · fetching: ${Math.round(tab.result.fetch_ms ?? 0)} ms · UI overhead: ${resultOverheadMs(tab.result, resultWallMs(tab.result, tab.stmtRuns, tab.resultStmtIdx))} ms`}>
              {resultWallMs(tab.result, tab.stmtRuns, tab.resultStmtIdx)}ms
            </span>
            {tab.prodCap !== null && (
              <span className="result-prodcap"
                title="Prod row cap applied (Settings → Safety) — the status-bar Default LIMIT choice overrides it">
                ⚠ prod cap {tab.prodCap.toLocaleString()}
              </span>
            )}
            {tab.result.truncated && (
              <span className="result-prodcap"
                title="The backend row cap cut this result — the server had more rows than shown. Narrow the query or add a LIMIT.">
                ⚠ truncated at {tab.result.rows.length.toLocaleString()} rows
              </span>
            )}
            {charset && <span className="result-charset" title={`Server charset: ${charset} · cells decoded to Unicode (UTF-8) for display`}>🌐 {charset}</span>}
          </div>
          {/* A write/SET/DDL has no result set — say so out loud instead
              of rendering an empty area (the "ran but nothing showed" bug). */}
          {resultKind(tab.result, tab.resultSql ?? '') === 'rows'
            ? <ResultSetTabs result={tab.result} engine={session.engine} apiOutRef={gridApiRef}
                sessionId={session.sessionId} sourceSql={tab.resultSql ?? undefined}
                onRunDerived={onRunDerived} />
            : (
              <div className="result-ok">
                <span className="result-ok-icon">✓</span>
                <span>{resultSummary(tab.result, tab.resultSql ?? '')}</span>
              </div>
            )}
        </div>
      )}

      {/* Mounted only while selected: the canvas and its resize
          observer cost nothing when the tab is not open, and the
          picker state is cheap to rebuild. */}
      {tab.view === 'map' && tab.result && (
        <Suspense fallback={null}>
        <GraphicsView
          columns={tab.result.columns}
          rows={tab.result.rows}
          initialMode={mappableResult(
            tab.result.columns.map(c => ({ name: c.name, typeName: c.type_name })),
            tab.result.rows,
          ) ? 'map' : 'chart'}
          onSelectRow={row => gridApiRef.current?.selectRow(row)}
          initialBbox={tab.result.geo_bbox ?? null}
          engine={session.engine}
          sourceSql={tab.resultSql}
          onRunDerived={onRunDerived}
        />
        </Suspense>
      )}

      {tab.view === 'plan' && tab.explain && (
        <Suspense fallback={null}>
        <ExplainView
          data={tab.explain}
          sessionId={session.sessionId}
          // The plan history lives ON THE TAB (per-tab, in-memory):
          // it survives the plan view unmounting, and comparing
          // against another session's runs was never meaningful.
          runs={tab.planRuns}
          onRecordRuns={runs => patchTab(tab.id, { planRuns: runs })}
          onAiExplain={evidence => onOpenAiAssistant('plan', evidence)}
          aiUnavailableReason={aiUnavailableReason}
          onAnalyze={async () => {
            if (await confirmDialog('EXPLAIN ANALYZE executes the statement. Continue?')) {
              onRunExplain(tab.explain!.sql, true);
            }
          }}
          onMode={m => onRunExplain(tab.explain!.sql, false, m)}
        />
        </Suspense>
      )}

      {tab.browsers.map((bt, bi) => (
        <div
          key={`${session.sessionId}:${bt}`}
          className="result-keepalive"
          style={{ display: tab.view === 'browser' && tab.activeBrowser === bi ? undefined : 'none' }}
        >
          <Suspense fallback={null}>
          <DataBrowser
            sessionId={session.sessionId}
            table={bt}
            resultLabel={`Result ${bi + 1}`}
            engine={session.engine}
            connectionName={session.connectionName}
            connectionId={session.connectionId}
            dbUser={dbUser}
            txOpen={txOpen}
            onBeginTx={async () => { await onBeginTx(); }}
            onEndTx={async cmd => { await onEndTx(cmd); }}
            showGraphics={tab.browserGraphics}
            onToggleGraphics={() => patchTab(tab.id, { browserGraphics: !tab.browserGraphics })}
            onClose={() => setTabs(prev => prev.map(t => {
              if (t.id !== tab.id) return t;
              const browsers = t.browsers.filter((_, i) => i !== bi);
              const activeBrowser = Math.max(0, Math.min(t.activeBrowser, browsers.length - 1));
              return { ...t, browsers, activeBrowser, view: browsers.length ? t.view : 'grid' };
            }))}
            onRunDerived={onRunDerived}
            onFkNavigate={fkTable => {
              // FK navigation opens a NEW result (keeps the current one)
              setTabs(prev => prev.map(t => {
                if (t.id !== tab.id) return t;
                const idx = t.browsers.indexOf(fkTable);
                const browsers = idx >= 0 ? t.browsers : [...t.browsers, fkTable];
                return { ...t, browsers, activeBrowser: idx >= 0 ? idx : browsers.length - 1 };
              }));
            }}
          />
          </Suspense>
        </div>
      ))}

      {tab.view === 'log' && (
        <LogView
          sid={sid}
          connectionName={session.connectionName}
          scope={logScope}
          onScope={onLogScope}
        />
      )}
    </div>
  );
}

export interface QueryStatusBarProps {
  tab: QueryTab;
  isActiveTab: boolean;
  defaultLimit: number;
  onSetDefaultLimit: (n: number) => void;
  encodings: string[];
  onReopenWithEncoding: (tabId: number, encoding: string) => void;
  onChangeEol: (tabId: number, eol: Eol) => void;
  diagCounts: DiagCounts;
}

export const QueryStatusBar = memo(function QueryStatusBar({
  tab,
  isActiveTab,
  defaultLimit,
  onSetDefaultLimit,
  encodings,
  onReopenWithEncoding,
  onChangeEol,
  diagCounts,
}: QueryStatusBarProps) {
  return (
    <div className="qtab-statusbar">
      <span className="qsb-label">Default LIMIT:</span>
      {LIMIT_CHOICES.map(n => (
        <button
          key={n}
          className={`qsb-btn ${defaultLimit === n ? 'active' : ''}`}
          title={n === 0 ? 'No automatic limit — full result sets!' : `Cap SELECTs without LIMIT at ${n.toLocaleString()} rows`}
          onClick={() => onSetDefaultLimit(n)}
        >{n === 0 ? '∞' : n >= 1000 ? `${n / 1000}k` : n}</button>
      ))}
      {tab.autoLimited !== null && (
        <span className="qsb-capped">
          ⚠ result capped at {tab.autoLimited.toLocaleString()} (query had no LIMIT)
        </span>
      )}
      <div style={{ flex: 1 }} />
      {isActiveTab && <CursorBadge tabId={tab.id} />}
      {/* Encoding and line endings belong to the *document*, and every
          editor in this class shows them here. Click to convert. */}
      {isActiveTab && tab.file && (
        <>
          <select
            className="qsb-select"
            value={tab.file.encoding}
            title={`Encoding of ${tab.file.path} — changing this re-reads the file`}
            onChange={e => onReopenWithEncoding(tab.id, e.target.value)}
          >
            {encodings.map(en => <option key={en} value={en}>{en}</option>)}
          </select>
          <select
            className="qsb-select"
            value={tab.file.eol}
            title="Line endings written on save"
            onChange={e => onChangeEol(tab.id, e.target.value as Eol)}
          >
            <option value="lf">LF</option>
            <option value="crlf">CRLF</option>
            <option value="cr">CR</option>
            <option value="mixed">mixed</option>
          </select>
        </>
      )}
      {(diagCounts.errors > 0 || diagCounts.warnings > 0 || diagCounts.infos > 0) && (
        <span className="qsb-diag" title="live analysis of this buffer — hover a squiggle for the detail">
          {diagCounts.errors > 0 && <b className="qsb-diag-err">✖ {diagCounts.errors}</b>}
          {diagCounts.warnings > 0 && <b className="qsb-diag-warn">⚠ {diagCounts.warnings}</b>}
          {diagCounts.infos > 0 && <b className="qsb-diag-info">ℹ {diagCounts.infos}</b>}
        </span>
      )}
      <span className="qsb-hint">alias: save a query with :1 :2 → run “name val1 val2”</span>
    </div>
  );
});
