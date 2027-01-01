import { errorDisplay } from '../utils/appError';
import { useEffect, useReducer, useRef, useState } from 'react';
import { ConnectionsStore } from '../store/connections';
import type { ConnectionConfig, Engine } from '../types';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog, save as saveDialog } from '@tauri-apps/plugin-dialog';
import { parseConnectionUrl } from '../utils/connUrl';
import { sshPortError } from '../utils/connValidate';
import { withDeadline, connectDeadlineMs } from '../utils/withDeadline';
import { stagedDeadlineMs, verdictLine } from '../utils/connDiag';
import type { StagedConnectResult } from '../utils/connDiag';
import { ConnDiagChecklist } from './ConnDiagChecklist';
import { DialogResizeHandle } from './DialogResizeHandle';
import {
  ENGINE_DEFAULTS, DEFAULT_HOST, databasePlaceholder,
} from '../utils/connDefaults';
import { EngineLogo } from './engineLogos';
import { PALETTE } from '../utils/palette';
import { basename } from '../utils/platform';
import { parseLabels } from '../utils/labels';
import { parseDbFilter } from '../utils/dbFilter';
import { ParquetSchemaDialog } from './ParquetSchemaDialog';
import { securityCopyFrom } from '../utils/connSecurity';
import { isQuackUri } from '../utils/quack';
import {
  createInitialDraft,
  connectionFormReducer,
  buildConnectionPayload,
  validateConnectionDraft,
  isFileEngine,
  isAdvancedDraftInUse,
} from './connectionForm/draftReducer';
import { SecurityTab, type SshHostKey } from './connectionForm/SecurityTab';
import { AdvancedTab } from './connectionForm/AdvancedTab';

const ENGINE_LABELS: Record<Engine, string> = {
  mysql:      'MySQL / MariaDB / Percona',
  postgres:   'PostgreSQL',
  redis:      'Redis',
  clickhouse: 'ClickHouse (HTTP)',
  sqlite:     'SQLite (file)',
  parquet:    'Parquet (file or folder)',
  duckdb:     'DuckDB (file, :memory: or Quack)',
  mongodb:    'MongoDB',
  sqlserver:  'SQL Server',
};

interface Props {
  initial?: Partial<ConnectionConfig>;
  /** prefilled folder path for a brand-new connection (sidebar folder menu) */
  initialGroup?: string;
  /** Empty password fields mean "leave the stored secret unchanged". */
  onSave: (config: ConnectionConfig, password: string, sshPassword: string) => Promise<void>;
  onCancel: () => void;
}

type CFTab = 'connection' | 'options' | 'security' | 'advanced';
const CF_TABS: ReadonlyArray<{ id: CFTab; label: string }> = [
  { id: 'connection', label: 'Connection' },
  { id: 'options',    label: 'Options' },
  { id: 'security',   label: 'SSH / SSL' },
  { id: 'advanced',   label: 'Advanced' },
];

export function ConnectionForm({ initial, initialGroup, onSave, onCancel }: Props) {
  const [draft, dispatch] = useReducer(
    connectionFormReducer,
    undefined,
    () => createInitialDraft(initial, initialGroup),
  );

  const {
    engine, name, host, port, user, password, database, sentinelMaster,
    filePath, duckdbMode, quackFingerprint, group, color, environment,
    readOnly, autocommit, prodAllowDdl, prodAllowUnfiltered, notes,
    autoConnect, labelText, dbFilterText, useSsh, sshHost, sshPort,
    sshPassword, useIamAuth, iamKeyPath,
  } = draft;

  const [knownGroups, setKnownGroups] = useState<string[]>([]);
  const [knownConns, setKnownConns] = useState<ConnectionConfig[]>([]);
  useEffect(() => {
    ConnectionsStore.list()
      .then(cs => {
        setKnownGroups([...new Set(cs.map(c => c.group).filter((g): g is string => !!g))].sort());
        setKnownConns(cs);
      })
      .catch(() => {});
  }, []);

  const [tab, setTab] = useState<CFTab>('connection');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showParquetNew, setShowParquetNew] = useState(false);

  const [agentStatus, setAgentStatus] = useState<{ available: boolean; key_count: number } | null>(null);
  useEffect(() => {
    if (!useSsh) return;
    invoke<{ available: boolean; key_count: number }>('ssh_agent_status')
      .then(setAgentStatus)
      .catch(() => setAgentStatus(null));
  }, [useSsh]);
  const [hostKeyProbe, setHostKeyProbe] = useState<{ host: string; port: number; keys: SshHostKey[] } | null>(null);
  const [selectedHostKey, setSelectedHostKey] = useState(0);
  const [hostKeyBusy, setHostKeyBusy] = useState(false);

  const [urlWarnings, setUrlWarnings] = useState<string[]>([]);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<{ ok: boolean; msg: string } | null>(null);
  const [testDiag, setTestDiag] = useState<StagedConnectResult | null>(null);

  const [dbOptions, setDbOptions] = useState<string[]>([]);
  const [dbFetching, setDbFetching] = useState(false);
  const [dbListError, setDbListError] = useState<string | null>(null);

  function buildConfig(): ConnectionConfig {
    return buildConnectionPayload(draft, initial);
  }

  async function fetchDatabases() {
    setDbFetching(true);
    setDbListError(null);
    try {
      const config = buildConfig();
      const names = await withDeadline(
        invoke<string[]>('connect_list_databases', { config, password: password || null }),
        connectDeadlineMs(config));
      setDbOptions(names);
      if (names.length === 0) setDbListError('The server reported no databases');
    } catch (err) {
      setDbListError(errorDisplay(err));
    } finally {
      setDbFetching(false);
    }
  }

  function applySecurityCopy(sourceId: string) {
    const src = knownConns.find(c => c.id === sourceId);
    if (!src) return;
    const c = securityCopyFrom(src);
    dispatch({
      type: 'PATCH',
      patch: {
        sslMode: c.ssl_mode,
        showSsl: c.has_custom_certs,
        sslCaPath: c.ssl_ca_path,
        sslCertPath: c.ssl_cert_path,
        sslKeyPath: c.ssl_key_path,
        trustCert: c.trust_server_cert,
        useSsh: c.use_ssh,
        sshHost: c.ssh_host,
        sshPort: c.ssh_port,
        sshUser: c.ssh_user,
        sshKeyPath: c.ssh_key_path,
        sshAcceptNewHost: c.ssh_accept_new_host ?? false,
        sshJump: c.ssh_jump,
        useSshPassword: c.use_ssh_password,
        sshPassword: '',
      },
    });
  }

  function pasteUrl(raw: string) {
    const p = parseConnectionUrl(raw);
    if (!p.ok) {
      setError(`Not a valid connection URL — ${p.error} (expected e.g. mysql://user:pass@host:3306/db)`);
      return;
    }
    dispatch({ type: 'LOAD_URL', parsed: p });
    if (Object.keys(p.extraParams).length > 0
      || p.connectTimeoutSecs != null
      || p.applicationName
      || p.socketPath) {
      setTab('advanced');
    }
    setUrlWarnings(p.warnings);
    setError(null);
  }

  async function pickFile() {
    const picked = await openDialog({
      multiple: false,
      directory: false,
      filters: engine === 'sqlite'
        ? [{ name: 'SQLite database', extensions: ['sqlite', 'sqlite3', 'db', 'db3'] },
           { name: 'All files', extensions: ['*'] }]
        : engine === 'duckdb'
          ? [{ name: 'DuckDB database', extensions: ['duckdb', 'ddb', 'db'] },
             { name: 'All files', extensions: ['*'] }]
          : [{ name: 'Parquet', extensions: ['parquet', 'parq', 'pq'] },
             { name: 'All files', extensions: ['*'] }],
    });
    if (typeof picked !== 'string') return;
    dispatch({
      type: 'PATCH',
      patch: {
        filePath: picked,
        ...(!name.trim() ? { name: basename(picked).replace(/\.[^.]+$/, '') ?? picked } : {}),
      },
    });
  }

  async function pickFolder() {
    const picked = await openDialog({ multiple: false, directory: true });
    if (typeof picked !== 'string') return;
    dispatch({
      type: 'PATCH',
      patch: {
        filePath: picked,
        ...(!name.trim() ? { name: basename(picked) ?? picked } : {}),
      },
    });
  }

  async function newSqliteFile() {
    const picked = await saveDialog({
      defaultPath: 'new-database.sqlite',
      filters: [{ name: 'SQLite database', extensions: ['sqlite', 'sqlite3', 'db'] }],
    });
    if (!picked) return;
    try {
      await invoke('create_sqlite_file', { path: picked });
      dispatch({
        type: 'PATCH',
        patch: {
          filePath: picked,
          ...(!name.trim() ? { name: basename(picked).replace(/\.[^.]+$/, '') ?? picked } : {}),
        },
      });
      setError(null);
    } catch (e) {
      setError(`Could not create the database — ${errorDisplay(e)}`);
    }
  }

  async function newDuckdbFile() {
    const picked = await saveDialog({
      defaultPath: 'new-database.duckdb',
      filters: [{ name: 'DuckDB database', extensions: ['duckdb', 'ddb', 'db'] }],
    });
    if (!picked) return;
    try {
      await invoke('create_duckdb_file', { path: picked });
      dispatch({
        type: 'PATCH',
        patch: {
          filePath: picked,
          ...(!name.trim() ? { name: basename(picked).replace(/\.[^.]+$/, '') ?? picked } : {}),
        },
      });
      setError(null);
    } catch (e) {
      setError(`Could not create the database — ${errorDisplay(e)}`);
    }
  }

  function onEngineChange(e: Engine) {
    dispatch({ type: 'SET_ENGINE', engine: e });
  }

  async function inspectHostKey() {
    const invalid = sshPortError(sshPort);
    if (invalid || !sshHost.trim()) {
      setError(invalid ?? 'SSH host is required before inspecting its key');
      return;
    }
    setHostKeyBusy(true);
    setHostKeyProbe(null);
    setError(null);
    try {
      const h = sshHost.trim();
      const keys = await invoke<SshHostKey[]>('ssh_host_key_probe', { host: h, port: sshPort });
      setHostKeyProbe({ host: h, port: sshPort, keys });
      setSelectedHostKey(0);
    } catch (err) {
      setError(errorDisplay(err));
    } finally {
      setHostKeyBusy(false);
    }
  }

  async function trustHostKeyAndTest() {
    const key = hostKeyProbe?.keys[selectedHostKey];
    if (!hostKeyProbe || !key || hostKeyProbe.host !== sshHost.trim() || hostKeyProbe.port !== sshPort) {
      setHostKeyProbe(null);
      setError('The SSH endpoint changed; inspect its host key again');
      return;
    }
    setHostKeyBusy(true);
    setError(null);
    try {
      await invoke('ssh_trust_host_key', { host: hostKeyProbe.host, port: hostKeyProbe.port, key });
      setHostKeyProbe(null);
      await handleTest();
    } catch (err) {
      setError(errorDisplay(err));
    } finally {
      setHostKeyBusy(false);
    }
  }

  async function handleTest() {
    const invalid = validateConnectionDraft(draft);
    if (invalid) { setError(invalid); return; }
    setTesting(true);
    setTestResult(null);
    setTestDiag(null);
    setError(null);
    try {
      const config = buildConfig();
      const result = await withDeadline(
        ConnectionsStore.testStaged(config, password, sshPassword),
        stagedDeadlineMs(config));
      setTestDiag(result);
      setTestResult({ ok: result.verdict === 'ok', msg: verdictLine(result) });
    } catch (err) {
      setTestResult({ ok: false, msg: errorDisplay(err) });
    } finally {
      setTesting(false);
    }
  }

  async function handleSave() {
    if (!name.trim()) { setError('Name is required'); return; }
    const invalid = validateConnectionDraft(draft);
    if (invalid) { setError(invalid); return; }
    setSaving(true);
    setError(null);
    try {
      await onSave(buildConfig(), password, sshPassword);
    } catch (err) {
      setError(errorDisplay(err));
    } finally {
      setSaving(false);
    }
  }

  const isRedis = engine === 'redis';
  const isQuack = engine === 'duckdb' && duckdbMode === 'remote';
  const isFile = isFileEngine(engine);
  const engineDefaults = ENGINE_DEFAULTS[engine];

  const dbFetchWhy: string | null = isQuack
    ? 'Database lookup — Quack catalogs are listed after connecting'
    : isFile
      ? 'Database lookup — not applicable here: a file engine opens a local path'
      : isRedis
      ? 'Database lookup — Redis databases are numbered 0–15; type the number'
      : !(host.trim() && port != null && user.trim())
        ? 'Fill in host, port and user first'
        : null;

  const dbFilterWhy: string | null = isQuack
    ? 'Database filter — not applicable to a Quack ATTACH connection'
    : isFile
      ? 'Database filter — not applicable here: a file engine opens one local path'
      : isRedis
      ? 'Database filter — Redis databases are numbered 0–15; the Database # field picks one'
      : engine === 'postgres'
        ? 'Database filter — PostgreSQL connects to one database; the Database field already scopes the tree'
        : null;

  const [drag, setDrag] = useState({ x: 0, y: 0 });
  const [size, setSize] = useState<{ width: number; height: number } | null>(null);
  const dragStart = useRef<{ px: number; py: number; x: number; y: number } | null>(null);
  function onTitleDown(e: React.PointerEvent<HTMLElement>) {
    dragStart.current = { px: e.clientX, py: e.clientY, x: drag.x, y: drag.y };
    e.currentTarget.setPointerCapture(e.pointerId);
  }
  function onTitleMove(e: React.PointerEvent<HTMLElement>) {
    const s = dragStart.current;
    if (!s) return;
    setDrag({ x: s.x + e.clientX - s.px, y: s.y + e.clientY - s.py });
  }
  function onTitleUp() { dragStart.current = null; }

  const advancedInUse = isAdvancedDraftInUse(draft);

  return (
    <div className="conn-form"
         style={{
           ...(drag.x || drag.y ? { transform: `translate(${drag.x}px, ${drag.y}px)` } : {}),
           ...(size ?? {}),
         }}>
      <h2 className="cf-title"
          onPointerDown={onTitleDown} onPointerMove={onTitleMove}
          onPointerUp={onTitleUp} onPointerCancel={onTitleUp}>
        {initial?.id ? 'Edit connection' : 'New connection'}
      </h2>

      <div className="settings-tabs cf-tabs" role="tablist">
        {CF_TABS.map(t => (
          <button key={t.id} type="button" role="tab" aria-selected={tab === t.id}
                  className={`settings-tab${tab === t.id ? ' active' : ''}`}
                  onClick={() => setTab(t.id)}>
            {t.label}
            {t.id === 'advanced' && tab !== 'advanced' && advancedInUse && (
              <span className="cf-tab-dot" title="Advanced settings in use" />
            )}
          </button>
        ))}
      </div>

      {tab === 'connection' && (<>

      {!initial?.id && (
        <label>Paste connection URL (optional)
          <input
            placeholder="mysql://user:pass@host:3306/db?ssl-mode=REQUIRED — fills the fields below"
            onPaste={e => { const t = e.clipboardData.getData('text'); if (/^\w+:\/\//.test(t)) { e.preventDefault(); pasteUrl(t); } }}
            onChange={e => { if (/^\w+:\/\//.test(e.target.value)) pasteUrl(e.target.value); }}
          />
        </label>
      )}
      {urlWarnings.length > 0 && (
        <p className="form-hint" style={{ margin: 0 }}>
          URL applied with notes: {urlWarnings.join(' · ')}
        </p>
      )}

      <div className="cf-grid">
        <div className="cf-row">
          <label>Engine</label>
          <div className="cf-engine"
               title={engine === 'redis'
                 ? 'Protocol-compatible forks (Valkey, DragonflyDB, KeyDB) generally work but are untested'
                 : undefined}>
            <EngineLogo engine={engine} size={22} title={false} />
            <select value={engine} onChange={e => onEngineChange(e.target.value as Engine)}>
              {(Object.keys(ENGINE_LABELS) as Engine[]).map(k => (
                <option key={k} value={k}>{ENGINE_LABELS[k]}</option>
              ))}
            </select>
          </div>
        </div>
        <div className="cf-row">
          <label>Name</label>
          <input value={name} onChange={e => dispatch({ type: 'SET', field: 'name', value: e.target.value })} placeholder="My database" />
        </div>
        {engine === 'duckdb' && (
          <div className="cf-row">
            <label>Mode</label>
            <select value={duckdbMode} onChange={e => {
              const remote = e.target.value === 'remote';
              dispatch({
                type: 'PATCH',
                patch: {
                  duckdbMode: remote ? 'remote' : 'local',
                  ...(remote && !isQuackUri(filePath) ? { filePath: 'quack:localhost' } : {}),
                  ...(!remote && isQuackUri(filePath) ? { filePath: '' } : {}),
                },
              });
            }}>
              <option value="local">Local file / :memory:</option>
              <option value="remote">Quack remote</option>
            </select>
          </div>
        )}
        {isQuack && (
          <>
            <div className="cf-row">
              <label>Quack endpoint</label>
              <input value={filePath} onChange={e => dispatch({ type: 'SET', field: 'filePath', value: e.target.value })}
                     placeholder="quack:localhost — default port 9494" spellCheck={false}
                     title="quack:host[:port]. localhost defaults to HTTP; non-local endpoints default to HTTPS" />
            </div>
            <div className="cf-row">
              <label>Quack token</label>
              <input type="password" value={password} onChange={e => dispatch({ type: 'SET', field: 'password', value: e.target.value })}
                     placeholder="blank keeps the saved token"
                     title="Stored only in TxUI's existing secret store, never in connections.json or the endpoint" />
            </div>
            <div className="cf-row">
              <label>TLS fingerprint</label>
              <div>
                <input value={quackFingerprint} onChange={e => dispatch({ type: 'SET', field: 'quackFingerprint', value: e.target.value })}
                       placeholder="optional SHA-256 certificate fingerprint" spellCheck={false}
                       title="Required for a self-signed Quack certificate. CA-verified HTTPS (for example a reverse proxy) needs no fingerprint" />
                <p className="form-hint">localhost defaults to plain HTTP; non-local endpoints default to HTTPS. Self-signed certificates require this fingerprint — there is no trust-all option.</p>
              </div>
            </div>
          </>
        )}
        {isFile && !isQuack && (
          <div className="cf-row">
            <label>{engine === 'parquet' ? 'File / folder' : 'File'}</label>
            <div className="cf-pair">
              <input value={filePath} onChange={e => dispatch({ type: 'SET', field: 'filePath', value: e.target.value })}
                     placeholder={engine === 'sqlite'
                       ? '/path/to/database.sqlite'
                       : engine === 'duckdb'
                         ? '/path/to/database.duckdb — or :memory:'
                         : '/path/to/data.parquet — or a dataset folder'}
                     title={engine === 'parquet'
                       ? 'A single Parquet file, or a folder of them opened as one partitioned dataset. Files are immutable — New… creates an empty one with a schema you design, or Export → Parquet writes one from a result grid'
                       : engine === 'duckdb'
                         ? 'The file must already exist — a mistyped path is an error, never a new database'
                         : undefined}
                     style={{ flex: 1 }} />
              <button type="button" className="toolbar-btn" onClick={pickFile}>Browse…</button>
              {engine === 'parquet' && (
                <button type="button" className="toolbar-btn" onClick={pickFolder}
                        title="Open a whole directory of Parquet files as one partitioned dataset — hive key=value folders become filterable columns">
                  Folder…
                </button>
              )}
              {engine === 'sqlite' && (
                <button type="button" className="toolbar-btn" onClick={newSqliteFile}
                        title="Create a new, empty SQLite database (WAL, foreign keys on)">
                  New…
                </button>
              )}
              {engine === 'parquet' && (
                <button type="button" className="toolbar-btn" onClick={() => setShowParquetNew(true)}
                        title="Create a new, empty Parquet file with a schema you design">
                  New…
                </button>
              )}
              {engine === 'duckdb' && (
                <button type="button" className="toolbar-btn" onClick={newDuckdbFile}
                        title="Create a new, empty DuckDB database; existing files are never overwritten">
                  New…
                </button>
              )}
              {engine === 'duckdb' && (
                <button type="button" className="toolbar-btn"
                        title="In-memory scratch database — nothing on disk; the way to query Parquet/CSV/JSON files with read_parquet() / read_csv() / read_json()"
                        onClick={() => dispatch({
                          type: 'PATCH',
                          patch: {
                            filePath: ':memory:',
                            ...(!name.trim() ? { name: 'scratch (memory)' } : {}),
                          },
                        })}>
                  :memory:
                </button>
              )}
            </div>
          </div>
        )}
        {!isFile && (
        <div className="cf-row">
          <label>Host / Port</label>
          <div className="cf-pair">
            <input value={host ?? ''} onChange={e => dispatch({ type: 'SET', field: 'host', value: e.target.value })}
                   placeholder={DEFAULT_HOST} style={{ flex: 1 }} />
            <input type="number" min={1} max={65535} value={port ?? ''} placeholder={String(engineDefaults.port)}
                   onChange={e => dispatch({ type: 'SET', field: 'port', value: e.target.value === '' ? null : Number(e.target.value) })}
                   style={{ width: 84 }} />
          </div>
        </div>
        )}
        {!isFile && (
        <div className="cf-row">
          <label>User / Pass</label>
          <div className="cf-pair">
            <input value={user ?? ''} onChange={e => dispatch({ type: 'SET', field: 'user', value: e.target.value })}
                   placeholder={engineDefaults.user || 'user'} style={{ flex: 1 }} />
            <input type="password" value={password} onChange={e => dispatch({ type: 'SET', field: 'password', value: e.target.value })}
                   placeholder={engine === 'mysql' && useIamAuth ? 'generated IAM token' : 'password'}
                   readOnly={engine === 'mysql' && useIamAuth}
                   title={engine === 'mysql' && useIamAuth
                     ? 'Cloud SQL IAM mints a short-lived token at connect time; no stored password is used'
                     : undefined}
                   style={{ flex: 1 }} />
          </div>
        </div>
        )}
        {engine === 'mysql' && (
        <div className="cf-row">
          <label>Authentication</label>
          <div className="cf-iam-main">
            <label className="form-check">
              <input type="checkbox" checked={useIamAuth}
                     onChange={e => dispatch({ type: 'SET', field: 'useIamAuth', value: e.target.checked })} />
              Cloud SQL IAM
            </label>
            <input className={`cf-iam-path${useIamAuth ? '' : ' cf-iam-hidden'}`}
                   value={iamKeyPath} onChange={e => dispatch({ type: 'SET', field: 'iamKeyPath', value: e.target.value })}
                   placeholder="Credential JSON path — blank uses gcloud application-default credentials"
                   title="User = IAM principal. TxUI mints the short-lived password token automatically; leave blank after gcloud auth application-default login."
                   aria-hidden={!useIamAuth} tabIndex={useIamAuth ? 0 : -1} readOnly={!useIamAuth}
                   spellCheck={false} />
          </div>
        </div>
        )}
        {engine !== 'parquet' && engine !== 'duckdb' && (
        <div className="cf-row">
          <label>{isRedis ? 'Database #' : 'Database'}</label>
          <div className="cf-pair">
            <input
              value={database ?? ''}
              onChange={e => dispatch({ type: 'SET', field: 'database', value: e.target.value })}
              placeholder={databasePlaceholder(engine)}
              inputMode={isRedis ? 'numeric' : undefined}
              list={dbOptions.length > 0 ? 'dbgui-db-names' : undefined}
              style={{ flex: 1 }}
            />
            <span className={dbFetchWhy ? 'unavail' : undefined}
                  data-tip={dbFetchWhy ?? undefined}>
              <button type="button" className="toolbar-btn"
                aria-disabled={dbFetchWhy ? true : undefined}
                title={dbFetchWhy ? undefined : 'Connect with the fields above and list the server’s databases'}
                onClick={() => { if (dbFetchWhy || dbFetching) return; void fetchDatabases(); }}>
                {dbFetching ? 'Fetching…' : 'Fetch'}
              </button>
            </span>
            <datalist id="dbgui-db-names">
              {dbOptions.map(d => <option key={d} value={d} />)}
            </datalist>
          </div>
          {dbListError && <p className="form-hint" style={{ margin: 0 }}>Fetch databases: {dbListError}</p>}
        </div>
        )}
        {isRedis && (
        <div className="cf-row">
          <label>Sentinel master</label>
          <div>
            <input value={sentinelMaster} onChange={e => dispatch({ type: 'SET', field: 'sentinelMaster', value: e.target.value })}
                   placeholder="mymaster — only for a Sentinel endpoint"
                   title="When the endpoint identifies itself as Sentinel, TxUI discovers this master and rediscovers it after connection failure. Required for Sentinel; ignored for standalone and Cluster." />
            <p className="form-hint">Leave blank for standalone and Cluster. No monitored master is guessed.</p>
          </div>
        </div>
        )}
        <div className="cf-row">
          <label>Folder</label>
          <input
            list="dbgui-groups"
            value={group ?? ''}
            onChange={e => dispatch({ type: 'SET', field: 'group', value: e.target.value })}
            placeholder="prod/eu — '/' nests; pick existing or type new"
          />
          <datalist id="dbgui-groups">
            {knownGroups.map(g => <option key={g} value={g} />)}
          </datalist>
        </div>
      </div>

      <label>Appearance
        <div className="cf-appearance">
          <div className="cf-swatch-row">
            <span className="cf-swatch-label">Colour</span>
            <button type="button" className={`cf-swatch cf-swatch-none ${color === null ? 'cf-swatch-on' : ''}`}
                    title="no colour" onClick={() => dispatch({ type: 'SET', field: 'color', value: null })}>∅</button>
            <span className="cf-current" style={color ? { background: color } : undefined} />
          </div>
          <div className="cf-palette">
            {PALETTE.map(c => (
              <button key={c} type="button"
                      className={`cf-chip ${color === c ? 'cf-chip-on' : ''}`}
                      style={{ background: c }} title={c}
                      onClick={() => dispatch({ type: 'SET', field: 'color', value: c })} />
            ))}
          </div>
        </div>
      </label>

      <label>Environment
        <select value={environment} onChange={e => dispatch({ type: 'SET', field: 'environment', value: e.target.value })}>
          <option value="">— none —</option>
          <option value="dev">dev</option>
          <option value="test">test</option>
          <option value="prod">prod (confirm before writes)</option>
        </select>
      </label>

      {environment === 'prod' && (
        <div className="cf-prod-warn">
          <div className="cf-prod-warn-title">⚠ Production hard limits (server-enforced)</div>
          <label className="form-check">
            <input type="checkbox" checked={prodAllowDdl}
                   onChange={e => dispatch({ type: 'SET', field: 'prodAllowDdl', value: e.target.checked })} />
            Allow destructive DDL (DROP/TRUNCATE/ALTER/…)
          </label>
          <label className="form-check">
            <input type="checkbox" checked={prodAllowUnfiltered}
                   onChange={e => dispatch({ type: 'SET', field: 'prodAllowUnfiltered', value: e.target.checked })} />
            Allow unfiltered UPDATE/DELETE (no WHERE)
          </label>
        </div>
      )}
      </>)}

      {tab === 'options' && (<>
      <div className={`cf-ro${readOnly ? ' cf-ro-on' : ''}`}>
        <label className="form-check cf-ro-toggle"
               title="Every statement is write-checked in the UI and again in the backend; import, datagen, dump/restore and kill are blocked">
          <input type="checkbox" checked={readOnly}
                 onChange={e => dispatch({ type: 'SET', field: 'readOnly', value: e.target.checked })} />
          <strong>READ-ONLY</strong> — refuse all writes in this session
        </label>
        {readOnly && (
          <div className="cf-ro-note">
            Writes are refused by TxUI and, where available, the engine (
            {engine === 'postgres'
              ? <code>default_transaction_read_only = on</code>
              : engine === 'mysql'
                ? <code>SET SESSION transaction_read_only = 1</code>
                : engine === 'clickhouse'
                  ? <><code>readonly=1</code> on every request</>
                  : isQuack
                    ? <>TxUI app + driver SQL guards; local <code>access_mode</code> is not used, and server-side authorization is a separate deployment control</>
                    : engine === 'duckdb'
                      ? <><code>access_mode = READ_ONLY</code> at open</>
                      : engine === 'mongodb'
                      ? <>driver has no write path</>
                      : engine === 'sqlserver'
                        ? <>client-side only — TDS has no read-only flag</>
                        : <>client-side only — Redis has no read-only mode</>}
            ); import, data generation, dump/restore and kill are blocked.
          </div>
        )}
      </div>

      {(engine === 'mysql' || engine === 'postgres') && (
        <div className="cf-block">
          <label className="form-check">
            <input type="checkbox" checked={!autocommit}
                   onChange={e => dispatch({ type: 'SET', field: 'autocommit', value: !e.target.checked })} />
            <strong>Autocommit off</strong> — Commit / Rollback live for the whole session
          </label>
          {!autocommit && (
            <div className="cf-ro-note">
              The session pins one connection and holds a transaction open on it —
              nothing is durable until you press <strong>Commit</strong>; closing the
              session rolls back.
            </div>
          )}
        </div>
      )}

      <label className="form-check">
        <input type="checkbox" checked={autoConnect}
               onChange={e => dispatch({ type: 'SET', field: 'autoConnect', value: e.target.checked })} />
        Connect automatically at launch
      </label>

      <label>Labels (comma-separated)
        <input
          value={labelText}
          onChange={e => dispatch({ type: 'SET', field: 'labelText', value: e.target.value })}
          placeholder="e.g. cz-test, prod-eu, .billing"
          spellCheck={false}
        />
      </label>
      <div className="cf-labels">
        {parseLabels(labelText).length === 0 ? (
          <span className="form-hint">
            Fleet checks (drift, index divergence, statistics) run on labels;
            a leading <code>.</code> hides one from the sidebar.
          </span>
        ) : (
          <>
            {parseLabels(labelText).map(l => (
              <span key={l.name} className={`cf-label${l.hidden ? ' cf-label-hidden' : ''}`}
                    title={l.hidden ? 'Hidden — groups and filters, but shows no chip' : 'Shown in the sidebar'}>
                {l.hidden && <span className="cf-label-eye">◌</span>}{l.name}
              </span>
            ))}
          </>
        )}
      </div>

      <label className={dbFilterWhy ? 'unavail' : undefined}
             data-tip={dbFilterWhy ?? undefined}
             aria-disabled={dbFilterWhy ? true : undefined}>
        Databases to show <span className="form-hint">(comma-separated; blank = all)</span>
        <input
          value={dbFilterText}
          onChange={e => { if (dbFilterWhy) return; dispatch({ type: 'SET', field: 'dbFilterText', value: e.target.value }); }}
          placeholder="e.g. shop, shop_staging"
          spellCheck={false}
        />
      </label>
      {!dbFilterWhy && parseDbFilter(dbFilterText).length > 0 && (
        <p className="form-hint" style={{ margin: 0 }}>
          The tree shows exactly these {parseDbFilter(dbFilterText).length}{' '}
          database{parseDbFilter(dbFilterText).length === 1 ? '' : 's'} — names match as the
          server stores them (MySQL is case-sensitive on Linux).
        </p>
      )}

      <label>Notes
        <textarea value={notes} onChange={e => dispatch({ type: 'SET', field: 'notes', value: e.target.value })} rows={2}
          placeholder="shown as a sidebar tooltip · searchable" style={{ resize: 'vertical', fontFamily: 'inherit' }} />
      </label>
      </>)}

      {tab === 'security' && (
        <SecurityTab
          draft={draft}
          dispatch={dispatch}
          engineLabel={ENGINE_LABELS[engine]}
          isFile={isFile}
          initialId={initial?.id ?? null}
          knownConns={knownConns}
          agentStatus={agentStatus}
          hostKeyProbe={hostKeyProbe}
          selectedHostKey={selectedHostKey}
          hostKeyBusy={hostKeyBusy}
          onApplySecurityCopy={applySecurityCopy}
          onClearHostKeyProbe={() => setHostKeyProbe(null)}
          onSelectHostKey={setSelectedHostKey}
          onInspectHostKey={inspectHostKey}
          onTrustHostKeyAndTest={trustHostKeyAndTest}
        />
      )}

      {tab === 'advanced' && (
        <AdvancedTab draft={draft} dispatch={dispatch} />
      )}

      {error && <p className="error">{error}</p>}
      {initial?.id && (
        <p className="form-hint" style={{ margin: 0 }}>
          Blank password fields keep the saved secrets — for Save and Test alike.
        </p>
      )}
      {testResult && (
        <p style={{ margin: 0, fontSize: 'calc(12px * var(--font-scale, 1))', color: testResult.ok ? 'var(--green)' : 'var(--red)', whiteSpace: 'pre-wrap' }}>
          {testResult.msg}
        </p>
      )}
      {testDiag && <ConnDiagChecklist result={testDiag} />}

      <div className="form-actions">
        <button onClick={handleTest} disabled={saving || testing}>
          {testing ? 'Testing…' : 'Test connection'}
        </button>
        <button onClick={onCancel} disabled={saving}>Cancel</button>
        <button className="primary" onClick={handleSave} disabled={saving}>
          {saving ? 'Saving…' : 'Save'}
        </button>
      </div>

      {showParquetNew && (
        <ParquetSchemaDialog
          onCancel={() => setShowParquetNew(false)}
          onCreated={path => {
            setShowParquetNew(false);
            dispatch({
              type: 'PATCH',
              patch: {
                filePath: path,
                ...(!name.trim() ? { name: basename(path).replace(/\.[^.]+$/, '') ?? path } : {}),
              },
            });
            setError(null);
          }}
        />
      )}
      <DialogResizeHandle target=".conn-form" label="Resize connection window" onResize={setSize} />
    </div>
  );
}
