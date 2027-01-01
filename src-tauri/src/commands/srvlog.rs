//! Per-connection server activity log: the frontend ships log lines here and
//! they are appended to `<log_dir>/<sanitized-connection-name>.log` from the
//! connection config. Logging must never break a query — a missing config or
//! log_dir is a silent no-op and I/O failures are warnings, not errors.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tauri::State;
use uuid::Uuid;

use crate::state::AppState;

const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LOG_LINE_BYTES: usize = 64 * 1024;
const MAX_LINES_PER_CALL: usize = 4096;

type PathLockMap = std::sync::Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>;
static PATH_LOCKS: OnceLock<PathLockMap> = OnceLock::new();

fn path_lock(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    let map = PATH_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn bounded_line(line: &str) -> &str {
    if line.len() <= MAX_LOG_LINE_BYTES { return line; }
    let mut end = MAX_LOG_LINE_BYTES;
    while !line.is_char_boundary(end) { end -= 1; }
    &line[..end]
}

fn needs_rotation(size: u64, incoming: u64, max: u64) -> bool {
    size.saturating_add(incoming) > max
}

/// True for Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM1..9`, `LPT1..9`), which Windows treats as devices regardless of case
/// or file extension (e.g. `CON.log` and `nul.prod.log`).
fn is_windows_reserved_name(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or("");
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// Filename-safe connection stem: keep ASCII alnum, '-', '_', '.'; replace
/// everything else with '_'; guard empty/dot-only stems and Windows reserved
/// device names by prefixing `_`.
fn sanitize_log_stem(raw: &str) -> String {
    let mut name: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    if name.trim_matches('.').is_empty() {
        name = "_".to_string();
    } else if name.starts_with('.') {
        name.insert(0, '_');
    }
    if is_windows_reserved_name(&name) {
        name.insert(0, '_');
    }
    name
}

async fn open_log_file(path: &Path) -> std::io::Result<tokio::fs::File> {
    let mut opts = tokio::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    {
        // On Windows the log file inherits the per-user directory ACL.
        let _ = &opts;
    }
    let f = opts.open(path).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600)).await?;
    }
    #[cfg(not(unix))]
    {
        let _ = &f;
    }
    Ok(f)
}

async fn append_lines_to_path(
    path: &Path,
    lines: &[String],
    max_bytes: u64,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let lock = path_lock(path);
    let _guard = lock.lock().await;
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let mut f = open_log_file(path).await?;
    let mut size = f.metadata().await?.len();
    for line in lines.iter().take(MAX_LINES_PER_CALL) {
        let text = bounded_line(line);
        let incoming = text.len() as u64 + 1;
        if needs_rotation(size, incoming, max_bytes) {
            drop(f);
            let backup = path.with_extension("log.1");
            let _ = tokio::fs::remove_file(&backup).await;
            tokio::fs::rename(path, &backup).await?;
            f = open_log_file(path).await?;
            size = 0;
        }
        f.write_all(text.as_bytes()).await?;
        f.write_all(b"\n").await?;
        size += incoming;
    }
    Ok(())
}

/// Append lines to the connection's server activity log.
#[tauri::command]
pub async fn append_server_log(
    connection_id: Uuid,
    lines: Vec<String>,
    state: State<'_, AppState>,
) -> Result<(), crate::apperror::AppError> {
    let Some(config) = state.configs.read().await.get(&connection_id).cloned() else {
        return Ok(());
    };
    let Some(dir) = config.log_dir.filter(|d| !d.trim().is_empty()) else {
        return Ok(());
    };
    if lines.is_empty() {
        return Ok(());
    }

    let name = sanitize_log_stem(&config.name);
    let path = Path::new(&dir).join(format!("{name}.log"));

    if let Err(e) = append_lines_to_path(&path, &lines, MAX_LOG_BYTES).await {
        log::warn!("append_server_log: could not write {}: {e}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_preserves_the_cap_without_overflow() {
        assert!(!needs_rotation(10, 10, 20));
        assert!(needs_rotation(11, 10, 20));
        assert!(needs_rotation(u64::MAX, 1, 20));
    }

    #[test]
    fn long_lines_are_bounded_on_utf8_boundaries() {
        let ascii = "x".repeat(MAX_LOG_LINE_BYTES + 1);
        assert_eq!(bounded_line(&ascii).len(), MAX_LOG_LINE_BYTES);
        let unicode = "🦆".repeat(MAX_LOG_LINE_BYTES);
        let bounded = bounded_line(&unicode);
        assert!(bounded.len() <= MAX_LOG_LINE_BYTES);
        assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());
        assert_eq!(bounded_line("short"), "short");
    }

    #[test]
    fn windows_reserved_device_names_are_prefixed() {
        for reserved in [
            "CON", "con", "PRN", "AUX", "NUL",
            "COM1", "com9", "LPT1", "lpt9",
            "CON.prod", "nul.db",
        ] {
            let safe = sanitize_log_stem(reserved);
            assert!(safe.starts_with('_'), "expected '_' prefix for {reserved:?}, got {safe:?}");
        }
        assert_eq!(sanitize_log_stem("prod-db"), "prod-db");
        assert_eq!(sanitize_log_stem("CON1"), "CON1");
        assert_eq!(sanitize_log_stem(".."), "_");
        assert_eq!(sanitize_log_stem(""), "_");
    }

    #[tokio::test]
    async fn line_count_cap_and_concurrent_rotation_are_serialized() {
        let dir = std::env::temp_dir().join(format!("txui-srvlog-{}", Uuid::new_v4()));
        let path = dir.join("app.log");

        // Cap incoming lines per call to MAX_LINES_PER_CALL.
        let many: Vec<String> = (0..MAX_LINES_PER_CALL + 100).map(|i| format!("l{i}")).collect();
        append_lines_to_path(&path, &many, MAX_LOG_BYTES).await.unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written.lines().count(), MAX_LINES_PER_CALL);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Concurrent writers triggering frequent rotation must not race on rename.
        let rot_path = dir.join("rot.log");
        let mut tasks = Vec::new();
        for t in 0..8 {
            let p = rot_path.clone();
            tasks.push(tokio::spawn(async move {
                let batch = vec![format!("worker-{t}-{}", "a".repeat(40)); 10];
                append_lines_to_path(&p, &batch, 128).await
            }));
        }
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        assert!(rot_path.exists());
        assert!(rot_path.with_extension("log.1").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
