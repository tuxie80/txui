import {
  EditorView,
  Decoration,
  gutter,
  GutterMarker,
  ViewPlugin,
  WidgetType,
  type DecorationSet,
  type ViewUpdate,
} from '@codemirror/view';
import {
  EditorState,
  StateField,
  StateEffect,
  Annotation,
  type Text,
} from '@codemirror/state';
import type { Diagnostic } from '../../utils/sqlDiagnostics';
import { firstCodeOffset } from '../../utils/sqlSplit';
import { insertValueHints } from '../../utils/insertHints';
import { fmtDurationCompact } from '../../utils/fmtDuration';
import {
  nextRunTick,
  runStamp,
  spinnerFrame,
  tickElapsed,
  timingLine,
  type RunTick,
} from '../../utils/runMarkers';
import { selectedLineNumbers } from '../../utils/selectionLines';
import type { SymbolRefs } from '../../utils/symbolRefs';
import { todoMarkers } from '../../utils/todoMarkers';
import { copyToClipboard } from '../../utils/exportersIo';
import { sqlDelimiter } from '../../store/preferences';
import {
  setStatementRuns,
  statementRunsField,
  setRunTick,
  runElapsedField,
  type StatementRun,
} from '../editorRunMarkers';
import { splitDoc, stmtAtIn } from './formatting';

/**
 * Split view (Editor §5.7). Tags a forwarded transaction so the peer applies
 * it without echoing it straight back.
 */
export const splitSync = Annotation.define<boolean>();

// ── Current-statement highlight (statement-at-caret is what ⌘↵ runs) ────────

const stmtMark = Decoration.mark({ class: 'cm-cur-stmt' });

function computeStmtDeco(state: EditorState): DecorationSet {
  const sel = state.selection.main;
  if (!sel.empty) return Decoration.none;
  const stmts = splitDoc(state.doc, sqlDelimiter());
  if (stmts.length <= 1) return Decoration.none;
  const s = stmtAtIn(stmts, sel.head);
  if (!s || s.to <= s.from) return Decoration.none;
  return Decoration.set([stmtMark.range(s.from, s.to)]);
}

export const currentStmtField = StateField.define<DecorationSet>({
  create: computeStmtDeco,
  update(deco, tr) {
    if (tr.docChanged || tr.selection) return computeStmtDeco(tr.state);
    return deco;
  },
  provide: f => EditorView.decorations.from(f),
});

// ── Live diagnostics (squiggles) ─────────────────────────────────────────────

export const setDiagnostics = StateEffect.define<Diagnostic[]>();

const diagMark: Record<string, Decoration> = {
  error:   Decoration.mark({ class: 'cm-diag cm-diag-error' }),
  warning: Decoration.mark({ class: 'cm-diag cm-diag-warning' }),
  info:    Decoration.mark({ class: 'cm-diag cm-diag-info' }),
};

export interface DiagState {
  list: Diagnostic[];
  deco: DecorationSet;
}

export const diagnosticsField = StateField.define<DiagState>({
  create: () => ({ list: [], deco: Decoration.none }),
  update(value, tr) {
    let next = value;
    for (const e of tr.effects) {
      if (!e.is(setDiagnostics)) continue;
      const len = tr.state.doc.length;
      const list = e.value.filter(d => d.from >= 0 && d.to <= len && d.to > d.from);
      next = {
        list,
        deco: Decoration.set(
          list.map(d => (diagMark[d.severity] ?? diagMark.info).range(d.from, d.to)), true),
      };
    }
    if (next === value && tr.docChanged) {
      return { list: value.list, deco: value.deco.map(tr.changes) };
    }
    return next;
  },
  provide: f => EditorView.decorations.from(f, v => v.deco),
});

// ── Per-statement run markers gutter ─────────────────────────────────────────

export class RunMarker extends GutterMarker {
  readonly run: StatementRun;
  readonly elapsed?: number;
  readonly statementIndex?: number;
  constructor(run: StatementRun, elapsed?: number, statementIndex?: number) {
    super();
    this.run = run;
    this.elapsed = elapsed;
    this.statementIndex = statementIndex;
  }
  override eq(other: RunMarker) {
    return other.run.status === this.run.status
      && other.run.ms === this.run.ms
      && other.elapsed === this.elapsed
      && other.statementIndex === this.statementIndex
      && other.run.hasPlan === this.run.hasPlan
      && other.run.stats?.runs === this.run.stats?.runs
      && other.run.stats?.p95Ms === this.run.stats?.p95Ms;
  }
  override toDOM() {
    const el = document.createElement('span');
    el.className = `cm-run-marker cm-run-${this.run.status}`;
    el.dataset.tipPersistent = 'true';
    const stamp = this.run.startedAt != null ? `${runStamp(this.run.startedAt)} ` : '';
    const tip = [this.run.ms != null
      ? `${stamp}${this.run.status} · ${this.run.ms} ms`
      : `${stamp}${this.run.status}`];
    if (this.run.stats) {
      tip.push(`ran ${this.run.stats.runs}× in history · p95 ${fmtDurationCompact(this.run.stats.p95Ms)}`);
    }
    if (this.run.hasPlan) tip.push('plan available — right-click → Open plan');
    if ((this.run.status === 'ok' || this.run.status === 'error') && this.run.ms != null) {
      tip.push('Click to copy timestamp + statement');
    }
    el.title = tip.join('\n');
    if (this.run.status === 'ok' || this.run.status === 'error') {
      const chip = document.createElement('span');
      chip.className = 'cm-run-chip';
      el.appendChild(chip);
      if (this.run.ms != null) {
        const ms = document.createElement('span');
        ms.className = 'cm-run-ms';
        ms.textContent = fmtDurationCompact(this.run.ms);
        el.appendChild(ms);
      }
      if (this.run.hasPlan) {
        const plan = document.createElement('span');
        plan.className = 'cm-run-plan';
        plan.textContent = '▦';
        el.appendChild(plan);
      }
      return el;
    }
    if (this.run.status === 'running') {
      const spin = document.createElement('span');
      spin.className = 'cm-run-spinner';
      spin.textContent = spinnerFrame(this.elapsed ?? 0);
      el.appendChild(spin);
      const ms = document.createElement('span');
      ms.className = 'cm-run-ms';
      ms.textContent = fmtDurationCompact(this.elapsed ?? 0);
      el.appendChild(ms);
      return el;
    }
    el.textContent = '·';
    return el;
  }
}

const TICK_MS = 125;

export const runTickerPlugin = ViewPlugin.fromClass(class {
  tick: RunTick | null = null;
  timer: number | undefined;

  update(update: ViewUpdate) {
    const next = nextRunTick(this.tick, update.state.field(statementRunsField), Date.now());
    if (next === this.tick) return;
    const wasRunning = this.tick !== null;
    this.tick = next;
    if (next === null) { this.stop(); return; }
    if (!wasRunning) this.start(update.view);
    const view = update.view;
    window.setTimeout(() => {
      if (this.tick === next) view.dispatch({ effects: setRunTick.of(0) });
    }, 0);
  }

  start(view: EditorView) {
    this.stop();
    this.timer = window.setInterval(() => {
      const t = this.tick;
      if (!t) { this.stop(); return; }
      view.dispatch({ effects: setRunTick.of(tickElapsed(t, Date.now())) });
    }, TICK_MS);
  }

  stop() {
    if (this.timer !== undefined) { window.clearInterval(this.timer); this.timer = undefined; }
  }

  destroy() { this.stop(); }
});

const runMarkersByLine = new WeakMap<readonly StatementRun[], { doc: Text; map: Map<number, RunMarker> }>();

export function markerMap(view: EditorView): Map<number, RunMarker> {
  const runs = view.state.field(statementRunsField);
  const doc = view.state.doc;
  const ticking = runs.some(r => r.status === 'running');
  if (!ticking) {
    const cached = runMarkersByLine.get(runs);
    if (cached && cached.doc === doc) return cached.map;
  }
  const elapsed = view.state.field(runElapsedField, false) ?? 0;
  const map = new Map<number, RunMarker>();
  if (runs.length > 0) {
    const text = doc.toString();
    const stmts = splitDoc(doc, sqlDelimiter()).filter(x => x.text.trim());
    for (let i = 0; i < stmts.length && i < runs.length; i++) {
      if (runs[i].status === 'skipped') continue;
      const anchor = runs[i].at;
      const at = Math.min(text.length, anchor === undefined
        ? firstCodeOffset(stmts[i])
        : Math.max(stmts[i].from, Math.min(stmts[i].to, anchor)));
      map.set(doc.lineAt(at).from,
        new RunMarker(runs[i], runs[i].status === 'running' ? elapsed : undefined, i));
    }
  }
  if (!ticking) runMarkersByLine.set(runs, { doc, map });
  return map;
}

export function runStatementIndexAt(view: EditorView, lineFrom: number, marker?: RunMarker): number {
  if (marker?.statementIndex !== undefined) return marker.statementIndex;
  const doc = view.state.doc;
  const stmts = splitDoc(doc, sqlDelimiter()).filter(x => x.text.trim());
  return stmts.findIndex(s =>
    doc.lineAt(Math.min(doc.length, firstCodeOffset(s))).from === lineFrom);
}

export const statementGutter = gutter({
  class: 'cm-run-gutter',
  lineMarker(view, line) {
    if (view.state.field(statementRunsField).length === 0) return null;
    return markerMap(view).get(line.from) ?? null;
  },
  initialSpacer: () => new RunMarker({ status: 'skipped' }),
  lineMarkerChange: (update) =>
    update.transactions.some(tr =>
      tr.effects.some(e => e.is(setStatementRuns) || e.is(setRunTick))),
  domEventHandlers: {
    click(view, line, event) {
      const marker = markerMap(view).get(line.from);
      if (!marker) return false;
      const idx = runStatementIndexAt(view, line.from, marker);
      if (idx < 0) return false;
      if ((event.target as HTMLElement).closest?.('.cm-run-plan')) {
        if (!marker.run.hasPlan) return false;
        window.dispatchEvent(new CustomEvent('dbgui:open-plan', { detail: { idx } }));
        return true;
      }
      const stmts = splitDoc(view.state.doc, sqlDelimiter()).filter(x => x.text.trim());
      const proof = stmts[idx] ? timingLine(marker.run, stmts[idx].text) : null;
      if (!proof) return false;
      void copyToClipboard(proof);
      return true;
    },
  },
});

// ── Line numbers with selection coverage ─────────────────────────────────────

class LineNoMarker extends GutterMarker {
  readonly text: string;
  override readonly elementClass: string;
  constructor(text: string, elementClass: string) {
    super();
    this.text = text;
    this.elementClass = elementClass;
  }
  override eq(other: LineNoMarker) {
    return other.text === this.text && other.elementClass === this.elementClass;
  }
  override toDOM() {
    const el = document.createElement('div');
    el.textContent = this.text;
    return el;
  }
}

const LINE_MARKER_CACHE_CAP = 4096;
const lineNoMarkerCache = new Map<string, LineNoMarker>();
function lineNoMarker(text: string, elementClass: string): LineNoMarker {
  const key = `${elementClass}·${text}`;
  let m = lineNoMarkerCache.get(key);
  if (!m) {
    if (lineNoMarkerCache.size >= LINE_MARKER_CACHE_CAP) lineNoMarkerCache.clear();
    m = new LineNoMarker(text, elementClass);
    lineNoMarkerCache.set(key, m);
  }
  return m;
}

const litLinesCache = new WeakMap<EditorState, ReadonlySet<number>>();
function litLines(state: EditorState): ReadonlySet<number> {
  let s = litLinesCache.get(state);
  if (!s) {
    s = selectedLineNumbers(state.doc.toString(), state.selection.ranges);
    litLinesCache.set(state, s);
  }
  return s;
}

export const selectionLineNumbers = gutter({
  class: 'cm-lineNumbers',
  lineMarker(view, line) {
    const n = view.state.doc.lineAt(line.from).number;
    const lit = litLines(view.state);
    if (lit.size > 0) {
      return lineNoMarker(String(n), lit.has(n) ? 'cm-selLineGutter' : '');
    }
    const heads = new Set<number>();
    for (const r of view.state.selection.ranges) {
      heads.add(view.state.doc.lineAt(r.head).number);
    }
    return lineNoMarker(String(n), heads.has(n) ? 'cm-activeLineGutter' : '');
  },
  lineMarkerChange: (update) => update.docChanged || update.selectionSet || update.viewportChanged,
  initialSpacer: () => lineNoMarker('8888', ''),
});

// ── INSERT … VALUES inlay hints ──────────────────────────────────────────────

class InsertHintWidget extends WidgetType {
  readonly label: string;
  constructor(label: string) { super(); this.label = label; }
  override eq(other: InsertHintWidget) { return other.label === this.label; }
  override toDOM() {
    const el = document.createElement('span');
    el.className = 'cm-insert-hint';
    el.textContent = this.label;
    return el;
  }
}

export const insertHintsPlugin = ViewPlugin.fromClass(class {
  decorations: DecorationSet;
  hintDoc: Text | null = null;
  hints: { pos: number; label: string }[] = [];

  constructor(view: EditorView) { this.decorations = this.build(view); }

  update(update: ViewUpdate) {
    if (update.docChanged || update.viewportChanged) {
      this.decorations = this.build(update.view);
    }
  }

  build(view: EditorView): DecorationSet {
    if (view.state.doc !== this.hintDoc) {
      this.hintDoc = view.state.doc;
      this.hints = insertValueHints(view.state.doc.toString(), sqlDelimiter());
    }
    if (this.hints.length === 0) return Decoration.none;
    const widgets = this.hints
      .filter(h => view.visibleRanges.some(r => h.pos >= r.from && h.pos <= r.to))
      .map(h => Decoration.widget({ widget: new InsertHintWidget(h.label), side: -1 }).range(h.pos));
    return Decoration.set(widgets);
  }
}, { decorations: v => v.decorations });

// ── Semantic symbol reference highlight ──────────────────────────────────────

const symbolRefMark = Decoration.mark({ class: 'cm-symbol-ref' });
const symbolDefMark = Decoration.mark({ class: 'cm-symbol-def' });
export const setSymbolRefs = StateEffect.define<SymbolRefs | null>();

export const symbolRefsField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(deco, tr) {
    if (tr.docChanged) deco = deco.map(tr.changes);
    for (const e of tr.effects) {
      if (!e.is(setSymbolRefs)) continue;
      const v = e.value;
      deco = !v || v.refs.length === 0 ? Decoration.none : Decoration.set([
        ...v.refs.map(r => symbolRefMark.range(r.from, r.to)),
        ...(v.def ? [symbolDefMark.range(v.def.from, v.def.to)] : []),
      ], true);
    }
    return deco;
  },
  provide: f => EditorView.decorations.from(f),
});

// ── TODO / FIXME markers ─────────────────────────────────────────────────────

const todoMark = Decoration.mark({ class: 'cm-todo-marker' });

function buildTodoDeco(text: string): DecorationSet {
  const marks = todoMarkers(text);
  return marks.length === 0
    ? Decoration.none
    : Decoration.set(marks.map(m => todoMark.range(m.from, m.to)), true);
}

export const todoField = StateField.define<DecorationSet>({
  create: s => buildTodoDeco(s.doc.toString()),
  update(deco, tr) {
    return tr.docChanged ? buildTodoDeco(tr.state.doc.toString()) : deco;
  },
  provide: f => EditorView.decorations.from(f),
});
