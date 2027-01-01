//! Tauri commands for the Dolphie **Replay** feature — opening a `daemon.db`
//! recording as a time-scrubbed observability dashboard.
//!
//! All commands are **path-based and read-only**: they do not go through the
//! normal connection/session machinery (a recording is a file, not a server).
//! The ingested columnar cache lives in `AppState.replay_cache`, keyed by a
//! path+size+mtime fingerprint, so re-opening the same file is instant and a
//! recording still being appended to by a live daemon is re-ingested when it
//! grows.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use sqlx::Row;
use tauri::{AppHandle, Emitter, State};

use crate::apperror::AppError;
use crate::db::replay::{self, ReplayCache, ReplayManifest, ReplayProbe, SeriesSlice};
use crate::state::AppState;

/// Fingerprint a `.db` path: is it a decodable Dolphie recording, and its
/// headline metadata + time range. Cheap — decodes no snapshot. This is what
/// the frontend calls on every SQLite file it opens to decide whether to offer
/// the Replay workspace.
#[tauri::command]
pub async fn replay_probe(path: String) -> Result<ReplayProbe, AppError> {
    Ok(replay::probe(&PathBuf::from(path)).await?)
}

/// Progress payload for the `replay-ingest-progress` event.
#[derive(Serialize, Clone)]
struct IngestProgress {
    path: String,
    done: usize,
    total: usize,
}

/// Maximum number of recordings held warm in `AppState.replay_cache` at once.
/// Each recording can keep a SQLite pool + multi-megabyte columnar arrays
/// resident, so opening many files evicts the oldest entries first.
const MAX_REPLAY_CACHES: usize = 8;

/// Drop every cached generation under `prefix` (a `path|` key prefix) except
/// `keep`, returning how many were evicted.
///
/// The cache key is `path|size|mtime`, so a recording still being appended to
/// by a live daemon re-keys on every growth — without this sweep each re-open
/// of a growing file stacked a new ReplayCache (a SQLite pool plus the decoded
/// columnar series) on top of the last, and `replay_evict` only ever removes
/// the CURRENT key. Generic over the value so the sweep is testable without a
/// real recording; the dropped entries' pools close once no in-flight command
/// still holds an Arc to them.
fn sweep_stale_generations<V>(map: &mut HashMap<String, V>, prefix: &str, keep: &str) -> usize {
    let stale: Vec<String> = map.keys()
        .filter(|k| k.starts_with(prefix) && k.as_str() != keep)
        .cloned().collect();
    let n = stale.len();
    for k in stale { map.remove(&k); }
    n
}

/// Evict the oldest entries (by `timestamp_of`) until `map.len() < cap` (so an
/// upcoming insert keeps the cache within `cap`).
fn evict_oldest_to_fit<V, T: Ord, F: Fn(&V) -> T>(
    map: &mut HashMap<String, V>,
    cap: usize,
    timestamp_of: F,
) {
    let cap = cap.max(1);
    while map.len() >= cap {
        let oldest = map
            .iter()
            .min_by_key(|(_, v)| timestamp_of(v))
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => { map.remove(&k); }
            None => break,
        }
    }
}

/// Remove every entry matching `exact_key` or starting with `prefix`, returning
/// the preferred removed value (exact match first, else any matched entry).
fn remove_all_matching<V>(
    map: &mut HashMap<String, V>,
    exact_key: Option<&str>,
    prefix: &str,
) -> Option<V> {
    let mut primary = exact_key.and_then(|k| map.remove(k));
    let matches: Vec<String> = map
        .keys()
        .filter(|k| k.starts_with(prefix))
        .cloned()
        .collect();
    for k in matches {
        if let Some(v) = map.remove(&k) {
            if primary.is_none() {
                primary = Some(v);
            }
        }
    }
    primary
}

/// Fetch a cached recording, or **open it lightly** (metadata + timestamp axis
/// + a small sample — no full decode) and cache it. Cheap and fast: the heavy
///   columnar series are built later, lazily, by `replay_series`. The cache key
///   includes size+mtime, so a grown recording is transparently re-opened.
async fn get_or_open(path: &str, state: &AppState) -> Result<Arc<ReplayCache>, AppError> {
    let p = PathBuf::from(path);
    let key = replay::cache_key_async(&p).await?;

    if let Some(hit) = state.replay_cache.read().await.get(&key).cloned() {
        return Ok(hit);
    }
    let cache = Arc::new(replay::open_light(&p).await?);
    let mut map = state.replay_cache.write().await;
    // A new key for a path already cached = the recording grew. The superseded
    // generations of THIS path are dead weight — sweep them (replay_evict's
    // prefix logic, applied on insert instead of only on explicit evict).
    sweep_stale_generations(&mut map, &format!("{}|", p.display()), &key);
    if !map.contains_key(&key) {
        evict_oldest_to_fit(&mut map, MAX_REPLAY_CACHES, |c| c.opened_at);
    }
    map.insert(key, cache.clone());
    Ok(cache)
}

/// Open a recording and return its manifest: the full timestamp axis for the
/// scrubber, available metric names, and which panels were actually recorded.
/// FAST — decodes no snapshot beyond a small sample, so the UI appears at once.
#[tauri::command]
pub async fn replay_open(
    path: String,
    state: State<'_, AppState>,
) -> Result<ReplayManifest, AppError> {
    let cache = get_or_open(&path, &state).await?;
    Ok(cache.manifest())
}

/// A downsampled slice of metric series between two timestamps (as handed back
/// from the manifest). The first call builds the full columnar series in
/// parallel (emitting `replay-ingest-progress`); later calls are instant.
/// `max_points` caps the returned resolution.
#[tauri::command]
pub async fn replay_series(
    app: AppHandle,
    path: String,
    metrics: Vec<String>,
    from_ts: String,
    to_ts: String,
    max_points: usize,
    state: State<'_, AppState>,
) -> Result<SeriesSlice, AppError> {
    let cache = get_or_open(&path, &state).await?;

    // Whether THIS call triggers the one-time build — so we report its duration
    // (for the audit log) only once, not on every later slice.
    let already_built = cache.built.read().await.is_some();
    let path_owned = path.clone();
    let built = cache
        .ensure_series(|done, total| {
            let _ = app.emit(
                "replay-ingest-progress",
                IngestProgress { path: path_owned.clone(), done, total },
            );
        })
        .await?;

    let from = replay::epoch_of(&from_ts);
    let to = replay::epoch_of(&to_ts);
    let (lo, hi) = cache.epoch_bounds();
    // Clamp to the recording, and default to full range if the caller sent
    // an inverted or empty window.
    let (from, to) = if from <= to { (from.max(lo), to.min(hi)) } else { (lo, hi) };
    let mut slice = cache.slice(&built, from, to, &metrics, max_points);
    if !already_built {
        slice.build_secs = *cache.build_secs.lock().unwrap_or_else(|e| e.into_inner());
    }
    Ok(slice)
}

/// The full decoded snapshot at (or nearest at-or-before) a timestamp — the
/// detail panels (processlist, locks, replication, binlog, innodb, variables,
/// table/file I/O) read straight off this. One blob decoded on demand.
#[tauri::command]
pub async fn replay_snapshot(
    path: String,
    ts: String,
    state: State<'_, AppState>,
) -> Result<Value, AppError> {
    let cache = get_or_open(&path, &state).await?;
    Ok(replay::snapshot_at(&cache.pool, &cache.decoder, &ts).await?)
}

/// One `variable_changes` row.
#[derive(Serialize)]
pub struct VarChange {
    pub timestamp: String,
    pub variable_name: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
}

/// The MySQL variable change-log within a time window (may be empty — not every
/// recording captures changes).
#[tauri::command]
pub async fn replay_variable_changes(
    path: String,
    from_ts: String,
    to_ts: String,
    state: State<'_, AppState>,
) -> Result<Vec<VarChange>, AppError> {
    let cache = get_or_open(&path, &state).await?;
    let rows = sqlx::query(
        "SELECT timestamp, variable_name, old_value, new_value FROM variable_changes \
         WHERE timestamp BETWEEN ? AND ? ORDER BY timestamp",
    )
    .bind(&from_ts)
    .bind(&to_ts)
    .fetch_all(&cache.pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| VarChange {
            timestamp: r.try_get("timestamp").unwrap_or_default(),
            variable_name: r.try_get("variable_name").unwrap_or_default(),
            old_value: r.try_get("old_value").ok(),
            new_value: r.try_get("new_value").ok(),
        })
        .collect())
}

/// Called when a Replay view unmounts. Intentionally a **no-op that keeps the
/// cache warm**: the whole point of the columnar cache is that re-opening the
/// same recording — toggling Replay↔Raw, switching tabs and back — is instant.
/// Dropping it here (as the view unmounts on every such toggle) is exactly the
/// bug that made re-opens take seconds again. The cache is keyed by
/// path+size+mtime and freed when the app exits (or explicitly evicted below).
#[tauri::command]
pub async fn replay_close(_path: String, _state: State<'_, AppState>) -> Result<(), AppError> {
    Ok(())
}

/// What `replay_evict` released — for the audit log.
#[derive(Serialize, Default)]
pub struct EvictInfo {
    pub freed: bool,
    pub snapshots: usize,
    pub metrics: usize,
    pub had_series: bool,
}

/// Explicitly evict a recording's cache (frees the columns + closes the pool).
/// Use when the underlying DB session is truly closed, not on view unmount.
/// Returns what was freed so the caller can record it in the audit log.
#[tauri::command]
pub async fn replay_evict(path: String, state: State<'_, AppState>) -> Result<EvictInfo, AppError> {
    let p = PathBuf::from(&path);
    let exact_key = replay::cache_key_async(&p).await.ok();
    let prefix = format!("{}|", p.display());
    let removed = {
        let mut map = state.replay_cache.write().await;
        remove_all_matching(&mut map, exact_key.as_deref(), &prefix)
    };
    match removed {
        Some(cache) => {
            // Dropping this Arc (once the map's ref is gone and no command still
            // holds one) frees the columnar series and closes the SQLite pool.
            let had_series = cache.built.read().await.is_some();
            Ok(EvictInfo {
                freed: true,
                snapshots: cache.timestamps.len(),
                metrics: cache.metric_names.len(),
                had_series,
            })
        }
        None => Ok(EvictInfo::default()),
    }
}

#[cfg(test)]
mod tests {
    /// The unbounded-growth fix: inserting a new generation of a path must
    /// sweep the older ones, and ONLY them — a path-similar sibling
    /// (`a.db.bak`) and unrelated recordings stay.
    #[test]
    fn sweep_drops_older_generations_of_the_same_path_only() {
        let mut map = std::collections::HashMap::new();
        map.insert("/r/a.db|100|1".to_string(), ());
        map.insert("/r/a.db|200|2".to_string(), ());
        map.insert("/r/a.db.bak|100|1".to_string(), ());
        map.insert("/r/b.db|100|1".to_string(), ());

        let n = super::sweep_stale_generations(&mut map, "/r/a.db|", "/r/a.db|200|2");
        assert_eq!(n, 1);
        assert!(map.contains_key("/r/a.db|200|2"), "the fresh generation stays");
        assert!(!map.contains_key("/r/a.db|100|1"), "the superseded one is gone");
        assert!(map.contains_key("/r/a.db.bak|100|1"),
            "the '|' terminator keeps a path-prefix sibling safe");
        assert!(map.contains_key("/r/b.db|100|1"), "other recordings are untouched");
    }

    #[test]
    fn evict_oldest_to_fit_caps_cache_size() {
        let mut map = std::collections::HashMap::new();
        map.insert("k1".to_string(), 10u64);
        map.insert("k2".to_string(), 20u64);
        map.insert("k3".to_string(), 30u64);

        super::evict_oldest_to_fit(&mut map, 3, |v| *v);
        assert_eq!(map.len(), 2);
        assert!(!map.contains_key("k1"), "oldest entry must be evicted");
        assert!(map.contains_key("k2"));
        assert!(map.contains_key("k3"));
    }

    #[test]
    fn remove_all_matching_removes_every_generation_for_a_path() {
        let mut map = std::collections::HashMap::new();
        map.insert("/r/a.db|100|1".to_string(), 1usize);
        map.insert("/r/a.db|200|2".to_string(), 2usize);
        map.insert("/r/a.db|300|3".to_string(), 3usize);
        map.insert("/r/a.db.bak|100|1".to_string(), 99usize);

        let removed = super::remove_all_matching(&mut map, None, "/r/a.db|");
        assert!(removed.is_some());
        assert_eq!(map.len(), 1);
        assert!(map.contains_key("/r/a.db.bak|100|1"));
    }
}
