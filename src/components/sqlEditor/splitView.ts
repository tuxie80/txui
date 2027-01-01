import {
  EditorView,
  keymap,
  highlightActiveLine,
  rectangularSelection,
  crosshairCursor,
  scrollPastEnd,
} from '@codemirror/view';
import { EditorState, Compartment } from '@codemirror/state';
import {
  defaultKeymap,
  history,
  historyKeymap,
  indentWithTab,
  cursorMatchingBracket,
} from '@codemirror/commands';
import { sql } from '@codemirror/lang-sql';
import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  acceptCompletion,
  type CompletionSource,
} from '@codemirror/autocomplete';
import { bracketMatching, indentOnInput, foldGutter, codeFolding, foldKeymap } from '@codemirror/language';
import { searchKeymap, highlightSelectionMatches, search } from '@codemirror/search';
import { appEditorTheme } from '../../utils/editorTheme';
import { statementAtCaret } from '../../utils/sqlSplit';
import { getPref, PREFS, sqlDelimiter } from '../../store/preferences';
import type { Engine } from '../../types';
import { editorCursorExtension } from '../editorCursor';
import { searchCountBadge } from '../searchBadge';
import { DIALECT } from './formatting';
import { selectionLineNumbers, splitSync } from './extensions';

export interface SplitViewConfig {
  primary: EditorView;
  host: HTMLElement;
  engine: Engine;
  hintsEnabled: boolean;
  wrap: boolean;
  zoom: number;
  readOnly: boolean;
  completionSource: CompletionSource;
  compartments: {
    cursor: Compartment;
    hints: Compartment;
    wrap: Compartment;
    zoom: Compartment;
    readOnly: Compartment;
  };
  getPrimary: () => EditorView | null;
  onRun: (sql: string, from?: number, opts?: { noResults?: boolean }) => void;
  onCloseSplit: () => void;
}

/**
 * Create the secondary EditorView for split-editor mode, synced bidirectionally
 * with the primary view via the `splitSync` annotation.
 */
export function createSecondarySplitView({
  primary,
  host,
  engine,
  hintsEnabled,
  wrap,
  zoom,
  readOnly,
  completionSource,
  compartments,
  getPrimary,
  onRun,
  onCloseSplit,
}: SplitViewConfig): EditorView {
  const sqlLang = sql({
    dialect: DIALECT[engine],
    upperCaseKeywords: getPref(PREFS.editorKeywordCase) === 'upper',
  });

  const state = EditorState.create({
    doc: primary.state.doc,
    selection: primary.state.selection,
    extensions: [
      EditorState.allowMultipleSelections.of(true),
      rectangularSelection(),
      crosshairCursor(),
      selectionLineNumbers,
      highlightActiveLine(),
      foldGutter(),
      codeFolding(),
      bracketMatching(),
      closeBrackets(),
      sqlLang.language.data.of({
        closeBrackets: { brackets: ['(', '[', '{', "'", '"', ...(engine === 'mysql' ? ['`'] : [])] },
      }),
      indentOnInput(),
      search({ top: true }),
      searchCountBadge,
      highlightSelectionMatches(),
      history(),
      appEditorTheme,
      compartments.cursor.of(editorCursorExtension()),
      sqlLang,
      compartments.hints.of(
        hintsEnabled
          ? autocompletion({ override: [completionSource] })
          : []),
      compartments.wrap.of(wrap ? EditorView.lineWrapping : []),
      compartments.zoom.of(EditorView.theme({ '&': { fontSize: `${zoom}%` } })),
      compartments.readOnly.of(
        readOnly ? [EditorState.readOnly.of(true), EditorView.editable.of(false)] : []),
      scrollPastEnd(),
      keymap.of([
        { key: 'Tab', run: acceptCompletion },
        ...closeBracketsKeymap,
        { key: 'Mod-Enter', run: (v) => {
          const sel = v.state.selection.main;
          const content = v.state.doc.toString();
          const stmt = sel.empty ? statementAtCaret(content, sel.head, sqlDelimiter()) : null;
          const q = (sel.empty
            ? (stmt?.text ?? content)
            : content.slice(sel.from, sel.to)).trim();
          onRun(q, sel.empty ? sel.head : sel.from);
          return true;
        } },
        { key: 'Mod-Alt-Shift-Enter', run: (v) => {
          const sel = v.state.selection.main;
          const content = v.state.doc.toString();
          const q = (sel.empty ? content : content.slice(sel.from, sel.to)).trim();
          if (q) onRun(q, sel.empty ? undefined : sel.from, { noResults: true });
          return true;
        } },
        { key: 'Mod-Shift-Enter', run: (v) => { onRun(v.state.doc.toString().trim()); return true; } },
        { key: 'F9', run: (v) => {
          const sel = v.state.selection.main;
          const content = v.state.doc.toString();
          const q = (sel.empty ? content : content.slice(sel.from, sel.to)).trim();
          if (q) onRun(q, sel.empty ? undefined : sel.from, { noResults: true });
          return true;
        } },
        { key: 'Mod-\\', run: () => { onCloseSplit(); return true; } },
        { key: 'Mod-Shift-\\', run: cursorMatchingBracket },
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
      }),
    ],
  });

  const secondary = new EditorView({
    state,
    parent: host,
    dispatchTransactions: (trs, view) => {
      view.update(trs);
      if (trs.some(tr => tr.annotation(splitSync))) return;
      const primaryNow = getPrimary();
      if (!primaryNow) return;
      for (const tr of trs) {
        if (!tr.changes.empty) {
          primaryNow.dispatch({ changes: tr.changes, annotations: splitSync.of(true) });
        }
      }
    },
  });
  secondary.focus();
  return secondary;
}
