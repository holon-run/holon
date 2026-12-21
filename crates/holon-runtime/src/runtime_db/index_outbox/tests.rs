use super::*;
use tempfile::tempdir;

fn runtime_db() -> (tempfile::TempDir, RuntimeDb) {
    let dir = tempdir().unwrap();
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )
    .unwrap();
    (dir, db)
}

fn change(agent_id: &str, id: &str) -> RuntimeIndexChange {
    RuntimeIndexChange {
        agent_id: agent_id.into(),
        source_kind: "brief".into(),
        source_id: id.into(),
        source_ref: format!("brief:{id}"),
        operation: RuntimeIndexOperation::Upsert,
        source_updated_at: Some(Utc::now()),
        reason: "test_watermark".into(),
    }
}

#[test]
fn produced_watermark_survives_outbox_gc_and_stays_monotonic() {
    let (_dir, db) = runtime_db();
    let outbox = db.runtime_index_outbox();
    outbox
        .append_changes(&[
            change("agent-a", "1"),
            change("agent-b", "2"),
            change("agent-a", "3"),
        ])
        .unwrap();
    assert_eq!(outbox.produced_watermark_for_agent("agent-a").unwrap(), 3);
    assert_eq!(outbox.produced_watermark_for_agent("agent-b").unwrap(), 2);
    assert_eq!(outbox.pending_count_for_agent("agent-a", 0).unwrap(), 2);
    assert_eq!(outbox.pending_count_for_agent("agent-b", 0).unwrap(), 1);

    // Draining an agent's outbox resets the row max but not the produced
    // watermark: `produced - applied` must stay meaningful after GC.
    outbox.delete_through("agent-a", 3).unwrap();
    assert_eq!(outbox.high_watermark_for_agent("agent-a").unwrap(), 0);
    assert_eq!(outbox.produced_watermark_for_agent("agent-a").unwrap(), 3);
    assert_eq!(outbox.pending_count_for_agent("agent-a", 0).unwrap(), 0);

    // Later appends only move the watermark forward.
    outbox.append_changes(&[change("agent-a", "4")]).unwrap();
    assert_eq!(outbox.produced_watermark_for_agent("agent-a").unwrap(), 4);
}

#[test]
fn deleting_pending_rows_preserves_produced_watermark() {
    let (_dir, db) = runtime_db();
    let outbox = db.runtime_index_outbox();
    outbox
        .append_changes(&[
            change("agent-a", "1"),
            change("agent-b", "2"),
            change("agent-a", "3"),
        ])
        .unwrap();

    assert_eq!(outbox.delete_all_for_agent("agent-a").unwrap(), 2);
    assert_eq!(outbox.pending_count_for_agent("agent-a", 0).unwrap(), 0);
    assert_eq!(outbox.pending_count_for_agent("agent-b", 0).unwrap(), 1);
    assert_eq!(outbox.produced_watermark_for_agent("agent-a").unwrap(), 3);
    assert_eq!(outbox.delete_all_for_agent("agent-a").unwrap(), 0);
}

#[test]
fn pending_count_and_oldest_pending_track_per_agent_backlog() {
    let (_dir, db) = runtime_db();
    let outbox = db.runtime_index_outbox();
    outbox
        .append_changes(&[change("agent-a", "1"), change("agent-b", "2")])
        .unwrap();

    assert_eq!(outbox.pending_count_for_agent("agent-a", 0).unwrap(), 1);
    assert_eq!(outbox.pending_count_for_agent("agent-c", 0).unwrap(), 0);
    let oldest = outbox
        .oldest_pending_created_at_for_agent("agent-a", 0)
        .unwrap()
        .expect("pending row has created_at");
    assert!(oldest <= Utc::now());
    assert_eq!(
        outbox
            .oldest_pending_created_at_for_agent("agent-c", 0)
            .unwrap(),
        None
    );

    // Rows at or below the applied cursor are acknowledged garbage, not
    // backlog, even before GC removes them.
    assert_eq!(outbox.pending_count_for_agent("agent-a", 1).unwrap(), 0);
    assert_eq!(
        outbox
            .oldest_pending_created_at_for_agent("agent-a", 1)
            .unwrap(),
        None
    );
    assert_eq!(outbox.delete_acknowledged_through("agent-a", 1).unwrap(), 1);
    assert_eq!(outbox.delete_acknowledged_through("agent-a", 1).unwrap(), 0);
}
