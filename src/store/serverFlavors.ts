/**
 * Which MySQL-protocol server each session is talking to.
 *
 * Probed once per session and cached, the same shape as `sessionPrivileges`:
 * several panels want the answer, none of them should ask again, and the
 * answer cannot change while a session is open.
 *
 * The distinction is not cosmetic. MySQL and MariaDB answer the same DBA
 * questions from different catalogs, and a panel that guesses wrong does not
 * degrade — it shows the server's "table doesn't exist" error, which reads as
 * though the user has broken something.
 *
 * The classification itself is pure and lives in `utils/serverFlavor.ts`.
 */
import { useEffect, useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { QueryResult } from '../types';
import { detectFlavor, capabilities } from '../utils/serverFlavor';
import type { ServerFlavor, Capabilities } from '../utils/serverFlavor';
import { ConnectionsStore } from './connections';

const cache = new Map<string, ServerFlavor>();
const inFlight = new Map<string, Promise<ServerFlavor>>();
const epochs = new Map<string, number>();
let epochSeq = 0;
const listeners = new Map<string, Set<() => void>>();
const subscribeFns = new Map<string, (cb: () => void) => () => void>();
const noopSubscribe = () => () => {};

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

/**
 * Until the probe lands, assume plain MySQL of no known version.
 *
 * Deliberately version 0: every capability gated on a version is then off, so
 * the first render cannot offer a feature the server may not have. Being
 * briefly too cautious is recoverable; running MariaDB-only SQL against MySQL
 * because we assumed is not.
 */
const UNKNOWN: ServerFlavor = { flavor: 'mysql', platform: 'generic', major: 0, minor: 0, patch: 0, raw: '' };

async function probe(sessionId: string, connectionId?: string): Promise<ServerFlavor> {
  try {
    const config = connectionId
      ? await ConnectionsStore.list()
        .then(all => all.find(c => c.id === connectionId))
        .catch(() => undefined)
      : undefined;
    const r = await invoke<QueryResult>('monitor_query', {
      sessionId,
      sql: 'SELECT VERSION() AS v, @@version_comment AS c',
    });
    const row = r.rows[0] ?? [];
    const detected = detectFlavor(String(row[0] ?? ''), String(row[1] ?? ''), {
      host: config?.host,
      cloudSqlIam: config?.use_iam_auth,
    });
    if (config && (config.detected_flavor !== detected.flavor
        || config.detected_platform !== detected.platform)) {
      await ConnectionsStore.save({
        ...config,
        detected_flavor: detected.flavor,
        detected_platform: detected.platform,
      }).catch(() => {});
    }
    return detected;
  } catch {
    // A server that will not answer this is not one to guess about.
    return UNKNOWN;
  }
}

/** The flavour of this session's server. `UNKNOWN` until the probe returns. */
export function useServerFlavor(sessionId: string, engine: string, connectionId?: string): ServerFlavor {
  const flavor = useSyncExternalStore(
    engine === 'mysql' ? subscribeSession(sessionId) : noopSubscribe,
    () => (engine === 'mysql' ? (cache.get(sessionId) ?? UNKNOWN) : UNKNOWN),
  );

  useEffect(() => {
    // Only the MySQL-protocol engines have a flavour question.
    if (engine !== 'mysql') return;
    if (!cache.has(sessionId) && !inFlight.has(sessionId)) {
      const epoch = ++epochSeq;
      epochs.set(sessionId, epoch);
      const p = probe(sessionId, connectionId).then(res => {
        if (epochs.get(sessionId) !== epoch) return res;
        cache.set(sessionId, res);
        inFlight.delete(sessionId);
        emit(sessionId);
        return res;
      });
      inFlight.set(sessionId, p);
    }
  }, [sessionId, engine, connectionId]);

  return flavor;
}

/** The flavour and what it can do, for callers that want both. */
export function useServerCapabilities(
  sessionId: string, engine: string,
): { flavor: ServerFlavor; caps: Capabilities } {
  const flavor = useServerFlavor(sessionId, engine);
  return { flavor, caps: capabilities(flavor) };
}

/** Drop a session's answer — call on disconnect so a reconnect re-probes. */
export function forgetFlavor(sessionId: string): void {
  epochs.delete(sessionId);
  cache.delete(sessionId);
  inFlight.delete(sessionId);
  const set = listeners.get(sessionId);
  if (!set || set.size === 0) {
    listeners.delete(sessionId);
    subscribeFns.delete(sessionId);
  }
}
