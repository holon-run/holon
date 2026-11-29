//! #4675 Part 2 end-to-end: the v124 migration re-freezes input-evidence
//! fingerprints drifted by (a) Turn terminalization writes and (b) the
//! historical work-item source-revision repair tool, with family-separated
//! byte-verified predicates, a closed-set candidate scan, and per-family
//! `runtime_metadata` counters. Drift matching neither predicate stays
//! untouched and fail-closed.
use super::*;
use crate::domain::execution_protocol::{
    self, ExecutionProtocolState, WorkItemExecutionRecord, WorkItemExecutionState,
};
use crate::runtime_db::evidence::append_audit_event_tx;
use crate::runtime_db::transitions::execution_protocol_repository::persist_state_tx;
use crate::types::AuditEvent;
use chrono::Utc;
use holon_domain::{TurnRecord, TurnTerminalKind, TurnTerminalSummary};

fn quarantine_error(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<InputEvidenceSnapshotError>(),
        Some(InputEvidenceSnapshotError::ProjectionChanged(_))
    )
}

/// Bind `agent-a` to a legacy-adopted seed so qualification runs the
/// fixed-seed admission path the migration has to keep consistent.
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

fn terminal(kind: TurnTerminalKind) -> TurnTerminalSummary {
    TurnTerminalSummary {
        kind,
        reason: None,
        no_brief_reason: None,
        completed_at: Utc::now(),
        duration_ms: 42,
    }
}

fn start_turn(db: &RuntimeDb, turn_id: &str, turn_index: u64) -> Result<TurnRecord> {
    let record = TurnRecord::new("agent-a", turn_id, turn_index);
    db.transaction(|tx| upsert_turn_record_tx(tx, &record))?;
    Ok(record)
}

/// Freeze the in-flight turn body across the fixed seed (both capture
/// phases) and the Current alias, exactly like a capture would.
fn freeze_turn_evidence(db: &RuntimeDb, turn_id: &str) -> Result<String> {
    let key = Key::new(Family::Turn, turn_id);
    let scope = scope();
    db.transaction(|tx| {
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
        let proof = serde_json::to_string(&fingerprint)?;
        tx.execute(
            "INSERT INTO input_evidence_eligibility
             VALUES('seed-a','upgrade','turn',?1,?2,1)",
            params![turn_id, &proof],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_eligibility
             VALUES('seed-a','first_import','turn',?1,?2,1)",
            params![turn_id, &proof],
        )?;
        Ok(digest)
    })
}

/// The pre-#4675 terminalization write: the storage-layer upsert advances
/// the turn body without the runtime settlement re-freeze hook.
fn legacy_terminalize(db: &RuntimeDb, record: &TurnRecord) -> Result<()> {
    db.transaction(|tx| {
        holon_storage::turn::upsert_turn_record_tx(
            tx,
            record,
            &crate::runtime_db::conversation::REVISION_WRITES,
        )?;
        Ok(())
    })
}

/// Every stored turn proof for the turn, keyed for drift-equality checks.
fn turn_proofs_snapshot(db: &RuntimeDb, turn_id: &str) -> Result<Vec<String>> {
    db.with_read(|connection| {
        let mut proofs = Vec::new();
        {
            let mut statement = connection.prepare(
                "SELECT capture_phase, fingerprint_json FROM input_evidence_eligibility
                 WHERE seed_id='seed-a' AND family='turn' AND record_id=?1
                 ORDER BY capture_phase",
            )?;
            let rows = statement.query_map(params![turn_id], |row| {
                Ok(format!(
                    "eligibility|{}|{}",
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?
                ))
            })?;
            for row in rows {
                proofs.push(row?);
            }
        }
        let (digest, fingerprint_json): (Option<String>, String) = connection.query_row(
            "SELECT content_digest, fingerprint_json FROM input_evidence_current
             WHERE agent_id='agent-a' AND family='turn' AND record_id=?1",
            params![turn_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        proofs.push(format!("current|{digest:?}|{fingerprint_json}"));
        Ok(proofs)
    })
}

fn current_payload_digest(db: &RuntimeDb, turn_id: &str) -> Result<String> {
    db.with_read(|connection| {
        let payload: String = connection.query_row(
            "SELECT payload_json FROM turn_records WHERE turn_id=?1",
            params![turn_id],
            |row| row.get(0),
        )?;
        Ok(bytes_digest(payload.as_bytes()))
    })
}

fn observe_turn_digest(db: &RuntimeDb, turn_id: &str) -> Result<String> {
    let scope = scope();
    let key = Key::new(Family::Turn, turn_id);
    db.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        let observed =
            observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
        Ok(observed.digest)
    })
}

fn observe_turn_error(db: &RuntimeDb, turn_id: &str) -> anyhow::Error {
    let scope = scope();
    let key = Key::new(Family::Turn, turn_id);
    db.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true).map(|_| ())
    })
    .unwrap_err()
}

/// Register a waiting work execution record (source_revision 1, generation
/// 1) for the repair-tool drift fixtures.
fn waiting_work_item(db: &RuntimeDb, work_item_id: &str) -> Result<()> {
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
    Ok(())
}

/// Freeze `work_execution` proofs (Current alias plus fixed-seed proof) over
/// the registration row's current payload.
fn freeze_work_execution_evidence(db: &RuntimeDb, work_item_id: &str) -> Result<String> {
    let key = Key::new(Family::WorkExecution, work_item_id);
    let scope = scope();
    db.transaction(|tx| {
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
        Ok(digest)
    })
}

/// Every stored work_execution proof for the record, for drift-equality
/// checks.
fn work_proofs_snapshot(db: &RuntimeDb, work_item_id: &str) -> Result<Vec<String>> {
    db.with_read(|connection| {
        let mut proofs = Vec::new();
        let proof: String = connection.query_row(
            "SELECT fingerprint_json FROM input_evidence_eligibility
             WHERE seed_id='seed-a' AND family='work_execution' AND record_id=?1",
            params![work_item_id],
            |row| row.get(0),
        )?;
        proofs.push(format!("eligibility|{proof}"));
        let (digest, fingerprint): (Option<String>, String) = connection.query_row(
            "SELECT content_digest, fingerprint_json FROM input_evidence_current
             WHERE agent_id='agent-a' AND family='work_execution' AND record_id=?1",
            params![work_item_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        proofs.push(format!("current|{digest:?}|{fingerprint}"));
        Ok(proofs)
    })
}

/// The pre-#4699 repair-tool rewrite: substitute `$.source_revision` for the
/// durable revision and (optionally) record the reconciliation audit event,
/// without touching the frozen evidence.
fn legacy_repair_tool_rewrite(
    db: &RuntimeDb,
    work_item_id: &str,
    durable_revision: i64,
    record_audit: bool,
) -> Result<()> {
    db.transaction(|tx| {
        let payload: String = tx.query_row(
            "SELECT payload_json FROM execution_protocol_work_items
             WHERE agent_id='agent-a' AND work_item_id=?1",
            params![work_item_id],
            |row| row.get(0),
        )?;
        let mut record = serde_json::from_str::<WorkItemExecutionRecord>(&payload)?;
        record.source_revision = u64::try_from(durable_revision)?;
        let updated = tx.execute(
            "UPDATE execution_protocol_work_items
             SET source_revision = ?2, payload_json = ?3
             WHERE agent_id='agent-a' AND work_item_id=?1",
            params![
                work_item_id,
                durable_revision,
                serde_json::to_string(&record)?
            ],
        )?;
        assert_eq!(updated, 1);
        if record_audit {
            append_audit_event_tx(
                tx,
                Some("agent-a"),
                &AuditEvent::legacy(
                    "work_item_source_revision_reconciled",
                    serde_json::json!({
                        "work_item_id": work_item_id,
                        "source_revision": 1,
                        "durable_revision": durable_revision,
                    }),
                ),
            )?;
        }
        Ok(())
    })
}

/// Re-run one real migration against the current database state, the same
/// replay the v123 contract test uses.
fn rerun_migration(db: &RuntimeDb, name: &str, version: i64) -> Result<()> {
    let migration = MIGRATIONS
        .iter()
        .find(|migration| migration.name == name)
        .unwrap_or_else(|| panic!("missing migration {name}"));
    let mut connection = db.connection()?;
    connection.execute(
        "DELETE FROM schema_migrations WHERE version = ?1",
        [version],
    )?;
    apply_migration(&mut connection, migration)?;
    Ok(())
}

fn v124_report(db: &RuntimeDb) -> Result<serde_json::Value> {
    db.with_read(|connection| {
        let report: String = connection.query_row(
            "SELECT value FROM runtime_metadata
             WHERE key = 'repair_turn_terminal_and_work_execution_input_evidence'",
            [],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&report)?)
    })
}

/// Both families repair: the terminalization drift re-freezes across the
/// turn membership, the repair-tool drift re-freezes through the audit
/// record's byte-verified reconstruction, and the counters stay
/// family-separated per table.
#[test]
fn v124_repairs_terminal_turn_and_repair_tool_work_execution_drift() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state/runtime.sqlite");
    let lock = directory.path().join("state/runtime.lock");
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    let scope = scope();
    bind_agent_a(&db)?;

    // Terminalization drift: the pre-#4675 write advanced the turn body
    // without re-freezing the membership proofs.
    let turn_id = "turn-v124-terminal";
    let mut record = start_turn(&db, turn_id, 7)?;
    let in_flight_digest = freeze_turn_evidence(&db, turn_id)?;
    record.terminal = Some(terminal(TurnTerminalKind::Completed));
    legacy_terminalize(&db, &record)?;
    let finished_digest = current_payload_digest(&db, turn_id)?;
    assert_ne!(in_flight_digest, finished_digest);
    assert!(
        quarantine_error(&observe_turn_error(&db, turn_id)),
        "terminalization drift must fail closed pre-migration"
    );

    // Repair-tool drift: the pre-#4699 rewrite substituted
    // `$.source_revision` 1->2 without re-freezing. The byte length is
    // unchanged; only the frozen revision_marker exposes the drift.
    let work_item_id = "work-v124-tool-rewrite";
    let work_key = Key::new(Family::WorkExecution, work_item_id);
    waiting_work_item(&db, work_item_id)?;
    let pre_repair_digest = freeze_work_execution_evidence(&db, work_item_id)?;
    legacy_repair_tool_rewrite(&db, work_item_id, 2, true)?;
    let post_repair_digest = db.with_read(|connection| {
        let payload: String = connection.query_row(
            "SELECT payload_json FROM execution_protocol_work_items
             WHERE agent_id='agent-a' AND work_item_id=?1",
            params![work_item_id],
            |row| row.get(0),
        )?;
        Ok(bytes_digest(payload.as_bytes()))
    })?;
    assert_ne!(pre_repair_digest, post_repair_digest);
    {
        let error = db
            .transaction(|tx| {
                let binding = binding_on(tx, &scope)?;
                let fingerprint = fingerprint_on(tx, "agent-a", &work_key)?.unwrap();
                observe_input_qualification_tx(tx, &scope, &binding, &work_key, fingerprint, true)
                    .map(|_| ())
            })
            .unwrap_err();
        assert!(
            quarantine_error(&error),
            "repair-tool drift must fail closed pre-migration, got {error:?}"
        );
    }

    // Re-run the real v124 repair migration against the drifted rows.
    rerun_migration(
        &db,
        "repair_turn_terminal_and_work_execution_input_evidence",
        124,
    )?;

    // The finished turn qualifies again and every membership proof advanced:
    // row completeness across both capture phases, byte-identical digests.
    assert_eq!(observe_turn_digest(&db, turn_id)?, finished_digest);
    let finished_bytes: usize = db.with_read(|connection| {
        let len = connection.query_row(
            "SELECT length(CAST(payload_json AS BLOB)) FROM turn_records WHERE turn_id=?1",
            params![turn_id],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(usize::try_from(len).unwrap())
    })?;
    db.with_read(|connection| {
        let mut statement = connection.prepare(
            "SELECT capture_phase, fingerprint_json FROM input_evidence_eligibility
             WHERE seed_id='seed-a' AND family='turn' AND record_id=?1
             ORDER BY capture_phase",
        )?;
        let phases = statement
            .query_map(params![turn_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            phases
                .iter()
                .map(|(phase, _)| phase.as_str())
                .collect::<Vec<_>>(),
            ["first_import", "upgrade"]
        );
        for (phase, proof) in &phases {
            let parsed: serde_json::Value = serde_json::from_str(proof)?;
            assert_eq!(
                parsed["frozen_payload_digest"].as_str(),
                Some(finished_digest.as_str()),
                "eligibility phase {phase} digest did not advance"
            );
            assert_eq!(
                parsed["payload_bytes"].as_u64(),
                Some(finished_bytes as u64),
                "eligibility phase {phase} payload_bytes did not advance"
            );
        }
        Ok(())
    })?;

    // The repaired work item qualifies on the post-rewrite body.
    db.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &work_key)?.unwrap();
        assert_eq!(fingerprint.revision_marker, "2:1:waiting");
        let observed =
            observe_input_qualification_tx(tx, &scope, &binding, &work_key, fingerprint, true)?;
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

    // Counters: family-separated, per-table, closed set with nothing left.
    let report = v124_report(&db)?;
    assert_eq!(
        report["repaired_terminal_turn"],
        serde_json::json!({
            "input_evidence_current": 1,
            "input_evidence_eligibility": 2,
            "input_evidence_seed_recovery_current": 0,
        })
    );
    assert_eq!(
        report["repaired_repair_tool_work_execution"],
        serde_json::json!({
            "input_evidence_current": 1,
            "input_evidence_eligibility": 1,
            "input_evidence_seed_recovery_current": 0,
        })
    );
    assert_eq!(
        report["non_v124"],
        serde_json::json!({
            "input_evidence_current": 0,
            "input_evidence_eligibility": 0,
            "input_evidence_seed_recovery_current": 0,
        })
    );
    Ok(())
}

/// Closed set: drift matching neither family predicate stays untouched and
/// fail-closed, counted per table instead of being silently legalized.
#[test]
fn v124_leaves_non_matching_drift_fail_closed() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state/runtime.sqlite");
    let lock = directory.path().join("state/runtime.lock");
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    let scope = scope();
    bind_agent_a(&db)?;

    // (a) A non-terminal payload rewrite: neither family predicate applies.
    let smuggled_id = "turn-v124-smuggled";
    start_turn(&db, smuggled_id, 3)?;
    freeze_turn_evidence(&db, smuggled_id)?;
    db.transaction(|tx| {
        let updated = tx.execute(
            "UPDATE turn_records
             SET payload_json = json_set(payload_json, '$.smuggled', json('1'))
             WHERE turn_id=?1",
            params![smuggled_id],
        )?;
        assert_eq!(updated, 1);
        Ok(())
    })?;
    let smuggled_before = turn_proofs_snapshot(&db, smuggled_id)?;
    assert!(
        quarantine_error(&observe_turn_error(&db, smuggled_id)),
        "smuggled rewrite must fail closed pre-migration"
    );

    // (b) Terminalization drift with tampered eligibility metadata: the
    // untampered Current alias repairs, the tampered seed proofs stay.
    let tampered_id = "turn-v124-tampered";
    let mut tampered = start_turn(&db, tampered_id, 4)?;
    freeze_turn_evidence(&db, tampered_id)?;
    db.transaction(|tx| {
        let updated = tx.execute(
            "UPDATE input_evidence_eligibility
             SET fingerprint_json = json_set(fingerprint_json, '$.turn_index', 99)
             WHERE seed_id='seed-a' AND family='turn' AND record_id=?1",
            params![tampered_id],
        )?;
        assert_eq!(updated, 2);
        Ok(())
    })?;
    tampered.terminal = Some(terminal(TurnTerminalKind::Completed));
    legacy_terminalize(&db, &tampered)?;
    let tampered_finished = current_payload_digest(&db, tampered_id)?;
    let tampered_before = turn_proofs_snapshot(&db, tampered_id)?;
    assert!(
        quarantine_error(&observe_turn_error(&db, tampered_id)),
        "tampered membership must fail closed pre-migration"
    );

    // (c) Repair-tool drift without the reconciliation audit record: the
    // byte-verified reconstruction has no durable basis.
    let orphan_id = "work-v124-no-audit";
    let orphan_key = Key::new(Family::WorkExecution, orphan_id);
    waiting_work_item(&db, orphan_id)?;
    freeze_work_execution_evidence(&db, orphan_id)?;
    legacy_repair_tool_rewrite(&db, orphan_id, 2, false)?;
    let orphan_before = work_proofs_snapshot(&db, orphan_id)?;
    {
        let error = db
            .transaction(|tx| {
                let binding = binding_on(tx, &scope)?;
                let fingerprint = fingerprint_on(tx, "agent-a", &orphan_key)?.unwrap();
                observe_input_qualification_tx(tx, &scope, &binding, &orphan_key, fingerprint, true)
                    .map(|_| ())
            })
            .unwrap_err();
        assert!(
            quarantine_error(&error),
            "audit-less tool drift must fail closed pre-migration"
        );
    }

    rerun_migration(
        &db,
        "repair_turn_terminal_and_work_execution_input_evidence",
        124,
    )?;

    // (a) Nothing advanced, still fail-closed.
    assert_eq!(turn_proofs_snapshot(&db, smuggled_id)?, smuggled_before);
    assert!(
        quarantine_error(&observe_turn_error(&db, smuggled_id)),
        "smuggled rewrite must stay fail-closed"
    );
    // (b) The Current alias advanced (it byte-verifies); the tampered seed
    // proofs stayed. The migration is per-row by contract (unlike the
    // all-or-nothing settlement re-freeze), so the byte-verified resident
    // alias re-qualifies the finished body on its own, while every path
    // that consults the tampered membership keeps failing closed.
    let tampered_after = turn_proofs_snapshot(&db, tampered_id)?;
    assert_eq!(tampered_after[0], tampered_before[0]);
    assert_eq!(tampered_after[1], tampered_before[1]);
    db.with_read(|connection| {
        let (content_digest, fingerprint_json): (Option<String>, String) = connection.query_row(
            "SELECT content_digest, fingerprint_json FROM input_evidence_current
             WHERE agent_id='agent-a' AND family='turn' AND record_id=?1",
            params![tampered_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(content_digest.as_deref(), Some(tampered_finished.as_str()));
        let parsed: serde_json::Value = serde_json::from_str(&fingerprint_json)?;
        assert!(parsed
            .get("frozen_payload_digest")
            .map_or(true, |v| v.is_null()));
        Ok(())
    })?;
    assert_eq!(observe_turn_digest(&db, tampered_id)?, tampered_finished);
    // Drop the resident alias (the pruned/quarantined-agent shape) so
    // qualification has to replay from the fixed seed's membership proofs,
    // where the tampered fingerprints are actually consulted.
    db.transaction(|tx| {
        let deleted = tx.execute(
            "DELETE FROM input_evidence_current
             WHERE agent_id='agent-a' AND family='turn' AND record_id=?1",
            params![tampered_id],
        )?;
        assert_eq!(deleted, 1);
        Ok(())
    })?;
    assert!(
        quarantine_error(&observe_turn_error(&db, tampered_id)),
        "tampered membership must stay fail-closed on the seed replay path"
    );
    // (c) Nothing advanced, still fail-closed.
    assert_eq!(work_proofs_snapshot(&db, orphan_id)?, orphan_before);
    {
        let error = db
            .transaction(|tx| {
                let binding = binding_on(tx, &scope)?;
                let fingerprint = fingerprint_on(tx, "agent-a", &orphan_key)?.unwrap();
                observe_input_qualification_tx(tx, &scope, &binding, &orphan_key, fingerprint, true)
                    .map(|_| ())
            })
            .unwrap_err();
        assert!(
            quarantine_error(&error),
            "audit-less tool drift must stay fail-closed"
        );
    }

    // Closed-set counters: only what byte-verifies repaired, the rest
    // counted and left for diagnosis.
    let report = v124_report(&db)?;
    assert_eq!(
        report["repaired_terminal_turn"],
        serde_json::json!({
            "input_evidence_current": 1,
            "input_evidence_eligibility": 0,
            "input_evidence_seed_recovery_current": 0,
        })
    );
    assert_eq!(
        report["repaired_repair_tool_work_execution"],
        serde_json::json!({
            "input_evidence_current": 0,
            "input_evidence_eligibility": 0,
            "input_evidence_seed_recovery_current": 0,
        })
    );
    assert_eq!(
        report["non_v124"],
        serde_json::json!({
            "input_evidence_current": 2,
            "input_evidence_eligibility": 5,
            "input_evidence_seed_recovery_current": 0,
        })
    );
    Ok(())
}

/// The v121 fence-retirement shape stays v123 territory: re-running the
/// chain in order heals it, and v124 afterwards reports a clean closed set
/// instead of interfering.
#[test]
fn v121_fence_retirement_still_repairs_through_v123_then_v124() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state/runtime.sqlite");
    let lock = directory.path().join("state/runtime.lock");
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    bind_agent_a(&db)?;
    let turn_id = "turn-v121-shape";

    // v117-era state: the payload carries the retired fence key and the
    // frozen evidence matches it.
    start_turn(&db, turn_id, 9)?;
    db.transaction(|tx| {
        let updated = tx.execute(
            "UPDATE turn_records
             SET payload_json = json_set(
               payload_json, '$.destructive_operation_id', 'legacy-fence')
             WHERE turn_id = ?1",
            params![turn_id],
        )?;
        assert_eq!(updated, 1);
        Ok(())
    })?;
    freeze_turn_evidence(&db, turn_id)?;

    // Replay the v121 fence retirement rewrite.
    db.transaction(|tx| {
        tx.execute_batch(
            "UPDATE turn_records
             SET payload_json = CASE
               WHEN terminal_kind IS NULL THEN json_remove(
                 json_set(payload_json, '$.external_side_effect_possible', json('true')),
                 '$.destructive_operation_id')
               ELSE json_remove(payload_json, '$.destructive_operation_id')
             END
             WHERE json_extract(payload_json, '$.destructive_operation_id') IS NOT NULL;",
        )?;
        Ok(())
    })?;
    assert!(
        quarantine_error(&observe_turn_error(&db, turn_id)),
        "fence-retirement drift must fail closed pre-migration"
    );

    // Re-run the chain in order: v123 repairs the fence-retirement shape,
    // v124 runs after it on healthy rows.
    rerun_migration(
        &db,
        "repair_retired_destructive_operation_turn_fingerprints",
        123,
    )?;
    rerun_migration(
        &db,
        "repair_turn_terminal_and_work_execution_input_evidence",
        124,
    )?;

    // The v121 shape still heals and v124 reports a clean closed set.
    assert_eq!(
        observe_turn_digest(&db, turn_id)?,
        current_payload_digest(&db, turn_id)?
    );
    let report = v124_report(&db)?;
    assert_eq!(
        report["repaired_terminal_turn"],
        serde_json::json!({
            "input_evidence_current": 0,
            "input_evidence_eligibility": 0,
            "input_evidence_seed_recovery_current": 0,
        })
    );
    assert_eq!(
        report["non_v124"],
        serde_json::json!({
            "input_evidence_current": 0,
            "input_evidence_eligibility": 0,
            "input_evidence_seed_recovery_current": 0,
        })
    );
    Ok(())
}
