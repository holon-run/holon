//! Regression and acceptance tests for preserving `events.projection-effect.v1`
//! proof integrity across turn-content deletion and verifying Option A reopen
//! recovery against real migrated runtime databases.

use anyhow::Result;
use chrono::{DateTime, Utc};
use holon_domain::AuditEvent;
use holon_storage::observer_sync::{
    EVENT_PROJECTION_EFFECT_COMPLETE, EVENT_PROJECTION_EFFECT_VERIFIER_VERSION,
};
use rusqlite::params;
use serde_json::{json, Value};

use super::turn_content_deletion::delete_turn_content;
use super::RuntimeDb;

const TIME: &str = "2026-12-18T16:00:00.000Z";

fn fixture_time() -> DateTime<Utc> {
    TIME.parse().expect("fixture timestamp parses")
}

fn open_temp_db() -> Result<(
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    RuntimeDb,
)> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("runtime.sqlite");
    let lock_path = dir.path().join("runtime.lock");
    let db = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    Ok((dir, db_path, lock_path, db))
}

fn seed_settled_turn(db: &RuntimeDb, agent_id: &str, turn_id: &str, turn_index: i64) -> Result<()> {
    let record = holon_domain::TurnRecord {
        terminal: Some(holon_domain::TurnTerminalSummary {
            kind: holon_domain::TurnTerminalKind::Completed,
            reason: Some("completed".to_owned()),
            no_brief_reason: None,
            completed_at: fixture_time(),
            duration_ms: 15,
        }),
        ..holon_domain::TurnRecord::new(agent_id, turn_id, u64::try_from(turn_index)?)
    };
    let payload_json = serde_json::to_string(&record)?;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records
               (turn_id, turn_index, agent_id, terminal_kind, created_at, completed_at, payload_json)
             VALUES (?1, ?2, ?3, 'completed', ?4, ?4, ?5)",
            params![turn_id, turn_index, agent_id, TIME, payload_json],
        )?;
        tx.execute(
            "INSERT INTO conversation_turn_revisions
               (agent_id, turn_id, summary_revision, detail_revision, result_settled, updated_at)
             VALUES (?1, ?2, 1, 1, 1, ?3)",
            params![agent_id, turn_id, TIME],
        )?;
        Ok(())
    })
}

fn proof_row(db: &RuntimeDb) -> Result<(bool, i64, String, i64, i64, String)> {
    db.with_read(|connection| {
        Ok(connection.query_row(
            "SELECT verified, verification_version, COALESCE(event_log_epoch, ''),
                    event_generation, verified_event_generation, verified_at
             FROM observer_sync_capability_verifications
             WHERE capability = ?1",
            [EVENT_PROJECTION_EFFECT_COMPLETE],
            |row| {
                Ok((
                    row.get::<_, i64>(0)? != 0,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )?)
    })
}

fn audit_event_row(db: &RuntimeDb, id: &str) -> Result<(String, Value)> {
    db.with_read(|connection| {
        let (kind, raw): (String, String) = connection.query_row(
            "SELECT kind, data_json FROM audit_events WHERE audit_event_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((kind, serde_json::from_str(&raw)?))
    })
}

fn classification_tuple(kind: &str, data_json: &Value) -> (String, Value, Value, Value) {
    (
        kind.to_owned(),
        data_json
            .get("contract_version")
            .cloned()
            .unwrap_or(Value::Null),
        data_json
            .get("payload_schema")
            .cloned()
            .unwrap_or(Value::Null),
        data_json
            .get("payload_schema_version")
            .cloned()
            .unwrap_or(Value::Null),
    )
}

fn append_scrubbable_turn_events(
    db: &RuntimeDb,
    agent_id: &str,
    turn_id: &str,
) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    let events = vec![
        AuditEvent::legacy(
            "tool_executed",
            json!({
                "turn_id": turn_id,
                "tool_name": "exec_command",
                "input": {"cmd": "secret-cmd-1"},
                "text_preview": "secret-preview-1",
                "last_assistant_preview": "secret-assistant-1",
                "exec_command_cmd": "secret-exec-1",
                "exec_command_display": "secret-display-1",
                "exec_command_batch_items": ["secret-batch-1"],
                "summary": "secret-summary-1",
                "error": "secret-error-1",
            }),
        ),
        AuditEvent::legacy(
            "tool_executed",
            json!({
                "turn_id": turn_id,
                "tool_name": "read_file",
                "input": {"path": "secret-2"},
                "summary": "secret-summary-2",
            }),
        ),
        AuditEvent::legacy(
            "operator_interjection_admitted",
            json!({
                "turn_id": turn_id,
                "operator_message": "secret-operator-msg",
                "text_preview": "secret-op-preview",
                "last_assistant_preview": "secret-op-assistant",
            }),
        ),
        AuditEvent::legacy(
            "text_only_round_observed",
            json!({
                "turn_id": turn_id,
                "text_preview": "secret-round-preview",
                "last_assistant_preview": "secret-round-assistant",
            }),
        ),
        AuditEvent::legacy(
            "deferred_to_fallback",
            json!({
                "turn_id": turn_id,
                "text_preview": "secret-fallback-preview",
            }),
        ),
    ];
    for event in events {
        ids.push(event.id.clone());
        db.audit_events().append(Some(agent_id), &event)?;
    }
    Ok(ids)
}

#[test]
fn turn_content_deletion_preserves_projection_effect_proof_for_multi_row_redaction_and_subsequent_appends(
) -> Result<()> {
    let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
    seed_settled_turn(&db, "agent-a", "turn-target", 1)?;
    seed_settled_turn(&db, "agent-a", "turn-other", 2)?;

    let target_ids = append_scrubbable_turn_events(&db, "agent-a", "turn-target")?;
    let other_event = AuditEvent::legacy(
        "tool_executed",
        json!({
            "turn_id": "turn-other",
            "input": "keep-other-turn-body",
            "summary": "keep-other-summary",
        }),
    );
    let other_id = other_event.id.clone();
    db.audit_events().append(Some("agent-a"), &other_event)?;

    let before_classifications: Vec<_> = target_ids
        .iter()
        .map(|id| {
            let (kind, body) = audit_event_row(&db, id)?;
            Ok(classification_tuple(&kind, &body))
        })
        .collect::<Result<Vec<_>>>()?;

    let before = proof_row(&db)?;
    assert!(before.0);
    assert_eq!(before.1, EVENT_PROJECTION_EFFECT_VERIFIER_VERSION);
    let base_gen = before.3;
    assert_eq!(before.4, base_gen);
    assert!(
        db.observer_sync_foundations()?
            .event_projection_effect_complete
    );

    let outcome = delete_turn_content(&db, "agent-a", "turn-target", Some(1), fixture_time())??;
    assert!(!outcome.already_deleted);

    // Every redacted row lost its body fields while keeping classification inputs intact.
    for (id, expected_classification) in target_ids.iter().zip(before_classifications.iter()) {
        let (kind, body) = audit_event_row(&db, id)?;
        assert_eq!(
            &classification_tuple(&kind, &body),
            expected_classification,
            "classification inputs changed for {id}"
        );
        let data = body.get("data").expect("event data object");
        for removed_key in [
            "input",
            "text_preview",
            "last_assistant_preview",
            "exec_command_cmd",
            "exec_command_display",
            "exec_command_batch_items",
            "summary",
            "error",
            "operator_message",
        ] {
            assert!(
                data.get(removed_key).is_none(),
                "expected {removed_key} to be removed from {id}: {body}"
            );
        }
    }

    // Unrelated turn event remains untouched.
    let (_, other_body) = audit_event_row(&db, &other_id)?;
    assert_eq!(other_body["data"]["input"], "keep-other-turn-body");

    // 5 redaction UPDATEs + 1 `turn_content_deleted` audit event append = +6.
    let after = proof_row(&db)?;
    assert!(after.0);
    assert_eq!(after.3, base_gen + 6);
    assert_eq!(after.4, base_gen + 6);
    assert!(
        db.observer_sync_foundations()?
            .event_projection_effect_complete
    );

    // Subsequent trusted appends keep advancing both generations in lockstep.
    for idx in 1..=2 {
        let followup = AuditEvent::legacy("agent_heartbeat", json!({ "idx": idx }));
        db.audit_events().append(Some("agent-a"), &followup)?;
    }
    let after_followup = proof_row(&db)?;
    assert!(after_followup.0);
    assert_eq!(after_followup.3, base_gen + 8);
    assert_eq!(after_followup.4, base_gen + 8);
    assert!(
        db.observer_sync_foundations()?
            .event_projection_effect_complete
    );
    Ok(())
}

#[test]
fn turn_content_deletion_zero_hits_and_idempotent_retry_keep_proof_aligned() -> Result<()> {
    let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
    seed_settled_turn(&db, "agent-a", "turn-empty", 1)?;
    seed_settled_turn(&db, "agent-a", "turn-no-body-fields", 2)?;

    let before = proof_row(&db)?;
    assert!(before.0);
    let base_gen = before.3;
    assert_eq!(before.4, base_gen);

    // Zero matching scrubbable audit rows: only the appended `turn_content_deleted`
    // event advances generation by +1.
    let first = delete_turn_content(&db, "agent-a", "turn-empty", Some(1), fixture_time())??;
    assert!(!first.already_deleted);
    let after_zero_hit = proof_row(&db)?;
    assert!(after_zero_hit.0);
    assert_eq!(after_zero_hit.3, base_gen + 1);
    assert_eq!(after_zero_hit.4, base_gen + 1);

    // Idempotent retry touches neither audit_events nor proof generations.
    let retry = delete_turn_content(&db, "agent-a", "turn-empty", None, fixture_time())??;
    assert!(retry.already_deleted);
    assert_eq!(proof_row(&db)?, after_zero_hit);

    // Matching audit row whose body keys are already absent still fires the SQLite
    // UPDATE trigger; verified_event_generation must still advance cleanly.
    let sparse_tool = AuditEvent::legacy(
        "tool_executed",
        json!({ "turn_id": "turn-no-body-fields", "tool_name": "noop" }),
    );
    db.audit_events().append(Some("agent-a"), &sparse_tool)?;
    let before_sparse = proof_row(&db)?;
    assert_eq!(before_sparse.3, base_gen + 2);
    assert_eq!(before_sparse.4, base_gen + 2);

    let sparse_delete = delete_turn_content(
        &db,
        "agent-a",
        "turn-no-body-fields",
        Some(1),
        fixture_time(),
    )??;
    assert!(!sparse_delete.already_deleted);
    let after_sparse = proof_row(&db)?;
    assert!(after_sparse.0);
    assert_eq!(after_sparse.3, base_gen + 4);
    assert_eq!(after_sparse.4, base_gen + 4);
    assert!(
        db.observer_sync_foundations()?
            .event_projection_effect_complete
    );
    Ok(())
}

#[test]
fn turn_content_deletion_sql_error_rolls_back_redaction_and_proof() -> Result<()> {
    let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
    seed_settled_turn(&db, "agent-a", "turn-rollback", 1)?;
    let ids = append_scrubbable_turn_events(&db, "agent-a", "turn-rollback")?;
    let before = proof_row(&db)?;
    assert!(before.0);
    assert_eq!(before.3, before.4);

    // Inject a failure AFTER `scrub_retained_payloads` runs inside the same
    // transaction (`UPDATE turn_records` happens after redaction).
    db.connection()?.execute_batch(
        "CREATE TRIGGER test_abort_turn_record_update
         BEFORE UPDATE ON turn_records
         WHEN NEW.turn_id = 'turn-rollback' AND NEW.content_deleted_at IS NOT NULL
         BEGIN
           SELECT RAISE(ABORT, 'injected rollback after redaction');
         END;",
    )?;

    let err =
        delete_turn_content(&db, "agent-a", "turn-rollback", Some(1), fixture_time()).unwrap_err();
    assert!(
        err.to_string()
            .contains("injected rollback after redaction"),
        "unexpected error: {err}"
    );

    // Both audit redaction and proof advancement rolled back completely.
    assert_eq!(proof_row(&db)?, before);
    let (_, body) = audit_event_row(&db, &ids[0])?;
    assert_eq!(body["data"]["text_preview"], "secret-preview-1");
    assert!(
        db.observer_sync_foundations()?
            .event_projection_effect_complete
    );
    Ok(())
}

#[test]
fn turn_content_deletion_does_not_repair_stale_or_invalid_proofs() -> Result<()> {
    // 1. Pre-existing drift: redaction must not mask prior drift, and read-side
    //    self-heal (Option A) must not trigger a full inventory scan.
    {
        let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        let before_drift = proof_row(&db)?;
        let g = before_drift.3;
        db.connection()?.execute(
            "UPDATE observer_sync_capability_verifications
             SET event_generation = ?2
             WHERE capability = ?1",
            params![EVENT_PROJECTION_EFFECT_COMPLETE, g + 2],
        )?;
        assert!(
            !db.observer_sync_foundations_with_self_heal()?
                .event_projection_effect_complete
        );

        delete_turn_content(&db, "agent-a", "turn-1", Some(1), fixture_time())??;
        let after = proof_row(&db)?;
        assert_eq!(
            after.4, g,
            "verified_event_generation must not advance over old drift"
        );
        assert_eq!(after.3, g + 2 + 5 + 1);
        assert!(
            !db.observer_sync_foundations_with_self_heal()?
                .event_projection_effect_complete
        );
    }

    // 2. Classifier version mismatch: redaction must not advance or overwrite version.
    {
        let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        let g = proof_row(&db)?.3;
        db.connection()?.execute(
            "UPDATE observer_sync_capability_verifications
             SET verification_version = ?2
             WHERE capability = ?1",
            params![
                EVENT_PROJECTION_EFFECT_COMPLETE,
                EVENT_PROJECTION_EFFECT_VERIFIER_VERSION + 99
            ],
        )?;

        delete_turn_content(&db, "agent-a", "turn-1", Some(1), fixture_time())??;
        let after = proof_row(&db)?;
        assert_eq!(after.1, EVENT_PROJECTION_EFFECT_VERIFIER_VERSION + 99);
        assert_eq!(after.4, g);
        assert_eq!(after.3, g + 6);
        assert!(
            !db.observer_sync_foundations()?
                .event_projection_effect_complete
        );
    }

    // 3. Epoch mismatch: redaction must not advance or overwrite epoch.
    {
        let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        let g = proof_row(&db)?.3;
        db.connection()?.execute(
            "UPDATE observer_sync_capability_verifications
             SET event_log_epoch = 'stale-epoch'
             WHERE capability = ?1",
            [EVENT_PROJECTION_EFFECT_COMPLETE],
        )?;

        delete_turn_content(&db, "agent-a", "turn-1", Some(1), fixture_time())??;
        let after = proof_row(&db)?;
        assert_eq!(after.2, "stale-epoch");
        assert_eq!(after.4, g);
        assert_eq!(after.3, g + 6);
        assert!(
            !db.observer_sync_foundations()?
                .event_projection_effect_complete
        );
    }

    // 4. Negative proof (`verified = 0`, aligned generations): redaction must not
    //    flip `verified = 1` or advance `verified_event_generation`.
    {
        let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        let g = proof_row(&db)?.3;
        db.connection()?.execute(
            "UPDATE observer_sync_capability_verifications
             SET verified = 0
             WHERE capability = ?1",
            [EVENT_PROJECTION_EFFECT_COMPLETE],
        )?;

        delete_turn_content(&db, "agent-a", "turn-1", Some(1), fixture_time())??;
        let after = proof_row(&db)?;
        assert!(
            !after.0,
            "negative proof must never be flipped to verified=true"
        );
        assert_eq!(
            after.4, g,
            "negative proof must not advance during redaction"
        );
        assert_eq!(after.3, g + 6);
        assert!(
            !db.observer_sync_foundations()?
                .event_projection_effect_complete
        );
    }

    // 5. Extra generation increment during redaction: `event_generation != G + N`
    //    must prevent advancing `verified_event_generation`.
    {
        let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        let g = proof_row(&db)?.3;
        db.connection()?.execute_batch(
            "CREATE TRIGGER test_extra_generation_bump
             AFTER UPDATE OF data_json ON audit_events
             WHEN NEW.kind = 'deferred_to_fallback'
             BEGIN
               UPDATE observer_sync_capability_verifications
               SET event_generation = event_generation + 1
               WHERE capability = 'event_projection_effect_complete';
             END;",
        )?;

        delete_turn_content(&db, "agent-a", "turn-1", Some(1), fixture_time())??;
        let after = proof_row(&db)?;
        assert_eq!(
            after.4, g,
            "extra generation increment must block verified_event_generation advancement"
        );
        assert_eq!(after.3, g + 5 + 1 + 1);
        assert!(
            !db.observer_sync_foundations()?
                .event_projection_effect_complete
        );
    }

    // 6a. Illegal classification change outside redaction (arbitrary UPDATE on
    //     audit_events) causes drift that subsequent turn deletion must not repair.
    {
        let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        let ids = append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        let g = proof_row(&db)?.3;
        db.connection()?.execute(
            "UPDATE audit_events
             SET data_json = json_set(data_json, '$.payload_schema', 'illegal.schema')
             WHERE audit_event_id = ?1",
            [&ids[0]],
        )?;
        assert_eq!(proof_row(&db)?.3, g + 1);
        assert_eq!(proof_row(&db)?.4, g);

        delete_turn_content(&db, "agent-a", "turn-1", Some(1), fixture_time())??;
        let after = proof_row(&db)?;
        assert_eq!(after.4, g);
        assert!(
            !db.observer_sync_foundations()?
                .event_projection_effect_complete
        );
    }

    // 6b. Illegal classification change during redaction (trigger mutates `kind`)
    //     must block advancing `verified_event_generation`.
    {
        let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        let g = proof_row(&db)?.3;
        db.connection()?.execute_batch(
            "CREATE TRIGGER test_illegal_classification_change
             AFTER UPDATE OF data_json ON audit_events
             WHEN NEW.kind = 'deferred_to_fallback'
             BEGIN
               UPDATE audit_events
               SET kind = 'mutated_illegal_kind'
               WHERE audit_event_id = NEW.audit_event_id;
             END;",
        )?;

        delete_turn_content(&db, "agent-a", "turn-1", Some(1), fixture_time())??;
        let after = proof_row(&db)?;
        assert_eq!(
            after.4, g,
            "classification mutation during redaction must block proof advancement"
        );
        assert!(
            !db.observer_sync_foundations()?
                .event_projection_effect_complete
        );
    }

    Ok(())
}

#[test]
fn reopen_recovers_classifiable_drift_and_rejects_unsupported_events() -> Result<()> {
    // Case A: drifted DB whose historical events are all classifiable recovers on
    // reopen, and a second reopen reuses the valid proof without re-scanning.
    {
        let (_dir, db_path, lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        let ids = append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        // Simulate pre-fix drift from an out-of-band body redaction.
        db.connection()?.execute(
            "UPDATE audit_events
             SET data_json = json_remove(data_json, '$.data.text_preview')
             WHERE audit_event_id = ?1",
            [&ids[0]],
        )?;
        assert!(
            !db.observer_sync_foundations_with_self_heal()?
                .event_projection_effect_complete
        );
        drop(db);

        let reopened = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        assert!(
            reopened
                .observer_sync_foundations()?
                .event_projection_effect_complete
        );
        let recovered = proof_row(&reopened)?;
        assert!(recovered.0);
        assert_eq!(recovered.3, recovered.4);

        // Stamp a distinct `verified_at` and reopen again: valid proof must be reused.
        reopened.connection()?.execute(
            "UPDATE observer_sync_capability_verifications
             SET verified_at = '2026-01-01T00:00:00.000Z'
             WHERE capability = ?1",
            [EVENT_PROJECTION_EFFECT_COMPLETE],
        )?;
        drop(reopened);

        let reopened_twice = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        assert!(
            reopened_twice
                .observer_sync_foundations()?
                .event_projection_effect_complete
        );
        assert_eq!(
            proof_row(&reopened_twice)?.5,
            "2026-01-01T00:00:00.000Z",
            "healthy proof should be reused across reopen without rescanning"
        );
    }

    // Case B: drifted DB containing an unsupported typed event stays unadvertised
    // even after reopen full inventory verification.
    {
        let (_dir, db_path, lock_path, db) = open_temp_db()?;
        let unsupported = json!({
            "id": "evt-unsupported",
            "event_seq": 1,
            "event_log_epoch": "epoch",
            "created_at": TIME,
            "kind": "future_unknown_typed_event",
            "contract_version": 2,
            "payload_schema": "holon.future.unknown",
            "payload_schema_version": 99,
            "data": {"secret": "do-not-expose"}
        })
        .to_string();
        db.connection()?.execute(
            "INSERT INTO audit_events (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
             VALUES ('evt-unsupported', 1, 'agent-a', 'future_unknown_typed_event', ?1, ?2)",
            params![TIME, unsupported],
        )?;
        assert!(
            !db.observer_sync_foundations()?
                .event_projection_effect_complete
        );
        drop(db);

        let reopened = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        let proof = proof_row(&reopened)?;
        assert!(!proof.0, "unsupported event must persist verified=false");
        assert_eq!(proof.3, proof.4);
        assert!(
            !reopened
                .observer_sync_foundations()?
                .event_projection_effect_complete
        );
    }

    Ok(())
}
