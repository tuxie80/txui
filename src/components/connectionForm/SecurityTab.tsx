import type { Dispatch } from 'react';
import type { ConnectionConfig, SslMode } from '../../types';
import { securityCopySources } from '../../utils/connSecurity';
import type { ConnectionFormAction, ConnectionFormDraft } from './draftReducer';

export interface SshHostKey {
  host: string;
  port: number;
  algorithm: string;
  key_base64: string;
  fingerprint: string;
  known_hosts_line: string;
}

interface SecurityTabProps {
  draft: ConnectionFormDraft;
  dispatch: Dispatch<ConnectionFormAction>;
  engineLabel: string;
  isFile: boolean;
  initialId: string | null;
  knownConns: ConnectionConfig[];
  agentStatus: { available: boolean; key_count: number } | null;
  hostKeyProbe: { host: string; port: number; keys: SshHostKey[] } | null;
  selectedHostKey: number;
  hostKeyBusy: boolean;
  onApplySecurityCopy: (sourceId: string) => void;
  onClearHostKeyProbe: () => void;
  onSelectHostKey: (index: number) => void;
  onInspectHostKey: () => void;
  onTrustHostKeyAndTest: () => void;
}

export function SecurityTab({
  draft,
  dispatch,
  engineLabel,
  isFile,
  initialId,
  knownConns,
  agentStatus,
  hostKeyProbe,
  selectedHostKey,
  hostKeyBusy,
  onApplySecurityCopy,
  onClearHostKeyProbe,
  onSelectHostKey,
  onInspectHostKey,
  onTrustHostKeyAndTest,
}: SecurityTabProps) {
  const {
    engine, useSsh, sshHost, sshPort, sshUser, sshKeyPath, sshAcceptNewHost,
    sshJump, useSshPassword, sshPassword, useIamAuth, iamKeyPath,
    passwordExec, passwordExecTtl, sslMode, showSsl, trustCert,
    sslCaPath, sslCertPath, sslKeyPath,
  } = draft;

  const sources = securityCopySources(knownConns, engine, initialId);
  const copyWhy = isFile
    ? 'Copy security settings — not applicable here: a file engine has no TLS or SSH to copy'
    : sources.length === 0
      ? `Copy security settings — no other saved ${engineLabel} connections`
      : null;

  return (
    <>
      {/* ── Copy from another connection (W5.5) ─────────────────── */}
      <div className={copyWhy ? 'form-section unavail' : 'form-section'}
           data-tip={copyWhy ?? undefined}
           aria-disabled={copyWhy ? true : undefined}>
        <div className="form-row">
          <label style={{ flex: 1 }}>Copy SSL/SSH settings from…
            <select value=""
                    onChange={e => { if (copyWhy) return; onApplySecurityCopy(e.target.value); }}>
              <option value="" disabled>— choose a connection —</option>
              {sources.map(c => <option key={c.id} value={c.id}>{c.name}</option>)}
            </select>
          </label>
        </div>
        {!copyWhy && (
          <p className="form-hint">
            Copies SSL mode, certificate paths and the SSH tunnel settings
            (incl. the auth choice) — never a password.
          </p>
        )}
      </div>

      {/* ── SSH tunnel ──────────────────────────────────────────── */}
      <div className={isFile ? 'form-section unavail' : 'form-section'}
           data-tip={isFile
             ? 'SSH tunnel — not applicable here: a file engine opens a local path, there is no server to tunnel to'
             : undefined}
           aria-disabled={isFile || undefined}>
        <label className="form-section-toggle">
          <input type="checkbox" checked={useSsh}
                 onChange={e => { if (isFile) return; dispatch({ type: 'SET', field: 'useSsh', value: e.target.checked }); }} />
          SSH tunnel
        </label>

        {useSsh && (
          <div className="form-subsection cf-tight">
            <div className="form-row">
              <input style={{ flex: 1 }} value={sshHost}
                     onChange={e => {
                       dispatch({ type: 'SET', field: 'sshHost', value: e.target.value });
                       onClearHostKeyProbe();
                     }}
                     placeholder="SSH host — bastion.example.com" />
              <input type="number" min={1} max={65535} style={{ flex: '0 0 70px' }} value={sshPort}
                     onChange={e => {
                       dispatch({ type: 'SET', field: 'sshPort', value: e.target.value === '' ? 0 : Number(e.target.value) });
                       onClearHostKeyProbe();
                     }}
                     title="SSH port" />
              <input style={{ flex: '0 0 120px' }} value={sshUser}
                     onChange={e => dispatch({ type: 'SET', field: 'sshUser', value: e.target.value })}
                     placeholder="user" />
            </div>
            <div className="form-row">
              <input style={{ flex: 1 }} value={sshKeyPath}
                     onChange={e => dispatch({ type: 'SET', field: 'sshKeyPath', value: e.target.value })}
                     placeholder="Private key — blank uses ssh-agent / ~/.ssh/id_*" />
              <input style={{ flex: 1 }} value={sshJump}
                     onChange={e => dispatch({ type: 'SET', field: 'sshJump', value: e.target.value })}
                     placeholder="Jump host (optional) — user@host:port" />
            </div>
            {!sshKeyPath.trim() && !useSshPassword && agentStatus && (
              <div className={`ssh-agent-pill ${agentStatus.available && agentStatus.key_count > 0 ? 'ok' : 'warn'}`}
                   title="With no key and no password, the tunnel authenticates with the ssh-agent's loaded keys (or ~/.ssh/id_*).">
                {agentStatus.available
                  ? (agentStatus.key_count > 0
                      ? `ssh-agent: ${agentStatus.key_count} key${agentStatus.key_count === 1 ? '' : 's'} loaded`
                      : 'ssh-agent: running, no keys — run ssh-add, or set a key path')
                  : 'ssh-agent: not running — set a key path or enable password auth'}
              </div>
            )}
            <div className="form-row">
              <button type="button" onClick={onInspectHostKey} disabled={hostKeyBusy}>
                {hostKeyBusy && !hostKeyProbe ? 'Inspecting…' : 'Inspect host key'}
              </button>
              <span className="form-hint" style={{ margin: 0 }}>Public key only — no login credentials are sent.</span>
            </div>
            {hostKeyProbe && (
              <div className="form-subsection" role="group" aria-label="Scanned SSH host keys">
                <strong>Compare the fingerprint with your server administrator or cloud console before trusting it.</strong>
                {hostKeyProbe.keys.map((key, index) => (
                  <label key={`${key.algorithm}-${key.fingerprint}`} className="form-check" style={{ alignItems: 'flex-start' }}>
                    <input type="radio" name="ssh-host-key" checked={selectedHostKey === index}
                           onChange={() => onSelectHostKey(index)} />
                    <span style={{ minWidth: 0 }}>
                      {key.algorithm}<br />
                      <code style={{ userSelect: 'all', overflowWrap: 'anywhere' }}>{key.fingerprint}</code>
                    </span>
                  </label>
                ))}
                <p className="form-hint">
                  This network scan alone does not verify identity. Confirming adds only the selected key to your OpenSSH known_hosts file.
                </p>
                <button type="button" className="primary" onClick={onTrustHostKeyAndTest} disabled={hostKeyBusy}>
                  {hostKeyBusy ? 'Trusting…' : 'Trust displayed key & retry test'}
                </button>
              </div>
            )}
            <div className="form-row">
              <label className="form-check" style={{ flex: '0 0 auto' }}>
                <input type="checkbox" checked={useSshPassword}
                       onChange={e => dispatch({ type: 'SET', field: 'useSshPassword', value: e.target.checked })} />
                Password auth
              </label>
              {useSshPassword && (
                <input type="password" style={{ flex: 1 }} value={sshPassword}
                       onChange={e => dispatch({ type: 'SET', field: 'sshPassword', value: e.target.value })}
                       placeholder="SSH password — blank keeps the saved one" />
              )}
            </div>
            <label className="form-check">
              <input type="checkbox" checked={sshAcceptNewHost}
                     onChange={e => dispatch({ type: 'SET', field: 'sshAcceptNewHost', value: e.target.checked })} />
              Trust new host keys (TOFU)
            </label>
            <p className="form-hint">
              Off refuses unknown hosts. Enable only after verifying the SSH fingerprint;
              a changed key for a known host is always rejected.
            </p>
          </div>
        )}
      </div>

      {/* MySQL IAM lives on the main Connection tab; PostgreSQL stays here. */}
      {engine === 'postgres' && (
        <div className="form-section">
          <label className="form-section-toggle">
            <input type="checkbox" checked={useIamAuth}
                   onChange={e => dispatch({ type: 'SET', field: 'useIamAuth', value: e.target.checked })} />
            Cloud SQL IAM authentication
          </label>
          {useIamAuth && (
            <div className="form-subsection cf-tight">
              <div className="form-row">
                <input style={{ flex: 1 }} value={iamKeyPath}
                       onChange={e => dispatch({ type: 'SET', field: 'iamKeyPath', value: e.target.value })}
                       placeholder="Service-account key (JSON) path — empty = gcloud ADC" />
              </div>
              <p className="form-hint">
                User = IAM principal; password = short-lived token minted from this key,
                never stored — leave the password blank. Leave the key path empty to use this
                machine&apos;s gcloud application-default credentials
                (gcloud auth application-default login).
              </p>
            </div>
          )}
        </div>
      )}

      {/* ── Password command (W5.1) ─────────────────────────────── */}
      <div className={isFile ? 'form-section unavail' : 'form-section'}
           data-tip={isFile
             ? 'Password command — not applicable here: a file engine opens a local path, there is no login to authenticate'
             : undefined}
           aria-disabled={isFile || undefined}>
        <label>Password command
          <input value={passwordExec} disabled={isFile}
                 onChange={e => dispatch({ type: 'SET', field: 'passwordExec', value: e.target.value })}
                 placeholder="op read op://Vault/prod-db/password" spellCheck={false} />
        </label>
        {passwordExec.trim() && (
          <div className="form-row">
            <label style={{ flex: '0 0 200px' }}>Re-run after (seconds)
              <input type="number" min={0} value={passwordExecTtl} disabled={isFile}
                     onChange={e => dispatch({ type: 'SET', field: 'passwordExecTtl', value: e.target.value })}
                     placeholder="blank = run once per connect" />
            </label>
          </div>
        )}
        <p className="form-hint">
          stdout becomes the password; <code>%HOST% %PORT% %USER% %DATABASE%</code>{' '}
          placeholders; re-run after the TTL — for IAM / Vault / 1Password CLIs.
        </p>
      </div>

      {/* ── SSL / TLS ───────────────────────────────────────────── */}
      <div className={isFile ? 'form-section unavail' : 'form-section'}
           data-tip={isFile
             ? 'SSL/TLS — not applicable here: a file engine opens a local path, there is no connection to encrypt'
             : undefined}
           aria-disabled={isFile || undefined}>
        <div className="form-row">
          <label style={{ flex: 1 }}>SSL mode
            <select value={sslMode} onChange={e => { if (isFile) return; dispatch({ type: 'SET', field: 'sslMode', value: e.target.value as SslMode }); }}>
              <option value="disable">Disable</option>
              <option value="preferred">Preferred</option>
              <option value="require">Require</option>
              <option value="verify_ca">Verify CA</option>
              <option value="verify_full">Verify (full)</option>
            </select>
          </label>
          <label className="form-check" style={{ flex: '0 0 auto', alignSelf: 'end' }}>
            <input type="checkbox" checked={showSsl}
                   onChange={e => dispatch({ type: 'SET', field: 'showSsl', value: e.target.checked })} />
            Custom certificates
          </label>
        </div>

        {engine === 'sqlserver' && (
          <div className="form-row">
            <label className="form-check">
              <input type="checkbox" checked={trustCert}
                     onChange={e => dispatch({ type: 'SET', field: 'trustCert', value: e.target.checked })} />
              Trust the server certificate — <strong>disables verification</strong>
            </label>
          </div>
        )}
        {engine === 'sqlserver' && trustCert && (
          <p className="form-hint cf-prod-warn">
            Disables verification — an interceptor can present their own certificate and
            read everything. For dev servers with self-signed certificates only, never
            production; to trust a private CA, set its path under <em>Custom certificates</em>.
          </p>
        )}

        {showSsl && (
          <div className="form-subsection cf-tight">
            <div className="form-row">
              <input style={{ flex: 1 }} value={sslCaPath}
                     onChange={e => dispatch({ type: 'SET', field: 'sslCaPath', value: e.target.value })} placeholder="CA certificate" />
              <input style={{ flex: 1 }} value={sslCertPath}
                     onChange={e => dispatch({ type: 'SET', field: 'sslCertPath', value: e.target.value })} placeholder="Client certificate (mTLS)" />
              <input style={{ flex: 1 }} value={sslKeyPath}
                     onChange={e => dispatch({ type: 'SET', field: 'sslKeyPath', value: e.target.value })} placeholder="Client key" />
            </div>
            {engine === 'clickhouse' && (
              <p className="form-hint">
                All three apply — client cert + key give mutual TLS (needs an https / 8443 endpoint).
              </p>
            )}
          </div>
        )}
      </div>
    </>
  );
}
