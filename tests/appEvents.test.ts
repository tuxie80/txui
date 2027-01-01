/**
 * Unit tests for:
 *  - src/utils/appEvents.ts (typed event bus + session-mount FIFO queue)
 *  - src/utils/changelog.ts (CRLF normalization)
 *  - src/utils/paletteCatalog.ts (6-engine SQL builders, PG matviews, TTL cache & invalidation)
 */
import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import {
  emitAppEvent,
  onAppEvent,
  queueOrEmitForSession,
  markSessionMounted,
  markSessionUnmounted,
} from '../src/utils/appEvents.ts';
import { parseChangelog } from '../src/utils/changelog.ts';
import {
  buildPaletteObjectsSql,
  buildPaletteColumnsSql,
  loadPaletteCatalog,
  forgetPaletteCatalog,
} from '../src/utils/paletteCatalog.ts';

const flushMicrotasks = () => new Promise<void>(resolve => queueMicrotask(() => resolve()));

describe('emitAppEvent / onAppEvent', () => {
  test('delivers typed payloads and stops after unsubscribe', () => {
    const received: string[] = [];
    const off = onAppEvent('dbgui:insert-sql', detail => {
      received.push(detail.sql);
    });

    emitAppEvent('dbgui:insert-sql', { sql: 'SELECT 1;' });
    emitAppEvent('dbgui:insert-sql', { sql: 'SELECT 2;' });
    off();
    emitAppEvent('dbgui:insert-sql', { sql: 'SELECT 3;' });

    assert.deepEqual(received, ['SELECT 1;', 'SELECT 2;']);
  });

  test('delivers void events without detail to multiple listeners', () => {
    let countA = 0;
    let countB = 0;
    const offA = onAppEvent('dbgui:galera-tab', () => { countA += 1; });
    const offB = onAppEvent('dbgui:galera-tab', () => { countB += 1; });

    emitAppEvent('dbgui:galera-tab');
    offA();
    emitAppEvent('dbgui:galera-tab');
    offB();

    assert.equal(countA, 1);
    assert.equal(countB, 2);
  });
});

describe('session-mount event queue', () => {
  test('queues events before mount and flushes in exact FIFO order on markSessionMounted', async () => {
    const sid = 'session-fifo-1';
    markSessionUnmounted(sid);

    const log: string[] = [];
    const offs = [
      onAppEvent('dbgui:toggle-panel', d => log.push(`panel:${d.panel}`)),
      onAppEvent('dbgui:galera-tab', () => log.push('galera-tab')),
      onAppEvent('dbgui:new-tab', () => log.push('new-tab')),
    ];

    try {
      queueOrEmitForSession(sid, 'dbgui:toggle-panel', { panel: 'replication' });
      queueOrEmitForSession(sid, 'dbgui:galera-tab');
      queueOrEmitForSession(sid, 'dbgui:new-tab');

      // Nothing emitted synchronously before the session mounts.
      assert.deepEqual(log, []);

      markSessionMounted(sid);
      // Flushes asynchronously on microtask, not synchronously inside markSessionMounted.
      assert.deepEqual(log, []);

      await flushMicrotasks();
      assert.deepEqual(log, ['panel:replication', 'galera-tab', 'new-tab']);

      // Once mounted and drained, subsequent calls emit immediately.
      queueOrEmitForSession(sid, 'dbgui:new-tab');
      assert.deepEqual(log, ['panel:replication', 'galera-tab', 'new-tab', 'new-tab']);
    } finally {
      offs.forEach(fn => fn());
      markSessionUnmounted(sid);
    }
  });

  test('preserves FIFO order if another event is queued synchronously after markSessionMounted', async () => {
    const sid = 'session-fifo-2';
    markSessionUnmounted(sid);

    const log: string[] = [];
    const offs = [
      onAppEvent('dbgui:toggle-panel', d => log.push(`panel:${d.panel}`)),
      onAppEvent('dbgui:galera-tab', () => log.push('galera-tab')),
    ];

    try {
      queueOrEmitForSession(sid, 'dbgui:toggle-panel', { panel: 'replication' });
      markSessionMounted(sid);
      // Second mount call is idempotent and must not double-flush.
      markSessionMounted(sid);
      queueOrEmitForSession(sid, 'dbgui:galera-tab');

      await flushMicrotasks();
      assert.deepEqual(log, ['panel:replication', 'galera-tab']);
    } finally {
      offs.forEach(fn => fn());
      markSessionUnmounted(sid);
    }
  });

  test('markSessionUnmounted cancels pending queued events before flush', async () => {
    const sid = 'session-cancel-1';
    markSessionUnmounted(sid);

    const log: string[] = [];
    const off = onAppEvent('dbgui:toggle-panel', d => log.push(d.panel));

    try {
      queueOrEmitForSession(sid, 'dbgui:toggle-panel', { panel: 'replication' });
      markSessionMounted(sid);
      markSessionUnmounted(sid);

      await flushMicrotasks();
      assert.deepEqual(log, []);

      // After unmount, new events queue again instead of emitting immediately.
      queueOrEmitForSession(sid, 'dbgui:toggle-panel', { panel: 'watch' });
      assert.deepEqual(log, []);
      markSessionMounted(sid);
      await flushMicrotasks();
      assert.deepEqual(log, ['watch']);
    } finally {
      off();
      markSessionUnmounted(sid);
    }
  });
});

describe('parseChangelog CRLF handling', () => {
  test('CRLF and LF inputs produce identical Release structures with no CR characters', () => {
    const lf = [
      '# Changelog',
      '',
      '## [Unreleased]',
      '',
      '- unshipped item',
      '',
      '## [1.6.1] — 2026-09-01',
      '',
      '- fixed CRLF parsing',
      '- added typed events',
      '',
      '## [1.6.0] - 2026-08-15',
      '',
      '- initial release',
      '',
    ].join('\n');

    const crlf = lf.replace(/\n/g, '\r\n');
    const fromLf = parseChangelog(lf);
    const fromCrlf = parseChangelog(crlf);

    assert.deepEqual(fromCrlf, fromLf);
    assert.equal(fromCrlf.length, 2);
    assert.equal(fromCrlf[0].version, '1.6.1');
    assert.equal(fromCrlf[0].date, '2026-09-01');
    for (const rel of fromCrlf) {
      assert.ok(!rel.version.includes('\r'));
      assert.ok(!rel.date.includes('\r'));
      for (const line of rel.body) {
        assert.ok(!line.includes('\r'), `unexpected CR in body line: ${JSON.stringify(line)}`);
      }
    }
  });
});

describe('paletteCatalog', () => {
  test('PostgreSQL queries use pg_catalog and include materialized views (relkind m)', () => {
    const objSql = buildPaletteObjectsSql('postgres');
    const colSql = buildPaletteColumnsSql('postgres');
    assert.ok(objSql && objSql.includes('pg_catalog.pg_class') && objSql.includes("'m'"));
    assert.ok(colSql && colSql.includes('pg_catalog.pg_attribute') && colSql.includes("'m'"));
  });

  test('SQLite columns query uses pragma_table_xinfo with hidden IN (0,2,3)', () => {
    const colSql = buildPaletteColumnsSql('sqlite', ['main', 'aux']);
    assert.ok(colSql && colSql.includes('JOIN pragma_table_xinfo(m.name) p'));
    assert.ok(colSql && colSql.includes('p.hidden IN (0,2,3)'));
    assert.ok(colSql && colSql.includes('"aux".sqlite_master'));
  });

  test('caches per session within TTL, invalidates on forgetPaletteCatalog, and ignores non-SQL engines', async () => {
    const sid = 'palette-cache-test';
    forgetPaletteCatalog(sid);

    let clock = 10_000;
    let queries = 0;
    const query = async (sql: string) => {
      queries += 1;
      if (sql.includes('pg_attribute')) {
        return {
          columns: [],
          rows: [['public', 'mv_sales', 'total']],
          rows_affected: 0,
          execution_ms: 1,
          truncated: false,
        };
      }
      return {
        columns: [],
        rows: [['public', 'mv_sales', 'view']],
        rows_affected: 0,
        execution_ms: 1,
        truncated: false,
      };
    };

    try {
      const first = await loadPaletteCatalog(sid, 'postgres', { ttlMs: 60_000, now: () => clock, query });
      assert.equal(queries, 2);
      assert.equal(first.objects[0].qualified, 'public.mv_sales');
      assert.equal(first.columns[0].qualified, 'public.mv_sales.total');

      // Within TTL: served from cache without firing new queries.
      clock += 30_000;
      const second = await loadPaletteCatalog(sid, 'postgres', { ttlMs: 60_000, now: () => clock, query });
      assert.equal(queries, 2);
      assert.deepEqual(second, first);

      // After forget: re-queries immediately.
      forgetPaletteCatalog(sid);
      await loadPaletteCatalog(sid, 'postgres', { ttlMs: 60_000, now: () => clock, query });
      assert.equal(queries, 4);

      // After TTL expiry: re-queries.
      clock += 60_001;
      await loadPaletteCatalog(sid, 'postgres', { ttlMs: 60_000, now: () => clock, query });
      assert.equal(queries, 6);

      // Non-SQL engines short-circuit without calling query.
      const redisRes = await loadPaletteCatalog('redis-sid', 'redis', { query });
      assert.deepEqual(redisRes, { objects: [], columns: [] });
      assert.equal(queries, 6);
    } finally {
      forgetPaletteCatalog(sid);
    }
  });
});
