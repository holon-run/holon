use super::{v113_work_execution_tests::insert_historical_writer_proof, *};
use crate::domain::execution_protocol::*;

const OUTCOME: &str = "lineage-outcome-0";

fn state_dir(directory: &tempfile::TempDir) -> std::path::PathBuf {
    directory.path().join(".holon/state")
}

fn open(directory: &tempfile::TempDir) -> Result<RuntimeDb> {
    RuntimeDb::open_and_migrate(
        state_dir(directory).join("runtime.sqlite"),
        state_dir(directory).join("runtime.lock"),
    )
}

fn bootstrap(directory: &tempfile::TempDir) -> Result<crate::runtime::RuntimeHandle> {
    crate::runtime::RuntimeHandle::new(
        "agent-a",
        directory.path().to_path_buf(),
        directory.path().to_path_buf(),
        String::new(),
        std::sync::Arc::new(crate::provider::StubProvider::new("unused")),
        "agent-a".into(),
        crate::context::ContextConfig::default(),
    )
}

const RETIRE_OUTCOME_VERSION: i64 = 115;

fn install_historical_provider_lineage(tx: &Transaction<'_>) -> Result<MessageEnvelope> {
    let (source, _) = append_message_tx(tx, &message("lineage-original"))?;
    let turn_id = "lineage-turn-0";
    let run_id = "lineage-run-0";
    let mut turn = TurnRecord::new("agent-a", turn_id, 1);
    turn.run_id = Some(run_id.into());
    turn.owner = Some(TurnOwner::AgentLifecycle {
        agent_id: "agent-a".into(),
    });
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&source));
    turn.input_message_ids = vec![source.id.clone()];
    turn.terminal = Some(crate::types::TurnTerminalSummary {
        kind: crate::types::TurnTerminalKind::DeferredToFallback,
        reason: None,
        no_brief_reason: None,
        completed_at: time(),
        duration_ms: 1,
    });
    upsert_turn_record_tx(tx, &turn)?;
    let (recovery, _) = append_message_tx(
        tx,
        &provider_lineage_recovery("lineage-recovery-1", &source.id, turn_id),
    )?;
    let generation = source.message_seq.context("historical source sequence")?;
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: "lineage-attempt-0".into(),
        agent_id: "agent-a".into(),
        source_message_id: Some(source.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: source.id.clone(),
            },
            generation,
        },
        binding: ExecutionBinding::AgentLifecycle {
            agent_id: "agent-a".into(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Operator,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: source.causation_id.clone(),
        },
        admitted_fences: AdmittedFences {
            source_revision: generation,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Interrupted,
        run_id: Some(run_id.into()),
        turn_id: Some(turn_id.into()),
        recovery_of_attempt_id: None,
        terminal_outcome_id: Some(OUTCOME.into()),
        admitted_at: time().to_rfc3339(),
        terminal_at: Some(time().to_rfc3339()),
    };
    store_attempt(tx, &attempt)?;
    let mut outcome = serde_json::to_value(ExecutionOutcomeRecord {
        outcome_id: OUTCOME.into(),
        attempt_id: attempt.attempt_id.clone(),
        outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Interrupted {
            reason: "provider failed".into(),
        }),
        created_at: time().to_rfc3339(),
    })?;
    outcome["outcome"]["outcome"] =
        serde_json::json!({"kind":"needs_repair","repair_id":"provider failed"});
    tx.execute(
        "INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json)
         VALUES('agent-a',?1,?2,?3)",
        params![OUTCOME, attempt.attempt_id, outcome.to_string()],
    )?;
    for key in [
        Key::new(Family::Message, &source.id),
        Key::new(Family::Message, &recovery.id),
        Key::new(Family::Turn, turn_id),
        Key::new(Family::Attempt, &attempt.attempt_id),
        Key::new(Family::Outcome, OUTCOME),
    ] {
        let fingerprint = fingerprint_on(tx, "agent-a", &key)?.context("fixture fingerprint")?;
        let payload = payload_on(tx, "agent-a", &key)?.context("fixture payload")?;
        insert_historical_writer_proof(
            tx,
            &scope(),
            &key,
            &fingerprint,
            &bytes_digest(payload.as_bytes()),
            None,
        )?;
    }
    Ok(recovery)
}

fn fixture(old_v115: bool) -> Result<(tempfile::TempDir, InputEvidenceLoadRequest)> {
    let directory = tempfile::tempdir()?;
    let mut connection = crate::runtime_db::connection::open_connection(
        &state_dir(&directory).join("runtime.sqlite"),
    )?;
    ensure_migration_table(&connection)?;
    // Build an actual pre-115 database so later migrations cannot leak into the fixture.
    for migration in MIGRATIONS
        .iter()
        .take_while(|m| m.version < RETIRE_OUTCOME_VERSION)
    {
        apply_migration(&mut connection, migration)?;
    }
    let request = {
        let tx = connection.transaction()?;
        tx.execute_batch(INPUT_EVIDENCE_SCHEMA)?;
        capture_input_evidence_upgrade_tx(&tx, time())?;
        upsert_agent_identity_tx(&tx, &identity())?;
        let mut state = AgentState::new("agent-a");
        state.pending = 1;
        upsert_agent_state_tx(&tx, &state)?;
        let source = install_historical_provider_lineage(&tx)?;
        crate::runtime_db::repositories::upsert_queue_entry_tx(
            &tx,
            &crate::types::QueueEntryRecord {
                message_id: source.id.clone(),
                agent_id: source.agent_id.clone(),
                priority: source.priority.clone(),
                status: crate::types::QueueEntryStatus::Queued,
                created_at: source.created_at,
                updated_at: source.created_at,
            },
        )?;
        tx.execute(
            "INSERT INTO input_evidence_current
             SELECT agent_id, 2, family, record_id, revision, content_digest,
                    fingerprint_json, attempt_turn_proof_json, availability, qualification, seed_id
             FROM input_evidence_current
             WHERE agent_id='agent-a' AND identity_incarnation=1 AND family='outcome'",
            [],
        )?;
        tx.commit()?;
        provider_lineage_request(&source)
    };
    if old_v115 {
        let migration = MIGRATIONS
            .iter()
            .find(|m| m.version == RETIRE_OUTCOME_VERSION)
            .context("missing retired Outcome migration")?;
        apply_migration(&mut connection, migration)?;
        // Recreate the only divergent write in old, already-recorded v115.
        connection.execute(
            "UPDATE input_evidence_current
             SET fingerprint_json=json_set(fingerprint_json,'$.frozen_payload_digest',content_digest)
             WHERE agent_id='agent-a' AND family='outcome' AND record_id=?1",
            [OUTCOME],
        )?;
    }
    Ok((directory, request))
}

#[tokio::test]
async fn retired_outcome_upgrade_preserves_current_bootstrap_and_is_idempotent() -> Result<()> {
    let key = Key::new(Family::Outcome, OUTCOME);
    let scope = scope();
    let other = InputEvidenceScope {
        identity_incarnation: 2,
        ..scope.clone()
    };
    for already_recorded in [false, true] {
        let (directory, request) = fixture(already_recorded)?;
        let db = open(&directory)?;
        db.transaction(|tx| {
            assert_eq!(canonical_input::revision_on(tx, &scope, &key)?, Some(1));
            assert_eq!(canonical_input::revision_on(tx, &other, &key)?, None);
            let payload = payload_on(tx, "agent-a", &key)?.context("migrated Outcome")?;
            assert!(payload.contains("\"kind\":\"interrupted\""));
            let captured = current(prepare_input_evidence_snapshot_tx(tx, &scope, &request)?)
                .resident
                .capture()?;
            assert_eq!(
                captured
                    .lookup(&key)?
                    .context("missing Outcome")?
                    .locator
                    .revision,
                1
            );
            Ok(())
        })?;
        drop(db);
        let runtime = bootstrap(&directory)?;
        assert_eq!(runtime.agent_state().await?.pending, 1);
        drop(runtime);
        open(&directory)?.transaction(|tx| {
            assert_eq!(canonical_input::revision_on(tx, &scope, &key)?, Some(1));
            Ok(())
        })?;
    }
    Ok(())
}
