import { EditorView } from '@codemirror/view';
import { Annotation, type Text } from '@codemirror/state';
import { MSSQL, MySQL, PostgreSQL, StandardSQL } from '@codemirror/lang-sql';
import { activeProfile, applyProfile } from '../../utils/formatProfiles';
import { splitStatements, statementAt, statementAtCaret, type Statement } from '../../utils/sqlSplit';
import { formatSql } from '../../utils/sqlBeautify';
import { getPref, PREFS, sqlDelimiter } from '../../store/preferences';
import type { Engine } from '../../types';

/**
 * One-line, length-capped preview of a clip for the paste-history picker.
 * Runs of whitespace (incl. newlines) collapse to a single space so a
 * multi-line copy still reads as one row.
 */
export function clipPreview(text: string): string {
  const oneLine = text.replace(/\s+/g, ' ').trim();
  return oneLine.length > 60 ? oneLine.slice(0, 59) + '…' : oneLine;
}

/**
 * Pretty-print with sql-formatter (lazy import). Formats the SELECTION when
 * there is one — a DBA usually wants to tidy the statement in hand, not
 * reflow a 500-line scratch buffer — and the whole document otherwise.
 * Keyword case follows the editor preference.
 */
export function formatDocument(view: EditorView, engine: Engine) {
  const docBefore = view.state.doc;
  import('sql-formatter').then(({ format }) => {
    if (view.state.doc !== docBefore) return;
    const dialectMap: Record<Engine, 'mysql' | 'postgresql' | 'sql' | 'transactsql'> = {
      mysql: 'mysql',
      postgres: 'postgresql',
      redis: 'sql',
      clickhouse: 'sql',
      sqlite: 'sql',
      parquet: 'sql',
      duckdb: 'sql',
      mongodb: 'sql',
      sqlserver: 'transactsql',
    };
    const sel = view.state.selection.main;
    const from = sel.empty ? 0 : sel.from;
    const to = sel.empty ? view.state.doc.length : sel.to;
    const source = view.state.doc.sliceString(from, to);
    let formatted: string;
    try {
      const profile = activeProfile(localStorage);
      formatted = format(source, {
        language: dialectMap[engine],
        tabWidth: 2,
        keywordCase: profile.keywordCase,
      });
      formatted = applyProfile(formatted, profile);
    } catch {
      return; // unparseable — leave the text untouched
    }
    if (!sel.empty) {
      const lineStart = view.state.doc.lineAt(from).from;
      const indent = view.state.doc.sliceString(lineStart, from).match(/^[ \t]*/)?.[0] ?? '';
      if (indent) formatted = formatted.split('\n').join('\n' + indent);
    }
    view.dispatch({
      changes: { from, to, insert: formatted },
      selection: { anchor: from, head: from + formatted.length },
    });
    view.focus();
  });
}

// Dialect map
export const DIALECT: Record<Engine, typeof MySQL | typeof StandardSQL> = {
  mysql:      MySQL,
  postgres:   PostgreSQL,
  redis:      StandardSQL,
  clickhouse: MySQL,
  sqlite:     StandardSQL,
  parquet:    StandardSQL,
  duckdb:     PostgreSQL,
  mongodb:    StandardSQL,
  sqlserver:  MSSQL,
};

/** Marks our own auto-format transactions so the listener doesn't re-fire. */
const autoFormatAn = Annotation.define<boolean>();

/**
 * Beautify the selection, or the statement under the caret, with the pure
 * formatter (utils/sqlBeautify.ts) — keyword case follows the preference.
 */
export function beautifyBlock(view: EditorView, engine: Engine): boolean {
  if (engine === 'redis') return false;
  const profile = activeProfile(localStorage);
  const opts = { keywordCase: profile.keywordCase, engine };
  const style = (text: string) => applyProfile(text, profile);
  const sel = view.state.selection.main;
  if (!sel.empty) {
    const source = view.state.sliceDoc(sel.from, sel.to);
    const lineStart = view.state.doc.lineAt(sel.from).from;
    const indent = view.state.sliceDoc(lineStart, sel.from).match(/^[ \t]*/)?.[0] ?? '';
    let formatted = style(formatSql(source, opts));
    if (indent) formatted = formatted.split('\n').join('\n' + indent);
    view.dispatch({
      changes: { from: sel.from, to: sel.to, insert: formatted },
      selection: { anchor: sel.from + formatted.length },
    });
  } else {
    const doc = view.state.doc.toString();
    const stmt = statementAtCaret(doc, sel.head, sqlDelimiter());
    if (!stmt || !stmt.text.trim()) return false;
    const formatted = style(formatSql(stmt.text, opts));
    if (formatted === stmt.text) return true;
    view.dispatch({
      changes: { from: stmt.from, to: stmt.to, insert: formatted },
      selection: { anchor: stmt.from },
    });
  }
  view.focus();
  return true;
}

/**
 * Auto-format listener for the `dbgui.editorAutoFormat` preference:
 *  - semicolon: format the statement a freshly typed `;` just terminated;
 *  - paste: format a pasted chunk that looks like SQL.
 */
export function autoFormatListener(engine: Engine) {
  return EditorView.updateListener.of(update => {
    if (engine === 'redis' || !update.docChanged) return;
    const mode = getPref(PREFS.editorAutoFormat);
    if (mode === 'off') return;
    if (update.transactions.some(tr => tr.annotation(autoFormatAn) !== undefined)) return;
    const profile = activeProfile(localStorage);
    const opts = { keywordCase: profile.keywordCase, engine };
    const style = (text: string) => applyProfile(text, profile);

    for (const tr of update.transactions) {
      if (mode === 'semicolon' && tr.isUserEvent('input.type')) {
        let semiEnd = -1;
        tr.changes.iterChanges((_fA, _tA, fB, _tB, inserted) => {
          if (inserted.toString() === ';') semiEnd = fB + inserted.length;
        });
        if (semiEnd < 0) continue;
        const doc = update.state.doc.toString();
        const stmt = statementAt(doc, semiEnd, sqlDelimiter());
        if (!stmt || stmt.to !== semiEnd || stmt.text.length < 4) continue;
        const formatted = style(formatSql(stmt.text, opts));
        if (!formatted || formatted === stmt.text) continue;
        update.view.dispatch({
          changes: { from: stmt.from, to: stmt.to, insert: formatted },
          selection: { anchor: stmt.from + formatted.length },
          annotations: autoFormatAn.of(true),
        });
      } else if (mode === 'paste' && tr.isUserEvent('input.paste')) {
        const edits: { from: number; to: number; insert: string }[] = [];
        tr.changes.iterChanges((_fA, _tA, fB, tB, inserted) => {
          const text = inserted.toString();
          if (!/\b(select|insert|update|delete|with|create|alter|drop|explain)\b/i.test(text)) return;
          const formatted = formatSql(text.trim(), opts);
          if (formatted && formatted !== text.trim()) {
            const lead = text.slice(0, text.length - text.trimStart().length);
            edits.push({ from: fB, to: tB, insert: lead + formatted });
          }
        });
        if (edits.length) {
          update.view.dispatch({ changes: edits, annotations: autoFormatAn.of(true) });
        }
      }
    }
  });
}

// ── Statement-split cache ────────────────────────────────────────────────────
const splitCache = new WeakMap<Text, { delim: string; stmts: Statement[] }>();

export function splitDoc(doc: Text, delim: string): Statement[] {
  const hit = splitCache.get(doc);
  if (hit && hit.delim === delim) return hit.stmts;
  const stmts = splitStatements(doc.toString(), delim);
  splitCache.set(doc, { delim, stmts });
  return stmts;
}

/** statementAt over a cached split — the whitespace/comment gap rule of statementAt. */
export function stmtAtIn(stmts: Statement[], pos: number): Statement | null {
  if (stmts.length === 0) return null;
  for (const s of stmts) if (pos >= s.from && pos <= s.to) return s;
  let prev: Statement | null = null;
  for (const s of stmts) { if (s.to <= pos) prev = s; else break; }
  return prev ?? stmts[0];
}
