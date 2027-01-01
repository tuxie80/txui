//! Import connections from other tools' config files.
//!
//! Reads the standard client config files from the home directory and turns
//! each entry into a ConnectionConfig the user can review and save:
//!   - `~/.pgpass`            → PostgreSQL host/port/db/user (password skipped)
//!   - `~/.pg_service.conf`   → one PostgreSQL connection per [service]
//!   - `~/.my.cnf`            → MySQL [client] host/port/user/socket
//!
//! Passwords are intentionally NOT imported — the user re-enters them into the
//! encrypted vault. Returns stubs (fresh ids); nothing is saved here.

use crate::apperror::AppError;
use crate::db::types::{ConnectionConfig, Engine};
use zeroize::Zeroizing;

/// Upper bound for local client config files (`~/.pgpass`, `~/.pg_service.conf`,
/// `~/.my.cnf`) so an unusually large or symlinked file cannot exhaust memory.
const MAX_CONFIG_FILE_BYTES: u64 = 4 * 1024 * 1024;

fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(Into::into)
}

fn read_bounded(path: &std::path::Path) -> Option<Zeroizing<String>> {
    use std::io::Read;

    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CONFIG_FILE_BYTES {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_CONFIG_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_CONFIG_FILE_BYTES {
        return None;
    }
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(text) => Some(Zeroizing::new(text)),
        Err(e) => {
            let _ = Zeroizing::new(e.into_bytes());
            None
        }
    }
}

/// Very small INI reader → Vec<(section, key, value)> borrowing from `text`
/// so secret values (such as `password=...`) are never copied out of the
/// caller's `Zeroizing<String>` buffer.
fn parse_ini(text: &str) -> Vec<(&str, &str, &str)> {
    let mut section = "";
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') { continue; }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = inner.trim();
            continue;
        }
        if let Some(eq) = line.find('=') {
            out.push((section, line[..eq].trim(), line[eq + 1..].trim()));
        }
    }
    out
}

/// Parse the first four fields (`host`, `port`, `database`, `username`) of a
/// `.pgpass` entry, honoring PostgreSQL libpq backslash escapes (`\:` and `\\`).
/// Returns immediately at the delimiter before the 5th field (password) so the
/// password is never copied out of the caller's `Zeroizing<String>` buffer.
fn parse_pgpass_fields(line: &str) -> Option<[String; 4]> {
    let mut fields: Vec<String> = Vec::with_capacity(4);
    let mut current = String::new();
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some(':') => current.push(':'),
                Some('\\') => current.push('\\'),
                Some(other) => {
                    current.push('\\');
                    current.push(other);
                }
                None => current.push('\\'),
            },
            ':' => {
                fields.push(std::mem::take(&mut current));
                if fields.len() == 4 {
                    return fields.try_into().ok();
                }
            }
            other => current.push(other),
        }
    }
    fields.push(current);
    if fields.len() == 4 {
        fields.try_into().ok()
    } else {
        None
    }
}

fn pgpass(text: &str, out: &mut Vec<ConnectionConfig>) {
    let mut seen = std::collections::HashSet::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        // host:port:database:username:password (last field ignored)
        let Some([host, port, db, user]) = parse_pgpass_fields(line) else { continue; };
        if host.is_empty() || host == "*" { continue; } // a wildcard host isn't a real endpoint to add
        let key = (host.clone(), port.clone(), db.clone(), user.clone());
        if !seen.insert(key) { continue; }
        let mut c = ConnectionConfig::new(Engine::Postgres, format!("{user}@{host} (pgpass)"));
        c.host = Some(host);
        c.port = port.parse().ok().filter(|_| port != "*").or(Some(5432));
        c.user = Some(user);
        if db != "*" && !db.is_empty() { c.database = Some(db); }
        c.group = Some("Imported/pgpass".into());
        out.push(c);
    }
}

fn pg_service(text: &str, out: &mut Vec<ConnectionConfig>) {
    let ini = parse_ini(text);
    let mut services: std::collections::BTreeMap<&str, ConnectionConfig> = Default::default();
    for (section, key, val) in ini {
        if section.is_empty() { continue; }
        let c = services.entry(section)
            .or_insert_with(|| {
                let mut c = ConnectionConfig::new(Engine::Postgres, format!("{section} (service)"));
                c.group = Some("Imported/pg_service".into());
                c
            });
        match key {
            "host" => c.host = Some(val.to_string()),
            "port" => c.port = val.parse().ok(),
            "dbname" => c.database = Some(val.to_string()),
            "user" => c.user = Some(val.to_string()),
            _ => {}
        }
    }
    out.extend(services.into_values());
}

fn my_cnf(text: &str, out: &mut Vec<ConnectionConfig>) {
    let ini = parse_ini(text);
    let mut c = ConnectionConfig::new(Engine::Mysql, "my.cnf (client)");
    c.group = Some("Imported/my.cnf".into());
    let mut found = false;
    for (section, key, val) in ini {
        if section != "client" && section != "mysql" { continue; }
        let v = val.trim_matches(|ch| ch == '"' || ch == '\'');
        match key {
            "host" => { c.host = Some(v.to_string()); found = true; }
            "port" => { c.port = v.parse().ok(); found = true; }
            "user" => { c.user = Some(v.to_string()); found = true; }
            "socket" => { c.socket_path = Some(v.to_string()); found = true; }
            "database" => { c.database = Some(v.to_string()); found = true; }
            _ => {}
        }
    }
    if found { out.push(c); }
}

/// Discover connections from the local tool config files. Read-only.
#[tauri::command]
pub async fn import_tool_configs() -> Result<Vec<ConnectionConfig>, AppError> {
    let Some(h) = home() else { return Ok(vec![]) };
    let mut out = Vec::new();
    if let Some(t) = read_bounded(&h.join(".pgpass")) {
        pgpass(&t, &mut out);
        drop(t);
    }
    if let Some(t) = read_bounded(&h.join(".pg_service.conf")) {
        pg_service(&t, &mut out);
        drop(t);
    }
    if let Some(t) = read_bounded(&h.join(".my.cnf")) {
        my_cnf(&t, &mut out);
        drop(t);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pgpass_parses_escaped_colons_and_backslashes() {
        let input = "\
# comment line
*:5432:*:ignored:secret
2001\\:db8\\:\\:1:5432:app\\:db:corp\\\\alice:p\\:a\\\\ss
host\\\\:15432:prod:bob\\\\\\:admin:topsecret
host\\\\:15432:prod:bob\\\\\\:admin:duplicate-ignored
incomplete\\:only:two:fields
";
        let mut out = Vec::new();
        pgpass(input, &mut out);
        assert_eq!(out.len(), 2);

        assert_eq!(out[0].host.as_deref(), Some("2001:db8::1"));
        assert_eq!(out[0].port, Some(5432));
        assert_eq!(out[0].database.as_deref(), Some("app:db"));
        assert_eq!(out[0].user.as_deref(), Some("corp\\alice"));

        assert_eq!(out[1].host.as_deref(), Some("host\\"));
        assert_eq!(out[1].port, Some(15432));
        assert_eq!(out[1].database.as_deref(), Some("prod"));
        assert_eq!(out[1].user.as_deref(), Some("bob\\:admin"));
    }

    #[test]
    fn read_bounded_rejects_oversized_files() {
        let dir = std::env::temp_dir().join(format!(
            "txui-connimport-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let small = dir.join("small.pgpass");
        std::fs::write(&small, "db.local:5432:app:alice:pw\n").unwrap();
        let text = read_bounded(&small).expect("small file should be read");
        assert!(text.contains("db.local"));
        drop(text);

        let oversized = dir.join("oversized.pgpass");
        let file = std::fs::File::create(&oversized).unwrap();
        file.set_len(MAX_CONFIG_FILE_BYTES + 1).unwrap();
        drop(file);
        assert!(
            read_bounded(&oversized).is_none(),
            "files larger than 4 MiB must be rejected before reading"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
