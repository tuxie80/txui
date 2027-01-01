/**
 * Command Palette ("Open Anything") 6-engine catalog SQL builders & loader
 * with an in-memory per-session TTL cache.
 *
 * Extracted from `src/App.tsx` so opening the palette does not re-fire
 * 13,000-row uncached sweeps on every ⌘K / ⌘P press, never races stale
 * promises after disconnect or schema refresh, and includes PostgreSQL
 * materialized views (`pg_catalog`, matching `hooks/useSchemaCompletions.ts`).
 */
import { invoke } from '@tauri-apps/api/core';
import type { Engine, QueryResult } from '../types';

export interface PaletteObjectEntry {
  schema: string;
  name: string;
  kind: string;
  qualified: string;
}

export interface PaletteColumnEntry {
  schema: string;
  table: string;
  column: string;
  qualified: string;
}

export interface PaletteCatalog {
  objects: PaletteObjectEntry[];
  columns: PaletteColumnEntry[];
}

export const PALETTE_CATALOG_TTL_MS = 60_000;

const EMPTY_CATALOG: PaletteCatalog = { objects: [], columns: [] };

type QueryFn = (sql: string) => Promise<QueryResult>;

interface CacheEntry {
  data: PaletteCatalog;
  fetchedAt: number;
}

const catalogCache = new Map<string, CacheEntry>();
const inflightLoads = new Map<string, Promise<PaletteCatalog>>();
const sessionGenerations = new Map<string, number>();

const lit = (v: string) => `'${v.replace(/'/g, "''")}'`;
const ident = (v: string) => `"${v.replace(/"/g, '""')}"`;

/** Whether an engine supports the SQL catalog sweep for Open Anything. */
export function supportsPaletteCatalog(engine: Engine): boolean {
  return engine !== 'redis' && engine !== 'mongodb' && engine !== 'parquet';
}

/** Build the per-engine SQL statement that lists up to 5,000 objects (tables, views, routines). */
export function buildPaletteObjectsSql(engine: Engine, sqliteDbs?: string[]): string | null {
  if (!supportsPaletteCatalog(engine)) return null;
  if (engine === 'sqlite') {
    const dbs = sqliteDbs && sqliteDbs.length > 0 ? sqliteDbs : ['main'];
    const union = dbs
      .map(
        d =>
          `SELECT ${lit(d)} AS db, name, type FROM ${ident(d)}.sqlite_master ` +
          `WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%'`,
      )
      .join(' UNION ALL ');
    return `${union} LIMIT 5000`;
  }
  if (engine === 'duckdb') {
    // The catalog functions span every attached database, so the catalog
    // name rides in the "schema" half — the qualified form is the tree's
    // three-level "db.schema.name", which browse and insert both accept.
    return (
      "SELECT database_name || '.' || schema_name, table_name, 'table' FROM duckdb_tables() WHERE NOT internal " +
      "UNION ALL SELECT database_name || '.' || schema_name, view_name, 'view' FROM duckdb_views() WHERE NOT internal " +
      "UNION ALL SELECT database_name || '.' || schema_name, function_name, 'function' FROM duckdb_functions() " +
      "WHERE NOT internal AND function_type IN ('macro','table_macro') LIMIT 5000"
    );
  }
  if (engine === 'clickhouse') {
    return (
      "SELECT database, name, if(engine LIKE '%View','view','table') FROM system.tables " +
      "WHERE database NOT IN ('system','INFORMATION_SCHEMA','information_schema') AND NOT is_temporary LIMIT 5000"
    );
  }
  if (engine === 'sqlserver') {
    // information_schema is per-database — this is the session's current
    // database, same scope as the editor's schema sweep. TOP, not LIMIT.
    return (
      "SELECT TOP 5000 table_schema, table_name, CASE table_type WHEN 'VIEW' THEN 'view' ELSE 'table' END FROM information_schema.tables " +
      'UNION ALL SELECT TOP 5000 routine_schema, routine_name, LOWER(routine_type) FROM information_schema.routines'
    );
  }
  if (engine === 'postgres') {
    // pg_catalog rather than information_schema: the latter omits materialized
    // views (`relkind = 'm'`), matching `hooks/useSchemaCompletions.ts`.
    return (
      "SELECT n.nspname, c.relname, CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'view' ELSE 'table' END " +
      'FROM pg_catalog.pg_class c ' +
      'JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace ' +
      "WHERE n.nspname NOT IN ('pg_catalog','information_schema') AND n.nspname NOT LIKE 'pg\\_temp%' " +
      "AND c.relkind IN ('r','p','v','m','f') " +
      'UNION ALL ' +
      "SELECT n.nspname, p.proname, CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END " +
      'FROM pg_catalog.pg_proc p ' +
      'JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace ' +
      "WHERE n.nspname NOT IN ('pg_catalog','information_schema') AND p.prokind IN ('f','p','a','w') " +
      'LIMIT 5000'
    );
  }
  // mysql
  return (
    "SELECT table_schema, table_name, IF(table_type='VIEW','view','table') FROM information_schema.tables " +
    "WHERE table_schema NOT IN ('information_schema','performance_schema','mysql','sys') " +
    'UNION ALL SELECT routine_schema, routine_name, LOWER(routine_type) FROM information_schema.routines ' +
    "WHERE routine_schema NOT IN ('information_schema','performance_schema','mysql','sys') LIMIT 5000"
  );
}

/** Build the per-engine SQL statement that lists up to 8,000 columns. */
export function buildPaletteColumnsSql(engine: Engine, sqliteDbs?: string[]): string | null {
  if (!supportsPaletteCatalog(engine)) return null;
  if (engine === 'sqlite') {
    const dbs = sqliteDbs && sqliteDbs.length > 0 ? sqliteDbs : ['main'];
    // table_xinfo, not table_info: table_info omits generated columns,
    // so they never joined the palette. hidden IN (0,2,3) keeps ordinary
    // + VIRTUAL/STORED generated columns and drops hidden-1
    // virtual-table internals (mirrors db/sqlite.rs).
    const union = dbs
      .map(
        d =>
          `SELECT ${lit(d)} AS db, m.name, p.name FROM ${ident(d)}.sqlite_master m ` +
          `JOIN pragma_table_xinfo(m.name) p ` +
          `WHERE m.type IN ('table','view') AND m.name NOT LIKE 'sqlite_%' AND p.hidden IN (0,2,3)`,
      )
      .join(' UNION ALL ');
    return `${union} LIMIT 8000`;
  }
  if (engine === 'duckdb') {
    return (
      "SELECT database_name || '.' || schema_name, table_name, column_name " +
      'FROM duckdb_columns() WHERE NOT internal LIMIT 8000'
    );
  }
  if (engine === 'clickhouse') {
    return (
      'SELECT database, table, name FROM system.columns ' +
      "WHERE database NOT IN ('system','INFORMATION_SCHEMA','information_schema') LIMIT 8000"
    );
  }
  if (engine === 'sqlserver') {
    return (
      'SELECT TOP 8000 table_schema, table_name, column_name FROM information_schema.columns ' +
      'ORDER BY table_schema, table_name, ordinal_position'
    );
  }
  if (engine === 'postgres') {
    // pg_attribute covers tables, views, partitioned/foreign tables AND
    // materialized views (which information_schema.columns omits).
    return (
      'SELECT n.nspname, c.relname, a.attname ' +
      'FROM pg_catalog.pg_attribute a ' +
      'JOIN pg_catalog.pg_class c ON c.oid = a.attrelid ' +
      'JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace ' +
      "WHERE n.nspname NOT IN ('pg_catalog','information_schema') AND n.nspname NOT LIKE 'pg\\_temp%' " +
      "AND c.relkind IN ('r','p','v','m','f') AND a.attnum > 0 AND NOT a.attisdropped " +
      'ORDER BY n.nspname, c.relname, a.attnum LIMIT 8000'
    );
  }
  // mysql
  return (
    'SELECT table_schema, table_name, column_name FROM information_schema.columns ' +
    "WHERE table_schema NOT IN ('information_schema','performance_schema','mysql','sys') " +
    'ORDER BY table_schema, table_name, ordinal_position LIMIT 8000'
  );
}

/** Drop cached catalog entries and detach any in-flight load for `sessionId`. */
export function forgetPaletteCatalog(sessionId: string): void {
  sessionGenerations.set(sessionId, (sessionGenerations.get(sessionId) ?? 0) + 1);
  catalogCache.delete(sessionId);
  inflightLoads.delete(sessionId);
}

export interface LoadPaletteCatalogOptions {
  ttlMs?: number;
  now?: () => number;
  query?: QueryFn;
}

/**
 * Load (or return cached) Command Palette objects & columns for a session.
 * Concurrent calls for the same session share one in-flight sweep, and calling
 * `forgetPaletteCatalog(sessionId)` invalidates both cached and in-flight data.
 */
export function loadPaletteCatalog(
  sessionId: string,
  engine: Engine,
  opts: LoadPaletteCatalogOptions = {},
): Promise<PaletteCatalog> {
  if (!supportsPaletteCatalog(engine)) return Promise.resolve(EMPTY_CATALOG);

  const ttlMs = opts.ttlMs ?? PALETTE_CATALOG_TTL_MS;
  const now = opts.now ?? Date.now;
  const cached = catalogCache.get(sessionId);
  if (cached && now() - cached.fetchedAt < ttlMs) {
    return Promise.resolve(cached.data);
  }

  const existing = inflightLoads.get(sessionId);
  if (existing) return existing;

  const q: QueryFn =
    opts.query ?? (sql => invoke<QueryResult>('monitor_query', { sessionId, sql }));
  const gen = sessionGenerations.get(sessionId) ?? 0;

  const promise: Promise<PaletteCatalog> = (async () => {
    let sqliteDbs: string[] | undefined;
    if (engine === 'sqlite') {
      try {
        const res = await q('SELECT name FROM pragma_database_list ORDER BY seq');
        sqliteDbs = res.rows.map(r => String(r[0]));
      } catch {
        sqliteDbs = ['main'];
      }
    }

    const objSql = buildPaletteObjectsSql(engine, sqliteDbs);
    const colSql = buildPaletteColumnsSql(engine, sqliteDbs);

    const [objRes, colRes] = await Promise.all([
      objSql ? q(objSql).catch(() => null) : Promise.resolve(null),
      colSql ? q(colSql).catch(() => null) : Promise.resolve(null),
    ]);

    const objects: PaletteObjectEntry[] = !objRes
      ? []
      : objRes.rows.map(row => {
          const schema = String(row[0]);
          const name = String(row[1]);
          const kind = String(row[2]);
          return { schema, name, kind, qualified: `${schema}.${name}` };
        });

    const columns: PaletteColumnEntry[] = !colRes
      ? []
      : colRes.rows.map(row => {
          const schema = String(row[0]);
          const table = String(row[1]);
          const column = String(row[2]);
          return { schema, table, column, qualified: `${schema}.${table}.${column}` };
        });

    const result: PaletteCatalog = { objects, columns };
    // Never cache if forgotten mid-flight or if both queries failed transiently.
    if ((sessionGenerations.get(sessionId) ?? 0) === gen && (objRes !== null || colRes !== null)) {
      catalogCache.set(sessionId, { data: result, fetchedAt: now() });
    }
    return result;
  })().finally(() => {
    if ((sessionGenerations.get(sessionId) ?? 0) === gen) {
      inflightLoads.delete(sessionId);
    }
  });

  inflightLoads.set(sessionId, promise);
  return promise;
}
