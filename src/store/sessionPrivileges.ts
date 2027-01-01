/**
 * What the connected role may do, probed once per session and cached.
 *
 * The rules live in the pure `utils/privileges.ts`; this is the part that
 * talks to the server and holds the answer. One probe per session, on first
 * use, because:
 *
 *  - it is one cheap statement (`SHOW GRANTS`, or a single-row PostgreSQL
 *    SELECT of five booleans) and the answer cannot change under us without a
 *    reconnect — grants take effect on the next session anyway;
 *  - every consumer is a toolbar button that renders dozens of times.
 *
 * A failed probe is not an error the user should see. It leaves every
 * capability `unknown`, which the UI treats exactly like granted — so a server
 * that refuses the probe loses the greying, not the features.
 */
import { useEffect, useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { QueryResult } from '../types';
import {
  MYSQL_PROBE, PG_PROBE, MSSQL_PROBE,
  mysqlPrivileges, pgPrivileges, pgProbeFromRow,
  mssqlPrivileges, mssqlProbeFromRow, unknownPrivileges,
} from '../utils/privileges';
import type { Privileges } from '../utils/privileges';

const cache = new Map<string, Privileges>();
const inFlight = new Map<string, Promise<Privileges>>();
const epochs = new Map<string, number>();
let epochSeq = 0;
const listeners = new Map<string, Set<() => void>>();
const subscribeFns = new Map<string, (cb: () => void) => () => void>();
const UNKNOWN: Privileges = unknownPrivileges();

function emit(sessionId: string) {
  listeners.get(sessionId)?.forEach(fn => fn());
}

// Stable per-session subscribe functions: a fresh identity per render would
// make useSyncExternalStore tear down and re-add the listener every render.
function subscribeSession(sessionId: string) {
  let fn = subscribeFns.get(sessionId);
  if (!fn) {
    fn = (cb: () => void) => {
      let set = listeners.get(sessionId);
      if (!set) { set = new Set(); listeners.set(sessionId, set); }
      set.add(cb);
      return () => {
        set!.delete(cb);
        if (set!.size === 0) {
          listeners.delete(sessionId);
          subscribeFns.delete(sessionId);
        }
      };
    };
    subscribeFns.set(sessionId, fn);
  }
  return fn;
}

async function probe(sessionId: string, engine: string): Promise<Privileges> {
  // Only the engines with a privilege model TxUI can read. Redis ACLs,
  // ClickHouse grants and the file engines are deliberately absent rather than
  // guessed at: no model means `unknown` means nothing is greyed.
  const PROBES: Record<string, string> = {
    mysql: MYSQL_PROBE, postgres: PG_PROBE, sqlserver: MSSQL_PROBE,
  };
  const sql = PROBES[engine];
  if (!sql) return unknownPrivileges();
  try {
    const r = await invoke<QueryResult>('panel_query', {
      sessionId, sql, token: `privileges-${sessionId}`,
    });
    if (engine === 'mysql') {
      // SHOW GRANTS is one column, one line per grant.
      return mysqlPrivileges(r.rows.map(row => String(row[0] ?? '')));
    }
    const row = r.rows[0];
    if (!row) return unknownPrivileges();
    const names = r.columns.map(c => c.name);
    if (engine === 'sqlserver') return mssqlPrivileges(mssqlProbeFromRow(names, row));
    return pgPrivileges(pgProbeFromRow(names, row));
  } catch {
    // No privileges to read privileges, server too old, connection dropped —
    // all the same answer: we do not know, so we grey nothing.
    return unknownPrivileges();
  }
}

/**
 * The capabilities of a session, starting as `unknown` and settling once the
 * probe returns. Safe to call from any number of components.
 */
export function useSessionPrivileges(sessionId: string, engine: string): Privileges {
  const privs = useSyncExternalStore(
    subscribeSession(sessionId),
    () => cache.get(sessionId) ?? UNKNOWN,
  );

  useEffect(() => {
    if (!cache.has(sessionId) && !inFlight.has(sessionId)) {
      const epoch = ++epochSeq;
      epochs.set(sessionId, epoch);
      const p = probe(sessionId, engine).then(res => {
        if (epochs.get(sessionId) !== epoch) return res;
        cache.set(sessionId, res);
        inFlight.delete(sessionId);
        emit(sessionId);
        return res;
      });
      inFlight.set(sessionId, p);
    }
  }, [sessionId, engine]);

  return privs;
}

/** Drop a session's answer — call on disconnect so a reconnect re-probes. */
export function forgetPrivileges(sessionId: string): void {
  epochs.delete(sessionId);
  cache.delete(sessionId);
  inFlight.delete(sessionId);
  const set = listeners.get(sessionId);
  if (!set || set.size === 0) {
    listeners.delete(sessionId);
    subscribeFns.delete(sessionId);
  }
}
