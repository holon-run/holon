use super::super::{
    prepare_work_domain_snapshot_tx, prepare_work_write_tx, WorkFamily, WorkKey, WorkSnapshotError,
};
use super::{
    fresh, insert_qualified_work, legacy, legacy_at_v89, raw_legacy_wait, raw_legacy_work, request,
    scope, task_wait, work,
};
use crate::runtime_db::RuntimeDb;
use crate::types::{WaitConditionStatus, WorkItemRecord, WorkItemState};
use anyhow::{ensure, Result};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const BLOCKER: &str = "operator input for blocker provenance";

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn blocked_work(id: &str) -> WorkItemRecord {
    let mut work = work(id, WorkItemState::Open);
    work.blocked_by = Some(BLOCKER.into());
    work
}

fn matching_wait(id: &str, work_id: &str) -> Result<crate::types::WaitConditionRecord> {
    let mut wait = task_wait(id, "unused-provenance-task", "unused-provenance-trigger")?;
    wait.work_item_id = Some(work_id.into());
    wait.waiting_for = BLOCKER.into();
    wait.status = WaitConditionStatus::Active;
    wait.resolved_at = None;
    wait.trigger_message_id = None;
    wait.triggered_at = None;
    Ok(wait)
}

fn reopen(dir: &std::path::Path) -> Result<RuntimeDb> {
    RuntimeDb::open_and_migrate(dir.join("runtime.sqlite"), dir.join("runtime.lock"))
}

fn payload_digest(db: &RuntimeDb, id: &str) -> Result<String> {
    db.transaction(|tx| {
        let payload: String = tx.query_row(
            "SELECT payload_json FROM work_items WHERE work_item_id=?1",
            [id],
            |row| row.get(0),
        )?;
        Ok(sha256_hex(payload.as_bytes()))
    })
}

fn eligibility_digests(db: &RuntimeDb, id: &str) -> Result<Vec<String>> {
    db.transaction(|tx| {
        let mut stmt = tx.prepare(
            "SELECT content_digest FROM work_domain_eligibility
             WHERE family='work' AND record_id=?1 ORDER BY seed_id, capture_phase",
        )?;
        let rows = stmt
            .query_map([id], |row| row.get(0))?
            .collect::<std::result::Result<Vec<String>, _>>()?;
        Ok(rows)
    })
}

fn frozen_bytes(db: &RuntimeDb) -> Result<(String, String)> {
    db.transaction(|tx| {
        let roots: String = tx.query_row(
            "SELECT roots_json FROM episode_continuity_seeds ORDER BY seed_id",
            [],
            |row| row.get(0),
        )?;
        let captures: String = tx.query_row(
            "SELECT group_concat(metadata_digest, ',') FROM (
               SELECT metadata_digest FROM work_domain_captures ORDER BY seed_id, capture_phase
             )",
            [],
            |row| row.get(0),
        )?;
        Ok((roots, captures))
    })
}

fn revision(db: &RuntimeDb, id: &str) -> Result<i64> {
    db.transaction(|tx| {
        tx.query_row(
            "SELECT revision FROM work_items WHERE work_item_id=?1",
            [id],
            |row| row.get(0),
        )
        .map_err(Into::into)
    })
}

#[test]
fn upgrade_normalizes_blocker_without_mutating_the_capture() -> Result<()> {
    let (dir, db) = legacy(|tx| {
        raw_legacy_work(tx, &blocked_work("provenance-work"))?;
        raw_legacy_wait(tx, &matching_wait("provenance-wait", "provenance-work")?)?;
        Ok(())
    })?;
    let digest = payload_digest(&db, "provenance-work")?;
    let eligibility = eligibility_digests(&db, "provenance-work")?;
    ensure!(
        !eligibility.is_empty(),
        "upgrade did not capture work eligibility"
    );
    ensure!(
        eligibility.iter().all(|item| item != &digest),
        "upgrade rewrote the frozen digest or did not normalize the blocker"
    );
    ensure!(revision(&db, "provenance-work")? == 1);
    db.transaction(|tx| {
        let loaded =
            prepare_work_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        assert!(loaded.resident.coverage().observations.contains_key(
            &crate::runtime::resident_work::WorkKey::new(
                crate::runtime::resident_work::WorkFamily::Work,
                "provenance-work",
            )
        ));
        let payload: String = tx.query_row(
            "SELECT payload_json FROM work_items WHERE work_item_id='provenance-work'",
            [],
            |row| row.get(0),
        )?;
        let record: WorkItemRecord = serde_json::from_str(&payload)?;
        assert_eq!(
            record.blocked_by_wait_id.as_deref(),
            Some("provenance-wait")
        );
        assert_eq!(record.revision, 1);
        Ok(())
    })?;
    let frozen = frozen_bytes(&db)?;
    drop(db);
    let db = reopen(dir.path())?;
    ensure!(payload_digest(&db, "provenance-work")? == digest);
    ensure!(eligibility_digests(&db, "provenance-work")? == eligibility);
    ensure!(frozen_bytes(&db)? == frozen);
    ensure!(revision(&db, "provenance-work")? == 1);
    Ok(())
}

fn captured_v124(id: &str, wait_id: &str) -> Result<(tempfile::TempDir, Connection)> {
    use crate::runtime_db::migrations::{apply_migration, MIGRATIONS};
    let dir = legacy_at_v89(true, |tx| {
        raw_legacy_work(tx, &blocked_work(id))?;
        raw_legacy_wait(tx, &matching_wait(wait_id, id)?)?;
        Ok(())
    })?;
    let mut conn = Connection::open(dir.path().join("runtime.sqlite"))?;
    for migration in MIGRATIONS.iter().filter(|m| (90..125).contains(&m.version)) {
        apply_migration(&mut conn, migration)?;
    }
    Ok((dir, conn))
}

fn rewrite_at_v124(
    conn: &Connection,
    id: &str,
    edit: impl FnOnce(&mut WorkItemRecord),
) -> Result<String> {
    let payload: String = conn.query_row(
        "SELECT payload_json FROM work_items WHERE work_item_id=?1",
        [id],
        |row| row.get(0),
    )?;
    let mut record: WorkItemRecord = serde_json::from_str(&payload)?;
    edit(&mut record);
    let changed = serde_json::to_string(&record)?;
    conn.execute(
        "UPDATE work_items SET payload_json=?1 WHERE work_item_id=?2",
        [&changed, id],
    )?;
    Ok(sha256_hex(changed.as_bytes()))
}

#[test]
fn upgrade_accepts_previous_blocker_only_reconciliation() -> Result<()> {
    let (dir, conn) = captured_v124("stuck-work", "stuck-wait")?;
    let digest = rewrite_at_v124(&conn, "stuck-work", |work| {
        work.blocked_by_wait_id = Some("stuck-wait".into());
    })?;
    ensure!(conn.execute(
        "UPDATE work_domain_eligibility SET content_digest=?1 WHERE family='work' AND record_id='stuck-work'",
        [&digest],
    )? > 0);
    drop(conn);
    let db = reopen(dir.path())?;
    ensure!(payload_digest(&db, "stuck-work")? == digest);
    ensure!(eligibility_digests(&db, "stuck-work")?
        .iter()
        .all(|item| item == &digest));
    ensure!(revision(&db, "stuck-work")? == 1);
    db.transaction(|tx| {
        let loaded =
            prepare_work_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        assert!(loaded
            .resident
            .coverage()
            .observations
            .contains_key(&WorkKey::new(WorkFamily::Work, "stuck-work")));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn unproven_blocker_divergence_stays_fail_closed() -> Result<()> {
    let (dir, conn) = captured_v124("closed-work", "closed-wait")?;
    let digest = rewrite_at_v124(&conn, "closed-work", |work| {
        work.blocked_by_wait_id = Some("closed-wait".into());
        work.objective = "diverged outside provenance".into();
    })?;
    drop(conn);
    let db = reopen(dir.path())?;
    assert_eq!(payload_digest(&db, "closed-work")?, digest);
    let key = WorkKey::new(WorkFamily::Work, "closed-work");
    let error = db
        .transaction(|tx| {
            prepare_work_write_tx(tx, &scope(), &BTreeSet::from([key.clone()])).map(|_| ())
        })
        .unwrap_err();
    assert!(
        matches!(error.downcast_ref::<WorkSnapshotError>(),
        Some(WorkSnapshotError::NeedsPreparation(missing)) if missing == &key),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn owned_work_writer_rejects_normalized_projection_divergence() -> Result<()> {
    let (_dir, db) = fresh()?;
    let item = blocked_work("owned-work");
    db.transaction(|tx| insert_qualified_work(tx, &item).map(|_| ()))?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE work_items SET revision=revision+1 WHERE work_item_id=?1",
            [&item.id],
        )?;
        let error = prepare_work_write_tx(
            tx,
            &scope(),
            &BTreeSet::from([WorkKey::new(WorkFamily::Work, &item.id)]),
        )
        .err()
        .expect("diverged work must be rejected");
        assert!(
            error
                .to_string()
                .contains("normalized/payload projection mismatch"),
            "{error:#}"
        );
        tx.execute(
            "UPDATE work_items SET revision=revision-1 WHERE work_item_id=?1",
            [&item.id],
        )?;
        prepare_work_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        Ok(())
    })?;
    ensure!(revision(&db, &item.id)? == 1);
    Ok(())
}
