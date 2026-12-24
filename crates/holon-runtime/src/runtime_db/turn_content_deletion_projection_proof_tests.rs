//! Turn-content deletion keeps the redaction boundary (#5587) while the legacy
//! `events.projection-effect.v1` inventory proof is no longer maintained (#5808
//! scheme C): deletion never touches the proof row, reopen never rescans, and
//! unsafe events are handled per Agent at delivery instead.

use anyhow::Result;
use chrono::{DateTime, Utc};
use holon_domain::AuditEvent;
use holon_storage::observer_sync::{
    EVENT_PROJECTION_EFFECT_COMPLETE, EVENT_PROJECTION_EFFECT_VERIFIER_VERSION,
};
use rusqlite::{params, OptionalExtension};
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
fn turn_content_deletion_redacts_multi_row_payloads_and_keeps_classification_inputs() -> Result<()>
{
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

    // The legacy proof row is never maintained by redaction or appends.
    let before = proof_row(&db)?;
    assert!(!before.0);
    let legacy_before = (
        before.0,
        before.1.clone(),
        before.2.clone(),
        before.4,
        before.5.clone(),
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

    // Retained triggers still record inventory activity, but the legacy
    // verified fields stay exactly as persisted.
    let after = proof_row(&db)?;
    assert!(after.3 >= before.3, "redaction activity is observable");
    assert_eq!(
        (
            after.0,
            after.1.clone(),
            after.2.clone(),
            after.4,
            after.5.clone()
        ),
        legacy_before
    );

    // Subsequent trusted appends keep working without proof maintenance.
    for idx in 1..=2 {
        let followup = AuditEvent::legacy("agent_heartbeat", json!({ "idx": idx }));
        db.audit_events().append(Some("agent-a"), &followup)?;
    }
    let after_followup = proof_row(&db)?;
    assert_eq!(
        (
            after_followup.0,
            after_followup.1,
            after_followup.2,
            after_followup.4,
            after_followup.5
        ),
        legacy_before
    );
    assert!(after_followup.3 > after.3);
    Ok(())
}

#[test]
fn turn_content_deletion_zero_hits_and_idempotent_retry_leave_proof_alone() -> Result<()> {
    let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
    seed_settled_turn(&db, "agent-a", "turn-empty", 1)?;
    seed_settled_turn(&db, "agent-a", "turn-no-body-fields", 2)?;

    let before = proof_row(&db)?;
    assert!(!before.0);
    let legacy_before = (
        before.0,
        before.1.clone(),
        before.2.clone(),
        before.4,
        before.5.clone(),
    );

    // Zero matching scrubbable audit rows still records the deletion.
    let first = delete_turn_content(&db, "agent-a", "turn-empty", Some(1), fixture_time())??;
    assert!(!first.already_deleted);
    let after_zero_hit = proof_row(&db)?;
    assert_eq!(
        (
            after_zero_hit.0,
            after_zero_hit.1.clone(),
            after_zero_hit.2.clone(),
            after_zero_hit.4,
            after_zero_hit.5.clone()
        ),
        legacy_before
    );
    let zero_hit_row = (
        after_zero_hit.0,
        after_zero_hit.1.clone(),
        after_zero_hit.2.clone(),
        after_zero_hit.3,
        after_zero_hit.4,
        after_zero_hit.5.clone(),
    );

    // Idempotent retry touches neither audit_events nor the proof row.
    let retry = delete_turn_content(&db, "agent-a", "turn-empty", None, fixture_time())??;
    assert!(retry.already_deleted);
    let after_retry = proof_row(&db)?;
    assert_eq!(
        (
            after_retry.0,
            after_retry.1,
            after_retry.2,
            after_retry.3,
            after_retry.4,
            after_retry.5
        ),
        zero_hit_row
    );

    // Matching audit row whose body keys are already absent still redacts cleanly.
    let sparse_tool = AuditEvent::legacy(
        "tool_executed",
        json!({ "turn_id": "turn-no-body-fields", "tool_name": "noop" }),
    );
    db.audit_events().append(Some("agent-a"), &sparse_tool)?;
    let sparse_delete = delete_turn_content(
        &db,
        "agent-a",
        "turn-no-body-fields",
        Some(1),
        fixture_time(),
    )??;
    assert!(!sparse_delete.already_deleted);
    let after_sparse = proof_row(&db)?;
    assert_eq!(
        (
            after_sparse.0,
            after_sparse.1,
            after_sparse.2,
            after_sparse.4,
            after_sparse.5
        ),
        legacy_before
    );
    Ok(())
}

#[test]
fn turn_content_deletion_sql_error_rolls_back_redaction() -> Result<()> {
    let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
    seed_settled_turn(&db, "agent-a", "turn-rollback", 1)?;
    let ids = append_scrubbable_turn_events(&db, "agent-a", "turn-rollback")?;
    let before = proof_row(&db)?;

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

    // Both audit redaction and any proof change rolled back completely.
    assert_eq!(proof_row(&db)?, before);
    let (_, body) = audit_event_row(&db, &ids[0])?;
    assert_eq!(body["data"]["text_preview"], "secret-preview-1");
    Ok(())
}

#[test]
fn turn_content_deletion_never_touches_the_legacy_proof_row() -> Result<()> {
    // Redaction must never mask, repair, or flip prior proof drift (#5808
    // scheme C): the row stays exactly as persisted.
    for mutation in [
        "UPDATE observer_sync_capability_verifications
         SET event_generation = event_generation + 2
         WHERE capability = 'event_projection_effect_complete'",
        "UPDATE observer_sync_capability_verifications
         SET verification_version = verification_version + 99
         WHERE capability = 'event_projection_effect_complete'",
        "UPDATE observer_sync_capability_verifications
         SET event_log_epoch = 'stale-epoch'
         WHERE capability = 'event_projection_effect_complete'",
        "UPDATE observer_sync_capability_verifications
         SET verified = 0
         WHERE capability = 'event_projection_effect_complete'",
    ] {
        let (_dir, _db_path, _lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        db.connection()?.execute_batch(mutation)?;
        let before = proof_row(&db)?;
        let legacy_before = (
            before.0,
            before.1.clone(),
            before.2.clone(),
            before.4,
            before.5.clone(),
        );

        delete_turn_content(&db, "agent-a", "turn-1", Some(1), fixture_time())??;
        let after = proof_row(&db)?;
        assert_eq!(
            (after.0, after.1, after.2, after.4, after.5),
            legacy_before,
            "redaction must not touch the legacy proof row: {mutation}"
        );
        // The redaction itself still happened.
        let rows = db.with_read(|connection| {
            Ok(connection.query_row(
                "SELECT COUNT(*) FROM audit_events
                 WHERE agent_id = 'agent-a' AND kind = 'turn_content_deleted'",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })?;
        assert_eq!(rows, 1, "deletion audit event appended: {mutation}");
    }
    Ok(())
}

#[test]
fn reopen_leaves_drifted_and_unsupported_rows_for_delivery_classification() -> Result<()> {
    // Case A: drifted DB whose historical events are all classifiable: reopen
    // performs no scan, leaves the proof row untouched, and trusted appends
    // keep working.
    {
        let (_dir, db_path, lock_path, db) = open_temp_db()?;
        seed_settled_turn(&db, "agent-a", "turn-1", 1)?;
        let ids = append_scrubbable_turn_events(&db, "agent-a", "turn-1")?;
        db.connection()?.execute(
            "UPDATE audit_events
             SET data_json = json_remove(data_json, '$.data.text_preview')
             WHERE audit_event_id = ?1",
            [&ids[0]],
        )?;
        let before = proof_row(&db)?;
        drop(db);

        let reopened = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        let after = proof_row(&reopened)?;
        assert_eq!(
            (after.0, after.1, after.2, after.3, after.4, after.5),
            (before.0, before.1, before.2, before.3, before.4, before.5),
            "reopen must not rescan or rewrite the proof row"
        );
        let followup = AuditEvent::legacy("agent_heartbeat", json!({ "idx": 1 }));
        reopened.audit_events().append(Some("agent-a"), &followup)?;
    }

    // Case B: a database containing an unsupported typed event opens normally;
    // the row stays in place for per-Agent delivery classification instead of
    // being rejected or rewritten at startup.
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
        let before = proof_row(&db)?;
        drop(db);

        let reopened = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        let after = proof_row(&reopened)?;
        assert_eq!(
            after, before,
            "reopen must not rescan or rewrite the proof row"
        );
        let kept: Option<String> = reopened.with_read(|connection| {
            Ok(connection
                .query_row(
                    "SELECT data_json FROM audit_events WHERE audit_event_id = 'evt-unsupported'",
                    [],
                    |row| row.get(0),
                )
                .optional()?)
        })?;
        assert!(
            kept.is_some_and(|raw| raw.contains("future_unknown_typed_event")),
            "unsupported rows stay stored for delivery classification"
        );
    }

    Ok(())
}
