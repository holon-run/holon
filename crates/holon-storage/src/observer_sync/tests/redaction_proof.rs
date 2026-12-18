use super::*;
use rusqlite::params;

fn insert_tool_event(connection: &Connection, id: &str, turn_id: &str, secret: &str) -> Result<()> {
    let event = AuditEvent::legacy(
        "tool_executed",
        serde_json::json!({
            "turn_id": turn_id,
            "input": secret,
            "text_preview": secret,
            "summary": secret,
        }),
    );
    let data_json = serde_json::to_string(&event)?;
    connection.execute(
        "INSERT INTO audit_events (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
         VALUES (?1, 1, 'agent-a', 'tool_executed', '2026-12-18T00:00:00.000Z', ?2)",
        params![id, data_json],
    )?;
    Ok(())
}

fn proof_row(connection: &Connection) -> Result<(bool, i64, String, i64, i64, String)> {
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
}

#[test]
fn redaction_rejects_non_data_paths_and_leaves_proof_untouched() -> Result<()> {
    let mut connection = migrated_connection()?;
    insert_tool_event(&connection, "evt-1", "turn-1", "secret-body")?;
    SYNC.verify_observer_sync_foundations(&mut connection)?;
    let before = proof_row(&connection)?;
    assert!(before.0);
    assert_eq!(before.3, before.4);

    for illegal in [
        "$.payload_schema",
        "$.payload_schema_version",
        "$.contract_version",
        "$",
        "$.data",
        "$.data.",
        "$.data.foo..bar",
        "$.data.foo'",
    ] {
        let tx = connection.transaction()?;
        let err = SYNC
            .preserve_event_projection_effect_proof_for_redaction(&tx, |redaction| {
                redaction.redact_json_data_fields(
                    "audit_event_id = ?1",
                    params!["evt-1"],
                    &[illegal],
                )?;
                Ok(())
            })
            .unwrap_err();
        assert!(
            err.to_string().contains("$.data.*"),
            "unexpected error for {illegal}: {err}"
        );
        tx.rollback()?;
    }

    let tx = connection.transaction()?;
    let empty_err = SYNC
        .preserve_event_projection_effect_proof_for_redaction(&tx, |redaction| {
            redaction.redact_json_data_fields("audit_event_id = ?1", params!["evt-1"], &[])?;
            Ok(())
        })
        .unwrap_err();
    assert!(empty_err.to_string().contains("at least one"));
    tx.rollback()?;

    assert_eq!(proof_row(&connection)?, before);
    Ok(())
}

#[test]
fn redaction_counts_trigger_executions_across_overlapping_statements() -> Result<()> {
    let mut connection = migrated_connection()?;
    insert_tool_event(&connection, "evt-overlap", "turn-1", "secret-body")?;
    SYNC.verify_observer_sync_foundations(&mut connection)?;
    let before = proof_row(&connection)?;
    assert!(before.0);
    let base_gen = before.3;
    assert_eq!(before.4, base_gen);

    // Two statements matching the same event fire the AFTER UPDATE trigger
    // twice; N must be 2 (trigger count), not 1 (deduplicated event count).
    let updated = {
        let tx = connection.transaction()?;
        let count =
            SYNC.preserve_event_projection_effect_proof_for_redaction(&tx, |redaction| {
                redaction.redact_json_data_fields(
                    "audit_event_id = ?1",
                    params!["evt-overlap"],
                    &["$.data.input"],
                )?;
                redaction.redact_json_data_fields(
                    "audit_event_id = ?1",
                    params!["evt-overlap"],
                    &["$.data.summary"],
                )?;
                Ok(())
            })?;
        tx.commit()?;
        count
    };
    assert_eq!(updated, 2);

    let after = proof_row(&connection)?;
    assert!(after.0);
    assert_eq!(after.3, base_gen + 2);
    assert_eq!(after.4, base_gen + 2);
    assert!(evaluate_event_projection_effect_status(&connection).complete);
    Ok(())
}

#[test]
fn redaction_zero_hits_does_not_touch_proof_row() -> Result<()> {
    let mut connection = migrated_connection()?;
    insert_tool_event(&connection, "evt-1", "turn-1", "secret-body")?;
    SYNC.verify_observer_sync_foundations(&mut connection)?;
    connection.execute(
        "UPDATE observer_sync_capability_verifications
         SET verified_at = '2026-01-01T00:00:00.000Z'
         WHERE capability = ?1",
        [EVENT_PROJECTION_EFFECT_COMPLETE],
    )?;
    let before = proof_row(&connection)?;

    let updated = {
        let tx = connection.transaction()?;
        let count =
            SYNC.preserve_event_projection_effect_proof_for_redaction(&tx, |redaction| {
                redaction.redact_json_data_fields(
                    "audit_event_id = ?1",
                    params!["does-not-exist"],
                    &["$.data.input"],
                )?;
                Ok(())
            })?;
        tx.commit()?;
        count
    };
    assert_eq!(updated, 0);
    assert_eq!(proof_row(&connection)?, before);
    Ok(())
}

#[test]
fn redaction_refuses_advancement_when_trigger_mutates_classification_inputs() -> Result<()> {
    let mut connection = migrated_connection()?;
    insert_tool_event(&connection, "evt-1", "turn-1", "secret-body")?;
    SYNC.verify_observer_sync_foundations(&mut connection)?;
    let before = proof_row(&connection)?;
    let base_gen = before.3;

    // Mutate `kind` via an AFTER UPDATE trigger and cancel out the trigger's
    // extra `event_generation` increment so `event_generation == G + N`; the
    // explicit classification-input check alone must still refuse advancement.
    connection.execute_batch(
        "CREATE TEMP TRIGGER test_corrupt_classification
         AFTER UPDATE ON audit_events
         WHEN NEW.audit_event_id = 'evt-1' AND NEW.kind = 'tool_executed'
         BEGIN
           UPDATE audit_events
           SET kind = 'unknown_mutated_kind'
           WHERE audit_event_id = NEW.audit_event_id;
           UPDATE observer_sync_capability_verifications
           SET event_generation = event_generation - 1
           WHERE capability = 'event_projection_effect_complete';
         END;",
    )?;

    let tx = connection.transaction()?;
    let updated = SYNC.preserve_event_projection_effect_proof_for_redaction(&tx, |redaction| {
        redaction.redact_json_data_fields(
            "audit_event_id = ?1",
            params!["evt-1"],
            &["$.data.input"],
        )?;
        Ok(())
    })?;
    tx.commit()?;
    assert_eq!(updated, 1);

    let after = proof_row(&connection)?;
    assert_eq!(after.3, base_gen + 1);
    assert_eq!(
        after.4, base_gen,
        "verified_event_generation must not advance when classification inputs changed"
    );
    let status = evaluate_event_projection_effect_status(&connection);
    assert!(!status.complete);
    assert_eq!(status.reason_code, "event_generation_drift");
    Ok(())
}

#[test]
fn evaluate_projection_effect_status_reports_exact_reason_codes() -> Result<()> {
    let mut connection = migrated_connection()?;
    SYNC.verify_observer_sync_foundations(&mut connection)?;
    let ok = evaluate_event_projection_effect_status(&connection);
    assert!(ok.complete);
    assert_eq!(ok.reason_code, "verified");
    assert!(ok.event_log_epoch_matches);

    connection.execute(
        "UPDATE observer_sync_capability_verifications
         SET event_generation = verified_event_generation + 2
         WHERE capability = ?1",
        [EVENT_PROJECTION_EFFECT_COMPLETE],
    )?;
    let drift = evaluate_event_projection_effect_status(&connection);
    assert!(!drift.complete);
    assert_eq!(drift.reason_code, "event_generation_drift");
    assert!(drift.event_log_epoch_matches);
    assert_eq!(drift.event_generation, Some(2));
    assert_eq!(drift.verified_event_generation, Some(0));

    connection.execute(
        "UPDATE observer_sync_capability_verifications
         SET verified = 0, event_generation = 0, verified_event_generation = 0
         WHERE capability = ?1",
        [EVENT_PROJECTION_EFFECT_COMPLETE],
    )?;
    let negative = evaluate_event_projection_effect_status(&connection);
    assert!(!negative.complete);
    assert_eq!(negative.reason_code, "inventory_unverified");

    connection.execute(
        "UPDATE observer_sync_capability_verifications
         SET verified = 1, event_log_epoch = 'different-epoch'
         WHERE capability = ?1",
        [EVENT_PROJECTION_EFFECT_COMPLETE],
    )?;
    let epoch_mismatch = evaluate_event_projection_effect_status(&connection);
    assert!(!epoch_mismatch.complete);
    assert_eq!(epoch_mismatch.reason_code, "event_log_epoch_mismatch");
    assert!(!epoch_mismatch.event_log_epoch_matches);

    connection.execute(
        "UPDATE observer_sync_capability_verifications
         SET verification_version = ?2
         WHERE capability = ?1",
        params![
            EVENT_PROJECTION_EFFECT_COMPLETE,
            EVENT_PROJECTION_EFFECT_VERIFIER_VERSION + 1
        ],
    )?;
    let version_mismatch = evaluate_event_projection_effect_status(&connection);
    assert!(!version_mismatch.complete);
    assert_eq!(
        version_mismatch.reason_code,
        "verification_version_mismatch"
    );

    connection.execute(
        "UPDATE observer_sync_capability_verifications
         SET verification_version = ?2,
             event_log_epoch = (SELECT value FROM runtime_metadata WHERE key = 'event_log_epoch'),
             event_generation = -1,
             verified_event_generation = -1
         WHERE capability = ?1",
        params![
            EVENT_PROJECTION_EFFECT_COMPLETE,
            EVENT_PROJECTION_EFFECT_VERIFIER_VERSION
        ],
    )?;
    let invalid_gen = evaluate_event_projection_effect_status(&connection);
    assert!(!invalid_gen.complete);
    assert_eq!(invalid_gen.reason_code, "invalid_event_generation");

    connection.execute(
        "DELETE FROM observer_sync_capability_verifications WHERE capability = ?1",
        [EVENT_PROJECTION_EFFECT_COMPLETE],
    )?;
    let missing = evaluate_event_projection_effect_status(&connection);
    assert!(!missing.complete);
    assert_eq!(missing.reason_code, "proof_missing");

    connection.execute(
        "DELETE FROM runtime_metadata WHERE key = 'event_log_epoch'",
        [],
    )?;
    let missing_epoch = evaluate_event_projection_effect_status(&connection);
    assert!(!missing_epoch.complete);
    assert_eq!(missing_epoch.reason_code, "event_log_epoch_missing");
    Ok(())
}
