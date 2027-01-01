//! The default, **no-password** storage backend.
//!
//! When the encrypted vault is not enabled, txui keeps:
//!   * `connections.json` — the connection list, plain JSON
//!   * `folders.json`     — folder attributes, plain JSON
//!   * `secrets.json`     — passwords, **machine-obfuscated**
//!
//! There is no master password and no unlock prompt — the app opens straight
//! into its connections, the way most tools behave by default.
//!
//! "Machine-obfuscated" is deliberately *not* the same claim as the vault. The
//! secrets file is AES-GCM-sealed under a key derived from this machine + user,
//! so a casual look at the file, or a copy swept into a cloud-sync folder or a
//! backup, does not show passwords in the clear. It is **not** real protection:
//! anyone with this code running on this machine can derive the same key. The
//! vault (Argon2id + a password you know) remains the real-security option; this
//! is the honest "common" default the user asked for (the vault-optional design
//! notes live in the maintainer's local docs).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use super::vaultfile::Contents;
use crate::db::types::ConnectionConfig;

/// Serializes read-modify-write operations on the plain-mode JSON files so
/// concurrent `set_secret` / `delete_secret` / `write_*` calls never clobber
/// each other's updates.
static PLAIN_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn plain_io_lock() -> std::sync::MutexGuard<'static, ()> {
    PLAIN_IO_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn zeroize_map(m: &mut BTreeMap<String, String>) {
    for v in m.values_mut() {
        v.zeroize();
    }
    m.clear();
}

pub fn connections_path(dir: &Path) -> PathBuf { dir.join("connections.json") }
pub fn folders_path(dir: &Path) -> PathBuf { dir.join("folders.json") }
pub fn secrets_path(dir: &Path) -> PathBuf { dir.join("secrets.json") }

/// True if any plain-mode file is present — i.e. this profile has been used in
/// plain mode.
pub fn any_exists(dir: &Path) -> bool {
    connections_path(dir).exists() || secrets_path(dir).exists() || folders_path(dir).exists()
}

// ── connections / folders: plain JSON (not secret — hostnames/tags, by design) ─

pub fn read_connections(dir: &Path) -> Vec<ConnectionConfig> {
    let _guard = plain_io_lock();
    read_connections_locked(dir)
}

fn read_connections_locked(dir: &Path) -> Vec<ConnectionConfig> {
    std::fs::read_to_string(connections_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn read_folders(dir: &Path) -> serde_json::Value {
    let _guard = plain_io_lock();
    read_folders_locked(dir)
}

fn read_folders_locked(dir: &Path) -> serde_json::Value {
    std::fs::read_to_string(folders_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::Value::Null)
}

pub fn write_connections(dir: &Path, list: &[ConnectionConfig]) -> std::io::Result<()> {
    let _guard = plain_io_lock();
    write_connections_locked(dir, list)
}

fn write_connections_locked(dir: &Path, list: &[ConnectionConfig]) -> std::io::Result<()> {
    let mut sorted = list.to_vec();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let text = serde_json::to_string_pretty(&sorted).map_err(std::io::Error::other)?;
    write_atomic(&connections_path(dir), &text)
}

pub fn write_folders(dir: &Path, folders: &serde_json::Value) -> std::io::Result<()> {
    let _guard = plain_io_lock();
    write_folders_locked(dir, folders)
}

fn write_folders_locked(dir: &Path, folders: &serde_json::Value) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(folders).map_err(std::io::Error::other)?;
    write_atomic(&folders_path(dir), &text)
}

// ── secrets: machine-obfuscated ───────────────────────────────────────────────

/// The on-disk envelope for `secrets.json`. `data` is base64(nonce ‖ ciphertext).
#[derive(Serialize, Deserialize)]
struct SecretsFile {
    v: u32,
    data: String,
}

/// A 32-byte key bound to this machine + user + profile dir. Not a password —
/// obfuscation only. sha2 (a direct dep) keeps it dependency-free.
fn machine_key(dir: &Path) -> Zeroizing<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let host = sysinfo::System::host_name().unwrap_or_default();
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();
    let mut h = Sha256::new();
    h.update(b"TxUI/plain-secrets/v1/machine-obfuscation/do-not-change");
    h.update(b"\x00");
    h.update(host.as_bytes());
    h.update(b"\x00");
    h.update(user.as_bytes());
    h.update(b"\x00");
    h.update(dir.to_string_lossy().as_bytes());
    let out = h.finalize();
    let mut k = Zeroizing::new([0u8; 32]);
    k.copy_from_slice(&out[..32]);
    k
}

pub fn read_secrets(dir: &Path) -> BTreeMap<String, String> {
    let _guard = plain_io_lock();
    read_secrets_locked(dir)
}

fn read_secrets_locked(dir: &Path) -> BTreeMap<String, String> {
    let Ok(text) = std::fs::read_to_string(secrets_path(dir)) else {
        return BTreeMap::new();
    };
    let Ok(file) = serde_json::from_str::<SecretsFile>(&text) else {
        return BTreeMap::new();
    };
    // Machine id changed, file copied from another host, or tampered → treat as
    // empty. Connections still load (they're plain JSON); the user re-enters
    // passwords. Never crash the app over an unreadable secrets file.
    decrypt(dir, &file).unwrap_or_default()
}

fn decrypt(dir: &Path, file: &SecretsFile) -> Result<BTreeMap<String, String>> {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Key, Nonce};
    use base64::Engine as _;
    let raw = base64::engine::general_purpose::STANDARD.decode(&file.data)?;
    if raw.len() < 13 {
        bail!("secrets file too short");
    }
    let (nonce, ct) = raw.split_at(12);
    let key = machine_key(dir);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key.as_ref()));
    let pt = Zeroizing::new(
        cipher
            .decrypt(Nonce::from_slice(nonce), ct)
            .map_err(|_| anyhow::anyhow!("secrets decrypt failed (different machine?)"))?,
    );
    Ok(serde_json::from_slice(&pt)?)
}

pub fn write_secrets(dir: &Path, secrets: &BTreeMap<String, String>) -> std::io::Result<()> {
    let _guard = plain_io_lock();
    write_secrets_locked(dir, secrets)
}

fn write_secrets_locked(dir: &Path, secrets: &BTreeMap<String, String>) -> std::io::Result<()> {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Key, Nonce};
    use base64::Engine as _;
    use rand::TryRngCore;

    let pt = Zeroizing::new(serde_json::to_vec(secrets).map_err(std::io::Error::other)?);
    let key = machine_key(dir);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key.as_ref()));
    let mut nonce = [0u8; 12];
    rand::rngs::OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(std::io::Error::other)?;
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), pt.as_slice())
        .map_err(|_| std::io::Error::other("obfuscation failed"))?;
    let mut raw = nonce.to_vec();
    raw.extend_from_slice(&ct);
    let file = SecretsFile {
        v: 1,
        data: base64::engine::general_purpose::STANDARD.encode(&raw),
    };
    let text = serde_json::to_string(&file).map_err(std::io::Error::other)?;
    write_atomic(&secrets_path(dir), &text)
}

pub fn get_secret(dir: &Path, key: &str) -> Option<String> {
    let mut m = read_secrets(dir);
    let val = m.remove(key);
    zeroize_map(&mut m);
    val
}

pub fn set_secret(dir: &Path, key: &str, val: &str) -> std::io::Result<()> {
    let _guard = plain_io_lock();
    let mut m = read_secrets_locked(dir);
    if let Some(mut old) = m.insert(key.to_string(), val.to_string()) {
        old.zeroize();
    }
    let res = write_secrets_locked(dir, &m);
    zeroize_map(&mut m);
    res
}

pub fn delete_secret(dir: &Path, key: &str) {
    let _guard = plain_io_lock();
    let mut m = read_secrets_locked(dir);
    if let Some(mut old) = m.remove(key) {
        old.zeroize();
        let _ = write_secrets_locked(dir, &m);
    }
    zeroize_map(&mut m);
}

// ── whole-store read/write, for enable/disable migration ──────────────────────

pub fn read_contents(dir: &Path) -> Contents {
    let _guard = plain_io_lock();
    Contents {
        connections: read_connections_locked(dir),
        folders: read_folders_locked(dir),
        secrets: read_secrets_locked(dir),
    }
}

pub fn write_contents(dir: &Path, c: &Contents) -> Result<()> {
    let _guard = plain_io_lock();
    write_connections_locked(dir, &c.connections)?;
    write_folders_locked(dir, &c.folders)?;
    write_secrets_locked(dir, &c.secrets)?;
    Ok(())
}

/// Delete every plain-mode file (used after folding them into a new vault).
pub fn remove_all(dir: &Path) {
    let _guard = plain_io_lock();
    for p in [connections_path(dir), folders_path(dir), secrets_path(dir)] {
        let _ = std::fs::remove_file(p);
    }
}

// ── shared atomic write (temp + rename, owner-only) ───────────────────────────

fn write_atomic(target: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(d) = target.parent() {
        std::fs::create_dir_all(d)?;
    }
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("plain");
    let tmp = target.with_file_name(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4()));
    let write_res: std::io::Result<()> = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        {
            // On Windows the file lives under the per-user AppData ACL.
            let _ = &opts;
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_round_trip_and_obfuscated_on_disk() {
        let dir = std::env::temp_dir().join(format!("txui-plain-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut m = BTreeMap::new();
        m.insert("dbgui:abc".to_string(), "s3cr3t-passw0rd".to_string());
        write_secrets(&dir, &m).unwrap();

        // Round-trips.
        assert_eq!(get_secret(&dir, "dbgui:abc").as_deref(), Some("s3cr3t-passw0rd"));

        // The password is not sitting in the file in clear text.
        let raw = std::fs::read_to_string(secrets_path(&dir)).unwrap();
        assert!(!raw.contains("s3cr3t-passw0rd"), "secret must be obfuscated on disk");

        delete_secret(&dir, "dbgui:abc");
        assert_eq!(get_secret(&dir, "dbgui:abc"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_secrets_degrade_to_empty() {
        let dir = std::env::temp_dir().join(format!("txui-plain-bad-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(secrets_path(&dir), r#"{"v":1,"data":"not-base64!!!"}"#).unwrap();
        assert!(read_secrets(&dir).is_empty(), "garbage file must not crash");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_set_secret_calls_do_not_lose_updates_or_leave_temp_files() {
        let dir = std::env::temp_dir().join(format!("txui-plain-conc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let d = dir.clone();
                std::thread::spawn(move || {
                    set_secret(&d, &format!("dbgui:k{i}"), &format!("val-{i}")).unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        for i in 0..8 {
            assert_eq!(
                get_secret(&dir, &format!("dbgui:k{i}")).as_deref(),
                Some(format!("val-{i}").as_str()),
                "lost concurrent write for k{i}",
            );
        }
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(secrets_path(&dir)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
