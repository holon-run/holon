use std::{sync::mpsc, thread, time::Duration};

use anyhow::{Context, Result};
use chrono::Utc;

use super::*;

#[test]
fn delete_all_for_agent_serializes_on_writer_queue() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    db.runtime_index_outbox().append_changes(&[
        RuntimeIndexChange {
            agent_id: "agent-a".into(),
            source_kind: "brief".into(),
            source_id: "1".into(),
            source_ref: "brief:1".into(),
            operation: RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "test_queue".into(),
        },
        RuntimeIndexChange {
            agent_id: "agent-b".into(),
            source_kind: "brief".into(),
            source_id: "2".into(),
            source_ref: "brief:2".into(),
            operation: RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "test_queue".into(),
        },
    ])?;

    // Hold the RuntimeDbWriteQueue turn without opening a SQLite write lock so
    // an unserialized connection would finish immediately instead of queuing.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let writer = db.writer.clone();
    let holder = thread::spawn(move || -> Result<()> {
        writer.append_wait(|_connection| {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Ok(())
        })
    });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .context("holder did not enter RuntimeDbWriteQueue")?;
    let db_deleter = db.clone();
    let deleter = thread::spawn(move || {
        db_deleter
            .runtime_index_outbox()
            .delete_all_for_agent("agent-a")
    });
    thread::sleep(Duration::from_millis(30));
    assert!(
        !deleter.is_finished(),
        "delete_all_for_agent must wait on RuntimeDbWriteQueue behind an active writer turn"
    );
    let _ = release_tx.send(());
    holder.join().expect("holder thread")?;
    let deleted = deleter.join().expect("deleter thread")?;
    assert_eq!(deleted, 1);
    assert_eq!(
        db.runtime_index_outbox()
            .pending_count_for_agent("agent-a", 0)?,
        0
    );
    assert_eq!(
        db.runtime_index_outbox()
            .produced_watermark_for_agent("agent-a")?,
        1
    );
    assert_eq!(
        db.runtime_index_outbox()
            .pending_count_for_agent("agent-b", 0)?,
        1
    );
    Ok(())
}
