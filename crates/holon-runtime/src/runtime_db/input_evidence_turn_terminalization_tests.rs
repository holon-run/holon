//! #4675 Part 1 end-to-end: terminalizing a Turn re-freezes the frozen
//! input-evidence proofs in the same settlement transaction, while `#4707`
//! trusts canonical `turn_records` on read without quarantining on shadow drift.
use super::*;
use chrono::Utc;
use holon_domain::{TurnRecord, TurnTerminalKind, TurnTerminalSummary};
use rusqlite::OptionalExtension;

/// Bind `agent-a` to a legacy-adopted seed so Turn qualification runs the
/// fixed-seed admission path terminalization has to keep consistent.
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

/// Start the in-flight turn through the settlement entrypoint under test.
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
                (seed_id,capture_phase,family,record_id,fingerprint_json,mandatory)
             VALUES('seed-a','upgrade','turn',?1,?2,1)",
            params![turn_id, &proof],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_eligibility
                (seed_id,capture_phase,family,record_id,fingerprint_json,mandatory)
             VALUES('seed-a','first_import','turn',?1,?2,1)",
            params![turn_id, &proof],
        )?;
        Ok(digest)
    })
}

/// Snapshot the frozen Turn proofs across all three tables, keyed so drift
/// assertions can pin both row completeness and byte equality.
fn turn_evidence_snapshot(db: &RuntimeDb, turn_id: &str) -> Result<Vec<(String, String)>> {
    db.with_read(|connection| {
        let mut snapshot = Vec::new();
        {
            let mut statement = connection.prepare(
                "SELECT capture_phase, fingerprint_json FROM input_evidence_eligibility
                 WHERE seed_id='seed-a' AND family='turn' AND record_id=?1
                 ORDER BY capture_phase",
            )?;
            let rows = statement.query_map(params![turn_id], |row| {
                Ok((
                    format!("eligibility|{}", row.get::<_, String>(0)?),
                    row.get::<_, String>(1)?,
                ))
            })?;
            for row in rows {
                snapshot.push(row?);
            }
        }
        {
            let (digest, fingerprint_json): (Option<String>, String) = connection.query_row(
                "SELECT content_digest, fingerprint_json FROM input_evidence_current
                 WHERE agent_id='agent-a' AND family='turn' AND record_id=?1",
                params![turn_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            snapshot.push((
                "current".to_owned(),
                format!("{:?}", (digest, fingerprint_json)),
            ));
        }
        {
            let fingerprint_json = connection
                .query_row(
                    "SELECT fingerprint_json FROM input_evidence_seed_recovery_current
                 WHERE seed_id='seed-a' AND family='turn' AND record_id=?1",
                    params![turn_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(fingerprint_json) = fingerprint_json {
                snapshot.push(("seed_recovery".to_owned(), fingerprint_json));
            }
        }
        Ok(snapshot)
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

/// Assert every frozen proof for the turn advanced to the finished body:
/// row set stays complete (no phase dropped) and every digest matches.
fn assert_refrozen_to_current_body(db: &RuntimeDb, turn_id: &str) -> Result<String> {
    let finished_digest = current_payload_digest(db, turn_id)?;
    let payload_len: usize = db.with_read(|connection| {
        let len = connection.query_row(
            "SELECT length(CAST(payload_json AS BLOB)) FROM turn_records WHERE turn_id=?1",
            params![turn_id],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(usize::try_from(len).unwrap())
    })?;
    db.with_read(|connection| {
        let phases: Vec<(String, String)> = {
            let mut statement = connection.prepare(
                "SELECT capture_phase, fingerprint_json FROM input_evidence_eligibility
                 WHERE seed_id='seed-a' AND family='turn' AND record_id=?1
                 ORDER BY capture_phase",
            )?;
            let rows = statement
                .query_map(params![turn_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        // Row completeness: both capture phases stayed frozen and advanced.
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
                Some(payload_len as u64),
                "eligibility phase {phase} payload_bytes did not advance"
            );
        }
        let (content_digest, fingerprint_json): (Option<String>, String) = connection.query_row(
            "SELECT content_digest, fingerprint_json FROM input_evidence_current
             WHERE agent_id='agent-a' AND family='turn' AND record_id=?1",
            params![turn_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(content_digest.as_deref(), Some(finished_digest.as_str()));
        let parsed: serde_json::Value = serde_json::from_str(&fingerprint_json)?;
        assert_eq!(parsed["payload_bytes"].as_u64(), Some(payload_len as u64));
        assert!(parsed
            .get("frozen_payload_digest")
            .map_or(true, |v| v.is_null()));
        Ok(())
    })?;
    Ok(finished_digest)
}

#[test]
fn terminalize_refreezes_membership_evidence_and_qualifies_after_restart() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state/runtime.sqlite");
    let lock = directory.path().join("state/runtime.lock");
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    let scope = scope();
    bind_agent_a(&db)?;
    let turn_id = "turn-terminalize";
    let key = Key::new(Family::Turn, turn_id);

    // Turn start → capture freezes the in-flight body.
    let mut record = start_turn(&db, turn_id, 1)?;
    let in_flight_digest = freeze_turn_evidence(&db, turn_id)?;
    assert_eq!(current_payload_digest(&db, turn_id)?, in_flight_digest);

    // Delivery-side qualification passes on the in-flight body.
    db.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        let observed =
            observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
        assert_eq!(observed.digest, in_flight_digest);
        Ok(())
    })?;
    let before = turn_evidence_snapshot(&db, turn_id)?;

    // Terminalize through the settlement entrypoint.
    record.terminal = Some(terminal(TurnTerminalKind::Completed));
    db.transaction(|tx| upsert_turn_record_tx(tx, &record))?;

    let finished_digest = assert_refrozen_to_current_body(&db, turn_id)?;
    assert_ne!(in_flight_digest, finished_digest);
    // Row completeness across the whole membership: no row was dropped.
    assert_eq!(turn_evidence_snapshot(&db, turn_id)?.len(), before.len());

    // Re-delivery qualification no longer reports `ProjectionChanged`.
    db.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        let observed =
            observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
        assert_eq!(observed.digest, finished_digest);
        let CanonicalInputEvidence::Turn(canonical) = observed.canonical.unwrap() else {
            panic!("expected Turn canonical evidence");
        };
        assert_eq!(canonical.turn_id, turn_id);
        assert_eq!(
            canonical.terminal.as_ref().map(|terminal| terminal.kind),
            Some(TurnTerminalKind::Completed)
        );
        Ok(())
    })?;

    // Idempotent replay of the same terminal record changes nothing.
    db.transaction(|tx| upsert_turn_record_tx(tx, &record))?;
    assert_eq!(current_payload_digest(&db, turn_id)?, finished_digest);

    // Restart keeps the finished turn qualified.
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(&path, &lock)?;
    reopened.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        let observed =
            observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
        assert_eq!(observed.digest, finished_digest);
        Ok(())
    })?;
    Ok(())
}

/// The startup-recovery interrupt shape terminalizes the same in-flight
/// record through the same transaction entrypoint; the fixture pins the
/// second terminalization path (interrupt → `$.terminal` write) with the
/// interrupt kind production evidence showed.
#[test]
fn startup_recovery_interrupt_terminalize_refreezes_the_same_way() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state/runtime.sqlite");
    let lock = directory.path().join("state/runtime.lock");
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    let scope = scope();
    bind_agent_a(&db)?;
    let turn_id = "turn-startup-interrupt";
    let key = Key::new(Family::Turn, turn_id);

    let mut record = start_turn(&db, turn_id, 2)?;
    let in_flight_digest = freeze_turn_evidence(&db, turn_id)?;

    // startup_recovery interrupt: the in-flight turn is terminalized as
    // Interrupted inside one recovery transaction.
    record.terminal = Some(terminal(TurnTerminalKind::Interrupted));
    db.transaction(|tx| upsert_turn_record_tx(tx, &record))?;

    let finished_digest = assert_refrozen_to_current_body(&db, turn_id)?;
    assert_ne!(in_flight_digest, finished_digest);
    db.transaction(|tx| {
        let binding = binding_on(tx, &scope)?;
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
        let observed =
            observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
        assert_eq!(observed.digest, finished_digest);
        Ok(())
    })?;
    Ok(())
}

/// Negative posture for the refreeze hook: a terminalization that also rewrites
/// other payload fields, a drifted fingerprint metadata block, and a direct
/// terminal removal leave frozen proofs untouched, while `#4707` read-side
/// qualification trusts canonical `turn_records` without quarantining.
#[test]
fn terminalize_leaves_unverifiable_drift_untouched_while_reads_trust_canonical() -> Result<()> {
    // (a) The terminal write smuggles an unrelated payload change, so
    // stripping `$.terminal` no longer reproduces the frozen bytes.
    {
        let directory = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            directory.path().join("state/runtime.sqlite"),
            directory.path().join("state/runtime.lock"),
        )?;
        let scope = scope();
        bind_agent_a(&db)?;
        let turn_id = "turn-smuggled-rewrite";
        let key = Key::new(Family::Turn, turn_id);
        let mut record = start_turn(&db, turn_id, 3)?;
        freeze_turn_evidence(&db, turn_id)?;
        record.terminal = Some(terminal(TurnTerminalKind::Completed));
        record.input_message_ids = vec!["smuggled-input".into()];
        let before = turn_evidence_snapshot(&db, turn_id)?;
        db.transaction(|tx| upsert_turn_record_tx(tx, &record))?;
        // Nothing advanced: the proofs still describe the frozen body.
        assert_eq!(turn_evidence_snapshot(&db, turn_id)?, before);
        let canonical_digest = current_payload_digest(&db, turn_id)?;
        db.transaction(|tx| {
            let binding = binding_on(tx, &scope)?;
            let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
            let observed =
                observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
            assert_eq!(observed.digest, canonical_digest);
            Ok(())
        })?;
    }
    // (b) The frozen fingerprint metadata itself drifted (turn_index
    // tampered), so the byte-verified predicate cannot match.
    {
        let directory = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            directory.path().join("state/runtime.sqlite"),
            directory.path().join("state/runtime.lock"),
        )?;
        let scope = scope();
        bind_agent_a(&db)?;
        let turn_id = "turn-metadata-drift";
        let key = Key::new(Family::Turn, turn_id);
        let mut record = start_turn(&db, turn_id, 4)?;
        freeze_turn_evidence(&db, turn_id)?;
        db.transaction(|tx| {
            let updated = tx.execute(
                "UPDATE input_evidence_eligibility
                 SET fingerprint_json = json_set(fingerprint_json, '$.turn_index', 99)
                 WHERE seed_id='seed-a' AND family='turn' AND record_id=?1",
                params![turn_id],
            )?;
            assert_eq!(updated, 2);
            Ok(())
        })?;
        let before = turn_evidence_snapshot(&db, turn_id)?;
        record.terminal = Some(terminal(TurnTerminalKind::Completed));
        db.transaction(|tx| upsert_turn_record_tx(tx, &record))?;
        assert_eq!(turn_evidence_snapshot(&db, turn_id)?, before);
        let canonical_digest = current_payload_digest(&db, turn_id)?;
        db.transaction(|tx| {
            let binding = binding_on(tx, &scope)?;
            let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
            let observed =
                observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
            assert_eq!(observed.digest, canonical_digest);
            Ok(())
        })?;
    }
    // (c) Removing the terminal key from the stored body leaves drift the
    // terminalization hook never repairs, while read qualification follows canonical bytes.
    {
        let directory = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            directory.path().join("state/runtime.sqlite"),
            directory.path().join("state/runtime.lock"),
        )?;
        let scope = scope();
        bind_agent_a(&db)?;
        let turn_id = "turn-terminal-removed";
        let key = Key::new(Family::Turn, turn_id);
        let mut record = start_turn(&db, turn_id, 5)?;
        freeze_turn_evidence(&db, turn_id)?;
        record.terminal = Some(terminal(TurnTerminalKind::Completed));
        db.transaction(|tx| upsert_turn_record_tx(tx, &record))?;
        assert_refrozen_to_current_body(&db, turn_id)?;
        let before = turn_evidence_snapshot(&db, turn_id)?;
        db.transaction(|tx| {
            tx.execute(
                "UPDATE turn_records
                 SET terminal_kind=NULL, completed_at=NULL,
                     payload_json=json_remove(payload_json, '$.terminal')
                 WHERE turn_id=?1",
                params![turn_id],
            )?;
            Ok(())
        })?;
        assert_eq!(turn_evidence_snapshot(&db, turn_id)?, before);
        let canonical_digest = current_payload_digest(&db, turn_id)?;
        db.transaction(|tx| {
            let binding = binding_on(tx, &scope)?;
            let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
            let observed =
                observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint, true)?;
            assert_eq!(observed.digest, canonical_digest);
            Ok(())
        })?;
    }
    Ok(())
}
