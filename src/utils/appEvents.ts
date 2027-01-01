/**
 * Typed frontend event bus (`dbgui:*` window CustomEvents) and session-mount
 * event queue.
 *
 * Centralizes payload shapes for cross-component `dbgui:*` window events and
 * replaces fragile `setTimeout(..., 250)` mount races (such as Galera cluster
 * drill-in) with an explicit session-mount queue that flushes in FIFO order on
 * a microtask once the target session's workspace has mounted.
 *
 * Pure DOM/ES module (no React or Tauri imports) — unit-tested with `node --test`.
 */
import type { ConnLogDetail } from './connLog.ts';
import type { Eol } from './sqlFile.ts';

export interface AppEventMap {
  'dbgui:insert-sql': { sql: string };
  'dbgui:toggle-panel': { panel: string; scope?: unknown };
  'dbgui:browse-table': { table: string; kind?: string };
  'dbgui:open-sql-file': {
    path: string;
    sql: string;
    encoding: string;
    eol: Eol;
    mtimeMs: number;
  };
  'dbgui:reveal-object': { name: string; sessionId?: string };
  'dbgui:new-tab': void;
  'dbgui:close-tab': void;
  'dbgui:galera-tab': void;
  'dbgui:bookmark-toggle': { line: number };
  'dbgui:bookmark-next': { line?: number };
  'dbgui:bookmark-prev': { line?: number };
  'dbgui:open-tool': string;
  'dbgui:set-theme': string;
  'dbgui:menu-action': string;
  'dbgui:open-connection': { connectionId: string; galera?: boolean; newTab?: boolean };
  'dbgui:connections-changed': void;
  'dbgui:recent-files-changed': void;
  'dbgui:schema-changed': { treeFresh?: boolean } | undefined;
  'dbgui:toggle-zen': void;
  'dbgui:toggle-wrap': void;
  'dbgui:new-scratch': void;
  'dbgui:save-sql': void;
  'dbgui:save-sql-as': void;
  'dbgui:export-results': void;
  'dbgui:connect': { connectionId: string };
  'dbgui:reconnect': { connectionId: string };
  'dbgui:close-session': { connectionId?: string; sessionId?: string };
  'dbgui:switch-session': { sessionId: string };
  'dbgui:conn-log': ConnLogDetail;
  'dbgui:vault-locked': void;
  'dbgui:goto-line': { line: number; tabId?: number };
  'dbgui:goto-line-number': { line: number };
  'dbgui:goto-line-dialog': void;
  'dbgui:toggle-history': void;
  'dbgui:toggle-processes': void;
  'dbgui:toggle-serverinfo': void;
  'dbgui:toggle-watch': void;
  'dbgui:toggle-locks': void;
  'dbgui:toggle-users': void;
  'dbgui:toggle-replication': void;
  'dbgui:toggle-dbaviews': void;
  'dbgui:toggle-tuner': void;
  'dbgui:toggle-erdiagram': void;
  'dbgui:toggle-datagen': void;
  'dbgui:toggle-saved': void;
  'dbgui:toggle-csvimport': void;
  'dbgui:toggle-quality': void;
  'dbgui:toggle-playground': void;
}

const fallbackTarget = new EventTarget();

function eventTarget(): EventTarget {
  return typeof window !== 'undefined' ? window : fallbackTarget;
}

/** Dispatch a typed `dbgui:*` CustomEvent on `window` (or an internal EventTarget in Node). */
export function emitAppEvent<K extends keyof AppEventMap>(
  name: K,
  detail?: AppEventMap[K],
): void {
  const ev = detail === undefined ? new CustomEvent(name) : new CustomEvent(name, { detail });
  eventTarget().dispatchEvent(ev);
}

/** Subscribe to a typed `dbgui:*` CustomEvent; returns an unsubscribe cleanup function. */
export function onAppEvent<K extends keyof AppEventMap>(
  name: K,
  handler: (detail: AppEventMap[K]) => void,
): () => void {
  const target = eventTarget();
  const listener = (e: Event) => {
    handler((e as CustomEvent<AppEventMap[K]>).detail);
  };
  target.addEventListener(name, listener);
  return () => target.removeEventListener(name, listener);
}

// ── Session-mount event queue ───────────────────────────────────────────────

interface QueuedAppEvent {
  name: keyof AppEventMap;
  detail: unknown;
}

const mountedSessions = new Set<string>();
const pendingBySession = new Map<string, QueuedAppEvent[]>();
const flushingSessions = new Set<string>();

/**
 * Emit an event immediately if `sessionId` is already mounted (and has no
 * pending flush ahead of it); otherwise queue it to flush in FIFO order once
 * `markSessionMounted(sessionId)` runs.
 */
export function queueOrEmitForSession<K extends keyof AppEventMap>(
  sessionId: string,
  name: K,
  detail?: AppEventMap[K],
): void {
  if (mountedSessions.has(sessionId) && !pendingBySession.has(sessionId)) {
    emitAppEvent(name, detail);
    return;
  }
  let queue = pendingBySession.get(sessionId);
  if (!queue) {
    queue = [];
    pendingBySession.set(sessionId, queue);
  }
  queue.push({ name, detail });
}

/**
 * Mark `sessionId` as mounted and flush any queued events on a microtask in
 * FIFO order. Idempotent across repeated calls before the microtask runs.
 */
export function markSessionMounted(sessionId: string): void {
  mountedSessions.add(sessionId);
  const hasQueued = pendingBySession.has(sessionId);
  if (!hasQueued || flushingSessions.has(sessionId)) return;
  flushingSessions.add(sessionId);
  queueMicrotask(() => {
    flushingSessions.delete(sessionId);
    const queued = pendingBySession.get(sessionId);
    pendingBySession.delete(sessionId);
    if (!queued || !mountedSessions.has(sessionId)) return;
    for (const ev of queued) {
      if (!mountedSessions.has(sessionId)) return;
      emitAppEvent(ev.name, ev.detail as AppEventMap[typeof ev.name]);
    }
  });
}

/**
 * Mark `sessionId` as unmounted and drop any pending queued events so a closed
 * or aborted session never receives stale flushes.
 */
export function markSessionUnmounted(sessionId: string): void {
  mountedSessions.delete(sessionId);
  pendingBySession.delete(sessionId);
  flushingSessions.delete(sessionId);
}
