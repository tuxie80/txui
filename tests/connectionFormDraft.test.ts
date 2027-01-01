import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import {
  createInitialDraft,
  connectionFormReducer,
  buildConnectionPayload,
  validateConnectionDraft,
  isAdvancedDraftInUse,
} from '../src/components/connectionForm/draftReducer.ts';
import { parseConnectionUrl } from '../src/utils/connUrl.ts';
import { QUACK_SSL_FINGERPRINT_PARAM } from '../src/utils/quack.ts';
import type { ConnectionConfig } from '../src/types';

describe('createInitialDraft', () => {
  test('populates defaults for a brand-new connection and honours initialGroup', () => {
    const d = createInitialDraft(undefined, 'prod/eu');
    assert.equal(d.engine, 'mysql');
    assert.equal(d.name, '');
    assert.equal(d.host, '');
    assert.equal(d.port, null);
    assert.equal(d.group, 'prod/eu');
    assert.equal(d.sslMode, 'preferred');
    assert.equal(d.autocommit, true);
    assert.equal(d.sshPort, 22);
    assert.equal(d.duckdbMode, 'local');
    assert.deepEqual(d.extraRows, []);
  });

  test('hydrates an existing connection and separates dedicated extra_params', () => {
    const initial: Partial<ConnectionConfig> = {
      id: 'conn-123',
      name: 'Analytics CH',
      engine: 'clickhouse',
      host: 'ch.internal',
      port: 8443,
      user: 'analyst',
      database: 'events',
      ssl_ca_path: '/etc/ssl/ca.pem',
      extra_params: {
        max_memory_usage: '1000000000',
        max_rows_to_read: '500000',
        max_threads: '8',
      },
      labels: [{ name: 'prod', hidden: false }, { name: 'billing', hidden: true }],
      db_filter: ['events', 'metrics'],
      connect_timeout_secs: 15,
    };
    const d = createInitialDraft(initial, 'ignored-folder');
    assert.equal(d.engine, 'clickhouse');
    assert.equal(d.showSsl, true);
    assert.equal(d.chMaxMemory, '1000000000');
    assert.equal(d.chMaxRows, '500000');
    assert.deepEqual(d.extraRows, [{ k: 'max_threads', v: '8' }]);
    assert.equal(d.labelText, 'prod, .billing');
    assert.equal(d.dbFilterText, 'events, metrics');
    assert.equal(d.connectTimeout, '15');
    assert.equal(isAdvancedDraftInUse(d), true);
  });

  test('detects remote DuckDB (Quack) mode and lifts fingerprint from extra_params', () => {
    const d = createInitialDraft({
      engine: 'duckdb',
      file_path: 'quack://remote.example:9494',
      extra_params: {
        [QUACK_SSL_FINGERPRINT_PARAM]: 'AA:BB:CC',
        threads: '4',
      },
    });
    assert.equal(d.duckdbMode, 'remote');
    assert.equal(d.quackFingerprint, 'AA:BB:CC');
    assert.deepEqual(d.extraRows, [{ k: 'threads', v: '4' }]);
  });
});

describe('connectionFormReducer', () => {
  test('SET and PATCH update fields immutably and RESET restores initial state', () => {
    const initial = createInitialDraft(undefined, 'team-a');
    const s1 = connectionFormReducer(initial, { type: 'SET', field: 'name', value: 'Primary' });
    assert.equal(s1.name, 'Primary');
    assert.equal(initial.name, '');

    const s2 = connectionFormReducer(s1, {
      type: 'PATCH',
      patch: { host: 'db.local', port: 3307, readOnly: true },
    });
    assert.equal(s2.host, 'db.local');
    assert.equal(s2.port, 3307);
    assert.equal(s2.readOnly, true);

    const s3 = connectionFormReducer(s2, { type: 'RESET', initialGroup: 'team-b' });
    assert.equal(s3.name, '');
    assert.equal(s3.host, '');
    assert.equal(s3.port, null);
    assert.equal(s3.readOnly, false);
    assert.equal(s3.group, 'team-b');
  });

  test('SET_ENGINE clears stale defaults from the previous engine', () => {
    const s0 = createInitialDraft({
      engine: 'mysql',
      host: '127.0.0.1',
      port: 3306,
      user: 'root',
      database: '',
    });
    const s1 = connectionFormReducer(s0, { type: 'SET_ENGINE', engine: 'postgres' });
    assert.equal(s1.engine, 'postgres');
    assert.equal(s1.port, null);
    assert.equal(s1.user, '');
  });

  test('LOAD_URL applies parsed PostgreSQL and Redis URLs and preserves existing extra rows', () => {
    const pgUrl = parseConnectionUrl(
      'postgresql://alice:s3cr3t@pg.example.com:5433/appdb?sslmode=verify-full&application_name=TxUI&connect_timeout=10&work_mem=64MB',
    );
    assert.equal(pgUrl.ok, true);
    if (!pgUrl.ok) return;

    const base = connectionFormReducer(createInitialDraft(), {
      type: 'SET',
      field: 'extraRows',
      value: [{ k: 'existing', v: '1' }, { k: 'work_mem', v: '16MB' }],
    });
    const loaded = connectionFormReducer(base, { type: 'LOAD_URL', parsed: pgUrl });
    assert.equal(loaded.engine, 'postgres');
    assert.equal(loaded.host, 'pg.example.com');
    assert.equal(loaded.port, 5433);
    assert.equal(loaded.user, 'alice');
    assert.equal(loaded.password, 's3cr3t');
    assert.equal(loaded.database, 'appdb');
    assert.equal(loaded.sslMode, 'verify_full');
    assert.equal(loaded.applicationName, 'TxUI');
    assert.equal(loaded.connectTimeout, '10');
    assert.equal(loaded.name, 'alice@pg.example.com');
    assert.deepEqual(loaded.extraRows, [
      { k: 'existing', v: '1' },
      { k: 'work_mem', v: '64MB' },
    ]);

    const redisUrl = parseConnectionUrl('redis://redis.local:6380/5');
    assert.equal(redisUrl.ok, true);
    if (!redisUrl.ok) return;
    const loadedRedis = connectionFormReducer(createInitialDraft(), { type: 'LOAD_URL', parsed: redisUrl });
    assert.equal(loadedRedis.engine, 'redis');
    assert.equal(loadedRedis.database, '5');
    assert.equal(loadedRedis.port, 6380);
  });
});

describe('buildConnectionPayload across engines', () => {
  test('MySQL: resolves defaults, IAM, labels/tags, db_filter, SSH, prod flags, strips PG application_name', () => {
    const draft = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'mysql',
        name: '  Prod MySQL  ',
        environment: 'prod',
        prodAllowDdl: true,
        prodAllowUnfiltered: false,
        useIamAuth: true,
        iamKeyPath: '/keys/sa.json',
        applicationName: 'should-be-dropped-for-mysql',
        labelText: 'eu-west, .internal',
        dbFilterText: 'shop, analytics',
        useSsh: true,
        sshHost: 'bastion.example',
        sshPort: 2222,
        sshUser: 'ops',
        sshAcceptNewHost: true,
        passwordExec: 'op read op://vault/mysql/pw',
        passwordExecTtl: '300',
        charset: 'utf8mb4',
      },
    });
    const cfg = buildConnectionPayload(draft);
    assert.equal(cfg.name, 'Prod MySQL');
    assert.equal(cfg.host, 'localhost');
    assert.equal(cfg.port, 3306);
    assert.equal(cfg.user, 'root');
    assert.equal(cfg.application_name, null);
    assert.equal(cfg.use_iam_auth, true);
    assert.equal(cfg.iam_key_path, '/keys/sa.json');
    assert.equal(cfg.prod_allow_ddl, true);
    assert.equal(cfg.prod_allow_unfiltered_write, false);
    assert.deepEqual(cfg.labels, [
      { name: 'eu-west', hidden: false },
      { name: 'internal', hidden: true },
    ]);
    assert.deepEqual(cfg.tags, ['eu-west']);
    assert.deepEqual(cfg.db_filter, ['shop', 'analytics']);
    assert.equal(cfg.use_ssh, true);
    assert.equal(cfg.ssh_host, 'bastion.example');
    assert.equal(cfg.ssh_port, 2222);
    assert.equal(cfg.ssh_accept_new_host, true);
    assert.equal(cfg.password_exec, 'op read op://vault/mysql/pw');
    assert.equal(cfg.password_exec_ttl_secs, 300);
    assert.equal(cfg.charset, 'utf8mb4');
  });

  test('Postgres: preserves application_name, IAM, pool settings, omits db_filter and non-prod flags', () => {
    const draft = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'postgres',
        name: 'Staging PG',
        environment: 'dev',
        prodAllowDdl: true,
        applicationName: 'TxUI-Staging',
        dbFilterText: 'ignored_db',
        poolMax: '12',
        stmtTimeout: '30',
      },
    });
    const cfg = buildConnectionPayload(draft, { id: 'existing-id' });
    assert.equal(cfg.id, 'existing-id');
    assert.equal(cfg.port, 5432);
    assert.equal(cfg.user, 'postgres');
    assert.equal(cfg.database, 'postgres');
    assert.equal(cfg.application_name, 'TxUI-Staging');
    assert.equal(cfg.prod_allow_ddl, false);
    assert.deepEqual(cfg.db_filter, []);
    assert.equal(cfg.pool_max, 12);
    assert.equal(cfg.statement_timeout_secs, 30);
  });

  test('Redis: carries sentinel_master, resolves port 6379, validates db number', () => {
    const draft = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'redis',
        name: 'Cache',
        database: '3',
        sentinelMaster: ' mymaster ',
        useIamAuth: true,
      },
    });
    assert.equal(validateConnectionDraft(draft), null);
    const cfg = buildConnectionPayload(draft);
    assert.equal(cfg.port, 6379);
    assert.equal(cfg.database, '3');
    assert.equal(cfg.sentinel_master, 'mymaster');
    assert.equal(cfg.use_iam_auth, false);
    assert.deepEqual(cfg.db_filter, []);

    const badRedis = connectionFormReducer(draft, { type: 'SET', field: 'database', value: '99' });
    assert.ok(validateConnectionDraft(badRedis));
  });

  test('ClickHouse: merges ceiling params over manual extra_params and keeps db_filter', () => {
    const draft = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'clickhouse',
        name: 'CH',
        chMaxMemory: '500000000',
        chMaxRows: '10000',
        extraRows: [{ k: 'max_threads', v: '4' }],
        dbFilterText: 'default, logs',
      },
    });
    const cfg = buildConnectionPayload(draft);
    assert.equal(cfg.port, 8123);
    assert.equal(cfg.user, 'default');
    assert.equal(cfg.database, 'default');
    assert.deepEqual(cfg.db_filter, ['default', 'logs']);
    assert.deepEqual(cfg.extra_params, {
      max_threads: '4',
      max_memory_usage: '500000000',
      max_rows_to_read: '10000',
    });
  });

  test('SQLite, DuckDB (local & remote Quack), and Parquet strip password_exec and resolve file paths', () => {
    const sqliteDraft = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'sqlite',
        name: 'Local SQLite',
        filePath: '/data/app.sqlite',
        passwordExec: 'should-be-nulled',
      },
    });
    assert.equal(validateConnectionDraft(sqliteDraft), null);
    const sqliteCfg = buildConnectionPayload(sqliteDraft);
    assert.equal(sqliteCfg.file_path, '/data/app.sqlite');
    assert.equal(sqliteCfg.password_exec, null);
    assert.equal(sqliteCfg.database, 'main');

    const parquetDraft = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'parquet',
        name: 'Dataset',
        filePath: '/data/events.parquet',
      },
    });
    assert.equal(validateConnectionDraft(parquetDraft), null);
    const parquetCfg = buildConnectionPayload(parquetDraft);
    assert.equal(parquetCfg.file_path, '/data/events.parquet');
    assert.equal(parquetCfg.password_exec, null);

    const duckdbLocal = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'duckdb',
        name: 'Scratch',
        duckdbMode: 'local',
        filePath: ':memory:',
      },
    });
    assert.equal(validateConnectionDraft(duckdbLocal), null);
    assert.equal(buildConnectionPayload(duckdbLocal).file_path, ':memory:');

    const duckdbRemote = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'duckdb',
        name: 'Quack Remote',
        duckdbMode: 'remote',
        filePath: 'quack:db.internal:9494',
        quackFingerprint: 'SHA256:abc',
      },
    });
    assert.equal(validateConnectionDraft(duckdbRemote), null);
    const quackCfg = buildConnectionPayload(duckdbRemote);
    assert.equal(quackCfg.file_path, 'quack://db.internal:9494');
    assert.equal(quackCfg.extra_params[QUACK_SSL_FINGERPRINT_PARAM], 'SHA256:abc');
    assert.equal(quackCfg.password_exec, null);
  });

  test('SQL Server and MongoDB: trust_server_cert, db_filter, and defaults', () => {
    const mssqlDraft = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'sqlserver',
        name: 'MSSQL Dev',
        trustCert: true,
        dbFilterText: 'master, app',
      },
    });
    const mssqlCfg = buildConnectionPayload(mssqlDraft);
    assert.equal(mssqlCfg.port, 1433);
    assert.equal(mssqlCfg.trust_server_cert, true);
    assert.deepEqual(mssqlCfg.db_filter, ['master', 'app']);

    const mongoDraft = connectionFormReducer(createInitialDraft(), {
      type: 'PATCH',
      patch: {
        engine: 'mongodb',
        name: 'Mongo Cluster',
        dbFilterText: 'orders',
      },
    });
    const mongoCfg = buildConnectionPayload(mongoDraft);
    assert.equal(mongoCfg.port, 27017);
    assert.deepEqual(mongoCfg.db_filter, ['orders']);
  });
});
