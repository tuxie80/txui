import type { EditorView } from '@codemirror/view';
import { ContextMenu, ContextMenuItem } from '../ContextMenu';
import { CommandPalette } from '../CommandPalette';
import { EDITOR_COMMANDS, formatKeys } from '../../utils/commandRegistry';
import { timingLine } from '../../utils/runMarkers';
import { copyToClipboard } from '../../utils/exportersIo';
import { clips } from '../../utils/clipboardRing';
import { shortcuts, shortcut } from '../../utils/platform';
import {
  convertCaseCmd,
  dedupeLinesCmd,
  keepDuplicatesCmd,
  removeBlankLinesCmd,
  reverseLinesCmd,
  shuffleLinesCmd,
  sortLinesCmd,
  trimTrailingCmd,
  indentToTabsCmd,
  indentToSpacesCmd,
} from '../editorLineCommands';
import type { Engine } from '../../types';
import { clipPreview } from './formatting';
import type { RunMenuState, SignatureHelpState } from './types';

const SC = shortcuts();
const PASTE_HISTORY_SC = shortcut('V', { shift: true });

export function SignatureBar({ signature }: { signature: SignatureHelpState }) {
  return (
    <div className="cm-sig-bar" title="signature of the call under the cursor">
      <span className="cm-sig-name">{signature.text.split('(')[0]}</span>
      <span className="cm-sig-parens">(</span>
      {signature.args.length === 0
        ? <span className="cm-sig-none">no arguments</span>
        : signature.args.map((a, i) => (
            <span key={i} className={`cm-sig-arg ${i === signature.active ? 'cm-sig-active' : ''}`}>
              {a}{i < signature.args.length - 1 ? ',' : ''}
            </span>
          ))}
      <span className="cm-sig-parens">)</span>
    </div>
  );
}

interface EditorOverlaysProps {
  engine: Engine;
  menu: { x: number; y: number } | null;
  hasSelection: boolean;
  canTransformSelect: boolean;
  wrap: boolean;
  paste: { x: number; y: number; items: string[] } | null;
  runMenu: RunMenuState | null;
  actionsOpen: boolean;
  recording: boolean;
  macroSteps: number;
  aiUnavailableReason?: string;
  availableCommandIds: ReadonlySet<string>;
  onCloseMenu: () => void;
  onRunCommandId: (id: string) => void;
  onDispatchCommand: (id: string) => void;
  onRunCmCmd: (cmd: (v: EditorView) => boolean) => void;
  onFormatDoc: () => void;
  onToggleWrap: () => void;
  onOpenPasteHistory: (x: number, y: number, items: string[]) => void;
  onInsertClip: (clip: string) => void;
  onClosePaste: () => void;
  onCloseRunMenu: () => void;
  onCloseActions: () => void;
}

export function EditorOverlays({
  engine,
  menu,
  hasSelection,
  canTransformSelect,
  wrap,
  paste,
  runMenu,
  actionsOpen,
  recording,
  macroSteps,
  aiUnavailableReason,
  availableCommandIds,
  onCloseMenu,
  onRunCommandId,
  onDispatchCommand,
  onRunCmCmd,
  onFormatDoc,
  onToggleWrap,
  onOpenPasteHistory,
  onInsertClip,
  onClosePaste,
  onCloseRunMenu,
  onCloseActions,
}: EditorOverlaysProps) {
  return (
    <>
      {menu && (
        <ContextMenu x={menu.x} y={menu.y} onClose={onCloseMenu}>
          <ContextMenuItem
            label={hasSelection ? `Run selection   ${SC.run}` : `Run statement   ${SC.run}`}
            onClick={() => { onRunCommandId('editor.run'); onCloseMenu(); }}
          />
          <ContextMenuItem
            label={`Run to cursor   ${SC.runToCursor}`}
            onClick={() => { onRunCommandId('editor.runToCursor'); onCloseMenu(); }}
          />
          <ContextMenuItem
            label={`Run script — no result tabs   ${SC.runAllBare}`}
            onClick={() => { onRunCommandId('editor.runAllNoResults'); onCloseMenu(); }}
          />
          {engine !== 'redis' && (
            <ContextMenuItem
              label={`Explain   ${SC.explain}`}
              onClick={() => { onRunCommandId('editor.explain'); onCloseMenu(); }}
            />
          )}
          <ContextMenuItem
            label={`Expand *  →  column list   ${SC.expandStar}`}
            onClick={() => { onRunCommandId('editor.expandStar'); onCloseMenu(); }}
          />
          {engine !== 'redis' && (
            <ContextMenuItem
              label="Rename symbol under cursor…   ⇧F6"
              onClick={() => { onRunCommandId('editor.renameAlias'); onCloseMenu(); }}
            />
          )}
          {engine !== 'redis' && canTransformSelect && (
            <>
              <ContextMenuItem
                label="Transform → INSERT INTO … SELECT"
                onClick={() => { onRunCommandId('editor.selectToInsert'); onCloseMenu(); }}
              />
              <ContextMenuItem
                label="Transform → CREATE TABLE AS"
                onClick={() => { onRunCommandId('editor.selectToCreateTable'); onCloseMenu(); }}
              />
              <ContextMenuItem
                label="Transform → CREATE VIEW AS"
                onClick={() => { onRunCommandId('editor.selectToCreateView'); onCloseMenu(); }}
              />
              <ContextMenuItem
                label="Transform → DELETE with the same WHERE"
                onClick={() => { onRunCommandId('editor.selectToDelete'); onCloseMenu(); }}
              />
              <ContextMenuItem
                label="Transform → UPDATE skeleton"
                onClick={() => { onRunCommandId('editor.selectToUpdate'); onCloseMenu(); }}
              />
            </>
          )}
          <ContextMenuItem
            label={`Go to object under cursor   ${SC.openObject} / F12`}
            onClick={() => { onRunCommandId('editor.goToObject'); onCloseMenu(); }}
          />
          <ContextMenuItem
            label={`Previous statement   ${SC.prevStmt}`}
            onClick={() => { onRunCommandId('editor.prevStatement'); onCloseMenu(); }}
          />
          <ContextMenuItem
            label={`Next statement   ${SC.nextStmt}`}
            onClick={() => { onRunCommandId('editor.nextStatement'); onCloseMenu(); }}
          />
          <ContextMenuItem
            label={`Beautify ${hasSelection ? 'selection' : 'statement'}   ${SC.beautify}`}
            onClick={() => { onRunCommandId('editor.beautify'); onCloseMenu(); }}
          />
          {clips().length > 0 && (
            <ContextMenuItem
              label={`Paste from history   ${PASTE_HISTORY_SC}`}
              onClick={() => { onOpenPasteHistory(menu.x, menu.y, clips()); onCloseMenu(); }}
            />
          )}
          <ContextMenuItem
            label={`Sort lines A→Z${hasSelection ? '' : ' (whole file)'}   ${SC.sortLines}`}
            onClick={() => { onRunCmCmd(sortLinesCmd('asc')); onCloseMenu(); }}
          />
          <ContextMenuItem
            label="Sort lines Z→A"
            onClick={() => { onRunCmCmd(sortLinesCmd('desc')); onCloseMenu(); }}
          />
          <ContextMenuItem
            label="Sort lines numerically"
            onClick={() => { onRunCmCmd(sortLinesCmd('numeric-asc')); onCloseMenu(); }}
          />
          <ContextMenuItem
            label={`Remove duplicate lines   ${SC.dedupeLines}`}
            onClick={() => { onRunCmCmd(dedupeLinesCmd()); onCloseMenu(); }}
          />
          <ContextMenuItem
            label="Keep only duplicated lines"
            onClick={() => { onRunCmCmd(keepDuplicatesCmd); onCloseMenu(); }}
          />
          <ContextMenuItem
            label="Remove blank lines"
            onClick={() => { onRunCmCmd(removeBlankLinesCmd); onCloseMenu(); }}
          />
          <ContextMenuItem
            label="Trim trailing whitespace"
            onClick={() => { onRunCmCmd(trimTrailingCmd); onCloseMenu(); }}
          />
          <ContextMenuItem
            label="Reverse line order"
            onClick={() => { onRunCmCmd(reverseLinesCmd); onCloseMenu(); }}
          />
          <ContextMenuItem
            label="Shuffle lines"
            onClick={() => { onRunCmCmd(shuffleLinesCmd); onCloseMenu(); }}
          />
          <ContextMenuItem
            label="Indent → tabs"
            onClick={() => { onRunCmCmd(indentToTabsCmd); onCloseMenu(); }}
          />
          <ContextMenuItem
            label="Indent → spaces"
            onClick={() => { onRunCmCmd(indentToSpacesCmd); onCloseMenu(); }}
          />
          {hasSelection && (
            <ContextMenuItem
              label="Title Case selection"
              onClick={() => { onRunCmCmd(convertCaseCmd('title')); onCloseMenu(); }}
            />
          )}
          {hasSelection && (
            <ContextMenuItem
              label="sWAP cASE selection"
              onClick={() => { onRunCmCmd(convertCaseCmd('swap')); onCloseMenu(); }}
            />
          )}
          <ContextMenuItem
            label={`Format ${hasSelection ? 'selection' : 'SQL'}   ${SC.format}`}
            onClick={() => { onFormatDoc(); onCloseMenu(); }}
          />
          <ContextMenuItem
            label={`${wrap ? '✓' : ' '}  Word wrap   ${SC.wrap}`}
            onClick={() => { onToggleWrap(); onCloseMenu(); }}
          />
        </ContextMenu>
      )}
      {paste && (
        <ContextMenu x={paste.x} y={paste.y} onClose={onClosePaste}>
          {paste.items.map((clip, i) => (
            <ContextMenuItem
              key={i}
              label={clipPreview(clip)}
              onClick={() => { onInsertClip(clip); onClosePaste(); }}
            />
          ))}
        </ContextMenu>
      )}
      {runMenu && (
        <ContextMenu x={runMenu.x} y={runMenu.y} onClose={onCloseRunMenu}>
          {(runMenu.run.status === 'ok' || runMenu.run.status === 'error') && (
            <ContextMenuItem
              label="Re-run this statement"
              onClick={() => {
                window.dispatchEvent(new CustomEvent('dbgui:run-statement',
                  { detail: { sql: runMenu.sql, from: runMenu.from } }));
                onCloseRunMenu();
              }}
            />
          )}
          {(runMenu.run.status === 'ok' || runMenu.run.status === 'error') && engine !== 'redis' && (
            <ContextMenuItem
              label="EXPLAIN this statement"
              onClick={() => {
                window.dispatchEvent(new CustomEvent('dbgui:explain-statement',
                  { detail: { sql: runMenu.sql } }));
                onCloseRunMenu();
              }}
            />
          )}
          {runMenu.run.hasPlan && (
            <ContextMenuItem
              label="Open plan"
              onClick={() => {
                window.dispatchEvent(new CustomEvent('dbgui:open-plan',
                  { detail: { idx: runMenu.idx } }));
                onCloseRunMenu();
              }}
            />
          )}
          <ContextMenuItem
            label="Copy SQL"
            onClick={() => { void copyToClipboard(runMenu.sql); onCloseRunMenu(); }}
          />
          {timingLine(runMenu.run, runMenu.sql) && (
            <ContextMenuItem
              label="Copy timing line"
              onClick={() => {
                const line = timingLine(runMenu.run, runMenu.sql);
                if (line) void copyToClipboard(line);
                onCloseRunMenu();
              }}
            />
          )}
        </ContextMenu>
      )}
      {actionsOpen && (
        <CommandPalette
          items={EDITOR_COMMANDS
            .filter(c => availableCommandIds.has(c.id))
            .map(c => {
              const label = c.id === 'editor.macroRecordToggle' && recording
                ? 'Stop recording macro'
                : c.id === 'editor.macroPlay'
                  ? `Play last macro${macroSteps ? ` (${macroSteps} step${macroSteps === 1 ? '' : 's'})` : ''}`
                  : c.label;
              return {
                id: c.id,
                label,
                hint: c.keys ? formatKeys(c.keys) : c.category,
                keywords: c.category,
                unavailableReason: c.id.startsWith('editor.ai') ? aiUnavailableReason : undefined,
                action: () => onDispatchCommand(c.id),
              };
            })}
          onClose={onCloseActions}
        />
      )}
    </>
  );
}
