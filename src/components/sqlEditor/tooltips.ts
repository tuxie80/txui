import { EditorView, hoverTooltip } from '@codemirror/view';
import type { Extension } from '@codemirror/state';
import { callSiteAt, resolveHover, signatureArgs, type HoverContext, type HoverTarget } from '../../utils/sqlHover';
import { keywordCatalog } from '../../utils/sqlKeywords';
import { findAliases } from '../../utils/sqlAlias';
import { insertContext } from '../../utils/sqlContext';
import { fixesFor } from '../../utils/sqlQuickFix';
import type { Diagnostic } from '../../utils/sqlDiagnostics';
import type { FkEdge } from '../../utils/sqlComplete';
import { shortcuts } from '../../utils/platform';
import type { Engine } from '../../types';
import { diagnosticsField } from './extensions';
import type { SchemaCompletion, SignatureHelpState } from './types';

export interface HoverBase {
  objects: Map<string, string>;
  databases: Map<string, string>;
  functions: Set<string>;
  keywords: Set<string>;
}

/**
 * Build the schema-level portion of HoverContext (everything except document
 * aliases, which depend on live buffer text).
 */
export function buildHoverBase(
  engine: Engine,
  schemaCompletions: SchemaCompletion[],
  duckdbSpatial: boolean,
): HoverBase {
  const objects = new Map<string, string>();
  const databases = new Map<string, string>();
  for (const c of schemaCompletions) {
    if (c.kind === 'schema') {
      objects.set(c.label.toLowerCase(), c.label);
      databases.set(c.label.toLowerCase(), c.label);
      continue;
    }
    const qualified = c.qualified ?? (c.apply && c.apply.includes('.') ? c.apply : c.label);
    objects.set(c.label.toLowerCase(), qualified);
    if (qualified.includes('.')) objects.set(qualified.toLowerCase().replace(/[`"]/g, ''), qualified);
  }
  const cat = keywordCatalog(engine, undefined, { duckdbSpatial });
  return {
    objects,
    databases,
    functions: new Set(cat.filter(k => k.type === 'function').map(k => k.label.toUpperCase())),
    keywords: new Set(
      cat.filter(k => k.type === 'keyword')
        .flatMap(k => k.label.toLowerCase().split(/[^a-z_]+/))
        .filter(Boolean),
    ),
  };
}

export interface TargetTooltipProviders {
  engine: Engine;
  duckdbSpatial: boolean;
  getDoc: () => string;
  getColumns?: (table: string) => Promise<SchemaCompletion[]>;
  getFks?: (table: string) => Promise<FkEdge[]>;
}

/** Build the tooltip DOM for a resolved hover target (async for column/FK lookups). */
export async function buildTargetTooltipDom(
  t: HoverTarget,
  providers: TargetTooltipProviders,
): Promise<HTMLElement | null> {
  const dom = document.createElement('div');
  dom.className = 'cm-sql-tip';
  const line = (cls: string, text: string) => {
    const el = document.createElement('div');
    el.className = cls;
    el.textContent = text;
    dom.appendChild(el);
    return el;
  };

  if (t.kind === 'keyword') return null;

  if (t.kind === 'function') {
    const item = keywordCatalog(providers.engine, undefined, { duckdbSpatial: providers.duckdbSpatial }).find(k =>
      k.type === 'function' && k.label.toUpperCase() === t.name);
    if (!item) return null;
    line('cm-tip-head', item.label);
    if (item.detail) line('cm-tip-detail', item.detail);
    return dom;
  }

  if (t.kind === 'variable') {
    line('cm-tip-head', t.name ?? '');
    line('cm-tip-detail', t.name?.startsWith('@@')
      ? 'server / session variable'
      : t.name?.startsWith(':') ? 'TxUI query variable — prompted before the run'
      : 'user-defined session variable');
    return dom;
  }

  if (t.kind === 'database' && t.name) {
    line('cm-tip-head', t.name);
    line('cm-tip-detail', 'database / schema');
    line('cm-tip-hint', `${shortcuts().clickOpen} / F12 to use it as the default database`);
    return dom;
  }

  if (t.kind === 'table' && t.table) {
    line('cm-tip-head', t.table);
    const cols = await providers.getColumns?.(t.table).catch(() => []) ?? [];
    if (cols.length) {
      line('cm-tip-detail', `${cols.length} column${cols.length === 1 ? '' : 's'}`);
      const pk = cols.filter(c => c.pk).map(c => c.label);
      if (pk.length) line('cm-tip-detail', `PK: ${pk.join(', ')}`);
      const pre = document.createElement('div');
      pre.className = 'cm-tip-cols';
      pre.textContent = cols.slice(0, 14).map(c => `${c.label} ${c.detail ?? ''}`.trim()).join('\n')
        + (cols.length > 14 ? `\n… ${cols.length - 14} more` : '');
      dom.appendChild(pre);
    }
    const fks = await providers.getFks?.(t.table).catch(() => []) ?? [];
    for (const fk of fks.slice(0, 6)) {
      line('cm-tip-fk', `${fk.fromTable}(${fk.fromCols.join(', ')}) → ${fk.toTable}(${fk.toCols.join(', ')})`);
    }
    line('cm-tip-hint', `${shortcuts().clickOpen} / F12 to browse it`);
    return dom;
  }

  if (t.kind === 'column' && t.column) {
    const doc = providers.getDoc();
    const tables = t.table ? [t.table] : [...new Set(findAliases(doc).values())];
    for (const table of tables.slice(0, 8)) {
      const cols = await providers.getColumns?.(table).catch(() => []) ?? [];
      const hit = cols.find(c => c.label.toLowerCase() === t.column!.toLowerCase());
      if (!hit) continue;
      line('cm-tip-head', `${table}.${hit.label}`);
      line('cm-tip-detail', [hit.detail, hit.pk ? 'PRIMARY KEY' : ''].filter(Boolean).join(' · '));
      const fks = await providers.getFks?.(table).catch(() => []) ?? [];
      for (const fk of fks) {
        if (fk.fromCols.some(c => c.toLowerCase() === hit.label.toLowerCase())) {
          line('cm-tip-fk', `FK → ${fk.toTable}(${fk.toCols.join(', ')})`);
        }
      }
      return dom;
    }
    return null;
  }

  return null;
}

/** Build the DOM for diagnostic hover tooltips (with clickable quick-fix buttons). */
export function buildDiagnosticTooltipDom(
  diags: Diagnostic[],
  docText: string,
  view: EditorView,
): HTMLElement {
  const dom = document.createElement('div');
  dom.className = 'cm-sql-tip';
  for (const d of diags) {
    const el = document.createElement('div');
    el.className = `cm-tip-diag cm-tip-diag-${d.severity}`;
    el.textContent = `${d.severity === 'error' ? '✖' : d.severity === 'warning' ? '⚠' : 'ℹ'} ${d.message}`;
    dom.appendChild(el);

    for (const fix of fixesFor(d, docText)) {
      const btn = document.createElement('button');
      btn.className = 'cm-tip-fix';
      btn.textContent = fix.title + (fix.complete ? '' : ' …');
      btn.onmousedown = ev => {
        ev.preventDefault();
        view.dispatch({
          changes: fix.edits.map(e => ({ from: e.from, to: e.to, insert: e.insert })),
          ...(fix.caret !== undefined ? { selection: { anchor: fix.caret } } : {}),
        });
        view.focus();
      };
      dom.appendChild(btn);
    }
  }
  return dom;
}

/** CodeMirror hoverTooltip extension uniting diagnostic + identifier hovers. */
export function createSqlHoverTooltip(
  engine: Engine,
  getHoverCtx: (doc: string) => HoverContext,
  describeTarget: (t: HoverTarget) => Promise<HTMLElement | null>,
): Extension {
  return hoverTooltip(async (view, pos) => {
    const diags = view.state.field(diagnosticsField).list
      .filter(d => pos >= d.from && pos <= d.to);
    if (diags.length > 0) {
      const dom = buildDiagnosticTooltipDom(diags, view.state.doc.toString(), view);
      return { pos: diags[0].from, end: diags[0].to, above: false, create: () => ({ dom }) };
    }
    const doc = view.state.doc.toString();
    const target = resolveHover(doc, pos, getHoverCtx(doc), engine);
    if (!target) return null;
    const dom = await describeTarget(target);
    if (!dom) return null;
    return { pos: target.span.from, end: target.span.to, above: false, create: () => ({ dom }) };
  }, { hoverTime: 250 });
}

export interface SignatureHelpParams {
  view: EditorView;
  engine: Engine;
  hintsEnabled: boolean;
  duckdbSpatial: boolean;
  getColumns?: (table: string) => Promise<SchemaCompletion[]>;
  getRoutineSignature?: (name: string) => Promise<string | null>;
  getCurrentView: () => EditorView | null;
  onResult: (sig: SignatureHelpState | null) => void;
}

/**
 * Resolve signature help at the caret for INSERT column/value tuples, built-in
 * functions, and stored routines.
 */
export function resolveSignatureHelp({
  view,
  engine,
  hintsEnabled,
  duckdbSpatial,
  getColumns,
  getRoutineSignature,
  getCurrentView,
  onResult,
}: SignatureHelpParams) {
  if (!hintsEnabled) { onResult(null); return; }
  const sel = view.state.selection.main;
  if (!sel.empty) { onResult(null); return; }
  const doc = view.state.doc.toString();

  const ins = insertContext(doc.slice(0, sel.head));
  if (ins && (ins.where === 'values' || ins.where === 'cols')) {
    getColumns?.(ins.table).then(cols => {
      if (!cols || cols.length === 0) { onResult(null); return; }
      const list = ins.columns && ins.columns.length > 0
        ? ins.columns.map(name =>
            cols.find(c => c.label.toLowerCase() === name.toLowerCase()) ?? { label: name, detail: '?' })
        : cols;
      onResult({
        text: `${ins.table} →(…)`,
        args: list.map(c => `${c.label}${c.detail ? ` ${c.detail}` : ''}`),
        active: ins.index,
      });
    }).catch(() => onResult(null));
    return;
  }

  const call = callSiteAt(doc, sel.head, engine);
  if (!call) { onResult(null); return; }
  const upper = call.name.toUpperCase();
  const hit = keywordCatalog(engine, undefined, { duckdbSpatial }).find(k =>
    k.type === 'function' && k.label.toUpperCase() === upper);
  if (hit?.detail) {
    onResult({ text: hit.detail, args: signatureArgs(hit.detail), active: call.argIndex });
    return;
  }
  if (!getRoutineSignature) { onResult(null); return; }
  getRoutineSignature(call.name).then(sig => {
    if (!sig) { onResult(null); return; }
    const now = getCurrentView();
    if (!now) return;
    const stillThere = callSiteAt(now.state.doc.toString(), now.state.selection.main.head, engine);
    if (stillThere?.name.toUpperCase() !== upper) return;
    onResult({ text: sig, args: signatureArgs(sig), active: stillThere.argIndex });
  }).catch(() => onResult(null));
}
