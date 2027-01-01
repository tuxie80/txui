use anyhow::Result;
use redis::aio::ConnectionManager;
use redis::cluster::ClusterClient;
use redis::{Client, IntoConnectionInfo};
use std::time::{Duration, Instant};

use super::redis_connection::{topology_from_info, RedisTopology, SentinelSettings};
use super::types::{ConnectionConfig, LiveSession, PingResult, QueryResult, SchemaNode, SslMode};

pub use super::redis_connection::RedisConnection;

/// Build the connection URL.
///
/// Covers what the previous two-line version did not: the Redis 6 ACL
/// username, TLS via `rediss://`, the database index (Redis has 16 numbered
/// databases and the browser needs to target one), and an SSH tunnel
/// endpoint. Credentials are percent-encoded.
#[cfg(test)]
fn build_url(
    config: &ConnectionConfig,
    password: Option<String>,
    host_override: Option<(&str, u16)>,
) -> String {
    build_url_tls(config, password, host_override, !matches!(config.ssl_mode, SslMode::Disable))
}

/// As [`build_url`] with the TLS decision made by the caller — `Preferred`
/// tries `true` first and falls back to `false` (see [`dial`]).
fn build_url_tls(
    config: &ConnectionConfig,
    password: Option<String>,
    host_override: Option<(&str, u16)>,
    tls: bool,
) -> String {
    let (host, port) = host_override.unwrap_or((
        config.host.as_deref().unwrap_or("127.0.0.1"),
        config.port.unwrap_or(6379),
    ));
    // Same reasoning as the MySQL/PG drivers: on macOS "localhost" can resolve
    // to ::1 only after a network change, breaking later reconnects.
    let host = if host_override.is_none() { super::util::pin_localhost(host) } else { host };

    // TLS is a scheme, not a flag. `disable` means plain redis://; anything
    // stricter means rediss://. Certificate verification itself is governed by
    // the `tls-rustls` feature's defaults.
    let scheme = if tls { "rediss" } else { "redis" };

    // Redis 6+ ACL: user AND password. Before ACLs only a password existed,
    // which is the `default` user — sending an empty username preserves that.
    let user = config.user.as_deref().unwrap_or("").trim();
    let creds = match (user.is_empty(), password.as_deref().filter(|p| !p.is_empty())) {
        (true, None)        => String::new(),
        (true, Some(p))     => format!(":{}@", super::util::userinfo_encode(p)),
        (false, None)       => format!("{}@", super::util::userinfo_encode(user)),
        (false, Some(p))    => format!("{}:{}@", super::util::userinfo_encode(user), super::util::userinfo_encode(p)),
    };

    // `database` holds the numeric index for Redis. A non-numeric value is
    // ignored rather than producing an invalid URL.
    let db = config.database.as_deref().unwrap_or("").trim();
    let db_path = match db.parse::<u32>() {
        Ok(n) if n > 0 => format!("/{n}"),
        _ => String::new(),
    };

    format!("{scheme}://{creds}{host}:{port}{db_path}")
}

/// Bounded ConnectionManager dial, shared by `open` and `ping`.
/// ConnectionManager retries internally and would otherwise hang past any
/// sensible UI wait when the host is unreachable. Never unbounded: `None`
/// falls back to DEFAULT_CONNECT_TIMEOUT_SECS.
async fn connect_manager(client: Client, connect_timeout_secs: Option<u32>) -> Result<ConnectionManager> {
    let secs = connect_timeout_secs
        .filter(|s| *s > 0)
        .map(u64::from)
        .unwrap_or(crate::db::types::DEFAULT_CONNECT_TIMEOUT_SECS);
    tokio::time::timeout(std::time::Duration::from_secs(secs), ConnectionManager::new(client))
        .await
        .map_err(|_| anyhow::anyhow!("connection timed out after {secs}s"))?
        .map_err(Into::into)
}

fn connect_timeout(config: &ConnectionConfig) -> Duration {
    Duration::from_secs(config.connect_timeout_secs
        .filter(|secs| *secs > 0)
        .map(u64::from)
        .unwrap_or(crate::db::types::DEFAULT_CONNECT_TIMEOUT_SECS))
}

fn database_index(config: &ConnectionConfig) -> i64 {
    config.database.as_deref().unwrap_or("").trim().parse().unwrap_or(0)
}

fn validate_topology(
    config: &ConnectionConfig,
    topology: RedisTopology,
    via_ssh: bool,
) -> Result<()> {
    if via_ssh && topology != RedisTopology::Standalone {
        anyhow::bail!(
            "Redis {topology:?} discovery returns additional node addresses, which one SSH port-forward cannot route to. Connect without SSH or provide direct network access; TxUI will not bypass the tunnel."
        );
    }
    match topology {
        RedisTopology::Cluster if database_index(config) != 0 => anyhow::bail!(
            "Redis Cluster supports only database 0; clear the Database # field."
        ),
        RedisTopology::Sentinel
            if config.sentinel_master.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() =>
            anyhow::bail!(
                "This endpoint is Redis Sentinel. Set Sentinel master to the monitored service name (for example mymaster); TxUI will not guess a master or run data commands on the Sentinel port."
            ),
        _ => Ok(()),
    }
}

async fn dial_seed(
    config: &ConnectionConfig,
    password: Option<String>,
    host_override: Option<(&str, u16)>,
    tls: bool,
) -> Result<(ConnectionManager, Client)> {
    let url = build_url_tls(config, password, host_override, tls);
    let client = Client::open(url)?;
    let mgr = connect_manager(client.clone(), config.connect_timeout_secs).await?;
    Ok((mgr, client))
}

/// Identify the seed before choosing the session driver. The probe uses db0
/// because Sentinel has no selectable databases; standalone connections with
/// a non-zero database are redialled with that database in their Client so
/// reconnects preserve it.
pub(crate) async fn dial(
    config: &ConnectionConfig,
    password: Option<String>,
    host_override: Option<(&str, u16)>,
) -> Result<(RedisConnection, Client, bool)> {
    let mut probe_config = config.clone();
    probe_config.database = None;
    let mut tls = !matches!(config.ssl_mode, SslMode::Disable);
    let (mut seed, client) = if matches!(config.ssl_mode, SslMode::Preferred) {
        match dial_seed(&probe_config, password.clone(), host_override, true).await {
            Ok(connected) => connected,
            Err(e) => {
                log::warn!(
                    "Redis TLS connect failed (ssl_mode=preferred): {e:#} — retrying without TLS");
                tls = false;
                dial_seed(&probe_config, password.clone(), host_override, false).await?
            }
        }
    } else {
        dial_seed(&probe_config, password.clone(), host_override, tls).await?
    };

    let info: String = redis::cmd("INFO").arg("server").query_async(&mut seed).await
        .map_err(|e| anyhow::anyhow!("could not identify Redis topology: {e}"))?;
    let topology = topology_from_info(&info);
    validate_topology(config, topology, host_override.is_some())?;

    let seed_info = build_url_tls(&probe_config, password.clone(), host_override, tls)
        .into_connection_info()?;
    match topology {
        RedisTopology::Standalone if database_index(config) != 0 => {
            let (mgr, client) = dial_seed(config, password, host_override, tls).await?;
            Ok((RedisConnection::standalone(mgr), client, tls))
        }
        RedisTopology::Standalone => Ok((RedisConnection::standalone(seed), client, tls)),
        RedisTopology::Cluster => {
            let cluster = ClusterClient::builder([seed_info])
                .connection_timeout(connect_timeout(config))
                .retries(3)
                .build()?;
            let connection = RedisConnection::cluster(cluster, connect_timeout(config)).await?;
            Ok((connection, client, tls))
        }
        RedisTopology::Sentinel => {
            let service_name = config.sentinel_master.as_deref().unwrap().trim().to_string();
            let settings = SentinelSettings {
                sentinels: vec![seed_info],
                service_name,
                master: redis::RedisConnectionInfo {
                    db: database_index(config),
                    username: config.user.as_deref().map(str::trim)
                        .filter(|user| !user.is_empty()).map(str::to_string),
                    password,
                    ..Default::default()
                },
                tls,
                connect_timeout: connect_timeout(config),
                db: database_index(config),
            };
            let connection = RedisConnection::sentinel(settings, seed).await?;
            Ok((connection, client, tls))
        }
    }
}

/// `host_override` = Some(("127.0.0.1", local_port)) when an SSH tunnel is up.
pub async fn open(
    config: &ConnectionConfig,
    password: Option<String>,
    host_override: Option<(&str, u16)>,
) -> Result<LiveSession> {
    let (mgr, client, _tls) = dial(config, password, host_override).await?;
    Ok(LiveSession::Redis(mgr, client))
}

pub async fn ping(config: &ConnectionConfig, password: Option<String>) -> PingResult {
    let start = Instant::now();
    // Bounded like `open` — the Test button must not hang on a dead host.
    match dial(config, password, None).await {
        Ok((mut mgr, _client, _tls)) => {
            let pong: Result<String, _> = redis::cmd("PING").query_async(&mut mgr).await;
            let info: Result<String, _> = redis::cmd("INFO").arg("server").query_async(&mut mgr).await;
            let version = info.ok().and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("redis_version:"))
                    .map(|l| l.trim_start_matches("redis_version:").trim().to_string())
            });
            // A failed PING must carry its reason — `ok: false` with
            // `error: None` told the user nothing (WP-09 9.8; the MongoDB
            // ping already did this).
            let error = pong.as_ref().err().map(|e| e.to_string());
            PingResult {
                ok: pong.is_ok(),
                latency_ms: start.elapsed().as_millis() as u64,
                server_version: version,
                error,
            }
        }
        Err(e) => PingResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            server_version: None,
            error: Some(e.to_string()),
        },
    }
}

/// Execute raw Redis commands typed as "CMD arg1 arg2 …".
///
/// Arguments are tokenised by `redisguard::split_args`, not `split_whitespace`:
/// the latter turned `SET greeting "hello world"` into four arguments and
/// stored the literal `"hello`, silently writing the wrong value.
pub async fn execute(mgr: RedisConnection, sql: &str) -> Result<QueryResult> {
    execute_capped(mgr, sql, None).await
}

/// As `execute`, capping materialised results to `max_rows` rows and
/// `MAX_RESULT_BYTES` (64 MiB), setting `truncated = true` when either cap
/// is reached so runaway replies (`KEYS *`, `HGETALL`, `LRANGE 0 -1`, huge
/// blobs) cannot OOM the app.
pub async fn execute_capped(
    mut mgr: RedisConnection,
    sql: &str,
    max_rows: Option<usize>,
) -> Result<QueryResult> {
    let start = Instant::now();
    let parts = crate::redisguard::split_args(sql).map_err(|e| anyhow::anyhow!(e))?;
    if parts.is_empty() {
        anyhow::bail!("empty command");
    }
    if mgr.is_cluster()
        && parts[0].eq_ignore_ascii_case("CLIENT")
        && parts.get(1).is_some_and(|arg| arg.eq_ignore_ascii_case("KILL"))
    {
        anyhow::bail!("CLIENT KILL is disabled for Redis Cluster: client ids and routing are node-local");
    }

    let mut cmd = redis::cmd(parts[0].to_ascii_uppercase().as_str());
    for arg in &parts[1..] {
        cmd.arg(arg.as_str());
    }

    let raw: redis::Value = cmd.query_async(&mut mgr).await?;
    Ok(materialize_and_shape(
        &parts,
        raw,
        start.elapsed().as_millis() as u64,
        max_rows,
        super::types::MAX_RESULT_BYTES,
    ))
}

fn is_pair_shaped_command(parts: &[String]) -> bool {
    matches!(
        crate::redisguard::display_name(parts).as_str(),
        "CONFIG GET" | "MEMORY STATS" | "XINFO STREAM"
    )
}

fn floor_char_boundary(s: &str, max_len: usize) -> usize {
    if max_len >= s.len() {
        return s.len();
    }
    let mut idx = max_len;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Convert a `redis::Value` to JSON and shape it into a `QueryResult` while
/// enforcing both `max_rows` and `max_bytes`.
fn materialize_and_shape(
    parts: &[String],
    raw: redis::Value,
    execution_ms: u64,
    max_rows: Option<usize>,
    max_bytes: usize,
) -> QueryResult {
    let pair_cmd = is_pair_shaped_command(parts);
    let max_top_items = max_rows.map(|cap| if pair_cmd { cap.saturating_mul(2) } else { cap });
    let (json, pre_truncated) =
        redis_value_to_json_capped(raw, max_top_items, pair_cmd, max_bytes);

    // Shape the reply into a grid. Returning one row with one JSON cell was
    // fine for `GET key` and useless for everything a DBA runs — SLOWLOG GET
    // and CLIENT LIST arrived as a single unreadable cell.
    let mut res = super::redis_shape::shape(parts, json, execution_ms);
    enforce_result_caps(&mut res, max_rows, max_bytes, pre_truncated);
    res
}

fn enforce_result_caps(
    res: &mut QueryResult,
    max_rows: Option<usize>,
    max_bytes: usize,
    pre_truncated: bool,
) {
    let mut truncated = pre_truncated;
    if let Some(cap) = max_rows {
        if res.rows.len() > cap {
            res.rows.truncate(cap);
            truncated = true;
        }
    }
    let mut total_bytes = 0usize;
    let mut keep = 0usize;
    for row in &res.rows {
        let rb = super::types::row_bytes(row);
        let next = total_bytes.saturating_add(rb);
        if next > max_bytes {
            truncated = true;
            break;
        }
        total_bytes = next;
        keep += 1;
    }
    if keep < res.rows.len() {
        res.rows.truncate(keep);
        truncated = true;
    }
    res.truncated = truncated;
}

#[cfg(test)]
fn redis_value_to_json(val: redis::Value) -> serde_json::Value {
    redis_value_to_json_capped(val, None, false, super::types::MAX_RESULT_BYTES).0
}

fn redis_value_to_json_capped(
    val: redis::Value,
    max_top_items: Option<usize>,
    keep_even_top_array: bool,
    max_bytes: usize,
) -> (serde_json::Value, bool) {
    let mut total_bytes = 0usize;
    let mut truncated = false;
    let json = convert_redis_value(
        val,
        0,
        max_top_items,
        keep_even_top_array,
        max_bytes,
        &mut total_bytes,
        &mut truncated,
    );
    (json, truncated)
}

fn convert_redis_value(
    val: redis::Value,
    depth: usize,
    max_top_items: Option<usize>,
    keep_even_top_array: bool,
    max_bytes: usize,
    total_bytes: &mut usize,
    truncated: &mut bool,
) -> serde_json::Value {
    use redis::Value;
    use serde_json::Value as J;

    let reserve_top_scalar = |max_bytes: usize| max_bytes.saturating_sub(4);

    match val {
        Value::Nil => {
            *total_bytes = total_bytes.saturating_add(4);
            J::Null
        }
        Value::Int(i) => {
            let v = J::from(i);
            *total_bytes = total_bytes.saturating_add(super::types::json_value_bytes(&v));
            v
        }
        // The MySQL Binary arm's rule: valid UTF-8 is text (most Redis values
        // are), anything else is lowercase hex — from_utf8_lossy would render
        // bytes that are not what is stored, indistinguishable from real text.
        Value::BulkString(b) => {
            let budget = if depth == 0 {
                reserve_top_scalar(max_bytes)
            } else {
                max_bytes.saturating_sub(*total_bytes).saturating_sub(2)
            };
            if b.len() > budget {
                *truncated = true;
                if depth > 0 {
                    *total_bytes = max_bytes.saturating_add(1);
                    return J::Null;
                }
                let slice = &b[..budget.min(b.len())];
                let text = match std::str::from_utf8(slice) {
                    Ok(s) => s.to_string(),
                    Err(e) if e.error_len().is_none() => {
                        std::str::from_utf8(&slice[..e.valid_up_to()])
                            .unwrap_or_default()
                            .to_string()
                    }
                    Err(_) => hex::encode(&b[..(budget / 2).min(b.len())]),
                };
                *total_bytes = total_bytes.saturating_add(text.len() + 2);
                return J::String(text);
            }
            let text = match String::from_utf8(b) {
                Ok(s) => s,
                Err(e) => {
                    let raw = e.into_bytes();
                    if raw.len().saturating_mul(2) > budget {
                        *truncated = true;
                        if depth > 0 {
                            *total_bytes = max_bytes.saturating_add(1);
                            return J::Null;
                        }
                        hex::encode(&raw[..(budget / 2).min(raw.len())])
                    } else {
                        hex::encode(raw)
                    }
                }
            };
            *total_bytes = total_bytes.saturating_add(text.len() + 2);
            J::String(text)
        }
        Value::SimpleString(s) => {
            let budget = if depth == 0 {
                reserve_top_scalar(max_bytes)
            } else {
                max_bytes.saturating_sub(*total_bytes).saturating_sub(2)
            };
            let text = if s.len() > budget {
                *truncated = true;
                if depth > 0 {
                    *total_bytes = max_bytes.saturating_add(1);
                    return J::Null;
                }
                s[..floor_char_boundary(&s, budget)].to_string()
            } else {
                s
            };
            *total_bytes = total_bytes.saturating_add(text.len() + 2);
            J::String(text)
        }
        Value::Array(arr) | Value::Set(arr) | Value::Push { data: arr, .. } => {
            let cap = if depth == 0 { max_top_items } else { None };
            let mut out = Vec::with_capacity(cap.map_or(arr.len(), |c| arr.len().min(c)));
            *total_bytes = total_bytes.saturating_add(2);
            for item in arr {
                if cap.is_some_and(|limit| out.len() >= limit) {
                    *truncated = true;
                    break;
                }
                if *total_bytes >= max_bytes {
                    *truncated = true;
                    break;
                }
                let before_bytes = *total_bytes;
                let before_trunc = *truncated;
                let converted = convert_redis_value(
                    item,
                    depth + 1,
                    None,
                    false,
                    max_bytes,
                    total_bytes,
                    truncated,
                );
                if *total_bytes > max_bytes || (*truncated && !before_trunc) {
                    *total_bytes = before_bytes;
                    *truncated = true;
                    break;
                }
                out.push(converted);
            }
            if depth == 0 && keep_even_top_array && out.len() % 2 == 1 {
                out.pop();
            }
            J::Array(out)
        }
        Value::Boolean(b) => {
            *total_bytes = total_bytes.saturating_add(if b { 4 } else { 5 });
            J::Bool(b)
        }
        Value::Double(d) => {
            let v = super::types::json_f64(d);
            *total_bytes = total_bytes.saturating_add(super::types::json_value_bytes(&v));
            v
        }
        Value::BigNumber(n) => {
            let s = n.to_string();
            *total_bytes = total_bytes.saturating_add(s.len() + 2);
            J::String(s)
        }
        Value::VerbatimString { text, .. } => {
            let budget = if depth == 0 {
                reserve_top_scalar(max_bytes)
            } else {
                max_bytes.saturating_sub(*total_bytes).saturating_sub(2)
            };
            let s = if text.len() > budget {
                *truncated = true;
                if depth > 0 {
                    *total_bytes = max_bytes.saturating_add(1);
                    return J::Null;
                }
                text[..floor_char_boundary(&text, budget)].to_string()
            } else {
                text
            };
            *total_bytes = total_bytes.saturating_add(s.len() + 2);
            J::String(s)
        }
        Value::Map(pairs) => {
            let cap = if depth == 0 { max_top_items } else { None };
            let mut map = serde_json::Map::new();
            *total_bytes = total_bytes.saturating_add(2);
            for (k, v) in pairs {
                if cap.is_some_and(|limit| map.len() >= limit) {
                    *truncated = true;
                    break;
                }
                if *total_bytes >= max_bytes {
                    *truncated = true;
                    break;
                }
                let before_bytes = *total_bytes;
                let before_trunc = *truncated;
                let key = match k {
                    Value::BulkString(b) => String::from_utf8_lossy(&b).into_owned(),
                    Value::SimpleString(s) => s,
                    other => format!("{:?}", other),
                };
                *total_bytes = total_bytes.saturating_add(key.len() + 3);
                if *total_bytes > max_bytes {
                    *total_bytes = before_bytes;
                    *truncated = true;
                    break;
                }
                let converted = convert_redis_value(
                    v,
                    depth + 1,
                    None,
                    false,
                    max_bytes,
                    total_bytes,
                    truncated,
                );
                if *total_bytes > max_bytes || (*truncated && !before_trunc) {
                    *total_bytes = before_bytes;
                    *truncated = true;
                    break;
                }
                map.insert(key, converted);
            }
            J::Object(map)
        }
        Value::Okay => {
            *total_bytes = total_bytes.saturating_add(4);
            J::String("OK".into())
        }
        Value::Attribute { data, .. } => convert_redis_value(
            *data,
            depth,
            max_top_items,
            keep_even_top_array,
            max_bytes,
            total_bytes,
            truncated,
        ),
        // A server error is data the user asked for — render the reply the
        // way Redis sent it ("WRONGTYPE Operation against …"), not a bare tag
        // that discards the message.
        Value::ServerError(e) => {
            let s = match e.details() {
                Some(d) => format!("{} {d}", e.code()),
                None => e.code().to_string(),
            };
            *total_bytes = total_bytes.saturating_add(s.len() + 2);
            J::String(s)
        }
    }
}

/// How many keys a namespace sweep will look at before giving up and
/// reporting a sample. Bounded on purpose: Redis is single-threaded, and an
/// unbounded sweep of a production keyspace would stall the server.
const PREFIX_SCAN_CAP: usize = 20_000;
/// Keys per SCAN round-trip.
const SCAN_COUNT: usize = 512;

/// Top level: the Redis databases that actually hold keys.
///
/// The previous version returned two invented nodes ("keys", "streams") as
/// SQL *schemas*, which rendered with the schema icon and led nowhere. Redis
/// has 16 numbered databases; `INFO keyspace` lists the non-empty ones in a
/// single cheap call.
fn keyspace_counts(info: &str, counts: &mut std::collections::BTreeMap<String, i64>) {
    for line in info.lines() {
        let line = line.trim();
        if !line.starts_with("db") { continue; }
        let Some((name, rest)) = line.split_once(':') else { continue };
        let keys = rest.split(',')
            .find_map(|kv| kv.strip_prefix("keys="))
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        *counts.entry(name.to_string()).or_insert(0) += keys;
    }
}

pub async fn list_schema(mut mgr: RedisConnection) -> Result<Vec<SchemaNode>> {
    let mut counts = std::collections::BTreeMap::new();
    let mut cmd = redis::cmd("INFO");
    cmd.arg("keyspace");
    if let Some(raw) = mgr.all_masters(&cmd).await? {
        let redis::Value::Map(replies) = raw else {
            anyhow::bail!("cluster INFO keyspace returned an unexpected reply");
        };
        for (_, value) in replies {
            match value {
                redis::Value::BulkString(bytes) =>
                    keyspace_counts(&String::from_utf8_lossy(&bytes), &mut counts),
                redis::Value::SimpleString(info) | redis::Value::VerbatimString { text: info, .. } =>
                    keyspace_counts(&info, &mut counts),
                _ => anyhow::bail!("cluster INFO keyspace returned a non-text node reply"),
            }
        }
    } else {
        let info: String = cmd.query_async(&mut mgr).await.unwrap_or_default();
        keyspace_counts(&info, &mut counts);
    }

    let mut out: Vec<SchemaNode> = counts.into_iter()
        .map(|(name, keys)| SchemaNode::Database { name: format!("{name} ({keys} keys)") })
        .collect();
    if out.is_empty() {
        out.push(SchemaNode::Database { name: "db0 (empty)".to_string() });
    }
    Ok(out)
}

/// Extract the numeric index from a "db3 (12 keys)" label.
fn db_index(label: &str) -> Option<u32> {
    label.trim_start_matches("db").split_whitespace().next()?.parse().ok()
}

// Instantiated once per namespace scan on the stack, never stored in bulk.
#[allow(clippy::large_enum_variant)]
enum PrefixScanConnection {
    Single(redis::aio::MultiplexedConnection),
    Cluster(RedisConnection),
}

impl PrefixScanConnection {
    async fn scan(&mut self, cursor: u64) -> Result<(u64, Vec<String>)> {
        match self {
            Self::Single(connection) => {
                let raw = redis::cmd("SCAN").arg(cursor).arg("MATCH").arg("*")
                    .arg("COUNT").arg(SCAN_COUNT).query_async(connection).await?;
                let (next, keys): (u64, Vec<String>) = raw;
                Ok((next, keys))
            }
            Self::Cluster(connection) => Ok(connection.scan("*", cursor, SCAN_COUNT as u64).await?),
        }
    }
}

/// Bounded, non-blocking namespace sweep. Cluster sweeps continue every
/// master's cursor; standalone and Sentinel sweeps use a dedicated connection
/// so SELECT cannot leak into concurrent session commands.
pub async fn list_prefixes(
    session: &RedisConnection,
    client: &Client,
    db_label: &str,
) -> Result<Vec<SchemaNode>> {
    use std::collections::BTreeMap;

    let idx = db_index(db_label).unwrap_or(0);
    let mut connection = if session.is_cluster() {
        if idx != 0 {
            anyhow::bail!("Redis Cluster supports only database 0");
        }
        PrefixScanConnection::Cluster(session.clone())
    } else {
        let mut connection = match session.dedicated_connection().await? {
            Some(connection) => connection,
            None => client.get_multiplexed_async_connection().await?,
        };
        if idx != 0 {
            redis::cmd("SELECT").arg(idx).query_async::<()>(&mut connection).await?;
        }
        PrefixScanConnection::Single(connection)
    };

    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    let mut bare = 0i64;
    let mut seen = 0usize;
    let mut cursor = 0;
    let mut sampled = false;

    loop {
        let (next, keys) = connection.scan(cursor).await?;
        for k in &keys {
            seen += 1;
            match k.find([':', '|', '/']) {
                Some(p) if p > 0 => *counts.entry(k[..=p].to_string()).or_insert(0) += 1,
                _ => bare += 1,
            }
        }
        cursor = next;
        if cursor == 0 { break; }
        if seen >= PREFIX_SCAN_CAP { sampled = true; break; }
    }

    let ns = Some(db_label.to_string());
    let mut out: Vec<SchemaNode> = counts.into_iter()
        .map(|(name, count)| SchemaNode::KeyPrefix { name, schema: ns.clone(), count, sampled })
        .collect();
    out.sort_by(|a, b| match (a, b) {
        (SchemaNode::KeyPrefix { count: x, .. }, SchemaNode::KeyPrefix { count: y, .. }) => y.cmp(x),
        _ => std::cmp::Ordering::Equal,
    });
    if bare > 0 {
        out.push(SchemaNode::KeyPrefix {
            name: "(no namespace)".into(), schema: ns, count: bare, sampled,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::types::{Engine, SslMode};

    fn cfg() -> ConnectionConfig {
        let mut c = ConnectionConfig::new(Engine::Redis, "r");
        c.host = Some("cache.internal".into());
        c.port = Some(6379);
        c.ssl_mode = SslMode::Disable;
        c.user = None;
        c.database = None;
        c
    }

    #[test]
    fn plain_connection_has_no_credentials() {
        assert_eq!(build_url(&cfg(), None, None), "redis://cache.internal:6379");
    }

    #[test]
    fn password_only_is_the_default_acl_user() {
        // Pre-ACL Redis has no username; an empty user must stay empty rather
        // than becoming a literal "default".
        assert_eq!(build_url(&cfg(), Some("s3cret".into()), None),
                   "redis://:s3cret@cache.internal:6379");
    }

    #[test]
    fn acl_username_is_sent() {
        // Redis 6 ACLs: without this, every ACL-secured server rejected the
        // connection because only the password was offered.
        let mut c = cfg();
        c.user = Some("reporting".into());
        assert_eq!(build_url(&c, Some("pw".into()), None),
                   "redis://reporting:pw@cache.internal:6379");
        assert_eq!(build_url(&c, None, None), "redis://reporting@cache.internal:6379");
    }

    #[test]
    fn credentials_are_percent_encoded() {
        // A password containing '@' or '/' would otherwise split the URL and
        // either fail to parse or authenticate with a truncated secret.
        let mut c = cfg();
        c.user = Some("user@corp".into());
        assert_eq!(build_url(&c, Some("p@ss/w:rd#1".into()), None),
                   "redis://user%40corp:p%40ss%2Fw%3Ard%231@cache.internal:6379");
    }

    #[test]
    fn tls_switches_the_scheme() {
        // TLS is a scheme in Redis, not a connection flag.
        let mut c = cfg();
        for mode in [SslMode::Preferred, SslMode::Require, SslMode::VerifyCa, SslMode::VerifyFull] {
            c.ssl_mode = mode;
            assert!(build_url(&c, None, None).starts_with("rediss://"),
                    "{:?} must use rediss://", c.ssl_mode);
        }
        c.ssl_mode = SslMode::Disable;
        assert!(build_url(&c, None, None).starts_with("redis://"));
    }

    #[test]
    fn preferred_dials_tls_first_then_plain() {
        // The fallback seam behind dial(): Preferred's two attempts are
        // rediss:// then redis:// — opportunistic, like MySQL's Preferred.
        let mut c = cfg();
        c.ssl_mode = SslMode::Preferred;
        assert_eq!(build_url_tls(&c, None, None, true), "rediss://cache.internal:6379");
        assert_eq!(build_url_tls(&c, None, None, false), "redis://cache.internal:6379");
    }

    #[test]
    fn database_index_is_appended() {
        // Redis has 16 numbered databases; without this the browser could only
        // ever see db0.
        let mut c = cfg();
        c.database = Some("3".into());
        assert_eq!(build_url(&c, None, None), "redis://cache.internal:6379/3");
        // db0 is the default — no path needed.
        c.database = Some("0".into());
        assert_eq!(build_url(&c, None, None), "redis://cache.internal:6379");
        // A non-numeric value must not produce an invalid URL.
        c.database = Some("mydb".into());
        assert_eq!(build_url(&c, None, None), "redis://cache.internal:6379");
    }

    #[test]
    fn ssh_tunnel_endpoint_wins() {
        let c = cfg();
        assert_eq!(build_url(&c, None, Some(("127.0.0.1", 51234))),
                   "redis://127.0.0.1:51234");
    }

    #[test]
    fn localhost_is_pinned_to_ipv4() {
        // Same macOS ::1-only resolution trap the MySQL and PG drivers guard
        // against — but not when an SSH tunnel supplied the endpoint.
        let mut c = cfg();
        c.host = Some("localhost".into());
        assert_eq!(build_url(&c, None, None), "redis://127.0.0.1:6379");
        assert_eq!(build_url(&c, None, Some(("localhost", 7000))), "redis://localhost:7000");
    }

    #[test]
    fn everything_at_once() {
        let mut c = cfg();
        c.user = Some("admin".into());
        c.database = Some("5".into());
        c.ssl_mode = SslMode::VerifyFull;
        assert_eq!(build_url(&c, Some("pw".into()), None),
                   "rediss://admin:pw@cache.internal:6379/5");
    }

    #[test]
    fn sentinel_requires_an_explicit_service_name() {
        let mut c = cfg();
        let error = validate_topology(&c, RedisTopology::Sentinel, false).unwrap_err();
        assert!(error.to_string().contains("Sentinel master"), "{error}");
        c.sentinel_master = Some("  mymaster  ".into());
        assert!(validate_topology(&c, RedisTopology::Sentinel, false).is_ok());
    }

    #[test]
    fn cluster_rejects_nonzero_databases_and_ssh_bypass() {
        let mut c = cfg();
        c.database = Some("3".into());
        assert!(validate_topology(&c, RedisTopology::Cluster, false).unwrap_err()
            .to_string().contains("only database 0"));
        c.database = Some("0".into());
        assert!(validate_topology(&c, RedisTopology::Cluster, false).is_ok());
        let error = validate_topology(&c, RedisTopology::Cluster, true).unwrap_err();
        assert!(error.to_string().contains("will not bypass the tunnel"), "{error}");
        c.sentinel_master = Some("mymaster".into());
        assert!(validate_topology(&c, RedisTopology::Sentinel, true).is_err());
        assert!(validate_topology(&c, RedisTopology::Standalone, true).is_ok());
    }

    #[test]
    fn cluster_keyspace_counts_are_summed_across_masters() {
        let mut counts = std::collections::BTreeMap::new();
        keyspace_counts("db0:keys=10,expires=1,avg_ttl=0\r\n", &mut counts);
        keyspace_counts("db0:keys=7,expires=0,avg_ttl=0\r\n", &mut counts);
        assert_eq!(counts.get("db0"), Some(&17));
    }

    #[test]
    fn bulk_strings_are_text_when_utf8_hex_when_not() {
        assert_eq!(redis_value_to_json(redis::Value::BulkString(b"hello".to_vec())),
                   serde_json::json!("hello"));
        // 0xFF is not UTF-8 — from_utf8_lossy would render the replacement
        // character and show bytes that are not what is stored.
        assert_eq!(redis_value_to_json(redis::Value::BulkString(vec![0xff, 0x00, 0x41])),
                   serde_json::json!("ff0041"));
    }

    #[test]
    fn server_errors_keep_the_message() {
        // ServerError itself is not nameable outside the redis crate — build
        // the value the way the server delivers it: an RESP error reply.
        let err = redis::parse_redis_value(
            b"-READONLY You can't write against a read only replica.\r\n").unwrap();
        assert_eq!(redis_value_to_json(err),
                   serde_json::json!("READONLY You can't write against a read only replica."));
        // A bare code with no detail still renders the code.
        let bare = redis::parse_redis_value(b"-TRYAGAIN\r\n").unwrap();
        assert_eq!(redis_value_to_json(bare), serde_json::json!("TRYAGAIN"));
    }

    #[test]
    fn materialize_caps_large_arrays_by_max_rows_and_sets_truncated() {
        let parts: Vec<String> = vec!["KEYS".into(), "*".into()];
        let arr = redis::Value::Array(
            (0..50)
                .map(|i| redis::Value::BulkString(format!("key:{i}").into_bytes()))
                .collect(),
        );
        let res = materialize_and_shape(&parts, arr, 2, Some(10), crate::db::types::MAX_RESULT_BYTES);
        assert!(res.truncated);
        assert_eq!(res.rows.len(), 10);
        assert_eq!(res.rows[0][0], serde_json::json!("key:0"));
        assert_eq!(res.rows[9][0], serde_json::json!("key:9"));

        // Pair-shaped commands (CONFIG GET) preserve even key/value pairs under max_rows.
        let cfg_parts: Vec<String> = vec!["CONFIG".into(), "GET".into(), "*".into()];
        let pairs = redis::Value::Array(
            (0..20)
                .flat_map(|i| [
                    redis::Value::BulkString(format!("param{i}").into_bytes()),
                    redis::Value::BulkString(format!("val{i}").into_bytes()),
                ])
                .collect(),
        );
        let res = materialize_and_shape(&cfg_parts, pairs, 1, Some(3), crate::db::types::MAX_RESULT_BYTES);
        assert!(res.truncated);
        assert_eq!(res.columns.len(), 2);
        assert_eq!(res.rows.len(), 3);
        assert_eq!(res.rows[2], vec![serde_json::json!("param2"), serde_json::json!("val2")]);

        // Post-shape expansion (CLIENT LIST lines) is also capped by max_rows.
        let cl_parts: Vec<String> = vec!["CLIENT".into(), "LIST".into()];
        let lines = (0..12)
            .map(|i| format!("id={i} addr=127.0.0.1:{}", 5000 + i))
            .collect::<Vec<_>>()
            .join("\n");
        let res = materialize_and_shape(
            &cl_parts,
            redis::Value::BulkString(lines.into_bytes()),
            1,
            Some(4),
            crate::db::types::MAX_RESULT_BYTES,
        );
        assert!(res.truncated);
        assert_eq!(res.rows.len(), 4);
    }

    #[test]
    fn materialize_caps_by_max_bytes_for_arrays_maps_and_bulk_scalars() {
        // Large array of bulk strings stops once the byte budget is exceeded.
        let parts: Vec<String> = vec!["LRANGE".into(), "big".into(), "0".into(), "-1".into()];
        let arr = redis::Value::Array(
            (0..20)
                .map(|_| redis::Value::BulkString(vec![b'a'; 32]))
                .collect(),
        );
        let res = materialize_and_shape(&parts, arr, 0, None, 128);
        assert!(res.truncated);
        assert!(!res.rows.is_empty() && res.rows.len() < 20, "got {} rows", res.rows.len());

        // RESP3 map (e.g. HGETALL) respects the byte budget too.
        let hparts: Vec<String> = vec!["HGETALL".into(), "h".into()];
        let map = redis::Value::Map(
            (0..20)
                .map(|i| (
                    redis::Value::BulkString(format!("f{i}").into_bytes()),
                    redis::Value::BulkString(vec![b'z'; 32]),
                ))
                .collect(),
        );
        let res = materialize_and_shape(&hparts, map, 0, None, 128);
        assert!(res.truncated);
        assert!(!res.rows.is_empty() && res.rows.len() < 20, "got {} rows", res.rows.len());

        // Single oversized BulkString (GET huge_key) truncates cleanly instead of OOMing.
        let get_parts: Vec<String> = vec!["GET".into(), "huge".into()];
        let huge = redis::Value::BulkString(vec![b'x'; 256]);
        let res = materialize_and_shape(&get_parts, huge, 0, None, 64);
        assert!(res.truncated);
        assert_eq!(res.rows.len(), 1);
        assert!(res.rows[0][0].as_str().unwrap().len() <= 60);
    }

    /// The Test button must not hang on a dead host: ping to an unroutable
    /// TEST-NET address (RFC 5737) with a 1 s connect timeout must come back
    /// quickly with ok:false, not sit on ConnectionManager's internal retries.
    #[tokio::test]
    async fn ping_is_bounded_by_the_connect_timeout() {
        let mut c = cfg();
        c.host = Some("192.0.2.1".into());
        c.connect_timeout_secs = Some(1);
        let start = std::time::Instant::now();
        let r = ping(&c, None).await;
        assert!(!r.ok);
        assert!(r.error.is_some());
        assert!(start.elapsed() < std::time::Duration::from_secs(20),
                "ping sat on the dial for {:?}", start.elapsed());
    }
}

#[cfg(test)]
mod live_tests {
    //! Against a local Redis loaded with `sh dev/redis_fixture.sh [host] [port]`.
    //! Skipped when nothing is listening. The port defaults to 6379; set
    //! TXUI_REDIS_TEST_PORT to point at a throwaway instance instead.
    //!
    //!   TXUI_REDIS_TEST_PORT=7790 cargo test --lib redis_live -- --ignored --nocapture
    use crate::db::types::{ConnectionConfig, Engine, SchemaNode, SslMode};

    fn config(db: Option<&str>) -> ConnectionConfig {
        let mut c = ConnectionConfig::new(Engine::Redis, "redis");
        c.host = Some("127.0.0.1".into());
        c.port = Some(std::env::var("TXUI_REDIS_TEST_PORT").ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(6379));
        c.ssl_mode = SslMode::Disable;
        c.database = db.map(String::from);
        c
    }

    async fn mgr(db: Option<&str>) -> Option<(super::RedisConnection, redis::Client)> {
        match super::open(&config(db), None, None).await.ok()? {
            crate::db::types::LiveSession::Redis(m, c) => Some((m, c)),
            _ => None,
        }
    }

    #[tokio::test]
    #[ignore]
    async fn redis_live_preferred_falls_back_to_plaintext() {
        // The fixture runs no TLS; a Preferred connection must downgrade and
        // connect anyway (MySQL's Preferred semantics), not fail the handshake.
        let mut c = config(None);
        c.ssl_mode = SslMode::Preferred;
        match super::open(&c, None, None).await {
            Ok(crate::db::types::LiveSession::Redis(..)) =>
                println!("  preferred → plaintext fallback connected"),
            Ok(_) => panic!("not a redis session"),
            Err(_) => println!("no redis — skipping"),
        }
    }

    #[tokio::test]
    #[ignore]
    async fn redis_live_ping_reports_version() {
        let r = super::ping(&config(None), None).await;
        if !r.ok { println!("no redis on 6379 — skipping"); return; }
        let v = r.server_version.expect("server_version");
        println!("  redis {v}");
        assert!(v.starts_with(char::is_numeric), "unexpected version {v}");
    }

    #[tokio::test]
    #[ignore]
    async fn redis_live_keyspace_tree_is_real() {
        let Some((m, client)) = mgr(None).await else { println!("no redis — skipping"); return };

        // Top level = actual databases, not the invented "keys"/"streams"
        // schema nodes the old implementation returned.
        let dbs = super::list_schema(m.clone()).await.expect("list_schema");
        let names: Vec<String> = dbs.iter().filter_map(|n| match n {
            SchemaNode::Database { name } => Some(name.clone()),
            _ => None,
        }).collect();
        println!("  databases: {names:?}");
        assert!(!names.is_empty(), "no databases listed");
        assert!(names.iter().any(|n| n.starts_with("db0")), "db0 missing: {names:?}");
        assert!(dbs.iter().all(|n| !matches!(n, SchemaNode::Schema { .. })),
                "Redis must not emit SQL schema nodes");

        // Expanding db0 = key namespaces from a bounded SCAN.
        let prefixes = super::list_prefixes(&m, &client, "db0 (1014 keys)").await.expect("prefixes");
        let mut found: Vec<(String, i64)> = prefixes.iter().filter_map(|n| match n {
            SchemaNode::KeyPrefix { name, count, .. } => Some((name.clone(), *count)),
            _ => None,
        }).collect();
        println!("  namespaces: {found:?}");
        assert!(!found.is_empty(), "no namespaces found");
        // The fixture writes 500 session:* and 500 product:* keys.
        assert!(found.iter().any(|(n, c)| n == "session:" && *c >= 400), "session: {found:?}");
        assert!(found.iter().any(|(n, c)| n == "product:" && *c >= 400), "product: {found:?}");
        // Keys with no separator land in their own bucket rather than vanishing.
        assert!(found.iter().any(|(n, _)| n == "(no namespace)"), "bare keys lost: {found:?}");
        // Sorted largest-first — what a DBA is looking for.
        found.retain(|(n, _)| n != "(no namespace)");
        assert!(found.windows(2).all(|w| w[0].1 >= w[1].1), "not sorted by size: {found:?}");
    }

    #[tokio::test]
    #[ignore]
    async fn redis_live_quoted_values_round_trip() {
        // The old split_whitespace tokeniser stored the literal `"hello` here.
        let Some((m, _)) = mgr(None).await else { return };
        super::execute(m.clone(), r#"SET dbgui:quoted "hello world""#).await.expect("set");
        let r = super::execute(m.clone(), "GET dbgui:quoted").await.expect("get");
        assert_eq!(r.rows[0][0], serde_json::json!("hello world"));

        super::execute(m.clone(), r#"SET dbgui:esc "a\tb\nc""#).await.expect("set esc");
        let r = super::execute(m.clone(), "GET dbgui:esc").await.expect("get esc");
        assert_eq!(r.rows[0][0], serde_json::json!("a\tb\nc"));

        super::execute(m.clone(), "DEL dbgui:quoted dbgui:esc").await.ok();
        println!("  quoted + escaped values round-trip intact");
    }

    #[tokio::test]
    #[ignore]
    async fn redis_live_all_value_types_decode() {
        let Some((m, _)) = mgr(None).await else { return };
        for (cmd, label) in [
            ("GET greeting", "string"),
            ("HGETALL user:1", "hash"),
            ("LRANGE queue:jobs 0 -1", "list"),
            ("SMEMBERS tags:post1", "set"),
            ("ZRANGE leaderboard 0 -1 WITHSCORES", "zset"),
            ("XRANGE events:log - +", "stream"),
            ("PFCOUNT visitors", "hyperloglog"),
            ("GEOPOS cities prague", "geo"),
            ("TTL ttl:soon", "ttl"),
            ("OBJECT ENCODING counter", "encoding"),
        ] {
            let r = super::execute(m.clone(), cmd).await
                .unwrap_or_else(|e| panic!("{label} ({cmd}): {e}"));
            // Shapes differ by reply kind now (redis_shape): a scalar is one
            // cell, a collection is one row per element. Both must decode.
            assert!(!r.rows.is_empty(), "{label}: no rows");
            assert!(!r.columns.is_empty(), "{label}: no columns");
            println!("  {label:<12} {:<38} {} col x {} row", cmd, r.columns.len(), r.rows.len());
        }
    }

    #[tokio::test]
    #[ignore]
    async fn redis_live_database_index_is_honoured() {
        // The fixture seeds exactly one key in db3.
        let Some((m0, _)) = mgr(Some("0")).await else { return };
        let Some((m3, _)) = mgr(Some("3")).await else { return };
        let r0 = super::execute(m0, "DBSIZE").await.expect("dbsize db0");
        let r3 = super::execute(m3, "DBSIZE").await.expect("dbsize db3");
        println!("  db0={} db3={}", r0.rows[0][0], r3.rows[0][0]);
        assert_eq!(r3.rows[0][0], serde_json::json!(1), "db3 should hold exactly the marker key");
        assert_ne!(r0.rows[0][0], r3.rows[0][0], "database index was ignored");
    }

    #[tokio::test]
    #[ignore]
    async fn redis_live_dba_replies_render_as_grids() {
        // The whole point of redis_shape: these used to be one JSON cell.
        let Some((m, _client)) = mgr(None).await else { println!("no redis — skipping"); return };
        // Make sure there is at least one slowlog entry to shape.
        super::execute(m.clone(), "CONFIG SET slowlog-log-slower-than 0").await.ok();
        super::execute(m.clone(), "GET greeting").await.ok();
        super::execute(m.clone(), "CONFIG SET slowlog-log-slower-than 10000").await.ok();

        for (cmd, min_cols, min_rows) in [
            ("SLOWLOG GET 5", 6, 1),
            ("CLIENT LIST", 5, 1),
            ("CONFIG GET maxmemory*", 2, 1),
            ("INFO", 3, 10),
            ("MEMORY STATS", 2, 5),
            ("SMEMBERS tags:post1", 1, 3),
            ("LRANGE queue:jobs 0 -1", 1, 4),
            ("XINFO STREAM events:log", 2, 5),
        ] {
            let r = super::execute(m.clone(), cmd).await
                .unwrap_or_else(|e| panic!("{cmd}: {e}"));
            assert!(r.columns.len() >= min_cols,
                    "{cmd}: {} columns, expected >= {min_cols}", r.columns.len());
            assert!(r.rows.len() >= min_rows,
                    "{cmd}: {} rows, expected >= {min_rows}", r.rows.len());
            println!("  {:<26} {} cols x {} rows  [{}]", cmd, r.columns.len(), r.rows.len(),
                     r.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(","));
        }
    }

    #[tokio::test]
    #[ignore]
    async fn redis_live_client_list_columns_are_addressable_by_name() {
        // kill_candidates looks CLIENT LIST fields up BY NAME, because Redis
        // adds fields between versions and positional indexing would silently
        // shift. Prove the names it depends on are actually present.
        let Some((m, _client)) = mgr(None).await else { println!("no redis — skipping"); return };
        let r = super::execute(m.clone(), "CLIENT LIST").await.expect("client list");
        let names: Vec<&str> = r.columns.iter().map(|c| c.name.as_str()).collect();
        for want in ["id", "addr", "name", "age", "idle", "flags", "db", "cmd", "user", "multi", "resp"] {
            assert!(names.contains(&want), "CLIENT LIST has no `{want}` column — {names:?}");
        }
        assert!(!r.rows.is_empty(), "at least this connection should be listed");

        // CLIENT ID must resolve, or self-protection in the kill path cannot
        // work and TxUI could disconnect itself.
        let id = super::execute(m, "CLIENT ID").await.expect("client id");
        assert!(id.rows[0][0].as_i64().unwrap_or(0) > 0, "CLIENT ID did not return an id");
        println!("  CLIENT LIST → {} columns, self id resolves", names.len());
    }

    #[tokio::test]
    #[ignore]
    async fn redis_live_server_catalog_matches_the_baseline() {
        // The baseline was generated from this server; confirm it still agrees,
        // and that the server path classifies the same way.
        let Some((m, _)) = mgr(None).await else { return };
        let r = super::execute(m, "ACL CAT write").await.expect("acl cat");
        // A flat array reply is now one row per element, not one cell holding
        // the whole array.
        let names: Vec<String> = r.rows.iter()
            .filter_map(|row| row.first().and_then(|v| v.as_str()).map(String::from))
            .collect();
        assert!(names.len() > 100, "expected many write commands, got {}", names.len());

        let cat = crate::redisguard::CommandCatalog::baseline()
            .with_server_writes(names.clone());
        assert!(cat.from_server);
        for c in ["set", "del", "flushall", "hset", "lpush"] {
            assert!(cat.classify(&[c.to_string()]).mutates(), "{c} must be a write");
        }
        println!("  server reports {} write commands; all classified as writes", names.len());
    }
}
