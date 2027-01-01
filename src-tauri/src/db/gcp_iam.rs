//! Cloud SQL IAM database authentication.
//!
//! With IAM auth, the database *username* is the IAM principal (e.g. a user
//! `jane.doe@…` truncated by Cloud SQL, or a service account) and the
//! *password* is a short-lived OAuth2 access token. This mints that token from a
//! service-account JSON key the way Google's own clients do: build a JWT
//! asserting the account and the Cloud SQL login scope, sign it RS256 with the
//! key's private key, and exchange it at the account's `token_uri` for an access
//! token (the JWT-bearer grant).
//!
//! The token is minted fresh at connect time and handed to the driver as the
//! password; it is never stored. It is valid ~1h, which comfortably covers
//! establishing the pool.

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

/// Trusted Google OAuth token hosts. A malicious or tampered service-account
/// JSON key must never trick TxUI into sending a signed RS256 JWT assertion to
/// an attacker-controlled server or over plaintext HTTP.
const TRUSTED_TOKEN_HOSTS: &[&str] = &[
    "oauth2.googleapis.com",
    "www.googleapis.com",
    "accounts.google.com",
];

const MAX_ERROR_BODY_BYTES: usize = 4 * 1024;
const MAX_TOKEN_BODY_BYTES: usize = 64 * 1024;

/// Validate that a token endpoint URI uses HTTPS on standard port 443, has no
/// embedded credentials, and targets a trusted Google OAuth host.
fn validate_token_uri(uri: &str) -> anyhow::Result<()> {
    let parsed = reqwest::Url::parse(uri)
        .map_err(|_| anyhow::anyhow!("service-account token_uri is not a valid URL"))?;
    if parsed.scheme() != "https" {
        anyhow::bail!("service-account token_uri must use https://");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        anyhow::bail!("service-account token_uri must not contain embedded credentials");
    }
    if parsed.port().is_some_and(|p| p != 443) {
        anyhow::bail!("service-account token_uri must use standard HTTPS port 443");
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if !TRUSTED_TOKEN_HOSTS.contains(&host.as_str()) {
        anyhow::bail!(
            "service-account token_uri host {host:?} is not a trusted Google OAuth endpoint"
        );
    }
    Ok(())
}

/// The fields we need from a service-account JSON key.
#[derive(Deserialize)]
struct ServiceAccountKey {
    client_email: String,
    private_key: String,
    token_uri: String,
    #[serde(default)]
    project_id: String,
}

impl Drop for ServiceAccountKey {
    fn drop(&mut self) {
        self.private_key.zeroize();
    }
}

/// The fields we need from gcloud **application-default credentials** — the
/// `authorized_user` JSON `gcloud auth application-default login` leaves
/// behind. This is how a human (not a service account) authenticates: there is
/// no private key to sign with, so the token comes from the OAuth
/// refresh-token grant instead of the JWT-bearer one.
#[derive(Deserialize)]
struct AuthorizedUserKey {
    client_id: String,
    client_secret: String,
    refresh_token: String,
}

impl Drop for AuthorizedUserKey {
    fn drop(&mut self) {
        self.client_secret.zeroize();
        self.refresh_token.zeroize();
    }
}

/// A credential file is one of the two shapes; `type` tells them apart.
/// Anything else is not something we can turn into a token.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum KeyFile {
    #[serde(rename = "service_account")]
    ServiceAccount(ServiceAccountKey),
    #[serde(rename = "authorized_user")]
    AuthorizedUser(AuthorizedUserKey),
}

/// Cloud SQL Admin scope — for listing instances (discovery), not DB login.
pub const SQL_ADMIN_SCOPE: &str = "https://www.googleapis.com/auth/sqlservice.admin";

/// Google Sheets scope — for exporting grids to a spreadsheet (create + write
/// values). Same service-account JWT-bearer flow as the Cloud SQL scopes.
pub const SHEETS_SCOPE: &str = "https://www.googleapis.com/auth/spreadsheets";

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
}

/// The IAM scope for logging in to a Cloud SQL database (as opposed to the
/// admin API). This is what the token must carry for the DB to accept it.
const SQL_LOGIN_SCOPE: &str = "https://www.googleapis.com/auth/sqlservice.login";

/// Mint an OAuth2 access token from a credential JSON file for `scope`.
/// Returns (access_token, project_id) — the project is empty for
/// authorized-user credentials, which carry no project.
///
/// Two grants, chosen by the file's `type`:
/// - `service_account` — the JWT-bearer grant below (sign claims with the
///   key, exchange at the account's `token_uri`).
/// - `authorized_user` (gcloud ADC) — the OAuth refresh-token grant. No scope
///   is sent: a refresh can only *narrow* the consented scopes, and the ADC
///   consent already carries `cloud-platform`, which Cloud SQL accepts for
///   IAM login (verified live against a Cloud SQL MySQL 8.0 instance).
///
/// `timeout` bounds the whole token endpoint round trip: without one a wedged
/// endpoint would hang `open_session` forever. Callers pass the connection's
/// connect timeout.
pub async fn mint_token(
    key_path: &str,
    scope: &str,
    timeout: std::time::Duration,
) -> anyhow::Result<(String, String)> {
    let raw = Zeroizing::new(
        std::fs::read_to_string(key_path)
            .map_err(|e| anyhow::anyhow!("credential file {key_path}: {e}"))?,
    );
    let key: KeyFile = serde_json::from_str(&raw).map_err(|e| {
        anyhow::anyhow!("credential file {key_path} is neither a service-account key nor \
            gcloud application-default credentials: {e}")
    })?;
    drop(raw);

    match key {
        KeyFile::ServiceAccount(key) => mint_service_account(&key, scope, timeout).await
            .map(|t| (t, key.project_id.clone())),
        KeyFile::AuthorizedUser(key) => mint_authorized_user(&key, timeout).await
            .map(|t| (t, String::new())),
    }
}

/// The JWT-bearer grant: sign claims with the service account's private key
/// and exchange the assertion at its `token_uri`.
async fn mint_service_account(
    key: &ServiceAccountKey,
    scope: &str,
    timeout: std::time::Duration,
) -> anyhow::Result<String> {
    validate_token_uri(&key.token_uri)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let claims = Claims {
        iss: &key.client_email,
        scope,
        aud: &key.token_uri,
        iat: now,
        exp: now + 3600,
    };

    let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    let enc = jsonwebtoken::EncodingKey::from_rsa_pem(key.private_key.as_bytes())
        .map_err(|e| anyhow::anyhow!("service-account private key is not valid RSA PEM: {e}"))?;
    let assertion = Zeroizing::new(
        jsonwebtoken::encode(&header, &claims, &enc)
            .map_err(|e| anyhow::anyhow!("signing the assertion failed: {e}"))?,
    );

    token_request(&key.token_uri, &[
        ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
        ("assertion", assertion.as_str()),
    ], timeout).await
}

/// The refresh-token grant for gcloud application-default credentials.
async fn mint_authorized_user(
    key: &AuthorizedUserKey,
    timeout: std::time::Duration,
) -> anyhow::Result<String> {
    token_request("https://oauth2.googleapis.com/token", &[
        ("grant_type", "refresh_token"),
        ("client_id", key.client_id.as_str()),
        ("client_secret", key.client_secret.as_str()),
        ("refresh_token", key.refresh_token.as_str()),
    ], timeout).await
}

async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> anyhow::Result<(Vec<u8>, bool)> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        let remaining = max_bytes.saturating_sub(buf.len());
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            return Ok((buf, true));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((buf, false))
}

/// POST a grant form to a token endpoint and unwrap the access token.
async fn token_request(
    url: &str,
    form: &[(&str, &str)],
    timeout: std::time::Duration,
) -> anyhow::Result<String> {
    validate_token_uri(url)?;
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let resp = client
        .post(url)
        .form(form)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("token request failed: {e}"))?;

    if !resp.status().is_success() {
        let code = resp.status();
        let (raw_err, truncated) = read_bounded_body(resp, MAX_ERROR_BODY_BYTES)
            .await
            .unwrap_or_default();
        let body = String::from_utf8_lossy(&raw_err);
        let suffix = if truncated { "…" } else { "" };
        anyhow::bail!("token endpoint returned {code}: {body}{suffix}");
    }
    let (raw_body, truncated) = read_bounded_body(resp, MAX_TOKEN_BODY_BYTES)
        .await
        .map_err(|e| anyhow::anyhow!("reading token response failed: {e}"))?;
    let raw_body = Zeroizing::new(raw_body);
    if truncated {
        anyhow::bail!("token response exceeded size limit");
    }
    let tok: TokenResponse = serde_json::from_slice(&raw_body)
        .map_err(|e| anyhow::anyhow!("token response was not JSON: {e}"))?;
    Ok(tok.access_token)
}

const ADC_FILE: &str = "application_default_credentials.json";

/// The pure core of credential-file resolution, with the environment injected
/// so every platform's shape is unit-tested without mutating real env vars.
///
/// Order (first hit wins):
/// 1. `GOOGLE_APPLICATION_CREDENTIALS` — Google's own convention; every Google
///    client library honors it, and the file may be either credential shape.
/// 2. `$CLOUDSDK_CONFIG/application_default_credentials.json` — gcloud's
///    config-dir override, same on all three desktops.
/// 3. `%APPDATA%\gcloud\…` — gcloud's default on Windows.
/// 4. `~/.config/gcloud\…` — gcloud's default on macOS and Linux.
///
/// APPDATA before HOME is deliberate, not a guess: on Windows both can exist
/// (git-bash sets HOME), and APPDATA is where gcloud actually writes; on
/// macOS/Linux APPDATA does not exist, so the Windows branch is unreachable
/// there. No `#[cfg]` — the difference is data, so it is resolved at runtime
/// and cannot rot on a platform nobody compiled.
fn credentials_path_from(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    if let Some(f) = get("GOOGLE_APPLICATION_CREDENTIALS") {
        if !f.is_empty() { return Some(std::path::PathBuf::from(f)); }
    }
    if let Some(dir) = get("CLOUDSDK_CONFIG") {
        if !dir.is_empty() { return Some(std::path::PathBuf::from(dir).join(ADC_FILE)); }
    }
    if let Some(appdata) = get("APPDATA") {
        if !appdata.is_empty() {
            return Some(std::path::PathBuf::from(appdata).join("gcloud").join(ADC_FILE));
        }
    }
    get("HOME").filter(|h| !h.is_empty())
        .map(|h| std::path::PathBuf::from(h).join(".config").join("gcloud").join(ADC_FILE))
}

/// The credential file to mint from when the connection sets no key path —
/// see `credentials_path_from` for the resolution order.
pub fn default_credentials_path() -> Option<std::path::PathBuf> {
    credentials_path_from(|k| std::env::var_os(k))
}

/// Mint a Cloud SQL IAM DB access token (the DB password). Thin wrapper;
/// `timeout` bounds the token endpoint round trip (the caller passes the
/// connection's connect timeout — a wedged endpoint must not hang connect).
pub async fn iam_access_token(key_path: &str, timeout: std::time::Duration) -> anyhow::Result<String> {
    Ok(mint_token(key_path, SQL_LOGIN_SCOPE, timeout).await?.0)
}

#[cfg(test)]
mod tests {
    /// The two credential shapes parse into the right grant, and anything
    /// else is rejected with a clear error. No network — the grant itself is
    /// exercised live by `live_iam_mysql_login` below.
    #[test]
    fn parses_service_account_key() {
        let k: super::KeyFile = serde_json::from_str(r#"{
            "type": "service_account",
            "client_email": "sa@proj.iam.gserviceaccount.com",
            "private_key": "-----BEGIN RSA PRIVATE KEY-----\n…\n-----END RSA PRIVATE KEY-----\n",
            "token_uri": "https://oauth2.googleapis.com/token",
            "project_id": "proj"
        }"#).unwrap();
        assert!(matches!(k, super::KeyFile::ServiceAccount(_)));
    }

    #[test]
    fn parses_authorized_user_key() {
        let k: super::KeyFile = serde_json::from_str(r#"{
            "type": "authorized_user",
            "client_id": "123.apps.googleusercontent.com",
            "client_secret": "secret",
            "refresh_token": "refresh"
        }"#).unwrap();
        assert!(matches!(k, super::KeyFile::AuthorizedUser(_)));
    }

    #[test]
    fn rejects_other_credential_types() {
        // (KeyFile deliberately does not derive Debug — it holds secrets.)
        let err = match serde_json::from_str::<super::KeyFile>(r#"{"type": "external_account"}"#) {
            Ok(_) => panic!("external_account must not parse"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("unknown variant"), "got: {err}");
    }

    #[test]
    fn token_uri_requires_https_and_trusted_google_oauth_host() {
        for ok in [
            "https://oauth2.googleapis.com/token",
            "https://www.googleapis.com/oauth2/v4/token",
            "https://accounts.google.com/o/oauth2/token",
            "https://OAUTH2.GOOGLEAPIS.COM/token",
        ] {
            assert!(super::validate_token_uri(ok).is_ok(), "rejected valid uri: {ok}");
        }
        for bad in [
            "http://oauth2.googleapis.com/token",
            "https://evil.example.com/token",
            "https://oauth2.googleapis.com.evil.com/token",
            "https://user:pass@oauth2.googleapis.com/token",
            "https://oauth2.googleapis.com:8443/token",
            "file:///etc/passwd",
            "not-a-url",
        ] {
            assert!(super::validate_token_uri(bad).is_err(), "accepted untrusted uri: {bad}");
        }
    }

    #[tokio::test]
    async fn bounded_body_reader_caps_oversized_error_responses() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 512];
            let _ = stream.read(&mut req_buf).await;
            let body = "E".repeat(super::MAX_ERROR_BODY_BYTES + 2048);
            let resp = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        });

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let resp = client.get(format!("http://{addr}/")).send().await.unwrap();
        let (bytes, truncated) = super::read_bounded_body(resp, super::MAX_ERROR_BODY_BYTES)
            .await
            .unwrap();
        assert!(truncated);
        assert_eq!(bytes.len(), super::MAX_ERROR_BODY_BYTES);
    }

    // ── credential-file resolution, per platform ─────────────────────────────
    //
    // These simulate each desktop's environment instead of trusting the build
    // machine's: the resolver is runtime code with no #[cfg], so these tables
    // ARE the Windows and Linux proof.

    use std::ffi::OsString;
    use std::path::PathBuf;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: std::collections::HashMap<String, OsString> = pairs.iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn resolves_macos_and_linux_default() {
        let p = super::credentials_path_from(env_of(&[("HOME", "/home/j")]));
        assert_eq!(p, Some(PathBuf::from("/home/j/.config/gcloud/application_default_credentials.json")));
        let p = super::credentials_path_from(env_of(&[("HOME", "/Users/j")]));
        assert_eq!(p, Some(PathBuf::from("/Users/j/.config/gcloud/application_default_credentials.json")));
    }

    #[test]
    fn resolves_windows_default() {
        let p = super::credentials_path_from(env_of(&[
            ("APPDATA", r"C:\Users\j\AppData\Roaming"),
            ("SystemRoot", r"C:\Windows"),
        ]));
        // Component comparison, not string: path separators render per host OS.
        let p = p.unwrap();
        assert_eq!(
            p.parent().and_then(|parent| parent.parent()),
            Some(PathBuf::from(r"C:\Users\j\AppData\Roaming").as_path()),
        );
        let comps: Vec<_> = p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        assert_eq!(comps[comps.len() - 2..], ["gcloud", "application_default_credentials.json"]);
    }

    #[test]
    fn windows_with_gitbash_home_still_picks_appdata() {
        // Both base variables exist (git-bash sets HOME on Windows) — APPDATA
        // is where gcloud really writes, so it must win.
        let p = super::credentials_path_from(env_of(&[
            ("APPDATA", r"C:\Users\j\AppData\Roaming"),
            ("HOME", r"C:\Users\j"),
        ]));
        let s = p.unwrap().to_string_lossy().into_owned();
        assert!(s.starts_with(r"C:\Users\j\AppData\Roaming"), "got: {s}");
        assert!(s.contains("gcloud"), "got: {s}");
    }

    #[test]
    fn cloudsdk_config_overrides_the_platform_default() {
        // macOS/Linux shape
        let p = super::credentials_path_from(env_of(&[
            ("CLOUDSDK_CONFIG", "/custom/gcloud"), ("HOME", "/home/j"),
        ])).unwrap();
        assert_eq!(p, PathBuf::from("/custom/gcloud/application_default_credentials.json"));
        // Windows shape (components compared — separators render per host OS)
        let p = super::credentials_path_from(env_of(&[
            ("CLOUDSDK_CONFIG", r"D:\gcloud"), ("APPDATA", r"C:\Users\j\AppData\Roaming"),
        ])).unwrap();
        let s = p.to_string_lossy().into_owned();
        assert!(s.starts_with(r"D:\gcloud"), "got: {s}");
        assert!(s.ends_with("application_default_credentials.json"), "got: {s}");
    }

    #[test]
    fn google_application_credentials_wins_over_everything() {
        let p = super::credentials_path_from(env_of(&[
            ("GOOGLE_APPLICATION_CREDENTIALS", "/keys/sa.json"),
            ("CLOUDSDK_CONFIG", "/custom/gcloud"),
            ("HOME", "/home/j"),
            ("APPDATA", r"C:\x"),
        ]));
        assert_eq!(p, Some(PathBuf::from("/keys/sa.json")));
        // …and it may point at either credential shape — mint_token branches
        // on the file's `type`, so a service-account key here is fine.
    }

    #[test]
    fn empty_and_missing_environment_resolves_nothing() {
        assert_eq!(super::credentials_path_from(env_of(&[])), None);
        assert_eq!(super::credentials_path_from(env_of(&[
            ("GOOGLE_APPLICATION_CREDENTIALS", ""), ("CLOUDSDK_CONFIG", ""),
            ("APPDATA", ""), ("HOME", ""),
        ])), None);
    }
    /// Live end-to-end check of IAM token-as-password against a real Cloud SQL
    /// MySQL instance. Opt-in, env-driven, never runs in the default suite:
    ///
    /// ```sh
    /// TXUI_LIVE_IAM=127.0.0.1:36070 TXUI_LIVE_IAM_USER='user@example.com' \
    /// TXUI_LIVE_IAM_TOKEN="$(gcloud sql generate-login-token)" \
    /// cargo test --lib live_iam_mysql_login -- --ignored --nocapture
    /// ```
    ///
    /// The token comes from the environment because minting is a separate
    /// concern: `mint_token` needs a *service-account* key, while the machine
    /// this test was written for authenticates as a user account via gcloud.
    #[tokio::test]
    #[ignore]
    async fn live_iam_mysql_login() {
        let addr = std::env::var("TXUI_LIVE_IAM").expect("TXUI_LIVE_IAM=host:port");
        let user = std::env::var("TXUI_LIVE_IAM_USER").expect("TXUI_LIVE_IAM_USER");
        let token = std::env::var("TXUI_LIVE_IAM_TOKEN").expect("TXUI_LIVE_IAM_TOKEN");
        let (host, port) = addr.split_once(':').expect("host:port");

        let mut cfg = crate::db::types::ConnectionConfig::new(crate::db::types::Engine::Mysql, "live-iam");
        cfg.host = Some(host.to_string());
        cfg.port = Some(port.parse().expect("port"));
        cfg.user = Some(user);

        let session = crate::db::mysql::open(&cfg, Some(token), None).await
            .expect("mysql::open with IAM token");
        let crate::db::types::LiveSession::Mysql(pool) = session else { panic!("not mysql") };
        let version: String = sqlx::query_scalar("SELECT VERSION()").fetch_one(&pool).await.unwrap();
        let who: String = sqlx::query_scalar("SELECT CURRENT_USER()").fetch_one(&pool).await.unwrap();
        println!("CONNECTED — server {version}, authenticated as {who}");
        pool.close().await;
    }

    /// The shipped path, whole: `open_session` with `use_iam_auth` and NO key
    /// path → resolves this machine's gcloud ADC → mints via the
    /// refresh-token grant → connects with the token as the password.
    ///
    /// ```sh
    /// TXUI_LIVE_IAM=127.0.0.1:36070 TXUI_LIVE_IAM_USER='jane.doe' \
    /// cargo test --lib live_iam_mysql_via_adc -- --ignored --nocapture
    /// ```
    #[tokio::test]
    #[ignore]
    async fn live_iam_mysql_via_adc() {
        let addr = std::env::var("TXUI_LIVE_IAM").expect("TXUI_LIVE_IAM=host:port");
        let user = std::env::var("TXUI_LIVE_IAM_USER").expect("TXUI_LIVE_IAM_USER");
        let (host, port) = addr.split_once(':').expect("host:port");

        let mut cfg = crate::db::types::ConnectionConfig::new(crate::db::types::Engine::Mysql, "live-iam-adc");
        cfg.host = Some(host.to_string());
        cfg.port = Some(port.parse().expect("port"));
        cfg.user = Some(user);
        cfg.use_iam_auth = true; // iam_key_path stays None → ADC fallback

        let sessions: crate::db::connection::SessionMap = Default::default();
        let id = crate::db::connection::open_session(&cfg, None, &sessions, None)
            .await.expect("open_session via ADC-minted IAM token");
        let session = crate::db::connection::get_session_pub(id, &sessions).await.unwrap();
        let version = crate::db::connection::probe_session(&session).await.unwrap();
        let crate::db::types::LiveSession::Mysql(pool) = session.as_ref() else { panic!("not mysql") };
        let who: String = sqlx::query_scalar("SELECT CURRENT_USER()").fetch_one(pool).await.unwrap();
        let databases = crate::db::mysql::execute(pool, "SHOW DATABASES").await.unwrap();
        println!("CONNECTED via ADC — server {version:?}, authenticated as {who}, {} databases visible",
            databases.rows.len());

        let tid: u64 = match std::env::var("TXUI_LIVE_IAM_WATCH") {
            Ok(id) => id.parse().expect("TXUI_LIVE_IAM_WATCH must be a numeric process id"),
            Err(_) => sqlx::query_scalar("SELECT CONNECTION_ID()").fetch_one(pool).await.unwrap(),
        };
        let progress = crate::db::mysql::execute(pool, &format!(
            "SELECT p.ID AS conn_id, IFNULL(p.INFO, '') AS query,
                    COALESCE(ROUND(stmt.TIMER_WAIT / 1e12, 1), p.TIME) AS query_secs,
                    IFNULL(p.STATE, '') AS state,
                    s.EVENT_NAME AS phase, s.WORK_COMPLETED, s.WORK_ESTIMATED,
                    ROUND(100 * s.WORK_COMPLETED / NULLIF(s.WORK_ESTIMATED, 0), 1) AS pct,
                    ROUND(s.TIMER_WAIT / 1e12, 1) AS phase_secs,
                    IF(s.END_EVENT_ID IS NULL, 'running', 'done') AS phase_status,
                    s.EVENT_ID, stmt.EVENT_ID AS statement_event_id,
                    IFNULL(p.USER, ''), IFNULL(p.HOST, ''), IFNULL(p.DB, ''), IFNULL(p.COMMAND, ''),
                    ROUND(stmt.LOCK_TIME / 1e12, 1) AS lock_secs,
                    stmt.ROWS_AFFECTED, stmt.ROWS_EXAMINED, stmt.ROWS_SENT, stmt.WARNINGS, stmt.ERRORS,
                    t.THREAD_ID AS statement_thread_id
             FROM information_schema.PROCESSLIST p
             LEFT JOIN performance_schema.threads t ON t.PROCESSLIST_ID = p.ID
             LEFT JOIN performance_schema.events_statements_current stmt ON stmt.THREAD_ID = t.THREAD_ID
             LEFT JOIN (
               SELECT THREAD_ID, EVENT_ID, END_EVENT_ID, NESTING_EVENT_ID, EVENT_NAME,
                      WORK_COMPLETED, WORK_ESTIMATED, TIMER_WAIT
               FROM performance_schema.events_stages_current
               UNION ALL
               SELECT THREAD_ID, EVENT_ID, END_EVENT_ID, NESTING_EVENT_ID, EVENT_NAME,
                      WORK_COMPLETED, WORK_ESTIMATED, TIMER_WAIT
               FROM performance_schema.events_stages_history
             ) s ON s.THREAD_ID = t.THREAD_ID
              AND s.NESTING_EVENT_ID = stmt.EVENT_ID
              AND (s.EVENT_NAME LIKE 'stage/innodb/alter%' OR s.EVENT_NAME LIKE 'stage/sql/copy%')
             WHERE p.ID = {tid} ORDER BY s.EVENT_ID"
        )).await.unwrap();
        println!("WATCH {tid}: {} phase/process rows: {:?}", progress.rows.len(), progress.rows);
        let workers = crate::db::mysql::execute(pool,
            "SELECT t.PROCESSLIST_ID AS conn_id, s.THREAD_ID, s.EVENT_ID, s.NESTING_EVENT_ID,
                    s.EVENT_NAME AS phase, s.WORK_COMPLETED, s.WORK_ESTIMATED,
                    ROUND(100 * s.WORK_COMPLETED / NULLIF(s.WORK_ESTIMATED, 0), 1) AS pct,
                    ROUND(s.TIMER_WAIT / 1e12, 1) AS phase_secs,
                    LEFT(t.PROCESSLIST_INFO, 120) AS query
             FROM performance_schema.events_stages_current s
             JOIN performance_schema.threads t USING (THREAD_ID)
             WHERE s.EVENT_NAME LIKE 'stage/innodb/alter%' OR s.EVENT_NAME LIKE 'stage/sql/copy%'
             ORDER BY s.EVENT_ID"
        ).await.unwrap();
        println!("ALL CURRENT ALTER WORKERS: {} rows: {:?}", workers.rows.len(), workers.rows);
        let setup = crate::db::mysql::execute(pool,
            "SELECT
               (SELECT COUNT(*) FROM performance_schema.setup_instruments
                 WHERE (NAME LIKE 'stage/innodb/alter%' OR NAME = 'stage/sql/copy to tmp table')
                   AND ENABLED = 'YES' AND TIMED = 'YES'),
               (SELECT COUNT(*) FROM performance_schema.setup_instruments
                 WHERE NAME LIKE 'stage/innodb/alter%' OR NAME = 'stage/sql/copy to tmp table'),
               (SELECT COUNT(*) FROM performance_schema.setup_consumers
                 WHERE NAME LIKE 'events_stages_%' AND ENABLED = 'YES'),
               (SELECT COUNT(*) FROM performance_schema.setup_consumers
                 WHERE NAME LIKE 'events_stages_%')"
        ).await.unwrap();
        assert_eq!(setup.rows.len(), 1);
        println!("READ-ONLY progress probes passed for thread {tid}; no setup changes made");
    }
}
