//! #4699 end-to-end: the work-item source-revision repair re-freezes the
//! frozen input-evidence proofs in the same transaction, so a repaired
//! agent re-qualifies after restart instead of failing closed with
//! `ProjectionChanged` (the post-repair quarantine).
use super::*;
use crate::domain::execution_protocol::{
    self, ExecutionProtocolState, WorkItemExecutionRecord, WorkItemExecutionState,
};
use crate::runtime_db::evidence::append_audit_event_tx;
use crate::runtime_db::input_evidence_snapshot::refreeze::{
    InputEvidenceRefreezeCounts, InputEvidenceRefreezeTable,
};
use crate::runtime_db::transitions::execution_protocol_repository::persist_state_tx;
use crate::types::AuditEvent;
use chrono::Utc;

fn quarantine_error(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<InputEvidenceSnapshotError>(),
        Some(InputEvidenceSnapshotError::ProjectionChanged(_))
    )
}

/// Bind `agent-a` to a legacy-adopted seed so work_execution qualification
/// runs the fixed-seed admission path the repair has to keep consistent.
fn bind_agent_a(db: &RuntimeDb) -> Result<()> {
    db.transaction(|tx| {
        upsert_agent_identity_tx(tx, &identity())?;
        upsert_agent_state_tx(tx, &AgentState::new("agent-a"))?;
        tx.execute_batch(
            "INSERT INTO execution_protocol_partitions VALUES('agent-a','2026-11-29');
             INSERT INTO episode_continuity_seeds(
               seed_id,agent_id,policy_version,boundary_id,identity_incarnation,
               source_kind,roots_json,candidate_payloads_json,import_required,captured_at
             ) VALUES ('seed-a','agent-a',1,'fixture',1,'upgrade_identity','{}','[]',0,'2026-11-29');",
        )?;
        assert_eq!(
            tx.execute(
                "UPDATE agent_episode_continuity
                 SET mode='legacy_adopted',seed_id='seed-a',bound_at='2026-11-29'
                 WHERE agent_id='agent-a' AND identity_incarnation=1 AND policy_version=1
                   AND mode='fresh_empty'",
                [],
            )?,
            1
        );
        Ok(())
    })
}

fn stranded_work_item(db: &RuntimeDb, work_item_id: &str) -> Result<WorkItemRecord> {
    let mut work = WorkItemRecord::new("agent-a", "drifted", WorkItemState::Open);
    work.id = work_item_id.to_string();
    db.work_items().insert_new(&work)?;
    let mut protocol = ExecutionProtocolState::empty("agent-a");
    protocol.work_items.insert(
        work_item_id.to_string(),
        WorkItemExecutionRecord {
            source_revision: 1,
            state: WorkItemExecutionState::Waiting {
                generation: 1,
                wait: execution_protocol::WaitReference {
                    wait_id: format!("wait-{work_item_id}"),
                },
            },
        },
    );
    db.transaction(|tx| persist_state_tx(tx, &protocol))?;
    // Strand the durable revision ahead of the registration.
    let mut drifted = work.clone();
    drifted.revision = 2;
    drifted.updated_at = Utc::now();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE work_items SET revision = ?1, payload_json = ?2 WHERE work_item_id = ?3",
            params![2, serde_json::to_string(&drifted)?, work_item_id],
        )?;
        append_audit_event_tx(
            tx,
            Some("agent-a"),
            &AuditEvent::legacy(
                "work_item_written",
                serde_json::json!({ "work_item_id": work_item_id, "revision": 2 }),
            ),
        )?;
        Ok(())
    })?;
    Ok(work)
}

#[test]
fn repair_refreezes_evidence_and_lifts_quarantine_after_restart() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state/runtime.sqlite");
    let lock = directory.path().join("state/runtime.lock");
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    let scope = scope();
    let work_item_id = "work-repair-refreeze";
    bind_agent_a(&db)?;
    stranded_work_item(&db, work_item_id)?;
    let key = Key::new(Family::WorkExecution, work_item_id);

    // Freeze the healthy registration row: a fixed seed proof plus a
    // Current alias row, both over the pre-repair payload digest.
    let (payload, pre_repair_digest) = db.transaction(|tx| {
        let mut fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        let payload = payload_on(tx, "agent-a", &key)?.unwrap();
        let digest = bytes_digest(payload.as_bytes());
        upsert_alias_tx(
            tx,
            &scope,
            &key,
            &fingerprint,
            Some(&digest),
            true,
            None,
            "committed_writer",
            None,
        )?;
        fingerprint.frozen_payload_digest = Some(digest.clone());
        tx.execute(
            "INSERT INTO input_evidence_eligibility
             VALUES('seed-a','upgrade','work_execution',?1,?2,1)",
            params![work_item_id, serde_json::to_string(&fingerprint)?],
        )?;
        Ok((payload, digest))
    })?;
    let mut rewritten = serde_json::from_str::<WorkItemExecutionRecord>(&payload)?;
    rewritten.source_revision = 2;
    let post_repair_digest = bytes_digest(serde_json::to_string(&rewritten)?.as_bytes());

    // Pre-repair, the registration row is healthy: qualification passes.
    db.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        let observed =
            observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
        assert_eq!(observed.digest, pre_repair_digest);
        Ok(())
    })?;

    // Apply the repair: the report carries the drift digests and the
    // byte-verified re-freeze counts.
    let applied = db.apply_work_item_source_revision_repair("agent-a", work_item_id, None)?;
    assert_eq!(applied.repaired, 1);
    let entry = &applied.entries[0];
    assert_eq!(
        entry.input_evidence_pre_repair_digest.as_deref(),
        Some(pre_repair_digest.as_str())
    );
    assert_eq!(
        entry.input_evidence_post_repair_digest.as_deref(),
        Some(post_repair_digest.as_str())
    );
    assert_eq!(
        entry.input_evidence_refreeze,
        Some(InputEvidenceRefreezeCounts {
            current: InputEvidenceRefreezeTable {
                candidates: 1,
                refreshed: 1,
            },
            eligibility: InputEvidenceRefreezeTable {
                candidates: 1,
                refreshed: 1,
            },
            seed_recovery: InputEvidenceRefreezeTable {
                candidates: 0,
                refreshed: 0,
            },
        })
    );

    // Restart: reopen, re-audit offline, and re-qualify the record.
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(&path, &lock)?;
    reopened.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        assert_eq!(fingerprint.revision_marker, "2:1:waiting");
        let observed =
            observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
        assert_eq!(observed.digest, post_repair_digest);
        let CanonicalInputEvidence::WorkExecution {
            work_item_id: observed_id,
            record,
        } = observed.canonical.unwrap()
        else {
            panic!("expected WorkExecution canonical evidence");
        };
        assert_eq!(observed_id, work_item_id);
        assert_eq!(record.source_revision, 2);
        assert!(matches!(
            record.state,
            WorkItemExecutionState::Waiting { generation: 1, .. }
        ));
        Ok(())
    })?;
    drop(reopened);
    let audit = RuntimeDb::audit_work_item_source_revision_repair_read_only(
        &path,
        Some("agent-a"),
        Some(work_item_id),
    )?;
    assert_eq!(audit.entries[0].verdict, "consistent");
    assert!(audit.entries[0].already_consistent);
    Ok(())
}

#[test]
fn repair_leaves_mismatched_frozen_proofs_fail_closed_after_restart() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state/runtime.sqlite");
    let lock = directory.path().join("state/runtime.lock");
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    let scope = scope();
    let work_item_id = "work-repair-stale-proof";
    bind_agent_a(&db)?;
    stranded_work_item(&db, work_item_id)?;
    let key = Key::new(Family::WorkExecution, work_item_id);

    // Freeze a stale proof: the metadata describes the live registration
    // row, but the frozen body digest belongs to different bytes.
    let stale_digest = bytes_digest(b"stale-frozen-payload");
    let stale_proof = db.transaction(|tx| {
        let mut fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        fingerprint.frozen_payload_digest = Some(stale_digest.clone());
        let proof = serde_json::to_string(&fingerprint)?;
        tx.execute(
            "INSERT INTO input_evidence_eligibility
             VALUES('seed-a','upgrade','work_execution',?1,?2,1)",
            params![work_item_id, proof],
        )?;
        Ok(proof)
    })?;

    // Pre-repair the record already fails closed: the frozen digest never
    // matched the stored payload.
    db.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        let error = observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)
            .expect_err("stale frozen proof must fail closed");
        assert!(quarantine_error(&error), "unexpected error: {error:#}");
        Ok(())
    })?;

    let applied = db.apply_work_item_source_revision_repair("agent-a", work_item_id, None)?;
    assert_eq!(applied.repaired, 1);
    let counts = applied.entries[0]
        .input_evidence_refreeze
        .expect("refreeze counts reported");
    assert_eq!(counts.eligibility.candidates, 1);
    assert_eq!(counts.eligibility.refreshed, 0);

    // After restart the mismatched proof is untouched and the record still
    // fails closed: no blind refresh, the operator keeps the evidence.
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(&path, &lock)?;
    reopened.transaction(|tx| {
        let stored: String = tx.query_row(
            "SELECT fingerprint_json FROM input_evidence_eligibility
             WHERE seed_id='seed-a' AND family='work_execution' AND record_id=?1",
            params![work_item_id],
            |row| row.get(0),
        )?;
        assert_eq!(stored, stale_proof);
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        let error = observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)
            .expect_err("mismatched frozen proof must stay fail-closed");
        assert!(quarantine_error(&error), "unexpected error: {error:#}");
        Ok(())
    })?;
    Ok(())
}
