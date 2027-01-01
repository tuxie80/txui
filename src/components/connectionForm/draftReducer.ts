/**
 * Pure draft state, reducer, validation, and payload builder for ConnectionForm.
 *
 * Keeps all connection-field state transitions, URL paste mapping, engine
 * switching, and ConnectionConfig serialization testable under `node --test`
 * without React or Tauri dependencies.
 */
import type { ConnectionConfig, Engine, SslMode } from '../../types';
import {
  clickhouseCeilingParams,
  CH_CEILING_KEYS,
  type ParsedConnectionUrlOk,
} from '../../utils/connUrl.ts';
import {
  resolveDefaults,
  clearStaleDefaults,
} from '../../utils/connDefaults.ts';
import {
  portError,
  sshPortError,
  redisDbError,
  filePathError,
} from '../../utils/connValidate.ts';
import {
  parseLabels,
  formatLabels,
  labelsFromTags,
} from '../../utils/labels.ts';
import {
  dbFilterApplies,
  parseDbFilter,
  formatDbFilter,
} from '../../utils/dbFilter.ts';
import { sentinelMasterConfig } from '../../utils/redisTopology.ts';
import {
  isQuackUri,
  parseQuackUri,
  quackPathError,
  QUACK_SSL_FINGERPRINT_PARAM,
} from '../../utils/quack.ts';

export interface ExtraParamRow {
  k: string;
  v: string;
}

export interface ConnectionFormDraft {
  engine: Engine;
  name: string;
  host: string;
  port: number | null;
  user: string;
  password: string;
  database: string;
  sentinelMaster: string;
  filePath: string;
  duckdbMode: 'local' | 'remote';
  quackFingerprint: string;
  group: string;
  color: string | null;
  environment: string;
  readOnly: boolean;
  autocommit: boolean;
  prodAllowDdl: boolean;
  prodAllowUnfiltered: boolean;
  notes: string;
  autoConnect: boolean;
  labelText: string;
  dbFilterText: string;
  sslMode: SslMode;

  // SSH tunnel
  useSsh: boolean;
  sshHost: string;
  sshPort: number;
  sshUser: string;
  sshKeyPath: string;
  sshAcceptNewHost: boolean;
  sshJump: string;
  useSshPassword: boolean;
  sshPassword: string;

  // SSL certs
  showSsl: boolean;
  sslCaPath: string;
  trustCert: boolean;
  sslCertPath: string;
  sslKeyPath: string;

  // Cloud SQL IAM auth
  useIamAuth: boolean;
  iamKeyPath: string;

  // Password command (W5.1)
  passwordExec: string;
  passwordExecTtl: string;

  // Advanced (connection tuning / pool)
  connectTimeout: string;
  queryTimeout: string;
  applicationName: string;
  socketPath: string;
  charset: string;
  collation: string;
  timeZone: string;
  initSql: string;
  logDir: string;
  enableCleartext: boolean;
  poolMax: string;
  poolAcquire: string;
  poolIdle: string;
  stmtTimeout: string;
  chMaxMemory: string;
  chMaxRows: string;
  extraRows: ExtraParamRow[];
}

export type SetDraftFieldAction = {
  [K in keyof ConnectionFormDraft]: {
    type: 'SET';
    field: K;
    value: ConnectionFormDraft[K];
  };
}[keyof ConnectionFormDraft];

export type ConnectionFormAction =
  | SetDraftFieldAction
  | { type: 'PATCH'; patch: Partial<ConnectionFormDraft> }
  | { type: 'RESET'; initial?: Partial<ConnectionConfig>; initialGroup?: string }
  | { type: 'LOAD_URL'; parsed: ParsedConnectionUrlOk }
  | { type: 'SET_ENGINE'; engine: Engine };

export function createInitialDraft(
  initial?: Partial<ConnectionConfig>,
  initialGroup?: string,
): ConnectionFormDraft {
  return {
    engine: initial?.engine ?? 'mysql',
    name: initial?.name ?? '',
    host: initial?.host ?? '',
    port: initial?.port ?? null,
    user: initial?.user ?? '',
    password: '',
    database: initial?.database ?? '',
    sentinelMaster: initial?.sentinel_master ?? '',
    filePath: initial?.file_path ?? '',
    duckdbMode: initial?.file_path && isQuackUri(initial.file_path) ? 'remote' : 'local',
    quackFingerprint: initial?.extra_params?.[QUACK_SSL_FINGERPRINT_PARAM] ?? '',
    group: initial?.group ?? initialGroup ?? '',
    color: initial?.color ?? null,
    environment: initial?.environment ?? '',
    readOnly: initial?.read_only ?? false,
    autocommit: initial?.autocommit ?? true,
    prodAllowDdl: initial?.prod_allow_ddl ?? false,
    prodAllowUnfiltered: initial?.prod_allow_unfiltered_write ?? false,
    notes: initial?.notes ?? '',
    autoConnect: initial?.auto_connect ?? false,
    labelText: formatLabels(
      initial?.labels?.length ? initial.labels : labelsFromTags(initial?.tags),
    ),
    dbFilterText: formatDbFilter(initial?.db_filter),
    sslMode: initial?.ssl_mode ?? 'preferred',

    // SSH tunnel
    useSsh: initial?.use_ssh ?? false,
    sshHost: initial?.ssh_host ?? '',
    sshPort: initial?.ssh_port ?? 22,
    sshUser: initial?.ssh_user ?? '',
    sshKeyPath: initial?.ssh_key_path ?? '',
    sshAcceptNewHost: initial?.ssh_accept_new_host ?? false,
    sshJump: initial?.ssh_jump ?? '',
    useSshPassword: initial?.use_ssh_password ?? false,
    sshPassword: '',

    // SSL certs
    showSsl: !!(initial?.ssl_ca_path || initial?.ssl_cert_path || initial?.ssl_key_path),
    sslCaPath: initial?.ssl_ca_path ?? '',
    trustCert: !!initial?.trust_server_cert,
    sslCertPath: initial?.ssl_cert_path ?? '',
    sslKeyPath: initial?.ssl_key_path ?? '',

    // Cloud SQL IAM auth
    useIamAuth: initial?.use_iam_auth ?? false,
    iamKeyPath: initial?.iam_key_path ?? '',

    // Password command (W5.1)
    passwordExec: initial?.password_exec ?? '',
    passwordExecTtl: initial?.password_exec_ttl_secs?.toString() ?? '',

    // Advanced
    connectTimeout: initial?.connect_timeout_secs?.toString() ?? '',
    queryTimeout: initial?.query_timeout_secs?.toString() ?? '',
    applicationName: initial?.application_name ?? '',
    socketPath: initial?.socket_path ?? '',
    charset: initial?.charset ?? '',
    collation: initial?.collation ?? '',
    timeZone: initial?.time_zone ?? '',
    initSql: initial?.init_sql ?? '',
    logDir: initial?.log_dir ?? '',
    enableCleartext: initial?.enable_cleartext_plugin ?? false,
    poolMax: initial?.pool_max?.toString() ?? '',
    poolAcquire: initial?.pool_acquire_timeout_secs?.toString() ?? '',
    poolIdle: initial?.pool_idle_timeout_secs?.toString() ?? '',
    stmtTimeout: initial?.statement_timeout_secs?.toString() ?? '',
    chMaxMemory: initial?.extra_params?.['max_memory_usage'] ?? '',
    chMaxRows: initial?.extra_params?.['max_rows_to_read'] ?? '',
    extraRows: Object.entries(initial?.extra_params ?? {})
      .filter(([k]) => !(CH_CEILING_KEYS as readonly string[]).includes(k)
        && k !== QUACK_SSL_FINGERPRINT_PARAM)
      .map(([k, v]) => ({ k, v })),
  };
}

export function connectionFormReducer(
  state: ConnectionFormDraft,
  action: ConnectionFormAction,
): ConnectionFormDraft {
  switch (action.type) {
    case 'SET':
      return { ...state, [action.field]: action.value };

    case 'PATCH':
      return { ...state, ...action.patch };

    case 'RESET':
      return createInitialDraft(action.initial, action.initialGroup);

    case 'SET_ENGINE': {
      const next = clearStaleDefaults(
        { host: state.host ?? '', port: state.port, user: state.user ?? '', database: state.database ?? '' },
        state.engine,
        action.engine,
      );
      return {
        ...state,
        engine: action.engine,
        port: next.port,
        user: next.user,
        database: next.database,
      };
    }

    case 'LOAD_URL': {
      const p = action.parsed;
      const next: ConnectionFormDraft = {
        ...state,
        engine: p.engine,
        port: p.port,
      };
      if (p.engine === 'duckdb') {
        next.duckdbMode = 'remote';
        if (p.filePath) next.filePath = p.filePath;
      }
      if (p.host) next.host = p.host;
      if (p.user) next.user = p.user;
      if (p.password) next.password = p.password;
      const db = p.engine === 'redis' && p.redisDb != null ? String(p.redisDb) : p.database;
      if (db) next.database = db;
      if (p.sslMode) next.sslMode = p.sslMode;
      if (p.connectTimeoutSecs != null) next.connectTimeout = String(p.connectTimeoutSecs);
      if (p.applicationName) next.applicationName = p.applicationName;
      if (p.socketPath) next.socketPath = p.socketPath;
      if (p.readOnly) next.readOnly = true;
      const extra = Object.entries(p.extraParams);
      if (extra.length > 0) {
        const rows = state.extraRows.filter(r => !(r.k in p.extraParams));
        next.extraRows = [...rows, ...extra.map(([k, v]) => ({ k, v }))];
      }
      if (!state.name.trim()) {
        next.name = `${p.user || 'db'}@${p.host ?? p.socketPath ?? 'localhost'}`;
      }
      return next;
    }
  }
}

/** Empty/invalid numeric fields become null (backend defaults apply). */
function toNum(s: string): number | null {
  const t = s.trim();
  if (!t) return null;
  const n = Number(t);
  return Number.isInteger(n) && n >= 0 ? n : null;
}

export function isFileEngine(engine: Engine): boolean {
  return engine === 'sqlite' || engine === 'parquet' || engine === 'duckdb';
}

export function isAdvancedDraftInUse(draft: ConnectionFormDraft): boolean {
  return !!(
    draft.connectTimeout || draft.queryTimeout || draft.applicationName
    || draft.socketPath || draft.charset || draft.collation || draft.timeZone
    || draft.initSql || draft.logDir || draft.enableCleartext
    || draft.poolMax || draft.poolAcquire || draft.poolIdle || draft.stmtTimeout
    || draft.chMaxMemory || draft.chMaxRows || draft.extraRows.some(r => r.k.trim())
  );
}

/** Validation ahead of both Save and Test so impossible values never leave the form. */
export function validateConnectionDraft(draft: ConnectionFormDraft): string | null {
  if (draft.engine === 'duckdb' && draft.duckdbMode === 'remote') {
    return quackPathError(draft.filePath);
  }
  if (isFileEngine(draft.engine)) {
    return filePathError(draft.filePath, draft.engine as 'sqlite' | 'parquet' | 'duckdb');
  }
  const p = portError(draft.port);
  if (p) return p;
  if (draft.engine === 'redis') {
    const r = redisDbError(draft.database ?? '');
    if (r) return r;
  }
  if (draft.useSsh) {
    const s = sshPortError(draft.sshPort);
    if (s) return s;
  }
  return null;
}

export function buildConnectionPayload(
  draft: ConnectionFormDraft,
  initial?: Partial<ConnectionConfig>,
): ConnectionConfig {
  const iamCapable = draft.engine === 'mysql' || draft.engine === 'postgres';
  const isFile = isFileEngine(draft.engine);

  const extraParams: Record<string, string> = {};
  for (const r of draft.extraRows) {
    if (r.k.trim()) extraParams[r.k.trim()] = r.v;
  }
  // ClickHouse memory / row ceilings ride along as session settings. They are
  // added last so the dedicated inputs win over any stray manual entry.
  if (draft.engine === 'clickhouse') {
    Object.assign(extraParams, clickhouseCeilingParams(draft.chMaxMemory, draft.chMaxRows));
  }
  if (draft.engine === 'duckdb' && draft.duckdbMode === 'remote' && draft.quackFingerprint.trim()) {
    extraParams[QUACK_SSL_FINGERPRINT_PARAM] = draft.quackFingerprint.trim();
  }

  const parsedLabels = parseLabels(draft.labelText);

  return {
    id: initial?.id ?? '00000000-0000-0000-0000-000000000000',
    name: draft.name.trim(),
    engine: draft.engine,
    file_path: draft.engine === 'duckdb' && draft.duckdbMode === 'remote'
      ? (parseQuackUri(draft.filePath)?.endpoint ?? (draft.filePath.trim() || null))
      : draft.filePath.trim() || null,
    ...resolveDefaults(
      { host: draft.host ?? '', port: draft.port, user: draft.user ?? '', database: draft.database ?? '' },
      draft.engine,
    ),
    sentinel_master: sentinelMasterConfig(draft.engine, draft.sentinelMaster),
    ssl_mode: draft.sslMode,
    group: draft.group || null,
    color: draft.color,
    environment: draft.environment || null,
    read_only: draft.readOnly,
    autocommit: draft.autocommit,
    prod_allow_ddl: draft.environment === 'prod' ? draft.prodAllowDdl : false,
    prod_allow_unfiltered_write: draft.environment === 'prod' ? draft.prodAllowUnfiltered : false,
    notes: draft.notes.trim() || null,
    detected_flavor: null,
    detected_platform: null,
    auto_connect: draft.autoConnect,
    labels: parsedLabels,
    // Stored only where it can act — a Redis/PG/file-engine config carrying
    // a dead filter would hide nothing and confuse the export reader.
    db_filter: dbFilterApplies(draft.engine) ? parseDbFilter(draft.dbFilterText) : [],
    // Kept in step so an export stays readable by an older build.
    tags: parsedLabels.filter(l => !l.hidden).map(l => l.name),
    // SSH
    use_ssh: draft.useSsh,
    ssh_host: draft.useSsh ? (draft.sshHost || null) : null,
    ssh_port: draft.useSsh ? (draft.sshPort || 22) : null,
    ssh_user: draft.useSsh ? (draft.sshUser || null) : null,
    ssh_key_path: draft.useSsh ? (draft.sshKeyPath || null) : null,
    ssh_accept_new_host: draft.useSsh && draft.sshAcceptNewHost,
    ssh_jump: draft.useSsh ? (draft.sshJump.trim() || null) : null,
    use_ssh_password: draft.useSsh && draft.useSshPassword,
    // SSL certs
    ssl_ca_path: draft.showSsl ? (draft.sslCaPath || null) : null,
    trust_server_cert: draft.trustCert,
    ssl_cert_path: draft.showSsl ? (draft.sslCertPath || null) : null,
    ssl_key_path: draft.showSsl ? (draft.sslKeyPath || null) : null,
    use_iam_auth: iamCapable && draft.useIamAuth,
    iam_key_path: iamCapable && draft.useIamAuth ? (draft.iamKeyPath || null) : null,
    // Password command — a file engine has no login to authenticate.
    password_exec: isFile ? null : (draft.passwordExec.trim() || null),
    password_exec_ttl_secs: isFile ? null : toNum(draft.passwordExecTtl),
    // Advanced
    connect_timeout_secs: toNum(draft.connectTimeout),
    query_timeout_secs: toNum(draft.queryTimeout),
    // Only PostgreSQL carries this (startup `application_name`); MySQL's
    // `program_name` equivalent is frozen into the handshake and sqlx gives
    // us no way to send it — don't store a value no server will ever see.
    application_name: draft.engine === 'postgres' ? (draft.applicationName.trim() || null) : null,
    extra_params: extraParams,
    socket_path: draft.socketPath.trim() || null,
    init_sql: draft.initSql.trim() || null,
    log_dir: draft.logDir.trim() || null,
    charset: draft.charset.trim() || null,
    collation: draft.collation.trim() || null,
    time_zone: draft.timeZone.trim() || null,
    enable_cleartext_plugin: draft.enableCleartext,
    pool_max: toNum(draft.poolMax),
    pool_acquire_timeout_secs: toNum(draft.poolAcquire),
    pool_idle_timeout_secs: toNum(draft.poolIdle),
    statement_timeout_secs: toNum(draft.stmtTimeout),
  };
}
