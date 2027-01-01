/// QAN-style digest snapshots and snapshot-to-snapshot delta computation.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use super::HistoryStore;

/// Cap on stored statement text. performance_schema caps DIGEST_TEXT at 1024
/// bytes server-side; pgss query text is unbounded, so this is the bound that
/// keeps a snapshot of long ad-hoc normalized queries from bloating the file.
const MAX_QUERY_TEXT_CHARS: usize = 8000;

/// Snapshots kept per connection. query_history itself is unbounded, but a
/// snapshot is a heavy row-set (one row per digest), so this store gets the
/// bound query_history never needed: the oldest roll off past the cap.
const MAX_SNAPSHOTS_PER_CONN: i64 = 100;

/// One digest row as the panels send it (cumulative counters, snake_case
/// inside the serialized payload per project convention).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigestRowIn {
    pub digest_id:        String,
    pub query_text:       String,
    pub calls:            i64,
    pub total_ms:         f64,
    pub mean_ms:          f64,
    pub rows_total:       i64,
    #[serde(default)]
    pub shared_blks_hit:  i64,
    #[serde(default)]
    pub shared_blks_read: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigestSnapshotMeta {
    pub id:            i64,
    pub connection_id: String,
    pub engine:        String,
    pub label:         String,
    pub rows_count:    i64,
    pub created_at:    String,
}

/// A stored digest row with its text resolved from digest_texts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredDigestRow {
    pub digest_id:        String,
    pub query_text:       String,
    pub calls:            i64,
    pub total_ms:         f64,
    pub mean_ms:          f64,
    pub rows_total:       i64,
    pub shared_blks_hit:  i64,
    pub shared_blks_read: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigestSnapshotStored {
    pub meta: DigestSnapshotMeta,
    pub rows: Vec<StoredDigestRow>,
}

/// One entry of a stored-snapshot diff. Mirrors the live pgss diff semantics:
/// `changed` = in both (deltas are the interval's work), `new` = only in the
/// later snapshot (baseline zero), `gone` = only in the earlier one (deltas
/// go negative). Deltas are raw subtractions — a counter reset shows up as a
/// negative d_calls, which is exactly how the panels detect a reset, so the
/// stored diff must not clamp it away.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigestDelta {
    pub digest_id:      String,
    pub query_text:     String,
    pub status:         String, // "changed" | "new" | "gone"
    pub d_calls:        i64,
    pub d_total_ms:     f64,
    pub d_rows:         i64,
    pub after_calls:    i64,
    pub after_total_ms: f64,
    pub after_mean_ms:  f64,
}

fn truncate_text(text: &str) -> String {
    if text.chars().count() <= MAX_QUERY_TEXT_CHARS {
        return text.to_string();
    }
    let mut t: String = text.chars().take(MAX_QUERY_TEXT_CHARS).collect();
    t.push('…');
    t
}

pub async fn save_digest_snapshot(
    store: &HistoryStore,
    connection_id: &str,
    engine: &str,
    label: &str,
    rows: &[DigestRowIn],
) -> Result<i64> {
    save_digest_snapshot_capped(
        store,
        connection_id,
        engine,
        label,
        rows,
        MAX_SNAPSHOTS_PER_CONN,
    )
    .await
}

/// `cap` is a parameter so the retention test does not have to insert 101
/// snapshots to see one roll off.
async fn save_digest_snapshot_capped(
    store: &HistoryStore,
    connection_id: &str,
    engine: &str,
    label: &str,
    rows: &[DigestRowIn],
    cap: i64,
) -> Result<i64> {
    let pool = store;
    // One transaction for the whole snapshot: a snapshot is one logical write,
    // and N digests used to cost 2N autocommit fsyncs while holding the lock.
    let mut tx = pool.begin().await?;
    let snap_id = sqlx::query(
        "INSERT INTO digest_snapshots (connection_id, engine, label) VALUES (?, ?, ?)",
    )
    .bind(connection_id)
    .bind(engine)
    .bind(label)
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();

    for r in rows {
        sqlx::query(
            "INSERT INTO digest_snapshot_rows
                (snapshot_id, digest_id, calls, total_ms, mean_ms, rows_total, shared_blks_hit, shared_blks_read)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(snap_id)
        .bind(&r.digest_id)
        .bind(r.calls)
        .bind(r.total_ms)
        .bind(r.mean_ms)
        .bind(r.rows_total)
        .bind(r.shared_blks_hit)
        .bind(r.shared_blks_read)
        .execute(&mut *tx)
        .await?;

        // Latest text wins: a digest's normalized text can shift across server
        // versions, and the newest wording is the one a diff should show.
        sqlx::query(
            "INSERT INTO digest_texts (connection_id, digest_id, query_text) VALUES (?, ?, ?)
             ON CONFLICT(connection_id, digest_id) DO UPDATE SET query_text = excluded.query_text",
        )
        .bind(connection_id)
        .bind(&r.digest_id)
        .bind(truncate_text(&r.query_text))
        .execute(&mut *tx)
        .await?;
    }

    // Retention: roll off the oldest snapshots beyond the cap. Rows go
    // explicitly rather than relying on the FK cascade firing.
    let doomed: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM digest_snapshots WHERE connection_id = ?
         ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET ?",
    )
    .bind(connection_id)
    .bind(cap)
    .fetch_all(&mut *tx)
    .await?;
    for id in doomed {
        sqlx::query("DELETE FROM digest_snapshot_rows WHERE snapshot_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM digest_snapshots WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }

    // Texts no remaining snapshot references are dead weight.
    sqlx::query(
        "DELETE FROM digest_texts WHERE connection_id = ? AND NOT EXISTS (
            SELECT 1 FROM digest_snapshot_rows r
            JOIN digest_snapshots s ON s.id = r.snapshot_id
            WHERE s.connection_id = digest_texts.connection_id
              AND r.digest_id = digest_texts.digest_id)",
    )
    .bind(connection_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(snap_id)
}

pub async fn list_digest_snapshots(
    store: &HistoryStore,
    connection_id: &str,
) -> Result<Vec<DigestSnapshotMeta>> {
    let pool = store;
    let rows = sqlx::query(
        "SELECT s.id, s.connection_id, s.engine, s.label,
                (SELECT COUNT(*) FROM digest_snapshot_rows r WHERE r.snapshot_id = s.id) AS rows_count,
                s.created_at
         FROM digest_snapshots s WHERE s.connection_id = ?
         ORDER BY s.created_at DESC, s.id DESC",
    )
    .bind(connection_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| DigestSnapshotMeta {
            id:            r.get(0),
            connection_id: r.get(1),
            engine:        r.get(2),
            label:         r.get(3),
            rows_count:    r.get(4),
            created_at:    r.get(5),
        })
        .collect())
}

/// Fetch one snapshot with texts resolved. Snapshot-local last row wins on a
/// duplicate digest id within the snapshot, matching rowsToSnapshot's
/// collapse-by-key behaviour in the live panels.
pub async fn get_digest_snapshot(store: &HistoryStore, id: i64) -> Result<DigestSnapshotStored> {
    let pool = store;
    let meta_row = sqlx::query(
        "SELECT s.id, s.connection_id, s.engine, s.label,
                (SELECT COUNT(*) FROM digest_snapshot_rows r WHERE r.snapshot_id = s.id) AS rows_count,
                s.created_at
         FROM digest_snapshots s WHERE s.id = ?",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    let meta = DigestSnapshotMeta {
        id:            meta_row.get(0),
        connection_id: meta_row.get(1),
        engine:        meta_row.get(2),
        label:         meta_row.get(3),
        rows_count:    meta_row.get(4),
        created_at:    meta_row.get(5),
    };

    let rows = sqlx::query(
        "SELECT r.digest_id, COALESCE(t.query_text, '') AS query_text,
                r.calls, r.total_ms, r.mean_ms, r.rows_total, r.shared_blks_hit, r.shared_blks_read
         FROM digest_snapshot_rows r
         LEFT JOIN digest_texts t
           ON t.connection_id = ? AND t.digest_id = r.digest_id
         WHERE r.snapshot_id = ?
         ORDER BY r.total_ms DESC",
    )
    .bind(&meta.connection_id)
    .bind(id)
    .fetch_all(pool)
    .await?;

    Ok(DigestSnapshotStored {
        meta,
        rows: rows
            .iter()
            .map(|r| StoredDigestRow {
                digest_id:        r.get(0),
                query_text:       r.get(1),
                calls:            r.get(2),
                total_ms:         r.get(3),
                mean_ms:          r.get(4),
                rows_total:       r.get(5),
                shared_blks_hit:  r.get(6),
                shared_blks_read: r.get(7),
            })
            .collect(),
    })
}

pub async fn delete_digest_snapshot(store: &HistoryStore, id: i64) -> Result<()> {
    let pool = store;
    delete_digest_snapshot_locked(pool, id).await
}

async fn delete_digest_snapshot_locked(pool: &SqlitePool, id: i64) -> Result<()> {
    let mut tx = pool.begin().await?;
    let connection_id: Option<String> =
        sqlx::query_scalar("SELECT connection_id FROM digest_snapshots WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM digest_snapshot_rows WHERE snapshot_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM digest_snapshots WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    if let Some(conn_id) = connection_id {
        sqlx::query(
            "DELETE FROM digest_texts WHERE connection_id = ? AND NOT EXISTS (
                SELECT 1 FROM digest_snapshot_rows r
                JOIN digest_snapshots s ON s.id = r.snapshot_id
                WHERE s.connection_id = digest_texts.connection_id
                  AND r.digest_id = digest_texts.digest_id)",
        )
        .bind(&conn_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Pure delta math over two stored snapshots — see DigestDelta for semantics.
/// Sorted by total-time increase, then call increase, then digest id, the
/// same "what got slower" ordering the live panels use.
pub fn diff_digest_rows(before: &[StoredDigestRow], after: &[StoredDigestRow]) -> Vec<DigestDelta> {
    use std::collections::HashMap;
    let prev: HashMap<&str, &StoredDigestRow> =
        before.iter().map(|r| (r.digest_id.as_str(), r)).collect();
    let next: HashMap<&str, &StoredDigestRow> =
        after.iter().map(|r| (r.digest_id.as_str(), r)).collect();

    let mut out: Vec<DigestDelta> = Vec::new();
    for a in after {
        let b = prev.get(a.digest_id.as_str());
        let (status, d_calls, d_total, d_rows) = match b {
            Some(b) => (
                "changed",
                a.calls - b.calls,
                a.total_ms - b.total_ms,
                a.rows_total - b.rows_total,
            ),
            None => ("new", a.calls, a.total_ms, a.rows_total),
        };
        out.push(DigestDelta {
            digest_id:      a.digest_id.clone(),
            query_text:     a.query_text.clone(),
            status:         status.to_string(),
            d_calls,
            d_total_ms:     d_total,
            d_rows,
            after_calls:    a.calls,
            after_total_ms: a.total_ms,
            after_mean_ms:  a.mean_ms,
        });
    }
    for b in before {
        if next.contains_key(b.digest_id.as_str()) {
            continue;
        }
        out.push(DigestDelta {
            digest_id:      b.digest_id.clone(),
            query_text:     b.query_text.clone(),
            status:         "gone".to_string(),
            d_calls:        -b.calls,
            d_total_ms:     -b.total_ms,
            d_rows:         -b.rows_total,
            after_calls:    0,
            after_total_ms: 0.0,
            after_mean_ms:  0.0,
        });
    }
    out.sort_by(|x, y| {
        y.d_total_ms
            .partial_cmp(&x.d_total_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(y.d_calls.cmp(&x.d_calls))
            .then(x.digest_id.cmp(&y.digest_id))
    });
    out
}

#[cfg(test)]
mod digest_store_tests {
    use super::*;
    use crate::history::open;

    fn row(digest: &str, text: &str, calls: i64, total_ms: f64, rows_total: i64) -> DigestRowIn {
        DigestRowIn {
            digest_id: digest.into(),
            query_text: text.into(),
            calls,
            total_ms,
            mean_ms: if calls > 0 { total_ms / calls as f64 } else { 0.0 },
            rows_total,
            shared_blks_hit: 0,
            shared_blks_read: 0,
        }
    }

    async fn temp_store(tag: &str) -> (HistoryStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("txui_digest_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = open(&dir).await.expect("open temp history db");
        (store, dir)
    }

    #[tokio::test]
    async fn save_list_get_roundtrip() {
        let (store, dir) = temp_store("roundtrip").await;
        let rows = vec![
            row("aaa", "SELECT * FROM t WHERE id = ?", 10, 123.0, 50),
            row("bbb", "UPDATE t SET x = ? WHERE id = ?", 4, 40.0, 4),
        ];
        let id = save_digest_snapshot(&store, "conn1", "postgres", "before deploy", &rows)
            .await
            .expect("save");

        let listed = list_digest_snapshots(&store, "conn1").await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].label, "before deploy");
        assert_eq!(listed[0].rows_count, 2);
        // Another connection must not see it.
        assert!(list_digest_snapshots(&store, "conn2")
            .await
            .expect("list other")
            .is_empty());

        let got = get_digest_snapshot(&store, id).await.expect("get");
        assert_eq!(got.meta.engine, "postgres");
        assert_eq!(got.rows.len(), 2);
        // Ordered by total_ms DESC, and the text came back from digest_texts.
        assert_eq!(got.rows[0].digest_id, "aaa");
        assert_eq!(got.rows[0].query_text, "SELECT * FROM t WHERE id = ?");
        assert_eq!(got.rows[0].calls, 10);
        assert_eq!(got.rows[1].digest_id, "bbb");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn texts_are_deduped_by_digest_across_snapshots() {
        let (store, dir) = temp_store("dedupe").await;
        let snap_rows = vec![
            row("aaa", "SELECT * FROM t WHERE id = ?", 10, 100.0, 50),
            row("bbb", "SELECT 1", 1, 1.0, 1),
        ];
        save_digest_snapshot(&store, "c", "mysql", "one", &snap_rows)
            .await
            .unwrap();
        let mut later = snap_rows.clone();
        later[0].calls = 20;
        later[0].total_ms = 250.0;
        save_digest_snapshot(&store, "c", "mysql", "two", &later)
            .await
            .unwrap();

        let pool = &store;
        let texts: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM digest_texts WHERE connection_id = 'c'")
                .fetch_one(pool)
                .await
                .unwrap();
        let rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM digest_snapshot_rows r
             JOIN digest_snapshots s ON s.id = r.snapshot_id WHERE s.connection_id = 'c'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(rows, 4, "two snapshots × two digests");
        assert_eq!(
            texts, 2,
            "the text is stored once per digest, not once per row"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn long_query_text_is_capped() {
        let (store, dir) = temp_store("cap").await;
        let long = "x".repeat(MAX_QUERY_TEXT_CHARS + 500);
        let id = save_digest_snapshot(&store, "c", "postgres", "", &[row("d", &long, 1, 1.0, 0)])
            .await
            .unwrap();
        let got = get_digest_snapshot(&store, id).await.unwrap();
        assert_eq!(
            got.rows[0].query_text.chars().count(),
            MAX_QUERY_TEXT_CHARS + 1,
            "cap plus the ellipsis marker"
        );
        assert!(got.rows[0].query_text.ends_with('…'));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn retention_prunes_oldest_beyond_cap() {
        let (store, dir) = temp_store("prune").await;
        let mut ids = Vec::new();
        for i in 0..4 {
            ids.push(
                save_digest_snapshot_capped(
                    &store,
                    "c",
                    "mysql",
                    &format!("s{i}"),
                    &[row(&format!("d{i}"), "SELECT 1", 1, 1.0, 1)],
                    3,
                )
                .await
                .unwrap(),
            );
            // Distinct created_at values for a deterministic order.
            let pool = &store;
            sqlx::query("UPDATE digest_snapshots SET created_at = printf('2026-01-01 00:00:0%d', ?) WHERE id = ?")
                .bind(i)
                .bind(ids[i as usize])
                .execute(pool)
                .await
                .unwrap();
        }

        let listed = list_digest_snapshots(&store, "c").await.expect("list");
        assert_eq!(listed.len(), 3, "cap is 3");
        assert!(
            listed.iter().all(|m| m.id != ids[0]),
            "the oldest rolled off"
        );
        // Its rows went with it.
        let pool = &store;
        let orphans: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM digest_snapshot_rows WHERE snapshot_id = ?")
                .bind(ids[0])
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(orphans, 0);
        // And its digest text, no longer referenced, was cleaned up.
        let stale: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM digest_texts WHERE connection_id = 'c' AND digest_id = 'd0'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(stale, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn delete_removes_header_and_rows() {
        let (store, dir) = temp_store("delete").await;
        let id = save_digest_snapshot(&store, "c", "mysql", "", &[row("d", "SELECT 1", 1, 1.0, 1)])
            .await
            .unwrap();
        delete_digest_snapshot(&store, id).await.unwrap();
        assert!(list_digest_snapshots(&store, "c").await.unwrap().is_empty());
        assert!(
            get_digest_snapshot(&store, id).await.is_err(),
            "fetch_one on a gone id must error"
        );
        let orphan_texts: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM digest_texts WHERE connection_id = 'c'")
                .fetch_one(&store)
                .await
                .unwrap();
        assert_eq!(
            orphan_texts, 0,
            "deleting the last snapshot must prune orphaned digest_texts"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn stored(
        digest: &str,
        text: &str,
        calls: i64,
        total_ms: f64,
        rows_total: i64,
    ) -> StoredDigestRow {
        StoredDigestRow {
            digest_id: digest.into(),
            query_text: text.into(),
            calls,
            total_ms,
            mean_ms: if calls > 0 { total_ms / calls as f64 } else { 0.0 },
            rows_total,
            shared_blks_hit: 0,
            shared_blks_read: 0,
        }
    }

    #[test]
    fn diff_marks_changed_new_and_gone() {
        let before = vec![
            stored("a", "SELECT a", 10, 100.0, 20),
            stored("b", "SELECT b", 5, 50.0, 5),
        ];
        let after = vec![
            stored("a", "SELECT a", 14, 190.0, 30), // changed
            stored("c", "SELECT c", 3, 30.0, 3),    // new
        ];
        let d = diff_digest_rows(&before, &after);
        assert_eq!(d.len(), 3);

        let a = d.iter().find(|e| e.digest_id == "a").unwrap();
        assert_eq!(a.status, "changed");
        assert_eq!(a.d_calls, 4);
        assert!((a.d_total_ms - 90.0).abs() < 1e-9);
        assert_eq!(a.d_rows, 10);
        assert_eq!(a.after_calls, 14);

        let c = d.iter().find(|e| e.digest_id == "c").unwrap();
        assert_eq!(c.status, "new");
        assert_eq!(c.d_calls, 3, "new digests diff against a zero baseline");

        let b = d.iter().find(|e| e.digest_id == "b").unwrap();
        assert_eq!(b.status, "gone");
        assert_eq!(b.d_calls, -5, "gone digests subtract to negatives");
    }

    #[test]
    fn diff_keeps_negative_deltas_visible_for_reset_detection() {
        // A counter reset makes the later snapshot smaller; clamping that to
        // zero would disguise the reset as "no work", which is the one lie a
        // diff tool must never tell.
        let before = vec![stored("a", "SELECT a", 100, 9000.0, 100)];
        let after = vec![stored("a", "SELECT a", 2, 10.0, 2)];
        let d = diff_digest_rows(&before, &after);
        assert_eq!(d[0].d_calls, -98, "a reset must surface as a negative delta");
    }

    #[test]
    fn diff_sorts_by_total_time_increase() {
        let before = vec![
            stored("slow", "SELECT s", 1, 10.0, 1),
            stored("fast", "SELECT f", 1, 5.0, 1),
        ];
        let after = vec![
            stored("slow", "SELECT s", 2, 30.0, 2),   // +20 ms
            stored("fast", "SELECT f", 100, 8.0, 100), // +3 ms, more calls
        ];
        let d = diff_digest_rows(&before, &after);
        assert_eq!(
            d[0].digest_id, "slow",
            "larger time increase leads even with fewer calls"
        );
        assert_eq!(d[1].digest_id, "fast");
    }

    #[tokio::test]
    async fn diff_two_stored_snapshots_end_to_end() {
        let (store, dir) = temp_store("e2e").await;
        let before_id = save_digest_snapshot(
            &store,
            "c",
            "mysql",
            "before",
            &[row("a", "SELECT * FROM orders WHERE id = ?", 10, 100.0, 20)],
        )
        .await
        .unwrap();
        let after_id = save_digest_snapshot(
            &store,
            "c",
            "mysql",
            "after",
            &[row("a", "SELECT * FROM orders WHERE id = ?", 25, 400.0, 60)],
        )
        .await
        .unwrap();

        let before = get_digest_snapshot(&store, before_id).await.unwrap();
        let after = get_digest_snapshot(&store, after_id).await.unwrap();
        let d = diff_digest_rows(&before.rows, &after.rows);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].d_calls, 15);
        assert!((d[0].d_total_ms - 300.0).abs() < 1e-9);
        assert_eq!(d[0].query_text, "SELECT * FROM orders WHERE id = ?");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
