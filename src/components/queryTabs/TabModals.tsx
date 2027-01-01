/**
 * Modals, overlays, and context menus hosted by QueryTabs:
 * - ScriptPreflight, VariablePrompt, DdlModal (Quick Definition), Optimizer trace, AiAssistModal
 * - Timed snapshot recovery modal
 * - Run-split caret menu & Tab bar context menu
 * - WriteConfirm, ScriptErrorPrompt, CloseTabConfirm, KillPicker
 */
import { lazy, Suspense } from 'react';
import type { Session } from '../../types';
import { DdlModal } from '../DdlModal';
import { CloseTabConfirm } from '../CloseTabConfirm';
import { ContextMenu, ContextMenuItem } from '../ContextMenu';
import type { KillContext } from '../SqlEditor';
import type { TabActivity } from '../../store/tabActivity';
import type { AiSchemaContext } from '../../utils/aiSchema';
import { BACKUP_INTERVAL_MS, describeAge, type Snapshot } from '../../utils/backups';
import { PALETTE } from '../../utils/palette';
import { can } from '../../utils/engineCaps';
import { findVariables, type VarValue } from '../../utils/sqlVars';
import { shortcuts } from '../../utils/platform';
import type {
  AiModalState,
  PeekDdlState,
  PreflightState,
  QueryTab,
  RunMenuState,
  ScriptErrorRequest,
  TabMenuState,
  VarPromptState,
  WriteAskState,
} from './types';

const ScriptPreflight = lazy(() => import('../ScriptPreflight').then(m => ({ default: m.ScriptPreflight })));
const VariablePrompt = lazy(() => import('../VariablePrompt').then(m => ({ default: m.VariablePrompt })));
const AiAssistModal = lazy(() => import('../AiAssistModal').then(m => ({ default: m.AiAssistModal })));
const WriteConfirm = lazy(() => import('../WriteConfirm').then(m => ({ default: m.WriteConfirm })));
const ScriptErrorPrompt = lazy(() => import('../ScriptErrorPrompt').then(m => ({ default: m.ScriptErrorPrompt })));
const KillPicker = lazy(() => import('../KillPicker').then(m => ({ default: m.KillPicker })));

const SC = shortcuts();

export interface TabModalsProps {
  session: Session;
  // Preflight
  preflight: PreflightState | null;
  onCancelPreflight: () => void;
  onRunPreflight: (p: PreflightState) => void;
  // Variable prompt
  varPrompt: VarPromptState | null;
  onRunVars: (values: Record<string, VarValue>) => void;
  onCancelVars: () => void;
  // Quick definition DDL peek
  peekDdl: PeekDdlState | null;
  onClosePeekDdl: () => void;
  onInsertSql: (sql: string) => void;
  // MySQL optimizer trace
  traceJson: string | null;
  onCloseTrace: () => void;
  // AI assistant
  aiModal: AiModalState | null;
  getAiSchemaContext: (text: string) => Promise<AiSchemaContext>;
  onCloseAi: () => void;
  // Timed snapshot recovery
  recoverOpen: boolean;
  recoverNow: number;
  snapshots: Snapshot[];
  onCloseRecover: () => void;
  onOpenRecovered: (snap: Snapshot) => void;
  // Run split caret menu
  runMenu: RunMenuState | null;
  onCloseRunMenu: () => void;
  onRunBareScript: (tabId: number) => void;
  // Tab context menu
  tabMenu: TabMenuState | null;
  tabMenuTab: QueryTab | undefined;
  showInvisibles: boolean;
  editorZoom: number;
  onCloseTabMenu: () => void;
  onStartRename: (tabId: number) => void;
  onToggleReadOnly: (tabId: number) => void;
  onToggleInvisibles: () => void;
  onResetZoom: () => void;
  onTogglePin: (tabId: number) => void;
  onOpenRecover: () => void;
  onDuplicateTab: (tabId: number) => void;
  onCloseOtherTabs: (tabId: number) => void;
  onCloseTabsToRight: (tabId: number) => void;
  onSetTabColor: (tabId: number, color: string) => void;
  // Write confirmation
  writeAsk: WriteAskState | null;
  onCancelWriteAsk: () => void;
  onApproveWriteAsk: (req: WriteAskState, vars: string[]) => void;
  // Mid-script error prompt
  scriptAsk: ScriptErrorRequest | null;
  // Guarded tab close
  closeAsk: { tab: QueryTab } | null;
  closeAskActivities: TabActivity[];
  onCancelCloseAsk: () => void;
  onCloseKeepRunning: () => void;
  onKillAndClose: () => Promise<void>;
  // Inline kill picker
  killCtx: KillContext | null;
  supportsProcesses: boolean;
  activePanel: string | null;
  onInsertKillIds: (text: string) => void;
  onCloseKillPicker: () => void;
}

export function TabModals({
  session,
  preflight,
  onCancelPreflight,
  onRunPreflight,
  varPrompt,
  onRunVars,
  onCancelVars,
  peekDdl,
  onClosePeekDdl,
  onInsertSql,
  traceJson,
  onCloseTrace,
  aiModal,
  getAiSchemaContext,
  onCloseAi,
  recoverOpen,
  recoverNow,
  snapshots,
  onCloseRecover,
  onOpenRecovered,
  runMenu,
  onCloseRunMenu,
  onRunBareScript,
  tabMenu,
  tabMenuTab,
  showInvisibles,
  editorZoom,
  onCloseTabMenu,
  onStartRename,
  onToggleReadOnly,
  onToggleInvisibles,
  onResetZoom,
  onTogglePin,
  onOpenRecover,
  onDuplicateTab,
  onCloseOtherTabs,
  onCloseTabsToRight,
  onSetTabColor,
  writeAsk,
  onCancelWriteAsk,
  onApproveWriteAsk,
  scriptAsk,
  closeAsk,
  closeAskActivities,
  onCancelCloseAsk,
  onCloseKeepRunning,
  onKillAndClose,
  killCtx,
  supportsProcesses,
  activePanel,
  onInsertKillIds,
  onCloseKillPicker,
}: TabModalsProps) {
  return (
    <>
      {preflight && (
        <Suspense fallback={null}>
        <ScriptPreflight
          report={preflight.report}
          connectionName={session.connectionName}
          environment={session.environment}
          readOnly={session.readOnly}
          onCancel={onCancelPreflight}
          onRun={() => onRunPreflight(preflight)}
        />
        </Suspense>
      )}

      {/* Variable prompt */}
      {varPrompt && (
        <Suspense fallback={null}>
        <VariablePrompt
          connectionId={session.connectionId}
          variables={varPrompt.vars}
          onRun={onRunVars}
          onCancel={onCancelVars}
        />
        </Suspense>
      )}

      {/* Quick Definition: the DDL of the object under the caret (⌘Y). */}
      {peekDdl && (
        <DdlModal
          title={peekDdl.title}
          sql={peekDdl.sql}
          onClose={onClosePeekDdl}
          onInsert={() => { onInsertSql(peekDdl.sql); onClosePeekDdl(); }}
        />
      )}

      {/* MySQL optimizer trace — the JSON "why this plan", read-only. */}
      {traceJson !== null && (
        <div className="modal-overlay" onMouseDown={onCloseTrace}>
          <div className="modal ai-modal" onMouseDown={e => e.stopPropagation()}>
            <div className="modal-header">
              <span className="modal-title">🔬 Optimizer trace</span>
              <div style={{ flex: 1 }} />
              <button className="toolbar-btn" onClick={() => navigator.clipboard.writeText(traceJson)}>Copy</button>
              <button className="icon-btn" onClick={onCloseTrace} title="Close">×</button>
            </div>
            <div className="ai-body">
              <pre className="ai-result">{traceJson}</pre>
            </div>
          </div>
        </div>
      )}

      {/* AI assistant — generate / explain / fix. Results are reviewable; the
          "Insert" drops the SQL into the editor, never auto-runs. */}
      {aiModal && (
        <Suspense fallback={null}>
        <AiAssistModal
          engine={session.engine}
          mode={aiModal.mode}
          sql={aiModal.sql}
          error={aiModal.error}
          getSchemaContext={getAiSchemaContext}
          onInsert={onInsertSql}
          onClose={onCloseAi}
        />
        </Suspense>
      )}

      {/* Recovery list. Read by *when*, so the age leads and the label follows. */}
      {recoverOpen && (
        <div className="modal-overlay" onClick={onCloseRecover}>
          <div className="modal" style={{ maxWidth: 560 }} onClick={e => e.stopPropagation()}>
            <div className="modal-header">
              <span className="modal-title">Recover an earlier version</span>
              <button className="modal-close" onClick={onCloseRecover}>×</button>
            </div>
            <div className="recover-body">
              {snapshots.length === 0 && (
                <p className="dv-desc" style={{ padding: 16 }}>
                  No snapshots yet — one is taken every {Math.round(BACKUP_INTERVAL_MS / 60000)} minutes
                  while a buffer has unsaved text in it.
                </p>
              )}
              {snapshots.map((snap, i) => (
                <div key={`${snap.at}-${i}`} className="recover-row">
                  <span className="recover-age">{describeAge(snap.at, recoverNow)}</span>
                  <span className="recover-label" title={snap.path}>{snap.label}</span>
                  <span className="recover-size">{snap.text.length.toLocaleString()} ch</span>
                  <button
                    className="toolbar-btn"
                    title="Open this version in a new tab — nothing you have now is replaced"
                    onClick={() => onOpenRecovered(snap)}
                  >Open in a new tab</button>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}

      {runMenu && (
        <ContextMenu x={runMenu.x} y={runMenu.y} onClose={onCloseRunMenu}>
          <ContextMenuItem
            label={`Run script — no result tabs   ${SC.runAllBare}`}
            onClick={() => onRunBareScript(runMenu.tabId)}
          />
        </ContextMenu>
      )}

      {tabMenu && (
        <ContextMenu x={tabMenu.x} y={tabMenu.y} onClose={onCloseTabMenu}>
          <div className="qtab-menu-rename" onClick={() => { onStartRename(tabMenu.id); onCloseTabMenu(); }}>Rename</div>
          {/* Read-only is per document, not per connection: this is "let me
              read production DDL without being able to fat-finger it". */}
          <ContextMenuItem
            label={tabMenuTab?.readOnly ? '✓ Read-only document' : 'Read-only document'}
            onClick={() => { onToggleReadOnly(tabMenu.id); onCloseTabMenu(); }}
          />
          <ContextMenuItem
            label={showInvisibles ? '✓ Show invisibles' : 'Show invisibles'}
            onClick={() => { onToggleInvisibles(); onCloseTabMenu(); }}
          />
          <ContextMenuItem
            label={`Reset zoom (${editorZoom}%)`}
            onClick={() => { onResetZoom(); onCloseTabMenu(); }}
          />
          {/* Ordinary tab-bar behaviour that was simply missing. */}
          <ContextMenuItem
            label={tabMenuTab?.pinned ? '✓ Pinned' : 'Pin tab'}
            onClick={() => { onTogglePin(tabMenu.id); onCloseTabMenu(); }}
          />
          <ContextMenuItem
            label={`Recover an earlier version… (${snapshots.length})`}
            onClick={() => { onOpenRecover(); onCloseTabMenu(); }}
          />
          <ContextMenuItem
            label="Duplicate tab"
            onClick={() => { onDuplicateTab(tabMenu.id); onCloseTabMenu(); }}
          />
          <ContextMenuItem
            label="Close other tabs"
            onClick={() => { onCloseOtherTabs(tabMenu.id); onCloseTabMenu(); }}
          />
          <ContextMenuItem
            label="Close tabs to the right"
            onClick={() => { onCloseTabsToRight(tabMenu.id); onCloseTabMenu(); }}
          />
          {/* The same 16 the connection form offers, so a query tab and its
              connection can be coloured from one vocabulary. */}
          <div className="qtab-menu-colors">
            <button
              className="qtab-swatch"
              title="no colour"
              style={{ background: 'transparent', borderColor: 'var(--border)' }}
              onClick={() => { onSetTabColor(tabMenu.id, ''); onCloseTabMenu(); }}
            >✕</button>
            {PALETTE.map(c => (
              <button
                key={c}
                className="qtab-swatch"
                title={c}
                style={{ background: c, borderColor: c }}
                onClick={() => { onSetTabColor(tabMenu.id, c); onCloseTabMenu(); }}
              />
            ))}
          </div>
        </ContextMenu>
      )}

      {writeAsk && (
        <Suspense fallback={null}>
        <WriteConfirm
          request={writeAsk}
          onCancel={onCancelWriteAsk}
          onRun={() => {
            const req = writeAsk;
            const vars = can(session.engine, 'sqlVariables') ? findVariables(req.sql, session.engine) : [];
            onApproveWriteAsk(req, vars);
          }}
        />
        </Suspense>
      )}

      {/* A script paused on a failed statement — the run is blocked on this
          answer, so it must be resolved exactly once whichever way it closes. */}
      {scriptAsk && (
        <Suspense fallback={null}>
        <ScriptErrorPrompt
          stmtNo={scriptAsk.stmtNo}
          total={scriptAsk.total}
          sql={scriptAsk.sql}
          error={scriptAsk.error}
          inTransaction={scriptAsk.inTransaction}
          savepointed={scriptAsk.savepointed}
          onChoose={choice => scriptAsk.resolve(choice)}
        />
        </Suspense>
      )}

      {closeAsk && (
        <CloseTabConfirm
          tabLabel={closeAsk.tab.label}
          activities={closeAskActivities}
          onCancel={onCancelCloseAsk}
          onCloseKeepRunning={onCloseKeepRunning}
          onKillAndClose={onKillAndClose}
        />
      )}

      {/* `kill …` / `killall` — live process picker at the caret. Never shown
          behind a panel overlay (the editor isn't visible then). */}
      {killCtx && supportsProcesses && activePanel === null && (
        <Suspense fallback={null}>
        <KillPicker
          session={session}
          trigger={killCtx.trigger}
          anchor={killCtx.anchor}
          onInsertIds={onInsertKillIds}
          onClose={onCloseKillPicker}
        />
        </Suspense>
      )}
    </>
  );
}
