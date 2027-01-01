/// Incident event stores: deadlock analyzer captures and Galera wsrep
/// transition events (deduped and retention-capped per connection).
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::Row;

use super::HistoryStore;

// ── Deadlock events (analyzer history) ───────────────────────────────────────

/// Events kept per connection. Each row carries the full raw section and its
/// parsed graph, so like digest snapshots the store gets the bound
/// query_history never needed: the oldest roll off past the cap.
const MAX_DEADLOCK_EVENTS_PER_CONN: i64 = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadlockEventMeta {
    pub id:            i64,
    pub connection_id: String,
    pub engine:        String,
    /// Timestamp from the report header; empty when the engine does not give
    /// one (PostgreSQL counters), in which case `created_at` is the truth.
    pub detected_at:   String,
    /// Short victim label ("(2) · thread 813"); empty on PG counter rows.
    pub victim:        String,
    pub txn_count:     i64,
    pub created_at:    String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadlockEvent {
    pub id:            i64,
    pub connection_id: String,
    pub engine:        String,
    pub detected_at:   String,
    pub victim:        String,
    pub txn_count:     i64,
    pub raw:           String,
    pub parsed:        String,
    pub created_at:    String,
}

#[allow(clippy::too_many_arguments)]
pub async fn record_deadlock_event(
    store: &HistoryStore,
    connection_id: &str,
    engine: &str,
    detected_at: &str,
    victim: &str,
    txn_count: i64,
    raw: &str,
    parsed: &str,
) -> Result<Option<i64>> {
    record_deadlock_event_capped(
        store,
        connection_id,
        engine,
        detected_at,
        victim,
        txn_count,
        raw,
        parsed,
        MAX_DEADLOCK_EVENTS_PER_CONN,
    )
    .await
}

/// Returns the new row id, or None when nothing was recorded.
///
/// `cap` is a parameter so the retention test does not have to insert 51
/// events to see one roll off.
#[allow(clippy::too_many_arguments)]
async fn record_deadlock_event_capped(
    store: &HistoryStore,
    connection_id: &str,
    engine: &str,
    detected_at: &str,
    victim: &str,
    txn_count: i64,
    raw: &str,
    parsed: &str,
    cap: i64,
) -> Result<Option<i64>> {
    let pool = store;
    let mut tx = pool.begin().await?;

    // Dedupe: the server's "latest deadlock" changes only when a new deadlock
    // happens (and PG counters only when one is counted), so a refresh loop
    // would otherwise store the same incident on every poll. Identical raw
    // text to the newest stored event ⇒ nothing new to record.
    let latest_raw: Option<String> = sqlx::query_scalar(
        "SELECT raw FROM deadlock_events WHERE connection_id = ? ORDER BY id DESC LIMIT 1",
    )
    .bind(connection_id)
    .fetch_optional(&mut *tx)
    .await?;
    if latest_raw.as_deref() == Some(raw) {
        tx.commit().await?;
        return Ok(None);
    }

    let id = sqlx::query(
        "INSERT INTO deadlock_events
            (connection_id, engine, detected_at, victim, txn_count, raw, parsed)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(connection_id)
    .bind(engine)
    .bind(detected_at)
    .bind(victim)
    .bind(txn_count)
    .bind(raw)
    .bind(parsed)
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();

    // Retention: roll off the oldest events beyond the cap.
    sqlx::query(
        "DELETE FROM deadlock_events WHERE connection_id = ? AND id IN (
            SELECT id FROM deadlock_events WHERE connection_id = ?
            ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET ?)",
    )
    .bind(connection_id)
    .bind(connection_id)
    .bind(cap)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Some(id))
}

pub async fn list_deadlock_events(
    store: &HistoryStore,
    connection_id: &str,
) -> Result<Vec<DeadlockEventMeta>> {
    let pool = store;
    let rows = sqlx::query(
        "SELECT id, connection_id, engine, detected_at, victim, txn_count, created_at
         FROM deadlock_events WHERE connection_id = ?
         ORDER BY created_at DESC, id DESC",
    )
    .bind(connection_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| DeadlockEventMeta {
            id:            r.get(0),
            connection_id: r.get(1),
            engine:        r.get(2),
            detected_at:   r.get(3),
            victim:        r.get(4),
            txn_count:     r.get(5),
            created_at:    r.get(6),
        })
        .collect())
}

pub async fn get_deadlock_event(store: &HistoryStore, id: i64) -> Result<DeadlockEvent> {
    let pool = store;
    let r = sqlx::query(
        "SELECT id, connection_id, engine, detected_at, victim, txn_count, raw, parsed, created_at
         FROM deadlock_events WHERE id = ?",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    Ok(DeadlockEvent {
        id:            r.get(0),
        connection_id: r.get(1),
        engine:        r.get(2),
        detected_at:   r.get(3),
        victim:        r.get(4),
        txn_count:     r.get(5),
        raw:           r.get(6),
        parsed:        r.get(7),
        created_at:    r.get(8),
    })
}

pub async fn delete_deadlock_event(store: &HistoryStore, id: i64) -> Result<()> {
    let pool = store;
    sqlx::query("DELETE FROM deadlock_events WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

// Historical long-query captures remain in their table for incident_timeline.

// ── Galera events (wsrep transition captures) ────────────────────────────────

/// Events kept per connection — same bound as the long-query store: rows are
/// small, and a flapping cluster can produce a burst of transitions. The
/// oldest roll off past the cap.
const MAX_GALERA_EVENTS_PER_CONN: i64 = 100;

#[derive(Debug, Clone, Serialize, Deserialize)]
// The incident timeline reads this table with its own scoped query; the row
// struct + list helper exist for the store tests, mirroring LongQueryEvent.
#[cfg_attr(not(test), allow(dead_code))]
pub struct GaleraEvent {
    pub id:            i64,
    pub connection_id: String,
    pub engine:        String,
    /// The transition class: local_state / cluster_size / flow_control /
    /// cluster_view (decided by the frontend's galeraEventsFromTransition).
    pub event_type:    String,
    pub summary:       String,
    pub detail:        String,
    /// false = incident (left Synced, member lost, FC rising); true = recovery
    /// or neutral observation — the timeline's red/green styling keys off it.
    pub ok:            bool,
    pub created_at:    String,
}

/// Returns the new row id, or None when nothing was recorded.
#[allow(clippy::too_many_arguments)]
pub async fn record_galera_event(
    store: &HistoryStore,
    connection_id: &str,
    engine: &str,
    event_type: &str,
    summary: &str,
    detail: &str,
    ok: bool,
) -> Result<Option<i64>> {
    record_galera_event_capped(
        store,
        connection_id,
        engine,
        event_type,
        summary,
        detail,
        ok,
        MAX_GALERA_EVENTS_PER_CONN,
    )
    .await
}

/// `cap` is a parameter so the retention test does not have to insert 101
/// events to see one roll off.
#[allow(clippy::too_many_arguments)]
async fn record_galera_event_capped(
    store: &HistoryStore,
    connection_id: &str,
    engine: &str,
    event_type: &str,
    summary: &str,
    detail: &str,
    ok: bool,
    cap: i64,
) -> Result<Option<i64>> {
    let pool = store;
    let mut tx = pool.begin().await?;

    // Dedupe, mirroring the long-query store: a node oscillating between two
    // states across consecutive polls would otherwise store the same
    // transition twice when the poll diffs against a stale previous sample.
    // Identical type+summary to the newest stored event ⇒ the same
    // observation, nothing new to record; anything in between (a recovery, a
    // different transition) breaks the identity, so a genuinely repeated
    // incident still lands.
    let latest: Option<(String, String)> = sqlx::query_as(
        "SELECT event_type, summary FROM galera_events WHERE connection_id = ? ORDER BY id DESC LIMIT 1",
    )
    .bind(connection_id)
    .fetch_optional(&mut *tx)
    .await?;
    if latest
        .as_ref()
        .is_some_and(|(t, s)| t == event_type && s == summary)
    {
        tx.commit().await?;
        return Ok(None);
    }

    let id = sqlx::query(
        "INSERT INTO galera_events
            (connection_id, engine, event_type, summary, detail, ok)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(connection_id)
    .bind(engine)
    .bind(event_type)
    .bind(summary)
    .bind(detail)
    .bind(ok)
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();

    // Retention: roll off the oldest events beyond the cap.
    sqlx::query(
        "DELETE FROM galera_events WHERE connection_id = ? AND id IN (
            SELECT id FROM galera_events WHERE connection_id = ?
            ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET ?)",
    )
    .bind(connection_id)
    .bind(connection_id)
    .bind(cap)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Some(id))
}

#[cfg_attr(not(test), allow(dead_code))] // see GaleraEvent above
pub async fn list_galera_events(
    store: &HistoryStore,
    connection_id: &str,
) -> Result<Vec<GaleraEvent>> {
    let pool = store;
    let rows = sqlx::query(
        "SELECT id, connection_id, engine, event_type, summary, detail, ok, created_at
         FROM galera_events WHERE connection_id = ?
         ORDER BY created_at DESC, id DESC",
    )
    .bind(connection_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| GaleraEvent {
            id:            r.get(0),
            connection_id: r.get(1),
            engine:        r.get(2),
            event_type:    r.get(3),
            summary:       r.get(4),
            detail:        r.get(5),
            ok:            r.get::<i64, _>(6) != 0,
            created_at:    r.get(7),
        })
        .collect())
}

#[cfg(test)]
mod deadlock_store_tests {
    use super::*;
    use crate::history::open;

    async fn temp_store(tag: &str) -> (HistoryStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("txui_deadlock_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = open(&dir).await.expect("open temp history db");
        (store, dir)
    }

    #[tokio::test]
    async fn record_list_get_roundtrip() {
        let (store, dir) = temp_store("roundtrip").await;
        let id = record_deadlock_event(
            &store,
            "c1",
            "mysql",
            "2026-08-20 14:03:11 0x7f",
            "(2) · thread 813",
            2,
            "RAW SECTION",
            "{\"victim\":2}",
        )
        .await
        .expect("record")
        .expect("a new event is recorded");

        let listed = list_deadlock_events(&store, "c1").await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].victim, "(2) · thread 813");
        assert_eq!(listed[0].txn_count, 2);
        assert_eq!(listed[0].detected_at, "2026-08-20 14:03:11 0x7f");
        // Another connection must not see it.
        assert!(list_deadlock_events(&store, "c2")
            .await
            .expect("list other")
            .is_empty());

        let got = get_deadlock_event(&store, id).await.expect("get");
        assert_eq!(got.raw, "RAW SECTION");
        assert_eq!(got.parsed, "{\"victim\":2}");
        assert_eq!(got.engine, "mysql");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_same_incident_is_not_recorded_twice() {
        let (store, dir) = temp_store("dedupe").await;
        let first = record_deadlock_event(&store, "c", "mysql", "t", "(2)", 2, "SAME RAW", "")
            .await
            .unwrap();
        assert!(first.is_some());
        // A refresh poll re-reads the unchanged LATEST DETECTED DEADLOCK.
        let again = record_deadlock_event(&store, "c", "mysql", "t", "(2)", 2, "SAME RAW", "")
            .await
            .unwrap();
        assert_eq!(again, None, "identical raw to the newest event ⇒ nothing new");
        // A different incident (different raw) is new even with the same stamp.
        let next = record_deadlock_event(&store, "c", "mysql", "t", "(1)", 2, "NEW RAW", "")
            .await
            .unwrap();
        assert!(next.is_some());
        assert_eq!(list_deadlock_events(&store, "c").await.unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn retention_prunes_oldest_beyond_cap() {
        let (store, dir) = temp_store("prune").await;
        let mut first_id = 0;
        for i in 0..4 {
            let id = record_deadlock_event_capped(
                &store,
                "c",
                "mysql",
                "",
                "",
                2,
                &format!("raw {i}"),
                "",
                3,
            )
            .await
            .unwrap()
            .unwrap();
            if i == 0 {
                first_id = id;
            }
        }
        let listed = list_deadlock_events(&store, "c").await.expect("list");
        assert_eq!(listed.len(), 3, "cap is 3");
        assert!(
            listed.iter().all(|m| m.id != first_id),
            "the oldest rolled off"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn delete_removes_the_event() {
        let (store, dir) = temp_store("delete").await;
        let id = record_deadlock_event(&store, "c", "postgres", "", "", 0, "counters", "")
            .await
            .unwrap()
            .unwrap();
        delete_deadlock_event(&store, id).await.unwrap();
        assert!(list_deadlock_events(&store, "c").await.unwrap().is_empty());
        assert!(
            get_deadlock_event(&store, id).await.is_err(),
            "fetch_one on a gone id must error"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod galera_store_tests {
    use super::*;
    use crate::history::open;

    async fn temp_store(tag: &str) -> (HistoryStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("txui_galera_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = open(&dir).await.expect("open temp history db");
        (store, dir)
    }

    #[tokio::test]
    async fn record_list_roundtrip() {
        let (store, dir) = temp_store("roundtrip").await;
        let id = record_galera_event(
            &store,
            "c1",
            "mysql",
            "local_state",
            "Node left Synced → Donor/Desynced (donating SST)",
            "cluster prod_galera · node galera1",
            false,
        )
        .await
        .expect("record")
        .expect("a new event is recorded");

        let listed = list_galera_events(&store, "c1").await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].event_type, "local_state");
        assert_eq!(
            listed[0].summary,
            "Node left Synced → Donor/Desynced (donating SST)"
        );
        assert_eq!(listed[0].detail, "cluster prod_galera · node galera1");
        assert!(!listed[0].ok, "leaving Synced is an incident, not a green row");
        assert!(
            !listed[0].created_at.is_empty(),
            "UTC created_at stamped by the store"
        );
        // Another connection must not see it.
        assert!(list_galera_events(&store, "c2")
            .await
            .expect("list other")
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_same_transition_is_not_recorded_twice() {
        let (store, dir) = temp_store("dedupe").await;
        let first = record_galera_event(
            &store,
            "c",
            "mysql",
            "cluster_size",
            "Cluster size 3 → 2",
            "",
            false,
        )
        .await
        .unwrap();
        assert!(first.is_some());
        // A stale-diff re-fire of the identical transition dedupes away.
        let again = record_galera_event(
            &store,
            "c",
            "mysql",
            "cluster_size",
            "Cluster size 3 → 2",
            "",
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            again, None,
            "identical type+summary to the newest event ⇒ nothing new"
        );
        // A different transition in between breaks the identity…
        let mid = record_galera_event(
            &store,
            "c",
            "mysql",
            "local_state",
            "Node back to Synced",
            "",
            true,
        )
        .await
        .unwrap();
        assert!(mid.is_some());
        // …so the same size change happening again IS a new incident.
        let later = record_galera_event(
            &store,
            "c",
            "mysql",
            "cluster_size",
            "Cluster size 3 → 2",
            "",
            false,
        )
        .await
        .unwrap();
        assert!(later.is_some());
        assert_eq!(list_galera_events(&store, "c").await.unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn retention_prunes_oldest_beyond_cap() {
        let (store, dir) = temp_store("prune").await;
        let mut first_id = 0;
        for i in 0..4 {
            let id = record_galera_event_capped(
                &store,
                "c",
                "mysql",
                "local_state",
                &format!("transition {i}"),
                "",
                true,
                3,
            )
            .await
            .unwrap()
            .unwrap();
            if i == 0 {
                first_id = id;
            }
        }
        let listed = list_galera_events(&store, "c").await.expect("list");
        assert_eq!(listed.len(), 3, "cap is 3");
        assert!(
            listed.iter().all(|e| e.id != first_id),
            "the oldest rolled off"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
