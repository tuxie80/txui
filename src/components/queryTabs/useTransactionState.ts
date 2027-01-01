/**
 * Manual transaction state hook for a QueryTabs session.
 *
 * Mirrors the server-held connection in `utils/txUi` (auto | pending | open),
 * auto-pins a transaction when the connection has `autocommit === false`, and
 * polls `tx_status` to surface any disagreement with the server's `@@autocommit`.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { Session } from '../../types';
import { addLog } from '../../store/logStore';
import { errorDisplay } from '../../utils/appError';
import { txControls, txIsBusy, txIsOpen, txReduce } from '../../utils/txUi';
import type { TxMode } from '../../utils/txUi';

export interface UseTransactionStateOptions {
  sessionId: string;
  engine: Session['engine'];
  manualCommit: boolean;
}

export function useTransactionState({
  sessionId,
  engine,
  manualCommit,
}: UseTransactionStateOptions) {
  // Manual transaction (autocommit off) — per session, held server-side.
  // UI state machine in utils/txUi (auto | pending | open) mirrors the backend:
  // end_transaction removes the held conn from the map BEFORE running COMMIT/
  // ROLLBACK, so any settled end — ok or failed — means back to autocommit.
  const [txMode, setTxModeState] = useState<TxMode>('auto');
  const txModeRef = useRef<TxMode>('auto');
  const txOpen = txIsOpen(txMode);
  const txOpenRef = useRef(txOpen);
  useEffect(() => { txOpenRef.current = txOpen; }, [txOpen]);

  const setTxMode = useCallback((m: TxMode) => {
    txModeRef.current = m;
    txOpenRef.current = txIsOpen(m);
    setTxModeState(m);
  }, []);

  const txBusy = txIsBusy(txMode);

  const beginTx = useCallback(async (): Promise<{ ok: boolean; error?: string }> => {
    const next = txReduce(txModeRef.current, 'begin');
    if (next === txModeRef.current) {
      const open = txIsOpen(txModeRef.current);
      return open ? { ok: true } : { ok: false, error: 'transaction transition already in progress' };
    }
    setTxMode(next);
    try {
      await invoke('begin_transaction', { sessionId });
      setTxMode(txReduce(txModeRef.current, 'begin-ok'));
      addLog(sessionId, {
        level: 'info',
        action: 'TX',
        detail: 'BEGIN — manual transaction opened',
        line: 'BEGIN',
      });
      return { ok: true };
    } catch (e) {
      const errMsg = errorDisplay(e);
      setTxMode(txReduce(txModeRef.current, 'begin-fail')); // stay AUTO, show the error
      addLog(sessionId, {
        level: 'err',
        action: 'TX',
        detail: errMsg,
        line: `! ${errMsg.replace(/\s+/g, ' ').trim()}`,
      });
      return { ok: false, error: errMsg };
    }
  }, [sessionId, setTxMode]);

  /**
   * The server's own `@@autocommit`, shown beside the buttons.
   *
   * Kept separate from the app's model on purpose. `SET autocommit = 0` typed
   * into the editor changes ONE pooled connection out of several and nothing
   * else — without this readout that looks like it worked, and the first thing
   * the user learns otherwise is that their COMMIT settled nothing.
   * `null` = the engine has no such setting (PostgreSQL) or it is unknown yet.
   */
  const [serverAutocommit, setServerAutocommit] = useState<boolean | null>(null);

  const endTx = useCallback(async (
    cmd: 'commit_transaction' | 'rollback_transaction',
  ): Promise<{ ok: boolean; error?: string }> => {
    const next = txReduce(txModeRef.current, 'end');
    if (next === txModeRef.current) {
      const closed = !txIsOpen(txModeRef.current) && !txIsBusy(txModeRef.current);
      return closed ? { ok: true } : { ok: false, error: 'transaction transition already in progress' };
    }
    setTxMode(next);
    try {
      await invoke(cmd, { sessionId });
      addLog(sessionId, {
        level: 'ok',
        action: 'TX',
        detail: cmd === 'commit_transaction' ? 'COMMIT' : 'ROLLBACK',
        line: cmd === 'commit_transaction' ? 'COMMIT' : 'ROLLBACK',
      });
      return { ok: true };
    } catch (e) {
      const errMsg = errorDisplay(e);
      addLog(sessionId, {
        level: 'err',
        action: 'TX',
        detail: errMsg,
        line: `! ${errMsg.replace(/\s+/g, ' ').trim()}`,
      });
      return { ok: false, error: errMsg };
    } finally {
      // Backend dropped the held conn either way (failed COMMIT rolls back on
      // drop) — autocommit is the truth again.
      setTxMode(txReduce(txModeRef.current, 'end-done'));
    }
  }, [sessionId, setTxMode]);

  /**
   * A connection configured without autocommit holds a transaction open for its
   * whole life: opened on connect, and re-opened the instant one is settled.
   *
   * Without the re-open there would be a window after every Commit where the
   * next statement silently autocommitted — the one moment a user is least
   * expecting it, having just deliberately committed.
   */
  const txCtl = txControls(txMode, manualCommit, serverAutocommit);
  // A refused BEGIN drops the machine back to `auto`, which would re-trigger
  // this effect — a tight retry loop against a server that just said no. One
  // failure stops the re-pinning for the session; the toolbar then shows
  // ⚡ AUTO and the @@autocommit mismatch, which is the honest report.
  const pinFailed = useRef(false);
  useEffect(() => {
    if (!manualCommit || pinFailed.current) return;
    if (engine !== 'mysql' && engine !== 'postgres') return;
    if (txMode !== 'auto') return;
    void beginTx().then(() => {
      if (txModeRef.current === 'auto') pinFailed.current = true;
    });
  }, [manualCommit, txMode, engine, beginTx]);

  // Poll the server's own setting: on connect, and after every transition, so a
  // disagreement surfaces rather than waiting to be discovered.
  useEffect(() => {
    // SQL Server joins the poll: it reports autocommit from @@OPTIONS bit 2
    // (IMPLICIT_TRANSACTIONS clear), so the mismatch warning works there too.
    if (engine !== 'mysql' && engine !== 'postgres' && engine !== 'sqlserver') return;
    let cancelled = false;
    invoke<{ held: boolean; server_autocommit: boolean | null }>(
      'tx_status', { sessionId })
      .then(st => { if (!cancelled) setServerAutocommit(st.server_autocommit); })
      .catch(() => {});
    return () => { cancelled = true; };
  }, [sessionId, engine, txMode]);

  return {
    txMode,
    txOpen,
    txOpenRef,
    txBusy,
    serverAutocommit,
    txCtl,
    beginTx,
    endTx,
  };
}
