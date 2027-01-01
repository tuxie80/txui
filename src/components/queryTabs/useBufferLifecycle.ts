/**
 * Buffer lifecycle hook for QueryTabs:
 * - keystroke-isolated live SQL refs + 250 ms state sync
 * - debounced & unmount buffer persistence (`utils/bufferStore`)
 * - persistent CodeMirror undo history (`utils/editorHistoryStore`)
 * - per-tab line bookmarks (`utils/sqlOutline`)
 * - per-tab local version history (`utils/bufferHistory`)
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { Session } from '../../types';
import { saveBuffers, type StoredEditorState } from '../../utils/bufferStore';
import {
  EDITOR_HISTORY_KEY, parseHistoryBlob, serializeHistoryBlob, withHistory,
  type HistoryBlob,
} from '../../utils/editorHistoryStore';
import { snapshot, loadHistory, saveHistory, historyKey, type BufferVersion } from '../../utils/bufferHistory';
import {
  toggleBookmark, nextBookmark, prevBookmark, loadBookmarks, saveBookmarks, bookmarkKey,
  type Bookmark,
} from '../../utils/sqlOutline';
import { isDirty } from '../../utils/sqlFile';
import type { QueryTab } from './types';

export interface UseBufferLifecycleOptions {
  session: Session;
  isActive: boolean;
  tabs: QueryTab[];
  activeId: number | null;
  activeTabId: number | undefined;
  tabsRef: React.MutableRefObject<QueryTab[]>;
  activeIdRef: React.MutableRefObject<number | null>;
  editorStatesRef: React.MutableRefObject<Map<string, StoredEditorState>>;
  setTabs: React.Dispatch<React.SetStateAction<QueryTab[]>>;
}

export function useBufferLifecycle({
  session,
  isActive,
  tabs,
  activeId,
  activeTabId,
  tabsRef,
  activeIdRef,
  editorStatesRef,
  setTabs,
}: UseBufferLifecycleOptions) {
  // Persistent undo history (Editor §5.2). The blob (bufferId → serialized
  // CodeMirror history) lives in the connection's own instance directory. The
  // load runs in a mount effect so render stays pure; anything captured before
  // it lands wins over the disk copy.
  const undoHistRef = useRef<HistoryBlob>({});
  // Bumped once when the blob lands, purely to re-render so each tab's
  // `initialHistory` prop re-reads the ref before its (lazy) editor mounts.
  const [undoTick, setUndoTick] = useState(0);
  void undoTick;
  useEffect(() => {
    let cancelled = false;
    void invoke<string | null>('instance_data_get', {
      connectionId: session.connectionId, key: EDITOR_HISTORY_KEY,
    })
      // Anything captured this session wins over the disk copy it came from.
      .then(raw => {
        if (cancelled) return;
        undoHistRef.current = { ...parseHistoryBlob(raw), ...undoHistRef.current };
        setUndoTick(n => n + 1);
      })
      .catch(() => {});
    return () => { cancelled = true; };
  }, [session.connectionId]);

  // ── Keystroke isolation ─────────────────────────────────────────────────
  // CodeMirror keeps its own buffer; pushing every keystroke into React state
  // re-renders the whole tab tree (grids included) and makes typing lag.
  // The live text lives in a ref; state syncs on a 250 ms debounce.
  const sqlRefs = useRef<Map<number, string>>(new Map());
  const sqlSyncTimer = useRef(0);

  // Persist the buffers: debounced while typing (the text itself is synced into
  // state on a 250 ms debounce already), and once more on unmount so a
  // disconnect or a quit never loses the last keystrokes.
  //
  // A scratch session is the exception: its connectionId is a one-off UUID,
  // so a persisted buffer could never be restored — it would be localStorage
  // garbage keyed to a dead id. Scratch means nothing persists, by definition.
  const persistBuffers = useCallback(() => {
    if (session.scratch) return;
    saveBuffers(session.connectionId, tabsRef.current.map(t => ({
      label: t.label,
      color: t.color,
      sql: t.panel ? '' : sqlRefs.current.get(t.id) ?? t.sql,
      panel: t.panel,
      view: t.view,
      editor: t.panel ? undefined : editorStatesRef.current.get(t.bid),
      active: t.id === activeIdRef.current,
      bid: t.bid,
    })));
  }, [session.connectionId, session.scratch, tabsRef, activeIdRef, editorStatesRef]);

  const editorStateTimer = useRef(0);
  const rememberEditorState = useCallback((bid: string, state: StoredEditorState) => {
    editorStatesRef.current.set(bid, state);
    window.clearTimeout(editorStateTimer.current);
    editorStateTimer.current = window.setTimeout(persistBuffers, 500);
  }, [editorStatesRef, persistBuffers]);

  useEffect(() => {
    const t = window.setTimeout(persistBuffers, 700);
    return () => window.clearTimeout(t);
  }, [tabs, activeId, persistBuffers]);

  useEffect(() => () => {
    window.clearTimeout(editorStateTimer.current);
    persistBuffers();
  }, [persistBuffers]);

  // Persist the undo history alongside the buffers (Editor §5.2). Serialized
  // pruned to the tabs still open, and the in-memory copy is pruned to match so
  // a long session of open/close does not accumulate dead stacks. Debounced on
  // change, and flushed once on unmount so a disconnect keeps the last edits.
  const undoPersistTimer = useRef(0);
  const persistUndoHistory = useCallback(() => {
    if (session.scratch) return;   // scratch persists nothing (see persistBuffers)
    const bids = tabsRef.current.filter(t => !t.panel).map(t => t.bid);
    const value = serializeHistoryBlob(undoHistRef.current, bids);
    undoHistRef.current = parseHistoryBlob(value);
    // No stacks left (every tab with history was closed) = a cleared blob —
    // remove the file rather than persisting an empty one.
    void (Object.keys(undoHistRef.current).length === 0
      ? invoke('instance_data_remove', {
          connectionId: session.connectionId, key: EDITOR_HISTORY_KEY,
        })
      : invoke('instance_data_set', {
          connectionId: session.connectionId, key: EDITOR_HISTORY_KEY, value,
        })
    ).catch(() => {});   // a failed history save must never interrupt editing
  }, [session.connectionId, session.scratch, tabsRef]);

  const rememberHistory = useCallback((bid: string, h: unknown) => {
    undoHistRef.current = withHistory(undoHistRef.current, bid, h);
    window.clearTimeout(undoPersistTimer.current);
    undoPersistTimer.current = window.setTimeout(persistUndoHistory, 900);
  }, [persistUndoHistory]);

  useEffect(() => () => {
    window.clearTimeout(undoPersistTimer.current);
    persistUndoHistory();
  }, [persistUndoHistory]);

  // ── Bookmarks ───────────────────────────────────────────────────────────
  /** Marked lines per tab, persisted with the buffer. */
  const bookmarksRef = useRef<Map<number, Bookmark[]>>(new Map());
  // Bumped only to re-render when a mark changes; the list lives in a ref.
  const [bookmarkTick, setBookmarkTick] = useState(0);
  void bookmarkTick;
  const marksFor = useCallback((tabId: number): Bookmark[] => {
    const cached = bookmarksRef.current.get(tabId);
    if (cached) return cached;
    const loaded = loadBookmarks(bookmarkKey(session.connectionId, tabId), localStorage);
    bookmarksRef.current.set(tabId, loaded);
    return loaded;
  }, [session.connectionId]);

  // ── Local version history ───────────────────────────────────────────────
  /** Version history per tab, so an overwrite is recoverable. */
  const [historyOpen, setHistoryOpen] = useState(false);
  const historyRef = useRef<Map<number, BufferVersion[]>>(new Map());
  // Bumped purely to re-render when a version lands — the list itself lives in
  // a ref so recording does not re-render on every keystroke.
  const [historyTick, setHistoryTick] = useState(0);
  void historyTick;

  /**
   * Record a version if the policy says so.
   *
   * Called on every buffer change and on every run. The policy (utils/
   * bufferHistory) decides what is worth keeping — crucially it captures a
   * large deletion immediately, which is the moment work actually disappears.
   */
  const recordVersion = useCallback((
    tabId: number, text: string, trigger: 'edit' | 'run' | 'manual' = 'edit',
  ) => {
    const key = historyKey(session.connectionId, tabId);
    const existing = historyRef.current.get(tabId) ?? loadHistory(key, localStorage);
    const next = snapshot(existing, text, Date.now(), trigger);
    if (next === existing) {
      historyRef.current.set(tabId, existing);
      return;
    }
    historyRef.current.set(tabId, next);
    if (!session.scratch) saveHistory(key, next, localStorage);
    setHistoryTick(n => n + 1);
  }, [session.connectionId, session.scratch]);

  useEffect(() => {
    const tabId = activeTabId;
    if (tabId === undefined) return;   // no tabs open — nothing to bookmark
    const setMarks = (marks: Bookmark[]) => {
      bookmarksRef.current.set(tabId, marks);
      // In-session only for scratch — the storage key would outlive its use.
      if (!session.scratch) saveBookmarks(bookmarkKey(session.connectionId, tabId), marks, localStorage);
      setBookmarkTick(n => n + 1);
    };
    const onToggle = (e: Event) => {
      if (!isActive) return;
      const line = (e as CustomEvent<{ line: number }>).detail?.line;
      if (typeof line === 'number') setMarks(toggleBookmark(marksFor(tabId), line));
    };
    const jump = (find: typeof nextBookmark) => (e: Event) => {
      if (!isActive) return;
      const line = (e as CustomEvent<{ line: number }>).detail?.line ?? 1;
      const hit = find(marksFor(tabId), line);
      if (hit) {
        window.dispatchEvent(new CustomEvent('dbgui:goto-line', { detail: { line: hit.line, tabId } }));
      }
    };
    const onNext = jump(nextBookmark);
    const onPrev = jump(prevBookmark);
    window.addEventListener('dbgui:bookmark-toggle', onToggle);
    window.addEventListener('dbgui:bookmark-next', onNext);
    window.addEventListener('dbgui:bookmark-prev', onPrev);
    return () => {
      window.removeEventListener('dbgui:bookmark-toggle', onToggle);
      window.removeEventListener('dbgui:bookmark-next', onNext);
      window.removeEventListener('dbgui:bookmark-prev', onPrev);
    };
  }, [isActive, activeTabId, session.connectionId, session.scratch, marksFor]);

  const handleSqlChange = useCallback((tabId: number, sql: string) => {
    sqlRefs.current.set(tabId, sql);
    window.clearTimeout(sqlSyncTimer.current);
    sqlSyncTimer.current = window.setTimeout(() => {
      // Coalesced onto the debounce tick: snapshotting a version on every
      // keystroke ran a full-buffer diff (and a localStorage write when the
      // policy kept it) on the hot typing path. 'run'/'manual' stay immediate.
      recordVersion(tabId, sqlRefs.current.get(tabId) ?? sql, 'edit');
      setTabs(prev => prev.map(t => {
        const live = sqlRefs.current.get(t.id);
        if (live === undefined || live === t.sql) return t;
        // The editor keeps gutter markers across token-preserving whitespace edits but
        // clears them after substantive changes. Cached auto-EXPLAIN plans are
        // invalidated conservatively because an edit can renumber statements.
        return { ...t, sql: live, autoPlans: {}, dirty: isDirty(t.file, live) };
      }));
    }, 250);
  }, [recordVersion, setTabs]);

  useEffect(() => () => window.clearTimeout(sqlSyncTimer.current), []);

  const flushSql = useCallback(() => {
    window.clearTimeout(sqlSyncTimer.current);
    setTabs(prev => prev.map(t => {
      const live = sqlRefs.current.get(t.id);
      // Same rule as the debounced sync: cached auto-EXPLAIN plans are
      // conservatively invalidated; token-preserving whitespace edits keep gutter markers.
      return live !== undefined && live !== t.sql ? { ...t, sql: live, autoPlans: {} } : t;
    }));
  }, [setTabs]);

  /** Always-fresh buffer text (ref first, state as fallback). */
  const liveSql = useCallback(
    (tab: QueryTab) => sqlRefs.current.get(tab.id) ?? tab.sql,
    []);

  return {
    sqlRefs,
    undoHistRef,
    rememberEditorState,
    rememberHistory,
    marksFor,
    historyOpen,
    setHistoryOpen,
    historyRef,
    recordVersion,
    handleSqlChange,
    flushSql,
    liveSql,
  };
}
