/**
 * Live ClickHouse read progress, per session + tab — the backend's
 * `dbgui:ch-progress` event fires every ~200 ms for the whole duration of a CH
 * query. Held here instead of in QueryTabs root state, so a running CH query
 * re-renders only the tiny badge next to the Cancel button (the LogCount
 * pattern, one level down), not the entire workspace several times a second.
 *
 * Keyed by `${sessionId}:${tabId}` so pruning idle tabs in Session B never
 * wipes Session A's live ClickHouse progress badge. Other engines never emit,
 * so their tabs never appear here.
 */
import { useSyncExternalStore } from 'react';
import type { ChProgressEvent } from '../utils/chProgress';

const progress = new Map<string, ChProgressEvent>();
const listeners = new Map<string, Set<() => void>>();

function keyOf(sessionId: string, tabId: number): string {
  return `${sessionId}:${tabId}`;
}

function emit(key: string) {
  listeners.get(key)?.forEach(fn => fn());
}

/** Record one progress sample — called from the `dbgui:ch-progress` listener. */
export function setChProgress(p: ChProgressEvent): void {
  const key = keyOf(p.sessionId, p.tabId);
  progress.set(key, p);
  emit(key);
}

/**
 * Drop every tab in `sessionId` that is no longer running, so a finished query
 * does not leave a stale figure next to an idle tab while leaving other
 * sessions untouched. Called when a ClickHouse session's tab set changes.
 */
export function pruneChProgress(sessionId: string, running: Set<number>): void {
  for (const [key, entry] of [...progress.entries()]) {
    if (entry.sessionId === sessionId && !running.has(entry.tabId)) {
      progress.delete(key);
      emit(key);
    }
  }
}

// Stable per-key subscribe functions: a fresh identity per render would make
// useSyncExternalStore tear down and re-add the listener every render.
const subscribeFns = new Map<string, (cb: () => void) => () => void>();
function subscribeKey(key: string) {
  let fn = subscribeFns.get(key);
  if (!fn) {
    fn = (cb: () => void) => {
      let set = listeners.get(key);
      if (!set) { set = new Set(); listeners.set(key, set); }
      set.add(cb);
      return () => {
        set!.delete(cb);
        if (set!.size === 0) {
          listeners.delete(key);
          subscribeFns.delete(key);
        }
      };
    };
    subscribeFns.set(key, fn);
  }
  return fn;
}

/** Live progress of one tab — re-renders only the subscribing badge. */
export function useChProgress(sessionId: string, tabId: number): ChProgressEvent | null {
  const key = keyOf(sessionId, tabId);
  return useSyncExternalStore(subscribeKey(key), () => progress.get(key) ?? null);
}
