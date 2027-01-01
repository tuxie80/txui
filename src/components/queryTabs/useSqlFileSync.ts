/**
 * SQL file open/save/save-as, encoding/EOL re-read, external mtime-conflict
 * watcher, and timed backup snapshots for QueryTabs.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { save as saveDialog } from '@tauri-apps/plugin-dialog';
import type { Session } from '../../types';
import {
  addSnapshot, BACKUP_INTERVAL_MS, BACKUP_KEY, parseBackups,
  serializeBackups, type Snapshot,
} from '../../utils/backups';
import {
  diskState, isDirty, parseRecent, pushRecent, RECENT_KEY, tabLabelFor,
  type Eol,
} from '../../utils/sqlFile';
import { errorDisplay } from '../../utils/appError';
import { confirmDialog } from '../../utils/appDialog';
import type { QueryTab } from './types';

export interface UseSqlFileSyncOptions {
  session: Session;
  tabsRef: React.MutableRefObject<QueryTab[]>;
  activeIdRef: React.MutableRefObject<number | null>;
  sqlRefs: React.MutableRefObject<Map<number, string>>;
  patchTab: (id: number, patch: Partial<QueryTab>) => void;
}

export function useSqlFileSync({
  session,
  tabsRef,
  activeIdRef,
  sqlRefs,
  patchTab,
}: UseSqlFileSyncOptions) {
  // ── Timed backups ───────────────────────────────────────────────────────
  //
  // `bufferStore` keeps the *current* text, which covers "the app closed".
  // This covers "I deleted three hundred lines and saved twenty minutes ago",
  // for which only an older copy helps. Written to the connection's own
  // instance directory, so snapshots belong to the server they were taken
  // against.
  const [snapshots, setSnapshots] = useState<Snapshot[]>([]);
  const [recoverOpen, setRecoverOpen] = useState(false);
  const [recoverNow, setRecoverNow] = useState(0);
  const openRecover = useCallback(() => {
    setRecoverNow(Date.now());
    setRecoverOpen(true);
  }, []);

  useEffect(() => {
    let gone = false;
    invoke<string | null>('instance_data_get', {
      connectionId: session.connectionId, key: BACKUP_KEY,
    })
      .then(t => { if (!gone) setSnapshots(parseBackups(t)); })
      .catch(() => {});
    return () => { gone = true; };
  }, [session.connectionId]);

  useEffect(() => {
    const tick = () => {
      setSnapshots(prev => {
        let next = prev;
        for (const t of tabsRef.current) {
          if (t.panel) continue;
          const text = sqlRefs.current.get(t.id) ?? t.sql ?? '';
          next = addSnapshot(next, {
            label: t.label,
            ...(t.file ? { path: t.file.path } : {}),
            at: Date.now(),
            text,
          });
        }
        if (next !== prev) {
          // Scratch keeps its snapshots in memory only — the instance file
          // would be keyed to a one-off UUID nobody can ever read back.
          if (session.scratch) return next;
          // An empty list is a cleared blob — remove the file rather than
          // persisting `{"snapshots":[]}`.
          void (next.length === 0
            ? invoke('instance_data_remove', {
                connectionId: session.connectionId,
                key: BACKUP_KEY,
              })
            : invoke('instance_data_set', {
                connectionId: session.connectionId,
                key: BACKUP_KEY,
                value: serializeBackups(next),
              })
          ).catch(() => {});   // a failed backup must never interrupt editing
        }
        return next;
      });
    };
    const id = window.setInterval(tick, BACKUP_INTERVAL_MS);
    return () => window.clearInterval(id);
  }, [session.connectionId, session.scratch, tabsRef, sqlRefs]);

  // ── Files ───────────────────────────────────────────────────────────────

  const rememberRecent = useCallback((path: string) => {
    try {
      const next = pushRecent(parseRecent(localStorage.getItem(RECENT_KEY)), path);
      localStorage.setItem(RECENT_KEY, JSON.stringify(next));
      window.dispatchEvent(new CustomEvent('dbgui:recent-files-changed'));
    } catch { /* quota — the list is a convenience, not state */ }
  }, []);

  /**
   * Save the active tab. `forceDialog` is Save As.
   *
   * Two guards worth their weight: a bound path is written in place, which is
   * the whole point of keeping it; and before overwriting we re-stat, so a
   * file edited outside the app is not silently clobbered by a buffer that
   * predates the change.
   */
  const saveActive = useCallback(async (forceDialog: boolean) => {
    const id = activeIdRef.current;
    if (id === null) return;          // no tabs open — nothing to save
    const tab = tabsRef.current.find(t => t.id === id);
    if (!tab || tab.panel) return;   // a plugin tab has no document
    const text = sqlRefs.current.get(id) ?? tab.sql ?? '';
    let file = tab.file;

    if (file && !forceDialog) {
      try {
        const stat = await invoke<{ mtimeMs: number } | null>('sqlfile_stat', { path: file.path });
        const state = diskState(file, stat ? { mtimeMs: stat.mtimeMs } : null);
        if (state === 'changed' && !await confirmDialog(
          `${file.path}\n\nhas changed on disk since you opened it.\n\nOverwrite it with what is in the editor?`)) {
          return;
        }
      } catch { /* unreadable — let the write report the real reason */ }
    }

    if (!file || forceDialog) {
      const picked = await saveDialog({
        defaultPath: file?.path ?? `${tab.label || 'query'}.sql`,
        filters: [{ name: 'SQL', extensions: ['sql', 'txt'] }],
      });
      if (typeof picked !== 'string') return;      // cancelled
      file = {
        path: picked,
        encoding: file?.encoding ?? 'UTF-8',
        eol: file?.eol ?? 'lf',
        mtimeMs: 0,
        savedText: '',
      };
    }

    try {
      // The mtime we loaded/last saved at rides along: the backend refuses
      // when the file is newer on disk (an external edit), and we ask before
      // overwriting instead of silently clobbering it (WP-13 13.1).
      let stat: { mtimeMs: number };
      try {
        stat = await invoke<{ mtimeMs: number }>('sqlfile_save', {
          path: file.path, text, encoding: file.encoding, eol: file.eol,
          expectedMtimeMs: file.mtimeMs || null,
        });
      } catch (err) {
        if (!String(errorDisplay(err)).includes('changed on disk')) throw err;
        const overwrite = await confirmDialog(
          `${file.path} changed on disk since it was loaded — someone else edited it.\n\nOverwrite their changes?`,
          { danger: true, okLabel: 'Overwrite' });
        if (!overwrite) return;
        stat = await invoke<{ mtimeMs: number }>('sqlfile_save', {
          path: file.path, text, encoding: file.encoding, eol: file.eol,
          expectedMtimeMs: null,
        });
      }
      patchTab(id, {
        file: { ...file, mtimeMs: stat.mtimeMs, savedText: text },
        label: tabLabelFor(file.path),
        dirty: false,
        error: null,
      });
      rememberRecent(file.path);
    } catch (err) {
      // A silently unwritten file is indistinguishable from a written one.
      patchTab(id, { error: `Could not save: ${errorDisplay(err)}` });
    }
  }, [activeIdRef, tabsRef, sqlRefs, patchTab, rememberRecent]);

  /** Encoding labels the backend offers, fetched once. */
  const [encodings, setEncodings] = useState<string[]>(['UTF-8']);
  useEffect(() => {
    invoke<string[]>('sqlfile_encodings').then(setEncodings).catch(() => {});
  }, []);

  /**
   * Re-read the file with a different encoding.
   *
   * Re-reads rather than re-interpreting the string in memory, because the
   * original bytes are the only place the information still exists — once a
   * CP1250 file has been decoded as UTF-8, the damage cannot be undone from
   * the text.
   */
  const reopenWithEncoding = useCallback(async (id: number, encoding: string) => {
    const tab = tabsRef.current.find(t => t.id === id);
    if (!tab?.file) return;
    if (isDirty(tab.file, sqlRefs.current.get(id) ?? tab.sql ?? '')
        && !await confirmDialog('Re-reading the file discards your unsaved edits. Continue?')) {
      return;
    }
    try {
      const r = await invoke<{ text: string; encoding: string; eol: Eol; mtimeMs: number }>(
        'sqlfile_open', { path: tab.file.path, encoding });
      sqlRefs.current.set(id, r.text);
      patchTab(id, {
        sql: r.text,
        file: { path: tab.file.path, encoding: r.encoding, eol: r.eol, mtimeMs: r.mtimeMs, savedText: r.text },
        dirty: false,
        error: null,
      });
    } catch (err) {
      patchTab(id, { error: `Could not re-read as ${encoding}: ${errorDisplay(err)}` });
    }
  }, [tabsRef, sqlRefs, patchTab]);

  /** Re-read a bound file from disk, discarding the buffer. */
  const reloadFromDisk = useCallback(async (id: number) => {
    const tab = tabsRef.current.find(t => t.id === id);
    if (!tab?.file) return;
    try {
      const r = await invoke<{ text: string; encoding: string; eol: Eol; mtimeMs: number }>(
        'sqlfile_open', { path: tab.file.path, encoding: tab.file.encoding });
      sqlRefs.current.set(id, r.text);
      patchTab(id, {
        sql: r.text,
        file: { path: tab.file.path, encoding: r.encoding, eol: r.eol, mtimeMs: r.mtimeMs, savedText: r.text },
        dirty: false,
        error: null,
      });
    } catch (err) {
      patchTab(id, { error: `Could not reload: ${errorDisplay(err)}` });
    }
  }, [tabsRef, sqlRefs, patchTab]);

  /**
   * Notice files that changed underneath us.
   *
   * On window focus, because that is when the user has plausibly just been in
   * another tool. A clean buffer reloads silently — there is nothing to lose
   * and nothing to ask about. A dirty one asks, because either answer discards
   * somebody's work.
   */
  const saveActiveRef = useRef(saveActive);
  useEffect(() => { saveActiveRef.current = saveActive; }, [saveActive]);
  const rememberRecentRef = useRef(rememberRecent);
  useEffect(() => { rememberRecentRef.current = rememberRecent; }, [rememberRecent]);
  const reloadRef = useRef(reloadFromDisk);
  useEffect(() => { reloadRef.current = reloadFromDisk; }, [reloadFromDisk]);

  useEffect(() => {
    const check = async () => {
      for (const tab of tabsRef.current) {
        if (!tab.file) continue;
        let stat: { mtimeMs: number } | null = null;
        try {
          stat = await invoke<{ mtimeMs: number } | null>('sqlfile_stat', { path: tab.file.path });
        } catch { continue; }
        const state = diskState(tab.file, stat);
        if (state === 'same') continue;
        if (state === 'deleted') {
          patchTab(tab.id, { error: `${tab.file.path} no longer exists on disk.` });
          continue;
        }
        const current = sqlRefs.current.get(tab.id) ?? tab.sql ?? '';
        if (!isDirty(tab.file, current)) {
          void reloadRef.current(tab.id);
        } else if (await confirmDialog(
          `${tab.file.path}\n\nhas changed on disk, and you have unsaved edits.\n\n`
          + 'Reload from disk and lose your edits?')) {
          void reloadRef.current(tab.id);
        } else {
          // Accept theirs as the new baseline so we stop asking every focus;
          // the next save will still warn before overwriting.
          patchTab(tab.id, { file: { ...tab.file, mtimeMs: stat!.mtimeMs } });
        }
      }
    };
    window.addEventListener('focus', check);
    return () => window.removeEventListener('focus', check);
  }, [tabsRef, sqlRefs, patchTab]);

  return {
    snapshots,
    recoverOpen,
    recoverNow,
    openRecover,
    setRecoverOpen,
    encodings,
    saveActive,
    saveActiveRef,
    rememberRecent,
    rememberRecentRef,
    reopenWithEncoding,
    reloadFromDisk,
  };
}
