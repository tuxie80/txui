import type { Dispatch } from 'react';
import { available, unavailableProps } from '../../utils/platformCaps';
import type { ConnectionFormAction, ConnectionFormDraft } from './draftReducer';

interface AdvancedTabProps {
  draft: ConnectionFormDraft;
  dispatch: Dispatch<ConnectionFormAction>;
}

export function AdvancedTab({ draft, dispatch }: AdvancedTabProps) {
  const {
    engine, readOnly, connectTimeout, queryTimeout, applicationName,
    socketPath, charset, collation, timeZone, initSql, logDir,
    enableCleartext, poolMax, poolAcquire, poolIdle, stmtTimeout,
    chMaxMemory, chMaxRows, extraRows,
  } = draft;

  return (
    <div className="cf-advanced">
      <section className="cf-advanced-group">
        <h3>Session</h3>
        <div className="cf-advanced-fields">
          <label>Connect timeout (s)
            <input type="number" min={0} value={connectTimeout}
                   onChange={e => dispatch({ type: 'SET', field: 'connectTimeout', value: e.target.value })}
                   placeholder="default" />
          </label>
          <label title={'Kill a query on this connection after this many seconds. Leave blank to use the Settings value; 0 means no deadline.'}>
            Query timeout (s)
            <input type="number" min={0} value={queryTimeout}
                   onChange={e => dispatch({ type: 'SET', field: 'queryTimeout', value: e.target.value })}
                   placeholder="from Settings" />
          </label>
          {engine === 'postgres' && (
            <label>Application name
              <input value={applicationName}
                     onChange={e => dispatch({ type: 'SET', field: 'applicationName', value: e.target.value })}
                     placeholder="TxUI" />
            </label>
          )}
          {engine === 'mysql' && (
            <>
              <label>Charset
                <input value={charset}
                       onChange={e => dispatch({ type: 'SET', field: 'charset', value: e.target.value })}
                       placeholder="utf8mb4" />
              </label>
              <label>Collation
                <input value={collation}
                       onChange={e => dispatch({ type: 'SET', field: 'collation', value: e.target.value })}
                       placeholder="server default" />
              </label>
              <label className="cf-advanced-wide">Session time zone{' '}
                <span className="form-hint">(blank = UTC)</span>
                <input value={timeZone}
                       onChange={e => dispatch({ type: 'SET', field: 'timeZone', value: e.target.value })}
                       placeholder="SYSTEM, +02:00, Europe/Prague" list="txui-tz-suggestions" />
                <datalist id="txui-tz-suggestions">
                  <option value="SYSTEM">Match the server&rsquo;s own zone</option>
                  <option value="+00:00">UTC</option>
                </datalist>
                <p className="form-hint">
                  <code>SYSTEM</code> matches the mysql CLI. Named zones need the server&rsquo;s time-zone tables.
                </p>
              </label>
            </>
          )}
          {engine !== 'redis' && engine !== 'sqlite' && engine !== 'parquet' && engine !== 'duckdb' && engine !== 'mongodb' && engine !== 'sqlserver' && (
            <label className="cf-advanced-wide">Statement timeout{' '}
              <span className="form-hint">(seconds; blank = server default)</span>
              <input type="number" min={0} value={stmtTimeout}
                     onChange={e => dispatch({ type: 'SET', field: 'stmtTimeout', value: e.target.value })}
                     placeholder="e.g. 30" />
              <p className="form-hint">
                {engine === 'mysql'
                  ? <><code>max_execution_time</code> — bounds read-only SELECTs only, not writes.</>
                  : engine === 'clickhouse'
                    ? <><code>max_execution_time</code>, applied to every query.</>
                    : <><code>statement_timeout</code> — reads and writes alike.</>}
              </p>
            </label>
          )}
        </div>
      </section>

      <section className="cf-advanced-group">
        <h3>Connection</h3>
        <div className="cf-advanced-fields">
          <label className="cf-advanced-wide" {...unavailableProps('unix-socket')}>
            Unix socket {engine === 'postgres' ? 'directory' : 'path'}{' '}
            <span className="form-hint">
              {available('unix-socket')
                ? <>(overrides host/port{engine === 'postgres' ? ' — directory, not socket file' : ''})</>
                : <>(not available on Windows — use host/port)</>}
            </span>
            <input value={socketPath}
                   onChange={e => dispatch({ type: 'SET', field: 'socketPath', value: e.target.value })}
                   disabled={!available('unix-socket')}
                   placeholder={engine === 'postgres' ? '/tmp' : '/var/run/mysqld/mysqld.sock'} />
          </label>
          <label className="cf-advanced-wide">Log directory{' '}
            <span className="form-hint">(enable in Settings → Logging)</span>
            <input value={logDir}
                   onChange={e => dispatch({ type: 'SET', field: 'logDir', value: e.target.value })}
                   placeholder="/var/log/txui" />
          </label>
          <label className="cf-advanced-wide">Init SQL{' '}
            <span className="form-hint">(once per pooled connection)</span>
            <textarea value={initSql}
                      onChange={e => dispatch({ type: 'SET', field: 'initSql', value: e.target.value })}
                      rows={2}
                      placeholder={engine === 'postgres' ? "SET statement_timeout = '30s';" : "SET time_zone = '+00:00';"}
                      style={{ resize: 'vertical', fontFamily: 'inherit' }} />
          </label>
          {engine === 'mysql' && (
            <label className="form-check cf-advanced-wide">
              <input type="checkbox" checked={enableCleartext}
                     onChange={e => dispatch({ type: 'SET', field: 'enableCleartext', value: e.target.checked })} />
              Enable cleartext auth plugin (mysql_clear_password — needed for PAM)
            </label>
          )}
        </div>
      </section>

      <section className="cf-advanced-group">
        <h3>Driver &amp; pool</h3>
        <div className="cf-advanced-fields">
          {engine === 'clickhouse' && (
            <div className="cf-advanced-wide">
              <span className="form-hint">Memory &amp; row ceilings (blank / 0 = no limit)</span>
              <div className="cf-advanced-fields">
                <label>RAM (bytes)
                  <input type="number" min={0} value={chMaxMemory} disabled={readOnly}
                         onChange={e => dispatch({ type: 'SET', field: 'chMaxMemory', value: e.target.value })}
                         placeholder="max_memory_usage" />
                </label>
                <label>Rows scanned
                  <input type="number" min={0} value={chMaxRows} disabled={readOnly}
                         onChange={e => dispatch({ type: 'SET', field: 'chMaxRows', value: e.target.value })}
                         placeholder="max_rows_to_read" />
                </label>
              </div>
              {readOnly && <p className="form-hint">Turn off READ-ONLY to set these — <code>readonly=1</code> makes the server reject them.</p>}
            </div>
          )}
          <div className="cf-advanced-wide">
            <span className="form-hint">Pool (blank = backend defaults)</span>
            <div className="cf-pool-fields">
              <label>Max connections
                <input type="number" min={0} value={poolMax}
                       onChange={e => dispatch({ type: 'SET', field: 'poolMax', value: e.target.value })}
                       placeholder="default" />
              </label>
              <label>Acquire (s)
                <input type="number" min={0} value={poolAcquire}
                       onChange={e => dispatch({ type: 'SET', field: 'poolAcquire', value: e.target.value })}
                       placeholder="default" />
              </label>
              <label>Idle (s)
                <input type="number" min={0} value={poolIdle}
                       onChange={e => dispatch({ type: 'SET', field: 'poolIdle', value: e.target.value })}
                       placeholder="default" />
              </label>
            </div>
          </div>
          <label className="cf-advanced-wide">Extra params{' '}
            <span className="form-hint">({engine === 'postgres' ? 'startup options' : 'SET SESSION key = value'})</span>
            <div className="cf-extra-params">
              {extraRows.map((r, i) => (
                <div key={i} className="cf-pair">
                  <input value={r.k} placeholder="key" style={{ flex: 1 }}
                         onChange={e => dispatch({
                           type: 'SET',
                           field: 'extraRows',
                           value: extraRows.map((x, j) => j === i ? { ...x, k: e.target.value } : x),
                         })} />
                  <input value={r.v} placeholder="value" style={{ flex: 1 }}
                         onChange={e => dispatch({
                           type: 'SET',
                           field: 'extraRows',
                           value: extraRows.map((x, j) => j === i ? { ...x, v: e.target.value } : x),
                         })} />
                  <button type="button" title="Remove" style={{ width: 28 }}
                          onClick={() => dispatch({
                            type: 'SET',
                            field: 'extraRows',
                            value: extraRows.filter((_, j) => j !== i),
                          })}>×</button>
                </div>
              ))}
              <button type="button" style={{ alignSelf: 'flex-start' }}
                      onClick={() => dispatch({
                        type: 'SET',
                        field: 'extraRows',
                        value: [...extraRows, { k: '', v: '' }],
                      })}>+ add param</button>
            </div>
            {engine === 'mysql' && (
              <p className="form-hint">
                Any <code>SET SESSION</code> option — e.g. <code>max_allowed_packet</code>,{' '}
                <code>sql_mode</code>, <code>net_read_timeout</code> — applied to every pooled connection.
              </p>
            )}
          </label>
        </div>
      </section>
    </div>
  );
}
