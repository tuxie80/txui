/**
 * CodeMirror 6-based SQL / Redis editor.
 * Schema-aware autocomplete is injected via the `schemaCompletions` prop.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  EditorView, keymap, highlightActiveLine,
  rectangularSelection, crosshairCursor,
  highlightWhitespace, highlightTrailingWhitespace, scrollPastEnd,
} from '@codemirror/view';
import { EditorState, Compartment, EditorSelection, type Extension } from '@codemirror/state';
import { parseKillTrigger } from '../utils/killAnalyze';
import { resolveHover } from '../utils/sqlHover';
import type { HoverContext, HoverTarget } from '../utils/sqlHover';
import { blank, findAliases } from '../utils/sqlAlias';
import { renameTargetAt, planRename, applyRename, type RenameSchemaTable } from '../utils/renameRefactor';
import { promptDialog } from '../utils/appDialog';
import { diagnose, emptyDiagContext } from '../utils/sqlDiagnostics';
import { fixesFor } from '../utils/sqlQuickFix';
import { splitStatements, statementAt, statementAtCaret, firstCodeOffset } from '../utils/sqlSplit';
import {
  defaultKeymap, history, historyField, historyKeymap, indentWithTab,
  moveLineUp, moveLineDown, copyLineUp, copyLineDown, deleteLine,
  toggleComment, indentMore, indentLess, cursorMatchingBracket,
} from '@codemirror/commands';
import { sql } from '@codemirror/lang-sql';
import {
  autocompletion, closeBrackets, closeBracketsKeymap, acceptCompletion,
} from '@codemirror/autocomplete';
import { buildCompletionSource } from '../utils/sqlComplete';
import { runningIndex } from '../utils/runMarkers';
import { expandRange } from '../utils/selectionExpand';
import { usageBoost, bumpUsageFromSql } from '../utils/usageRank';
import { buildRedisCompletionSource } from '../utils/redisComplete';
import { appEditorTheme } from '../utils/editorTheme';
import { bracketMatching, indentOnInput, foldGutter, codeFolding, foldKeymap, foldEffect, foldedRanges } from '@codemirror/language';
import { searchKeymap, highlightSelectionMatches, search, openSearchPanel, gotoLine, selectNextOccurrence } from '@codemirror/search';
import { selectAllOccurrences, splitSelectionIntoLines, surroundInputHandler } from '../utils/editorSelect';
import { occurrenceHighlighter } from '../utils/occurrenceHighlight';
import { symbolRefs } from '../utils/symbolRefs';
import { completeStatement } from '../utils/completeStatement';
import { todoMarkers, jumpTarget } from '../utils/todoMarkers';
import {
  wrapInSubquery, extractCte, parseSelect, transformStatement,
  selectToInsert, selectToCreateTable, selectToCreateView, selectToDelete, selectToUpdate,
} from '../utils/sqlRefactor';
import { minimap } from './minimap';
import { indentGuides } from './indentGuides';
import { rulers } from './editorRulers';
import { changeBars } from './editorChangeBars';
import { CURSOR_PREF_KEYS, editorCursorExtension } from './editorCursor';
import { searchCountBadge } from './searchBadge';
import { sqlPatternSearch } from './sqlPatternSearch';
import { EDITOR_COMMANDS } from '../utils/commandRegistry';
import { MacroRecorder, isRecordable } from '../utils/macroRecorder';
import type { StoredEditorState } from '../utils/bufferStore';
import { getPref, PREFS, sqlDelimiter } from '../store/preferences';
import { SqlTemplatesStore } from '../store/sqlTemplates';
import { shortcut } from '../utils/platform';
import { pushClip, clips } from '../utils/clipboardRing';
import {
  convertCaseCmd, dedupeLinesCmd, insertNumberSequenceCmd, joinLinesCmd,
  keepDuplicatesCmd, removeBlankLinesCmd, reverseLinesCmd, shuffleLinesCmd,
  sortLinesCmd, trimTrailingCmd, indentToTabsCmd, indentToSpacesCmd,
} from './editorLineCommands';
import { setStatementRuns, statementRunsField, runElapsedField } from './editorRunMarkers';
import {
  DIALECT,
  formatDocument,
  beautifyBlock,
  autoFormatListener,
  splitDoc,
} from './sqlEditor/formatting';
import {
  splitSync,
  currentStmtField,
  setDiagnostics,
  diagnosticsField,
  runTickerPlugin,
  markerMap,
  runStatementIndexAt,
  statementGutter,
  selectionLineNumbers,
  insertHintsPlugin,
  setSymbolRefs,
  symbolRefsField,
  todoField,
} from './sqlEditor/extensions';
import {
  buildHoverBase,
  buildTargetTooltipDom,
  createSqlHoverTooltip,
  resolveSignatureHelp,
} from './sqlEditor/tooltips';
import { createSecondarySplitView } from './sqlEditor/splitView';
import { EditorOverlays, SignatureBar } from './sqlEditor/EditorMenus';
import type {
  SchemaCompletion,
  SqlEditorProps,
  SignatureHelpState,
  RunMenuState,
} from './sqlEditor/types';

export type { StatementRun } from './editorRunMarkers';
export type { SchemaCompletion, KillContext } from './sqlEditor/types';

const WRAP_KEY = 'dbgui:editor-wrap';
const SPLIT_SC = shortcut('\\');

export function SqlEditor({
  engine,
  flavor,
  duckdbSpatial = false,
  initialValue = '',
  initialHistory,
  onHistoryChange,
  initialEditorState,
  onEditorStateChange,
  minimap: minimapProp,
  schemaCompletions,
  getColumns,
  getFks,
  getSchemaTables,
  getServerVariables,
  onRun,
  onExplain,
  onChange,
  onCursor,
  insertTextRef,
  explainNowRef,
  runNowRef,
  runBareNowRef,
  tabId,
  active = false,
  placeholder,
  showInvisibles = false,
  readOnly = false,
  restoreFocusOnEditable = false,
  zoom = 100,
  onZoom,
  onKillContext,
  killReplaceRef,
  onOpenObject,
  onOpenDatabase,
  onPeekObject,
  onAiAssist,
  aiUnavailableReason,
  onOptimizerTrace,
  diagContext,
  onDiagnostics,
  getRoutineSignature,
  statementRuns,
  onRenameReport,
}: SqlEditorProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const viewRef      = useRef<EditorView | null>(null);
  const tabIdRef = useRef(tabId);
  const activeRef = useRef(active);
  const runCmdRef     = useRef<((v: EditorView) => void) | null>(null);
  const runBareCmdRef = useRef<((v: EditorView) => void) | null>(null);
  const explainCmdRef = useRef<((v: EditorView) => void) | null>(null);
  const completionsCompartment = useRef(new Compartment());
  const cursorCompartment      = useRef(new Compartment());
  const wrapCompartment        = useRef(new Compartment());
  const minimapCompartment     = useRef(new Compartment());
  const invisiblesCompartment  = useRef(new Compartment());
  const readOnlyCompartment    = useRef(new Compartment());
  const zoomCompartment        = useRef(new Compartment());
  const rulersCompartment      = useRef(new Compartment());
  const changeBarsCompartment  = useRef(new Compartment());
  const hintsCompartment       = useRef(new Compartment());
  const hintsRef               = useRef(getPref(PREFS.editorHints));
  const hintExtensionsRef      = useRef<Extension[]>([]);

  const runCmd = useCallback((cmd: (v: EditorView) => boolean) => {
    const view = viewRef.current;
    if (!view) return;
    cmd(view);
    view.focus();
  }, []);

  const insertClip = useCallback((text: string) => {
    const view = viewRef.current;
    if (!view) return;
    const sel = view.state.selection.main;
    view.dispatch({
      changes: { from: sel.from, to: sel.to, insert: text },
      selection: { anchor: sel.from + text.length },
      userEvent: 'input.paste',
    });
    view.focus();
  }, []);

  const onZoomRef = useRef(onZoom);
  useEffect(() => { onZoomRef.current = onZoom; }, [onZoom]);
  const showMinimap = minimapProp ?? getPref(PREFS.editorMinimap);
  const showChangeBars = getPref(PREFS.editorChangeBars);
  const changeBarsBaselineRef = useRef(initialValue);
  const minimapPropRef = useRef(minimapProp);
  useEffect(() => { minimapPropRef.current = minimapProp; }, [minimapProp]);

  const [wrap, setWrap] = useState(() => localStorage.getItem(WRAP_KEY) === '1');
  const [split, setSplit] = useState(false);
  const [splitRatio, setSplitRatio] = useState(0.5);
  const secondaryRef = useRef<HTMLDivElement>(null);
  const shellRef     = useRef<HTMLDivElement>(null);
  const splitViewRef = useRef<EditorView | null>(null);
  const wrapCompartment2 = useRef(new Compartment());
  const cursorCompartment2 = useRef(new Compartment());
  const zoomCompartment2 = useRef(new Compartment());
  const hintsCompartment2 = useRef(new Compartment());
  const readOnlyCompartment2 = useRef(new Compartment());
  const dragCleanupRef = useRef<(() => void) | null>(null);
  useEffect(() => () => { dragCleanupRef.current?.(); }, []);

  const startDividerDrag = useCallback((e: React.PointerEvent) => {
    e.preventDefault();
    const shell = shellRef.current;
    if (!shell) return;
    const rect = shell.getBoundingClientRect();
    const onMove = (ev: PointerEvent) => {
      const r = (ev.clientX - rect.left) / rect.width;
      setSplitRatio(Math.min(0.85, Math.max(0.15, r)));
    };
    const onUp = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      dragCleanupRef.current = null;
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    dragCleanupRef.current = onUp;
  }, []);

  const [signature, setSignature] = useState<SignatureHelpState | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const [canTransformSelect, setCanTransformSelect] = useState(false);
  const expandStackRef = useRef<{ from: number; to: number }[]>([]);
  const [runMenu, setRunMenu] = useState<RunMenuState | null>(null);
  const [hasSelection, setHasSelection] = useState(false);
  const [paste, setPaste] = useState<{ x: number; y: number; items: string[] } | null>(null);
  const [actionsState, setActionsState] = useState<{
    open: boolean;
    availableIds: ReadonlySet<string>;
    macroSteps: number;
  }>({ open: false, availableIds: new Set(), macroSteps: 0 });
  const macroRef = useRef(new MacroRecorder());
  const [recording, setRecording] = useState(false);

  const onRunRef      = useRef(onRun);
  const onExplainRef  = useRef(onExplain);
  const onChangeRef   = useRef(onChange);
  const onCursorRef   = useRef(onCursor);
  const onHistoryChangeRef = useRef(onHistoryChange);
  const onEditorStateChangeRef = useRef(onEditorStateChange);
  const initialEditorStateRef = useRef(initialEditorState);
  const initialHistoryRef = useRef(initialHistory);
  initialHistoryRef.current = initialHistory;
  const getColumnsRef = useRef(getColumns);
  const getFksRef     = useRef(getFks);
  const getSchemaTablesRef = useRef(getSchemaTables);
  const getServerVariablesRef = useRef(getServerVariables);
  const onKillContextRef = useRef(onKillContext);
  const onOpenObjectRef = useRef(onOpenObject);
  const onOpenDatabaseRef = useRef(onOpenDatabase);
  const onPeekObjectRef = useRef(onPeekObject);
  const onAiAssistRef = useRef(onAiAssist);
  const onOptimizerTraceRef = useRef(onOptimizerTrace);
  const diagContextRef = useRef(diagContext);
  const onDiagnosticsRef = useRef(onDiagnostics);
  const getRoutineSignatureRef = useRef(getRoutineSignature);
  const onRenameReportRef = useRef(onRenameReport);
  const schemaCompletionsRef = useRef(schemaCompletions);
  const duckdbSpatialRef = useRef(duckdbSpatial);
  duckdbSpatialRef.current = duckdbSpatial;
  const hoverCtxForRef = useRef<(doc: string) => HoverContext>(() => ({
    aliases: new Map(), objects: new Map(), functions: new Set(), keywords: new Set(),
  }));
  const describeTargetRef = useRef<(t: HoverTarget) => Promise<HTMLElement | null>>(
    async () => null);
  const diagTimerRef = useRef(0);
  const sigTimerRef = useRef(0);
  const killTimerRef = useRef(0);
  const symTimerRef = useRef(0);
  const historyTimerRef = useRef(0);
  const editorStateTimerRef = useRef(0);
  const editorCommandsRef = useRef<Record<string, () => void>>({});

  const dispatchCommand = useCallback((id: string) => {
    macroRef.current.record(id);
    editorCommandsRef.current[id]?.();
  }, []);
  const toggleMacroRecord = useCallback(() => {
    setRecording(macroRef.current.toggle());
  }, []);
  const playMacro = useCallback(() => {
    const rec = macroRef.current;
    if (rec.isRecording || !rec.hasMacro()) return;
    for (const id of rec.lastMacro()) editorCommandsRef.current[id]?.();
    viewRef.current?.focus();
  }, []);

  const hoverBase = useMemo(
    () => buildHoverBase(engine, schemaCompletions, duckdbSpatial),
    [engine, schemaCompletions, duckdbSpatial],
  );

  const hoverCtxFor = useCallback(
    (doc: string): HoverContext => ({ ...hoverBase, aliases: findAliases(doc) }),
    [hoverBase]);

  const describeTarget = useCallback(
    (t: HoverTarget) => buildTargetTooltipDom(t, {
      engine,
      duckdbSpatial,
      getDoc: () => viewRef.current?.state.doc.toString() ?? '',
      getColumns: tbl => getColumnsRef.current?.(tbl) ?? Promise.resolve([]),
      getFks: tbl => getFksRef.current?.(tbl) ?? Promise.resolve([]),
    }),
    [engine, duckdbSpatial]);

  useEffect(() => {
    tabIdRef.current      = tabId;
    activeRef.current     = active;
    onRunRef.current      = onRun;
    onExplainRef.current  = onExplain;
    onChangeRef.current   = onChange;
    onCursorRef.current   = onCursor;
    onHistoryChangeRef.current = onHistoryChange;
    onEditorStateChangeRef.current = onEditorStateChange;
    getColumnsRef.current = getColumns;
    getFksRef.current     = getFks;
    getSchemaTablesRef.current = getSchemaTables;
    getServerVariablesRef.current = getServerVariables;
    onKillContextRef.current = onKillContext;
    onOpenObjectRef.current = onOpenObject;
    onOpenDatabaseRef.current = onOpenDatabase;
    onPeekObjectRef.current = onPeekObject;
    onAiAssistRef.current = onAiAssist;
    onOptimizerTraceRef.current = onOptimizerTrace;
    diagContextRef.current = diagContext;
    onDiagnosticsRef.current = onDiagnostics;
    getRoutineSignatureRef.current = getRoutineSignature;
    onRenameReportRef.current = onRenameReport;
    schemaCompletionsRef.current = schemaCompletions;
    hoverCtxForRef.current = hoverCtxFor;
    describeTargetRef.current = describeTarget;
  });

  const makeCompletionSource = useCallback((completions: SchemaCompletion[]) => {
    if (engine === 'redis') {
      return buildRedisCompletionSource({
        getKeys: async (prefix) => completions
          .filter(c => c.kind === 'table' || c.kind === 'view')
          .map(c => c.label)
          .filter(l => !prefix || l.toLowerCase().startsWith(prefix.toLowerCase()))
          .slice(0, 200),
      });
    }
    return buildCompletionSource(engine, completions, {
      getColumns: t => getColumnsRef.current?.(t) ?? Promise.resolve([]),
      getFks: t => getFksRef.current?.(t) ?? Promise.resolve([]),
      getSchemaTables: s => getSchemaTablesRef.current?.(s) ?? Promise.resolve([]),
      getServerVariables: () => getServerVariablesRef.current?.() ?? Promise.resolve([]),
      getTemplates: () => SqlTemplatesStore.list(),
    }, {
      upperCaseKeywords: getPref(PREFS.editorKeywordCase) === 'upper',
      flavor,
      duckdbSpatial,
      usageBoost,
      delimiter: sqlDelimiter(),
    });
  }, [engine, flavor, duckdbSpatial]);

  // Initial editor setup
  useEffect(() => {
    if (!containerRef.current) return;

    const currentSql = (view: EditorView): string => {
      const content = view.state.doc.toString();
      const nonEmpty = view.state.selection.ranges.filter(r => !r.empty);
      if (nonEmpty.length > 1) {
        return nonEmpty
          .map(r => content.slice(r.from, r.to).trim().replace(/;\s*$/, ''))
          .filter(Boolean)
          .join(';\n');
      }
      const selection = view.state.selection.main;
      return (selection.empty
        ? (statementAtCaret(content, selection.head, sqlDelimiter())?.text ?? content)
        : content.slice(selection.from, selection.to)).trim();
    };

    const currentSqlFrom = (view: EditorView): number | undefined => {
      const nonEmpty = view.state.selection.ranges.filter(r => !r.empty);
      if (nonEmpty.length > 1) return undefined;
      const selection = view.state.selection.main;
      return selection.empty ? selection.head : selection.from;
    };

    const recordUsage = (sqlText: string) => {
      const known = new Set<string>();
      for (const c of schemaCompletionsRef.current) {
        known.add(c.label.toLowerCase());
        if (c.apply) known.add(String(c.apply).replace(/[`"]/g, '').split('.').pop()!.toLowerCase());
      }
      bumpUsageFromSql(sqlText, known);
    };

    const runCommand = (view: EditorView) => {
      const sqlText = currentSql(view);
      recordUsage(sqlText);
      onRunRef.current(sqlText, currentSqlFrom(view));
      return true;
    };

    const runAllCommand = (view: EditorView) => {
      onRunRef.current(view.state.doc.toString().trim());
      return true;
    };

    const runAllNoResultsCommand = (view: EditorView) => {
      const sel = view.state.selection.main;
      const sqlText = (sel.empty
        ? view.state.doc.toString()
        : view.state.doc.sliceString(sel.from, sel.to)).trim();
      if (!sqlText) return true;
      recordUsage(sqlText);
      onRunRef.current(sqlText, sel.empty ? undefined : sel.from, { noResults: true });
      return true;
    };

    const explainCommand = (view: EditorView) => {
      onExplainRef.current?.(currentSql(view));
      return true;
    };

    const openReplacePanel = (view: EditorView) => {
      openSearchPanel(view);
      requestAnimationFrame(() => {
        const f = view.dom.querySelector<HTMLInputElement>('.cm-panel.cm-search input[name=replace]');
        if (f) { f.focus(); f.select(); }
      });
      return true;
    };

    const expandStarCommand = (view: EditorView) => {
      const doc = view.state.doc.toString();
      const caret = view.state.selection.main.head;
      const stmt = statementAt(doc, caret, sqlDelimiter());
      const region = stmt ?? { from: 0, to: doc.length, text: doc };
      const blanked = blank(region.text);
      let best: { from: number; to: number; qualifier?: string } | null = null;
      const starRe = /(?:\bselect\s+(?:distinct\s+)?|,\s*)((?:([A-Za-z_][\w$]*)\s*\.\s*)?\*)/gi;
      for (const m of blanked.matchAll(starRe)) {
        const starOffset = m.index! + m[0].length - m[1].length;
        const from = region.from + starOffset;
        const to = from + m[1].length;
        if (best && Math.abs(caret - from) >= Math.abs(caret - best.from)) continue;
        best = { from, to, qualifier: m[2] };
      }
      if (!best) return false;

      const aliases = findAliases(region.text);
      const targets = best.qualifier
        ? [aliases.get(best.qualifier.toLowerCase()) ?? best.qualifier]
        : [...new Set(aliases.values())];
      if (targets.length === 0) return false;

      const docBefore = view.state.doc;
      (async () => {
        const parts: string[] = [];
        for (const table of targets) {
          const cols = await getColumnsRef.current?.(table).catch(() => []) ?? [];
          if (cols.length === 0) continue;
          const ref = best!.qualifier
            ?? [...aliases.entries()].find(([, t]) => t === table)?.[0];
          const prefix = targets.length > 1 || best!.qualifier ? `${ref}.` : '';
          parts.push(...cols.map(c => `${prefix}${c.apply ?? c.label}`));
        }
        if (parts.length === 0) return;
        const v = viewRef.current;
        if (!v || v.state.doc !== docBefore) return;
        const inserted = parts.join(', ');
        v.dispatch({
          changes: { from: best!.from, to: best!.to, insert: inserted },
          selection: { anchor: best!.from + inserted.length },
        });
        v.focus();
      })();
      return true;
    };

    const renameSymbolCommand = (view: EditorView) => {
      const doc = view.state.doc.toString();
      const caret = view.state.selection.main.head;
      const target = renameTargetAt(doc, caret, engine, sqlDelimiter());
      if (!target) return false;

      const docBefore = view.state.doc;
      void (async () => {
        const tables: RenameSchemaTable[] = [];
        for (const t of target.tablesNeeded) {
          const cols = await getColumnsRef.current?.(t).catch(() => []) ?? [];
          if (cols.length > 0) tables.push({ name: t, columns: cols.map(c => c.label) });
        }
        if (view.state.doc !== docBefore) return;
        const plan = planRename(doc, target, { tables }, engine, sqlDelimiter());
        const what = `${target.kind === 'cte' ? 'CTE' : target.kind} ${target.name}`;
        const hint = plan.definite > 0
          ? `${plan.definite} occurrence${plan.definite === 1 ? '' : 's'} will be rewritten`
            + (plan.review > 0
              ? `; ${plan.review} more need${plan.review === 1 ? 's' : ''} review and will be left untouched`
              : '')
          : 'nothing provably names this symbol — no text will be rewritten';
        const newName = await promptDialog(
          `Rename ${what} to:\n${hint}.\nThis buffer only — the database object is NOT altered (no ALTER TABLE is run), and no other buffer or file is touched.`,
          target.name, { title: 'Rename symbol' });
        if (!newName || newName === target.name) return;
        if (view.state.doc !== docBefore) return;

        const result = applyRename(doc, plan, newName, engine);
        if (!result) return;

        view.dispatch({
          changes: { from: 0, to: doc.length, insert: result.text },
          selection: { anchor: Math.min(result.text.length, caret) },
        });
        view.focus();

        const entries: { level: 'ok' | 'warn'; line: string }[] = [{
          level: 'ok',
          line: `Renamed ${what} → ${newName.trim()}: ${result.rewritten} occurrence${result.rewritten === 1 ? '' : 's'} rewritten in this buffer (the database object itself is unchanged — no ALTER TABLE was run)`,
        }];
        const SHOWN = 20;
        for (const r of result.reviews.slice(0, SHOWN)) {
          entries.push({ level: 'warn', line: `rename: review line ${r.line}: ${r.lineText} — ${r.reason}` });
        }
        if (result.reviews.length > SHOWN) {
          entries.push({ level: 'warn', line: `rename: …and ${result.reviews.length - SHOWN} more occurrence(s) left for review` });
        }
        onRenameReportRef.current?.(entries);
      })();
      return true;
    };

    const gotoStatement = (dir: 1 | -1) => (view: EditorView) => {
      const doc = view.state.doc.toString();
      const caret = view.state.selection.main.head;
      const stmts = splitStatements(doc, sqlDelimiter()).filter(x => x.text.trim());
      if (stmts.length === 0) return false;
      const idx = stmts.findIndex(x => caret >= x.from && caret <= x.to);
      const next = stmts[Math.min(stmts.length - 1, Math.max(0, (idx < 0 ? 0 : idx) + dir))];
      if (!next) return false;
      const at = Math.min(next.to, firstCodeOffset(next));
      view.dispatch({ selection: { anchor: at }, scrollIntoView: true });
      return true;
    };

    const expandSelectionCommand = (view: EditorView) => {
      const sel = view.state.selection.main;
      const next = expandRange(view.state.doc.toString(), sel.from, sel.to, sqlDelimiter());
      if (!next) return false;
      expandStackRef.current.push({ from: sel.from, to: sel.to });
      view.dispatch({
        selection: EditorSelection.range(next.from, next.to),
        scrollIntoView: true,
      });
      return true;
    };

    const shrinkSelectionCommand = (view: EditorView) => {
      const sel = view.state.selection.main;
      const stack = expandStackRef.current;
      while (stack.length > 0) {
        const prev = stack.pop()!;
        if (prev.from >= sel.from && prev.to <= sel.to && (prev.from > sel.from || prev.to < sel.to)) {
          view.dispatch({
            selection: EditorSelection.range(prev.from, prev.to),
            scrollIntoView: true,
          });
          return true;
        }
      }
      return false;
    };

    const completeStatementCommand = (view: EditorView) => {
      const sel = view.state.selection.main;
      if (!sel.empty) return false;
      const doc = view.state.doc.toString();
      const res = completeStatement(doc, sel.head, sqlDelimiter());
      if (res.edits.length === 0 && res.caret === sel.head) return false;
      view.dispatch({
        changes: res.edits,
        selection: { anchor: res.caret },
        scrollIntoView: true,
      });
      view.focus();
      return true;
    };

    const jumpTodoCommand = (dir: 1 | -1) => (view: EditorView) => {
      const marks = todoMarkers(view.state.doc.toString());
      const target = jumpTarget(marks, view.state.selection.main.head, dir);
      if (!target) return false;
      view.dispatch({ selection: { anchor: target.from }, scrollIntoView: true });
      view.focus();
      return true;
    };

    const runToCursorCommand = (view: EditorView) => {
      const doc = view.state.doc.toString();
      const caret = view.state.selection.main.head;
      const stmts = splitStatements(doc, sqlDelimiter()).filter(x => x.text.trim() && x.from < caret);
      if (stmts.length === 0) return false;
      const upto = stmts.map(x => x.text).join('\n');
      onRunRef.current(upto, stmts[0].from);
      return true;
    };

    const goToObjectCommand = (view: EditorView) => {
      const doc = view.state.doc.toString();
      const target = resolveHover(doc, view.state.selection.main.head,
        hoverCtxForRef.current(doc), engine);
      if (target?.kind === 'database' && target.name && onOpenDatabaseRef.current) {
        onOpenDatabaseRef.current(target.name);
        return true;
      }
      if (target?.kind !== 'table' || !target.table || !onOpenObjectRef.current) return false;
      onOpenObjectRef.current(target.table);
      return true;
    };

    const peekObjectCommand = (view: EditorView) => {
      const doc = view.state.doc.toString();
      const target = resolveHover(doc, view.state.selection.main.head,
        hoverCtxForRef.current(doc), engine);
      if (target?.kind !== 'table' || !target.table || !onPeekObjectRef.current) return false;
      onPeekObjectRef.current(target.table);
      return true;
    };

    const recordClips = (view: EditorView) => {
      for (const r of view.state.selection.ranges) {
        if (!r.empty) pushClip(view.state.sliceDoc(r.from, r.to));
      }
    };

    const pasteHistoryCommand = (view: EditorView) => {
      const items = clips();
      if (items.length === 0) return false;
      const c = view.coordsAtPos(view.state.selection.main.head);
      setPaste({ x: c?.left ?? 0, y: c?.bottom ?? 0, items });
      return true;
    };

    const applyQuickFix = (view: EditorView) => {
      const pos = view.state.selection.main.head;
      const doc = view.state.doc.toString();
      const here = view.state.field(diagnosticsField).list
        .filter(d => pos >= d.from && pos <= d.to);
      const fixes = here.flatMap(d => fixesFor(d, doc));
      if (fixes.length !== 1) return false;
      const fix = fixes[0];
      view.dispatch({
        changes: fix.edits.map(e => ({ from: e.from, to: e.to, insert: e.insert })),
        ...(fix.caret !== undefined ? { selection: { anchor: fix.caret } } : {}),
      });
      return true;
    };

    runCmdRef.current     = runCommand;
    runBareCmdRef.current = runAllNoResultsCommand;
    explainCmdRef.current = explainCommand;

    const withView = (fn: (v: EditorView) => unknown) => () => {
      if (viewRef.current) fn(viewRef.current);
    };
    const cm = (fn: (v: EditorView) => boolean) => () => runCmd(fn);
    const bookmark = (event: string) => () => {
      const v = viewRef.current;
      if (!v) return;
      const line = v.state.doc.lineAt(v.state.selection.main.head).number;
      window.dispatchEvent(new CustomEvent(event, { detail: { line } }));
    };

    editorCommandsRef.current = {
      'editor.run':           withView(runCommand),
      'editor.runAll':        withView(runAllCommand),
      'editor.runToCursor':   withView(runToCursorCommand),
      'editor.runAllNoResults': withView(runAllNoResultsCommand),
      'editor.goToObject':    withView(goToObjectCommand),
      'editor.peekObject':    withView(peekObjectCommand),
      'editor.revealObject':  withView((v: EditorView) => {
        const doc = v.state.doc.toString();
        const target = resolveHover(doc, v.state.selection.main.head,
          hoverCtxForRef.current(doc), engine);
        if (target?.kind !== 'table' || !target.table) return;
        window.dispatchEvent(new CustomEvent('dbgui:reveal-object', { detail: { name: target.table } }));
      }),
      'editor.aiGenerate':    () => onAiAssistRef.current?.('generate'),
      'editor.aiExplain':     () => { const v = viewRef.current; if (v) onAiAssistRef.current?.('explain', currentSql(v)); },
      'editor.optimizerTrace': () => { const v = viewRef.current; if (v) onOptimizerTraceRef.current?.(currentSql(v)); },
      'editor.prevStatement': withView(gotoStatement(-1)),
      'editor.nextStatement': withView(gotoStatement(1)),
      'editor.gotoLine':      cm(gotoLine),
      'editor.matchingBracket': cm(cursorMatchingBracket),
      'editor.nextTodo':      withView(jumpTodoCommand(1)),
      'editor.prevTodo':      withView(jumpTodoCommand(-1)),
      'editor.replace':       withView(openReplacePanel),
      'editor.selectNextOccurrence': cm(selectNextOccurrence),
      'editor.selectAllOccurrences': cm(selectAllOccurrences),
      'editor.splitSelectionIntoLines': cm(splitSelectionIntoLines),
      'editor.expandSelection': cm(expandSelectionCommand),
      'editor.shrinkSelection': cm(shrinkSelectionCommand),
      'editor.wrapInSubquery': withView(wrapInSubquery),
      'editor.extractCte': withView(extractCte),
      'editor.toggleComment': cm(toggleComment),
      'editor.indentMore':    cm(indentMore),
      'editor.indentLess':    cm(indentLess),
      'editor.lowerCase':     cm(convertCaseCmd('lower')),
      'editor.upperCase':     cm(convertCaseCmd('upper')),
      'editor.pasteHistory':  withView(pasteHistoryCommand),
      'editor.quickFix':      withView(applyQuickFix),
      'editor.completeStatement': withView(completeStatementCommand),
      'editor.moveLineUp':    cm(moveLineUp),
      'editor.moveLineDown':  cm(moveLineDown),
      'editor.copyLineUp':    cm(copyLineUp),
      'editor.copyLineDown':  cm(copyLineDown),
      'editor.deleteLine':    cm(deleteLine),
      'editor.joinLines':     cm(joinLinesCmd),
      'editor.sortLinesAsc':  cm(sortLinesCmd('asc')),
      'editor.sortLinesDesc': cm(sortLinesCmd('desc')),
      'editor.sortLinesNumeric': cm(sortLinesCmd('numeric-asc')),
      'editor.dedupeLines':   cm(dedupeLinesCmd()),
      'editor.keepDuplicates': cm(keepDuplicatesCmd),
      'editor.removeBlankLines': cm(removeBlankLinesCmd),
      'editor.trimTrailing':  cm(trimTrailingCmd),
      'editor.reverseLines':  cm(reverseLinesCmd),
      'editor.shuffleLines':  cm(shuffleLinesCmd),
      'editor.indentToTabs':  cm(indentToTabsCmd),
      'editor.indentToSpaces': cm(indentToSpacesCmd),
      'editor.insertNumberSequence': cm(insertNumberSequenceCmd()),
      'editor.bookmarkToggle': bookmark('dbgui:bookmark-toggle'),
      'editor.bookmarkNext':   bookmark('dbgui:bookmark-next'),
      'editor.bookmarkPrev':   bookmark('dbgui:bookmark-prev'),
      'editor.macroRecordToggle': toggleMacroRecord,
      'editor.macroPlay':         playMacro,
      'editor.wordWrap':      () => window.dispatchEvent(new CustomEvent('dbgui:toggle-wrap')),
      'editor.zenMode':       () => window.dispatchEvent(new CustomEvent('dbgui:toggle-zen')),
      'editor.zoomIn':        () => onZoomRef.current?.(+10),
      'editor.zoomOut':       () => onZoomRef.current?.(-10),
      'editor.zoomReset':     () => onZoomRef.current?.(0),
      ...(engine === 'redis' ? {} : {
        'editor.explain':     withView(explainCommand),
        'editor.beautify':    () => { if (viewRef.current) beautifyBlock(viewRef.current, engine); },
        'editor.format':      () => { if (viewRef.current) formatDocument(viewRef.current, engine); },
        'editor.expandStar':  withView(expandStarCommand),
        'editor.renameAlias': withView(renameSymbolCommand),
        'editor.selectToInsert': withView(v => transformStatement(v, selectToInsert, sqlDelimiter())),
        'editor.selectToCreateTable': withView(v => transformStatement(v, selectToCreateTable, sqlDelimiter())),
        'editor.selectToCreateView': withView(v => transformStatement(v, selectToCreateView, sqlDelimiter())),
        'editor.selectToDelete': withView(v => transformStatement(v, selectToDelete, sqlDelimiter())),
        'editor.selectToUpdate': withView(v => transformStatement(v, selectToUpdate, sqlDelimiter())),
      }),
    };

    const captureEditorState = (): StoredEditorState => {
      const view = viewRef.current!;
      const folds: Array<{ from: number; to: number }> = [];
      foldedRanges(view.state).between(0, view.state.doc.length, (from, to) => {
        folds.push({ from, to });
      });
      return {
        anchor: view.state.selection.main.anchor,
        head: view.state.selection.main.head,
        scrollTop: view.scrollDOM.scrollTop,
        scrollLeft: view.scrollDOM.scrollLeft,
        folds,
      };
    };

    const reportEditorState = () => {
      if (!onEditorStateChangeRef.current) return;
      window.clearTimeout(editorStateTimerRef.current);
      editorStateTimerRef.current = window.setTimeout(() => {
        if (viewRef.current) onEditorStateChangeRef.current?.(captureEditorState());
      }, 350);
    };

    const updateSignatureDebounced = (view: EditorView) => {
      if (!hintsRef.current || !view.state.selection.main.empty) {
        window.clearTimeout(sigTimerRef.current);
        setSignature(null);
        return;
      }
      window.clearTimeout(sigTimerRef.current);
      sigTimerRef.current = window.setTimeout(() => {
        const v = viewRef.current;
        if (!v) return;
        resolveSignatureHelp({
          view: v,
          engine,
          hintsEnabled: hintsRef.current,
          duckdbSpatial: duckdbSpatialRef.current,
          getColumns: t => getColumnsRef.current?.(t) ?? Promise.resolve([]),
          getRoutineSignature: name => getRoutineSignatureRef.current?.(name) ?? Promise.resolve(null),
          getCurrentView: () => viewRef.current,
          onResult: setSignature,
        });
      }, 150);
    };

    const reportKillContext = (view: EditorView) => {
      const cb = onKillContextRef.current;
      if (!cb) return;
      const sel = view.state.selection.main;
      if (!sel.empty) { cb(null); return; }
      const trigger = parseKillTrigger(view.state.doc.sliceString(0, sel.head));
      if (!trigger) { cb(null); return; }
      const coords = view.coordsAtPos(sel.head);
      if (!coords) { cb(null); return; }
      cb({ trigger, anchor: { x: coords.left, y: coords.top, lineBottom: coords.bottom } });
    };

    const reportKillContextDebounced = (view: EditorView) => {
      const cb = onKillContextRef.current;
      if (!cb) return;
      if (!view.state.selection.main.empty) {
        window.clearTimeout(killTimerRef.current);
        cb(null);
        return;
      }
      window.clearTimeout(killTimerRef.current);
      killTimerRef.current = window.setTimeout(() => {
        const v = viewRef.current;
        if (v) reportKillContext(v);
      }, 150);
    };

    const updateListener = EditorView.updateListener.of(update => {
      reportEditorState();
      if (update.docChanged) {
        onChangeRef.current?.(update.state.doc.toString());
        expandStackRef.current.length = 0;
        if (onHistoryChangeRef.current) {
          window.clearTimeout(historyTimerRef.current);
          historyTimerRef.current = window.setTimeout(() => {
            const view = viewRef.current;
            if (!view) return;
            try {
              onHistoryChangeRef.current?.(view.state.toJSON({ history: historyField }).history);
            } catch { /* serialization is best-effort */ }
          }, 700);
        }
      }
      if (update.docChanged || update.selectionSet) {
        const sel = update.state.selection;
        const head = sel.main.head;
        const line = update.state.doc.lineAt(head);
        const selLen = sel.ranges.reduce((n, r) => n + (r.to - r.from), 0);
        onCursorRef.current?.({
          line: line.number,
          col: head - line.from + 1,
          selLen,
          carets: sel.ranges.length,
        });
        reportKillContextDebounced(update.view);
        updateSignatureDebounced(update.view);
      }
    });

    const sqlLang = sql({
      dialect: DIALECT[engine],
      upperCaseKeywords: getPref(PREFS.editorKeywordCase) === 'upper',
    });

    let lastRunningIdx = -1;

    const hintExtensions: Extension[] = [
      EditorView.updateListener.of(update => {
        if (!update.docChanged) return;
        window.clearTimeout(diagTimerRef.current);
        diagTimerRef.current = window.setTimeout(() => {
          const view = viewRef.current;
          if (!view) return;
          const text = view.state.doc.toString();
          const ctxNow = diagContextRef.current?.(text) ?? emptyDiagContext();
          const list = diagnose(text, ctxNow, sqlDelimiter());
          view.dispatch({ effects: setDiagnostics.of(list) });
          onDiagnosticsRef.current?.({
            errors: list.filter(d => d.severity === 'error').length,
            warnings: list.filter(d => d.severity === 'warning').length,
            infos: list.filter(d => d.severity === 'info').length,
          });
        }, 350);
      }),
      insertHintsPlugin,
      createSqlHoverTooltip(
        engine,
        doc => hoverCtxForRef.current(doc),
        t => describeTargetRef.current(t),
      ),
    ];
    hintExtensionsRef.current = hintExtensions;

    const editorExtensions = [
      EditorState.allowMultipleSelections.of(true),
      rectangularSelection(),
      crosshairCursor(),
      statementGutter,
      selectionLineNumbers,
      changeBarsCompartment.current.of(showChangeBars ? changeBars(initialValue) : []),
      highlightActiveLine(),
      foldGutter(),
      codeFolding(),
      bracketMatching(),
      closeBrackets(),
      surroundInputHandler,
      occurrenceHighlighter,
      sqlLang.language.data.of({
        closeBrackets: { brackets: ['(', '[', '{', "'", '"', ...(engine === 'mysql' ? ['`'] : [])] },
      }),
      indentOnInput(),
      search({ top: true }),
      searchCountBadge,
      highlightSelectionMatches(),
      history(),
      appEditorTheme,
      cursorCompartment.current.of(editorCursorExtension()),
      sqlLang,
      completionsCompartment.current.of(
        hintsRef.current
          ? autocompletion({ override: [makeCompletionSource(schemaCompletions)] })
          : [],
      ),
      wrapCompartment.current.of(wrap ? EditorView.lineWrapping : []),
      invisiblesCompartment.current.of(
        showInvisibles
          ? [highlightWhitespace(), highlightTrailingWhitespace(), indentGuides()]
          : []),
      readOnlyCompartment.current.of(readOnly ? [EditorState.readOnly.of(true), EditorView.editable.of(false)] : []),
      zoomCompartment.current.of(EditorView.theme({ '&': { fontSize: `${zoom}%` } })),
      rulersCompartment.current.of(rulers(getPref(PREFS.editorRulers))),
      scrollPastEnd(),
      minimapCompartment.current.of(showMinimap ? minimap() : []),
      autoFormatListener(engine),
      currentStmtField,
      diagnosticsField,
      symbolRefsField,
      todoField,
      sqlPatternSearch,
      hintsCompartment.current.of(hintsRef.current ? hintExtensions : []),
      statementRunsField,
      runElapsedField,
      runTickerPlugin,
      EditorView.updateListener.of(update => {
        const idx = runningIndex(update.state.field(statementRunsField));
        if (idx === lastRunningIdx) return;
        lastRunningIdx = idx;
        if (idx < 0) return;
        const stmts = splitDoc(update.state.doc, sqlDelimiter()).filter(x => x.text.trim());
        const s = stmts[idx];
        if (!s) return;
        update.view.dispatch({
          effects: EditorView.scrollIntoView(s.from, { y: 'nearest' }),
        });
      }),
      EditorView.updateListener.of(update => {
        if (!update.docChanged && !update.selectionSet) return;
        window.clearTimeout(symTimerRef.current);
        symTimerRef.current = window.setTimeout(() => {
          const view = viewRef.current;
          if (!view) return;
          const sel = view.state.selection.main;
          const refs = !sel.empty || engine === 'redis'
            ? null
            : symbolRefs(view.state.doc.toString(), sel.head, engine, sqlDelimiter());
          view.dispatch({ effects: setSymbolRefs.of(refs) });
        }, 150);
      }),
      EditorView.domEventHandlers({
        mousedown(event, view) {
          if (!(event.metaKey || event.ctrlKey)) return false;
          const pos = view.posAtCoords({ x: event.clientX, y: event.clientY });
          if (pos == null) return false;
          const doc = view.state.doc.toString();
          const target = resolveHover(doc, pos, hoverCtxForRef.current(doc), engine);
          if (target?.kind === 'database' && target.name && onOpenDatabaseRef.current) {
            event.preventDefault();
            onOpenDatabaseRef.current(target.name);
            return true;
          }
          if (target?.kind !== 'table' || !target.table || !onOpenObjectRef.current) return false;
          event.preventDefault();
          onOpenObjectRef.current(target.table);
          return true;
        },
      }),
      EditorView.domEventHandlers({
        copy(_event, view) { recordClips(view); return false; },
        cut(_event, view)  { recordClips(view); return false; },
      }),
      keymap.of(
        EDITOR_COMMANDS
          .filter(c => c.keys && isRecordable(c.id))
          .map(c => ({ key: c.keys!, run: () => { macroRef.current.record(c.id); return false; } })),
      ),
      keymap.of([
        { key: 'Tab', run: acceptCompletion },
        ...closeBracketsKeymap,
        { key: 'Mod-Enter', run: runCommand },
        { key: 'Mod-Alt-Shift-Enter', run: runAllNoResultsCommand },
        { key: 'Mod-Shift-Enter', run: runAllCommand },
        { key: 'F9', run: runAllNoResultsCommand },
        { key: 'Mod-Shift-p', run: () => {
          setActionsState({
            open: true,
            availableIds: new Set(Object.keys(editorCommandsRef.current)),
            macroSteps: macroRef.current.lastMacro().length,
          });
          return true;
        } },
        { key: 'Mod-Shift-m', run: () => { toggleMacroRecord(); return true; } },
        { key: 'Mod-Shift-,', run: () => { playMacro(); return true; } },
        { key: 'Mod-e', run: explainCommand },
        { key: 'F12', run: goToObjectCommand },
        { key: 'Mod-l', run: goToObjectCommand },
        { key: 'Mod-y', run: peekObjectCommand },
        { key: 'Mod-i', run: () => { onAiAssistRef.current?.('generate'); return true; } },
        { key: 'Mod-Shift-8', run: expandStarCommand },
        { key: 'Shift-F6', run: renameSymbolCommand },
        { key: 'Mod-Alt-ArrowUp', run: gotoStatement(-1) },
        { key: 'Mod-Alt-ArrowDown', run: gotoStatement(1) },
        { key: 'Mod-Alt-ArrowRight', run: expandSelectionCommand },
        { key: 'Mod-Alt-ArrowLeft', run: shrinkSelectionCommand },
        { key: 'Mod-Alt-Enter', run: runToCursorCommand },
        { key: 'Mod-Alt-;', run: completeStatementCommand },
        { key: 'Mod-Shift-f', run: (view) => { formatDocument(view, engine); return true; } },
        { key: 'Shift-Alt-f', run: (view) => beautifyBlock(view, engine) },
        { key: 'Mod-Alt-f', run: openReplacePanel },
        { key: 'Mod-h', run: openReplacePanel },
        { key: 'Mod-g', run: gotoLine },
        { key: 'Mod-u', run: convertCaseCmd('lower') },
        { key: 'Mod-Shift-u', run: convertCaseCmd('upper') },
        { key: 'Mod-Shift-v', run: pasteHistoryCommand },
        { key: 'Mod-Shift-l', run: selectAllOccurrences },
        { key: 'Shift-Alt-i', run: splitSelectionIntoLines },
        { key: 'Mod-Alt-s', run: sortLinesCmd('asc') },
        { key: 'Mod-Alt-Shift-s', run: sortLinesCmd('desc') },
        { key: 'Mod-Alt-u', run: dedupeLinesCmd() },
        { key: 'Mod-j', run: joinLinesCmd },
        { key: 'Mod-Alt-n', run: insertNumberSequenceCmd() },
        { key: 'Mod-=', run: () => { onZoomRef.current?.(+10); return true; } },
        { key: 'Mod-+', run: () => { onZoomRef.current?.(+10); return true; } },
        { key: 'Mod--', run: () => { onZoomRef.current?.(-10); return true; } },
        { key: 'Mod-0', run: () => { onZoomRef.current?.(0); return true; } },
        { key: 'Mod-d', run: selectNextOccurrence },
        { key: 'Alt-ArrowUp', run: moveLineUp },
        { key: 'Alt-ArrowDown', run: moveLineDown },
        { key: 'Shift-Alt-ArrowUp', run: copyLineUp },
        { key: 'Shift-Alt-ArrowDown', run: copyLineDown },
        { key: 'Shift-Mod-k', run: deleteLine },
        { key: 'Mod-/', run: toggleComment },
        { key: 'Mod-]', run: indentMore },
        { key: 'Mod-[', run: indentLess },
        { key: 'Mod-Shift-\\', run: cursorMatchingBracket },
        { key: 'Mod-\\', run: () => { setSplit(s => !s); return true; } },
        { key: 'Mod-F2', run: (view) => {
          const line = view.state.doc.lineAt(view.state.selection.main.head).number;
          window.dispatchEvent(new CustomEvent('dbgui:bookmark-toggle', { detail: { line } }));
          return true;
        } },
        { key: 'F2', run: (view) => {
          const line = view.state.doc.lineAt(view.state.selection.main.head).number;
          window.dispatchEvent(new CustomEvent('dbgui:bookmark-next', { detail: { line } }));
          return true;
        } },
        { key: 'Shift-F2', run: (view) => {
          const line = view.state.doc.lineAt(view.state.selection.main.head).number;
          window.dispatchEvent(new CustomEvent('dbgui:bookmark-prev', { detail: { line } }));
          return true;
        } },
        { key: 'Mod-.', run: applyQuickFix },
        indentWithTab,
        ...foldKeymap,
        ...defaultKeymap,
        ...historyKeymap,
        ...searchKeymap,
      ]),
      EditorView.theme({
        '&': { height: '100%', fontSize: 'calc(13px * var(--font-scale, 1))' },
        '.cm-scroller': { fontFamily: 'var(--font-mono)', overflow: 'auto' },
        '.cm-content': { padding: '8px 0' },
        '.cm-placeholder': { color: 'var(--text2)' },
      }),
      EditorView.updateListener.of(update => {
        const peer = splitViewRef.current;
        if (!peer || !update.docChanged) return;
        if (update.transactions.some(tr => tr.annotation(splitSync))) return;
        peer.dispatch({ changes: update.changes, annotations: splitSync.of(true) });
      }),
      updateListener,
      EditorView.contentAttributes.of({ 'data-placeholder': placeholder ?? '' }),
    ];

    const restoreHist = initialHistoryRef.current;
    let state: EditorState;
    if (restoreHist != null) {
      try {
        state = EditorState.fromJSON(
          { doc: initialValue, history: restoreHist },
          { extensions: editorExtensions },
          { history: historyField },
        );
      } catch {
        state = EditorState.create({ doc: initialValue, extensions: editorExtensions });
      }
    } else {
      state = EditorState.create({ doc: initialValue, extensions: editorExtensions });
    }

    const view = new EditorView({ state, parent: containerRef.current });
    viewRef.current = view;
    const restoreEditor = initialEditorStateRef.current;
    if (restoreEditor) {
      const length = view.state.doc.length;
      view.dispatch({
        selection: {
          anchor: Math.min(restoreEditor.anchor, length),
          head: Math.min(restoreEditor.head, length),
        },
        effects: restoreEditor.folds
          .filter(range => range.to <= length && range.from < range.to)
          .map(range => foldEffect.of(range)),
      });
      view.scrollDOM.scrollTop = restoreEditor.scrollTop;
      view.scrollDOM.scrollLeft = restoreEditor.scrollLeft;
    }
    view.scrollDOM.addEventListener('scroll', reportEditorState, { passive: true });

    if (hintsRef.current && initialValue.trim()) {
      const ctxNow = diagContextRef.current?.(initialValue) ?? emptyDiagContext();
      view.dispatch({ effects: setDiagnostics.of(diagnose(initialValue, ctxNow, sqlDelimiter())) });
    }

    return () => {
      window.clearTimeout(diagTimerRef.current);
      window.clearTimeout(symTimerRef.current);
      window.clearTimeout(historyTimerRef.current);
      window.clearTimeout(editorStateTimerRef.current);
      window.clearTimeout(sigTimerRef.current);
      window.clearTimeout(killTimerRef.current);
      view.scrollDOM.removeEventListener('scroll', reportEditorState);
      if (onEditorStateChangeRef.current && viewRef.current) {
        onEditorStateChangeRef.current(captureEditorState());
      }
      if (onHistoryChangeRef.current) {
        try {
          onHistoryChangeRef.current(view.state.toJSON({ history: historyField }).history);
        } catch { /* best-effort */ }
      }
      view.destroy();
      viewRef.current = null;
      runCmdRef.current = null;
      runBareCmdRef.current = null;
      explainCmdRef.current = null;
    };
    // Only run once on mount
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [engine]);

  useEffect(() => {
    if (!runNowRef) return;
    runNowRef.current = () => { if (viewRef.current) runCmdRef.current?.(viewRef.current); };
    return () => { runNowRef.current = null; };
  }, [runNowRef]);

  useEffect(() => {
    if (!runBareNowRef) return;
    runBareNowRef.current = () => { if (viewRef.current) runBareCmdRef.current?.(viewRef.current); };
    return () => { runBareNowRef.current = null; };
  }, [runBareNowRef]);

  useEffect(() => {
    if (!explainNowRef) return;
    explainNowRef.current = () => { if (viewRef.current) explainCmdRef.current?.(viewRef.current); };
    return () => { explainNowRef.current = null; };
  }, [explainNowRef]);

  // Split view: build/tear down the second pane.
  useEffect(() => {
    if (!split) return;
    const primary = viewRef.current;
    const host = secondaryRef.current;
    if (!primary || !host) return;

    const secondary = createSecondarySplitView({
      primary,
      host,
      engine,
      hintsEnabled: hintsRef.current,
      wrap,
      zoom,
      readOnly,
      completionSource: makeCompletionSource(schemaCompletionsRef.current),
      compartments: {
        cursor: cursorCompartment2.current,
        hints: hintsCompartment2.current,
        wrap: wrapCompartment2.current,
        zoom: zoomCompartment2.current,
        readOnly: readOnlyCompartment2.current,
      },
      getPrimary: () => viewRef.current,
      onRun: (q, from, opts) => onRunRef.current(q, from, opts),
      onCloseSplit: () => setSplit(false),
    });
    splitViewRef.current = secondary;

    return () => {
      splitViewRef.current = null;
      secondary.destroy();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [split, engine, makeCompletionSource]);

  useEffect(() => {
    splitViewRef.current?.dispatch({
      effects: wrapCompartment2.current.reconfigure(wrap ? EditorView.lineWrapping : []),
    });
  }, [wrap]);

  useEffect(() => {
    splitViewRef.current?.dispatch({
      effects: zoomCompartment2.current.reconfigure(EditorView.theme({ '&': { fontSize: `${zoom}%` } })),
    });
  }, [zoom]);

  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    view.dispatch({ effects: setStatementRuns.of(statementRuns ?? []) });
  }, [statementRuns]);

  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    view.dispatch({
      effects: completionsCompartment.current.reconfigure(
        hintsRef.current
          ? autocompletion({ override: [makeCompletionSource(schemaCompletions)] })
          : [],
      ),
    });
  }, [schemaCompletions, makeCompletionSource]);

  useEffect(() => {
    if (!insertTextRef) return;
    insertTextRef.current = (text: string) => {
      const view = viewRef.current;
      if (!view) return;
      const { from, to } = view.state.selection.main;
      view.dispatch({
        changes: { from, to, insert: text },
        selection: { anchor: from + text.length },
      });
      view.focus();
    };
    return () => { if (insertTextRef) insertTextRef.current = null; };
  }, [insertTextRef]);

  useEffect(() => {
    if (!killReplaceRef) return;
    killReplaceRef.current = (text: string) => {
      const view = viewRef.current;
      if (!view) return;
      const caret = view.state.selection.main.head;
      const trigger = parseKillTrigger(view.state.doc.sliceString(0, caret));
      const from = trigger ? trigger.from : caret;
      view.dispatch({
        changes: { from, to: caret, insert: text },
        selection: { anchor: from + text.length },
      });
      view.focus();
    };
    return () => { if (killReplaceRef) killReplaceRef.current = null; };
  }, [killReplaceRef]);

  const toggleWrap = useCallback(() => {
    setWrap(prev => {
      const next = !prev;
      localStorage.setItem(WRAP_KEY, next ? '1' : '0');
      window.dispatchEvent(new CustomEvent('dbgui:prefs-changed', { detail: { key: WRAP_KEY } }));
      viewRef.current?.dispatch({
        effects: wrapCompartment.current.reconfigure(next ? EditorView.lineWrapping : []),
      });
      return next;
    });
  }, []);

  useEffect(() => {
    viewRef.current?.dispatch({
      effects: invisiblesCompartment.current.reconfigure(
        showInvisibles
          ? [highlightWhitespace(), highlightTrailingWhitespace(), indentGuides()]
          : []),
    });
  }, [showInvisibles]);

  const wasReadOnlyRef = useRef(readOnly);
  const focusBeforeLockRef = useRef<'primary' | 'secondary' | null>(null);
  useEffect(() => {
    const wasReadOnly = wasReadOnlyRef.current;
    if (readOnly && !wasReadOnly) {
      focusBeforeLockRef.current = splitViewRef.current?.hasFocus
        ? 'secondary' : viewRef.current?.hasFocus ? 'primary' : null;
    }
    viewRef.current?.dispatch({
      effects: readOnlyCompartment.current.reconfigure(
        readOnly ? [EditorState.readOnly.of(true), EditorView.editable.of(false)] : []),
    });
    splitViewRef.current?.dispatch({
      effects: readOnlyCompartment2.current.reconfigure(
        readOnly ? [EditorState.readOnly.of(true), EditorView.editable.of(false)] : []),
    });
    wasReadOnlyRef.current = readOnly;
    if (wasReadOnly && !readOnly && restoreFocusOnEditable && activeRef.current) {
      const frame = requestAnimationFrame(() => {
        const view = focusBeforeLockRef.current === 'secondary'
          ? splitViewRef.current ?? viewRef.current : viewRef.current;
        view?.focus();
        focusBeforeLockRef.current = null;
      });
      return () => cancelAnimationFrame(frame);
    }
  }, [readOnly, restoreFocusOnEditable]);

  useEffect(() => {
    const go = () => {
      if (!activeRef.current) return;
      const v = viewRef.current; if (v) { gotoLine(v); v.focus(); }
    };
    window.addEventListener('dbgui:goto-line-dialog', go);
    return () => window.removeEventListener('dbgui:goto-line-dialog', go);
  }, []);

  useEffect(() => {
    const go = (e: Event) => {
      const d = (e as CustomEvent<{ line: number; tabId?: number | string }>).detail;
      const target = d?.tabId;
      if (target !== undefined ? target !== tabIdRef.current : !activeRef.current) return;
      const n = d?.line;
      const v = viewRef.current;
      if (!v || !n) return;
      const line = v.state.doc.line(Math.max(1, Math.min(v.state.doc.lines, n)));
      v.dispatch({
        selection: { anchor: line.from },
        effects: EditorView.scrollIntoView(line.from, { y: 'center' }),
      });
      v.focus();
    };
    window.addEventListener('dbgui:goto-line-number', go);
    return () => window.removeEventListener('dbgui:goto-line-number', go);
  }, []);

  useEffect(() => {
    viewRef.current?.dispatch({
      effects: zoomCompartment.current.reconfigure(
        EditorView.theme({ '&': { fontSize: `${zoom}%` } })),
    });
  }, [zoom]);

  useEffect(() => {
    const onPrefs = (e: Event) => {
      const view = viewRef.current;
      if (!view) return;
      const key = (e as CustomEvent<{ key: string }>).detail?.key;
      if (key === PREFS.editorMinimap.key) {
        view.dispatch({
          effects: minimapCompartment.current.reconfigure(
            (minimapPropRef.current ?? getPref(PREFS.editorMinimap)) ? minimap() : []),
        });
        return;
      }
      if (key === PREFS.editorRulers.key) {
        view.dispatch({
          effects: rulersCompartment.current.reconfigure(rulers(getPref(PREFS.editorRulers))),
        });
        return;
      }
      if (key === PREFS.editorChangeBars.key) {
        view.dispatch({
          effects: changeBarsCompartment.current.reconfigure(
            getPref(PREFS.editorChangeBars) ? changeBars(changeBarsBaselineRef.current) : []),
        });
        return;
      }
      if (CURSOR_PREF_KEYS.includes(key)) {
        view.dispatch({
          effects: cursorCompartment.current.reconfigure(editorCursorExtension()),
        });
        splitViewRef.current?.dispatch({
          effects: cursorCompartment2.current.reconfigure(editorCursorExtension()),
        });
        return;
      }
      if (key === PREFS.editorKeywordCase.key || key === PREFS.sqlDelimiter.key) {
        view.dispatch({
          effects: completionsCompartment.current.reconfigure(
            hintsRef.current
              ? autocompletion({ override: [makeCompletionSource(schemaCompletionsRef.current)] })
              : []),
        });
        return;
      }
      if (key === PREFS.editorHints.key) {
        const on = getPref(PREFS.editorHints);
        hintsRef.current = on;
        view.dispatch({
          effects: [
            hintsCompartment.current.reconfigure(on ? hintExtensionsRef.current : []),
            completionsCompartment.current.reconfigure(
              on ? autocompletion({ override: [makeCompletionSource(schemaCompletionsRef.current)] }) : []),
          ],
        });
        splitViewRef.current?.dispatch({
          effects: hintsCompartment2.current.reconfigure(
            on ? autocompletion({ override: [makeCompletionSource(schemaCompletionsRef.current)] }) : []),
        });
        if (!on) {
          view.dispatch({ effects: setDiagnostics.of([]) });
          onDiagnosticsRef.current?.({ errors: 0, warnings: 0, infos: 0 });
          setSignature(null);
        }
        return;
      }
    };
    window.addEventListener('dbgui:prefs-changed', onPrefs);
    return () => window.removeEventListener('dbgui:prefs-changed', onPrefs);
  }, [makeCompletionSource]);

  useEffect(() => {
    const on = () => { if (activeRef.current) toggleWrap(); };
    window.addEventListener('dbgui:toggle-wrap', on);
    return () => window.removeEventListener('dbgui:toggle-wrap', on);
  }, [toggleWrap]);

  useEffect(() => {
    const on = (e: Event) => {
      const target = (e as CustomEvent<{ tabId?: number | string }>).detail?.tabId;
      if (target !== undefined ? target !== tabIdRef.current : !activeRef.current) return;
      if (viewRef.current) formatDocument(viewRef.current, engine);
    };
    window.addEventListener('dbgui:format-sql', on);
    return () => window.removeEventListener('dbgui:format-sql', on);
  }, [engine]);

  useEffect(() => {
    const on = (e: Event) => {
      const view = viewRef.current;
      const detail = (e as CustomEvent<{ line: number; tabId?: number | string }>).detail;
      const targetTab = detail?.tabId;
      if (targetTab !== undefined ? targetTab !== tabIdRef.current : !activeRef.current) return;
      const line = detail?.line;
      if (!view || typeof line !== 'number') return;
      const total = view.state.doc.lines;
      const target = view.state.doc.line(Math.max(1, Math.min(total, line)));
      view.dispatch({
        selection: { anchor: target.from },
        effects: EditorView.scrollIntoView(target.from, { y: 'center' }),
      });
      view.focus();
    };
    window.addEventListener('dbgui:goto-line', on);
    return () => window.removeEventListener('dbgui:goto-line', on);
  }, []);

  useEffect(() => {
    const on = (e: Event) => {
      const view = viewRef.current;
      const detail = (e as CustomEvent<{ sql: string; tabId?: number | string }>).detail;
      const target = detail?.tabId;
      if (target !== undefined ? target !== tabIdRef.current : !activeRef.current) return;
      const sqlText = detail?.sql;
      if (!view || typeof sqlText !== 'string') return;
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: sqlText },
        selection: { anchor: Math.min(sqlText.length, view.state.selection.main.head) },
      });
      view.focus();
    };
    window.addEventListener('dbgui:replace-sql', on);
    return () => window.removeEventListener('dbgui:replace-sql', on);
  }, []);

  useEffect(() => {
    const on = (e: Event) => {
      const view = viewRef.current;
      const d = (e as CustomEvent<{ from: number; to: number; tabId?: number | string }>).detail;
      const target = d?.tabId;
      if (target !== undefined ? target !== tabIdRef.current : !activeRef.current) return;
      if (!view || !d) return;
      const max = view.state.doc.length;
      const from = Math.max(0, Math.min(max, d.from));
      const to = Math.max(from, Math.min(max, d.to));
      view.dispatch({
        selection: { anchor: from, head: to },
        effects: EditorView.scrollIntoView(from, { y: 'center' }),
        scrollIntoView: false,
      });
      view.focus();
    };
    window.addEventListener('dbgui:goto-range', on);
    return () => window.removeEventListener('dbgui:goto-range', on);
  }, []);

  return (
    <>
      {signature && <SignatureBar signature={signature} />}
      <div ref={shellRef} className="sqled-split-shell">
        {recording && (
          <div
            className="sqled-macro-rec"
            title="Recording macro — press the record shortcut again to stop"
            style={{
              position: 'absolute', top: 4, right: 44, zIndex: 5,
              display: 'flex', alignItems: 'center', gap: 4,
              fontSize: 'calc(11px * var(--font-scale, 1))', fontWeight: 600, letterSpacing: 0.5,
              color: '#e5484d', pointerEvents: 'none', userSelect: 'none',
            }}
          >
            <span style={{
              width: 8, height: 8, borderRadius: '50%',
              background: '#e5484d', display: 'inline-block',
            }} />
            REC
          </div>
        )}
        <div
          ref={containerRef}
          className="cm-editor-wrap"
          style={{ flexGrow: split ? splitRatio : 1, flexBasis: 0, minWidth: 0 }}
          onContextMenu={e => {
            e.preventDefault();
            const view = viewRef.current;
            const onMarker = view
              && (e.target as HTMLElement).closest?.('.cm-run-marker')
              && e.target !== view.contentDOM;
            if (view && onMarker) {
              const pos = view.posAtCoords({ x: e.clientX, y: e.clientY });
              const marker = pos != null ? markerMap(view).get(view.state.doc.lineAt(pos).from) : undefined;
              if (pos != null && marker) {
                const doc = view.state.doc;
                const lineFrom = doc.lineAt(pos).from;
                const idx = runStatementIndexAt(view, lineFrom, marker);
                if (idx >= 0) {
                  const stmts = splitDoc(doc, sqlDelimiter()).filter(x => x.text.trim());
                  setRunMenu({ x: e.clientX, y: e.clientY, sql: stmts[idx].text, from: stmts[idx].from, run: marker.run, idx });
                  return;
                }
              }
            }
            const sel = view?.state.selection.main;
            setHasSelection(!(sel?.empty ?? true));
            if (view && sel) {
              const text = sel.empty
                ? (statementAtCaret(view.state.doc.toString(), sel.head, sqlDelimiter())?.text ?? '')
                : view.state.sliceDoc(sel.from, sel.to);
              setCanTransformSelect(parseSelect(text) != null);
            } else {
              setCanTransformSelect(false);
            }
            setMenu({ x: e.clientX, y: e.clientY });
          }}
        />
        {split && (
          <div
            className="sqled-split-divider"
            title="Drag to resize · double-click to reset"
            onPointerDown={startDividerDrag}
            onDoubleClick={() => setSplitRatio(0.5)}
          />
        )}
        {split && (
          <div
            ref={secondaryRef}
            className="cm-editor-wrap"
            style={{ flexGrow: 1 - splitRatio, flexBasis: 0, minWidth: 0 }}
          />
        )}
        <button
          type="button"
          className="sqled-split-toggle"
          aria-pressed={split}
          title={`${split ? 'Close split editor' : 'Split editor'}   ${SPLIT_SC}`}
          onClick={() => setSplit(s => !s)}
        >{split ? '⬌✕' : '⬌'}</button>
      </div>
      <EditorOverlays
        engine={engine}
        menu={menu}
        hasSelection={hasSelection}
        canTransformSelect={canTransformSelect}
        wrap={wrap}
        paste={paste}
        runMenu={runMenu}
        actionsOpen={actionsState.open}
        recording={recording}
        macroSteps={actionsState.macroSteps}
        aiUnavailableReason={aiUnavailableReason}
        availableCommandIds={actionsState.availableIds}
        onCloseMenu={() => setMenu(null)}
        onRunCommandId={id => { editorCommandsRef.current[id]?.(); }}
        onDispatchCommand={dispatchCommand}
        onRunCmCmd={runCmd}
        onFormatDoc={() => { if (viewRef.current) formatDocument(viewRef.current, engine); }}
        onToggleWrap={toggleWrap}
        onOpenPasteHistory={(x, y, items) => setPaste({ x, y, items })}
        onInsertClip={insertClip}
        onClosePaste={() => setPaste(null)}
        onCloseRunMenu={() => setRunMenu(null)}
        onCloseActions={() => setActionsState(s => ({ ...s, open: false }))}
      />
    </>
  );
}
