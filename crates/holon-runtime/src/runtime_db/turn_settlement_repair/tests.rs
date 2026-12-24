use std::collections::BTreeMap;

use chrono::Utc;
use tempfile::tempdir;

use super::*;
use crate::{
    domain::execution_protocol::{
        AdmittedFences, ExecutionBinding, ExecutionOrigin, ExecutionPriority,
        ExecutionProtocolState, ExecutionProvenance, ExecutionSource, ExecutionSourceIdentity,
        ExecutionTrust,
    },
    runtime_db::transitions::{
        execution_protocol_repository::load_state_unchecked_tx, persist_state_tx,
    },
    types::{
        AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageKind,
        MessageOrigin, Priority, ToolExecutionStatus, TurnOwner, WaitConditionKind,
        WaitConditionRecord, WaitConditionStatus, WorkItemExecutionBinding,
    },
};

fn fixture() -> Result<(tempfile::TempDir, RuntimeDb, PathBuf)> {
    let dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    let plan_path = dir.path().join("turn-settlement-plan.json");
    Ok((dir, db, plan_path))
}

fn seed_orphaned_turn(db: &RuntimeDb) -> Result<(String, String, String)> {
    seed_orphaned_turn_fixture(db, false)
}

fn seed_orphaned_turn_fixture(
    db: &RuntimeDb,
    canonical_input: bool,
) -> Result<(String, String, String)> {
    let agent_id = "agent-a".to_string();
    let turn_id = "turn-a".to_string();
    let attempt_id = "attempt-a".to_string();
    let mut message = MessageEnvelope::new(
        &agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "wait for review".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.id = "message-a".into();
    message.turn_id = Some(turn_id.clone());
    if canonical_input {
        message.message_seq = Some(1);
    }
    db.messages().upsert(&message)?;
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: message.id.clone(),
        agent_id: agent_id.clone(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: message.created_at,
        updated_at: message.created_at,
    })?;

    let mut turn = TurnRecord::new(&agent_id, &turn_id, 7);
    turn.owner = Some(TurnOwner::Conversation {
        interaction_id: "interaction-a".into(),
    });
    turn.input_message_ids = vec![message.id.clone()];
    if canonical_input {
        turn.run_id = Some("run-a".into());
        turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&message));
    }
    db.turn_records().upsert(&turn)?;

    let now = Utc::now();
    db.evidence().append_tool_execution(&ToolExecutionRecord {
        id: "tool-wait-a".into(),
        agent_id: agent_id.clone(),
        work_item_id: None,
        turn_index: 7,
        turn_id: Some(turn_id.clone()),
        tool_name: "WaitFor".into(),
        created_at: now,
        completed_at: Some(now),
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({ "wake": "external" }),
        output: serde_json::json!({
            "envelope": {
                "tool_name": "WaitFor",
                "status": "success",
                "result": { "wait_condition": { "id": "wait-a" } }
            },
            "is_error": false,
            "should_sleep": true,
            "sleep_duration_ms": null,
            "error": null
        }),
        summary: "prepared external wait".into(),
        call_binding: None,
        invocation_surface: None,
    })?;
    let mut brief = BriefRecord::new(
        &agent_id,
        BriefKind::Result,
        "completed work item report",
        Some(message.id.clone()),
        None,
    );
    brief.id = "brief-result-a".into();
    brief.work_item_id = Some("work-completed-a".into());
    brief.turn_index = Some(7);
    brief.turn_id = Some(turn_id.clone());
    db.evidence().append_brief(&brief)?;

    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: attempt_id.clone(),
        agent_id: agent_id.clone(),
        source_message_id: Some(message.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: message.id.clone(),
            },
            generation: 1,
        },
        binding: ExecutionBinding::Conversation {
            interaction_id: "interaction-a".into(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Operator,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Open,
        run_id: Some("run-a".into()),
        turn_id: Some(turn_id.clone()),
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: "2026-09-18T08:00:00Z".into(),
        terminal_at: None,
    };
    let mut protocol = ExecutionProtocolState {
        agent_id: agent_id.clone(),
        attempts: BTreeMap::new(),
        work_items: BTreeMap::new(),
        outcomes: BTreeMap::new(),
    };
    protocol.attempts.insert(attempt_id.clone(), attempt);
    db.transaction(|tx| persist_state_tx(tx, &protocol))?;

    let mut agent_state = AgentState::new(&agent_id);
    agent_state.status = AgentStatus::AwakeRunning;
    agent_state.current_run_id = Some("run-a".into());
    agent_state.current_turn_id = Some(turn_id.clone());
    agent_state.current_execution_binding = Some(WorkItemExecutionBinding {
        activation_id: Some("activation-a".into()),
        admission_provenance: None,
        source_message_id: message.id.clone(),
        turn_id: turn_id.clone(),
        owner: Some(TurnOwner::Conversation {
            interaction_id: "interaction-a".into(),
        }),
        work_item_id: None,
        claimed_work_revision: None,
    });
    if canonical_input {
        agent_state.turn_index = turn.turn_index;
        agent_state
            .current_execution_binding
            .as_mut()
            .unwrap()
            .activation_id = Some(attempt_id.clone());
    }
    db.agent_states().upsert_for_fixture(&agent_state)?;
    Ok((agent_id, turn_id, attempt_id))
}

#[test]
fn qualified_turn_settlement_refreshes_actual_protocol_and_queue_in_original_tx() -> Result<()> {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
    };
    use crate::runtime_db::input_evidence_snapshot::{
        register_committed_input_evidence_tx, validate_existing_input_evidence_tx,
        CanonicalInputEvidence as Fact,
    };
    let (directory, db, plan_path) = fixture()?;
    let (agent, turn_id, attempt_id) = seed_orphaned_turn_fixture(&db, true)?;
    let scope = InputEvidenceScope {
        agent_id: agent.clone(),
        identity_incarnation: 1,
    };
    db.transaction(|tx| {
        let identity = crate::types::AgentIdentityRecord::new(
            &agent,
            crate::types::AgentKind::Named,
            crate::types::AgentVisibility::Public,
            crate::types::AgentOwnership::SelfOwned,
            crate::types::AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &identity)?;
        let payload: String = tx.query_row(
            "SELECT payload_json FROM messages WHERE evidence_id='message-a'",
            [],
            |r| r.get(0),
        )?;
        let message: MessageEnvelope = serde_json::from_str(&payload)?;
        let payload: String = tx.query_row(
            "SELECT payload_json FROM turn_records WHERE turn_id=?1",
            [&turn_id],
            |r| r.get(0),
        )?;
        let turn: TurnRecord = serde_json::from_str(&payload)?;
        let protocol = load_state_unchecked_tx(tx, &agent)?;
        register_committed_input_evidence_tx(
            tx,
            &scope,
            &[
                Fact::Message(message),
                Fact::Turn(turn),
                Fact::Attempt(protocol.attempts[&attempt_id].clone()),
            ],
        )?;
        Ok(())
    })?;
    db.prepare_turn_settlement_repair(Some(&plan_path), Some(&agent), Some(&turn_id), 10, |_| {})?;
    let missing_authority = db
        .apply_turn_settlement_repair_plan(&plan_path, None, 10, |_| {})
        .unwrap_err();
    assert!(
        missing_authority
            .downcast_ref::<crate::runtime_db::NeedsOfflineInputMaintenance>()
            .is_some(),
        "{missing_authority:#}"
    );
    assert!(db
        .turn_records()
        .by_id(Some(&agent), &turn_id)?
        .unwrap()
        .terminal
        .is_none());
    let path = directory.path().join("runtime-maintenance.lock");
    let lease = crate::runtime_db::RuntimeDbLock::try_lock(&path)?;
    let authority = crate::runtime_db::OfflineInputMaintenance::for_database(&db, &lease, &path)?;
    let report = db.apply_turn_settlement_repair_plan_with_maintenance(
        &plan_path,
        None,
        10,
        |_| {},
        &authority,
    )?;
    assert_eq!(report.repaired_turns, 1);
    db.transaction(|tx| {
        for key in [
            Key::new(Family::Message, "message-a"),
            Key::new(Family::Turn, &turn_id),
            Key::new(Family::Attempt, &attempt_id),
        ] {
            validate_existing_input_evidence_tx(tx, &scope, &key)?;
        }
        let protocol = load_state_unchecked_tx(tx, &agent)?;
        let outcome = protocol.attempts[&attempt_id]
            .terminal_outcome_id
            .as_ref()
            .unwrap();
        validate_existing_input_evidence_tx(tx, &scope, &Key::new(Family::Outcome, outcome))
    })?;
    Ok(())
}

#[test]
fn turn_settlement_repair_is_dry_run_fenced_and_idempotent() -> Result<()> {
    let (_dir, db, plan_path) = fixture()?;
    let (agent_id, turn_id, attempt_id) = seed_orphaned_turn(&db)?;

    let report = db.prepare_turn_settlement_repair(
        Some(&plan_path),
        Some(&agent_id),
        Some(&turn_id),
        20,
        |_| {},
    )?;
    assert!(!report.apply);
    assert_eq!(report.scanned_turns, 1);
    assert_eq!(report.repairable_turns, 1);
    assert_eq!(
        db.queue_entries()
            .latest("message-a")?
            .expect("queue entry")
            .status,
        QueueEntryStatus::Dequeued
    );
    assert!(db
        .turn_records()
        .by_id(Some(&agent_id), &turn_id)?
        .expect("turn")
        .terminal
        .is_none());

    db.preflight_turn_settlement_repair_plan(&plan_path)?;
    let backup_path = db.create_turn_settlement_repair_backup()?;
    assert!(backup_path.is_file());
    let applied =
        db.apply_turn_settlement_repair_plan(&plan_path, Some(backup_path.clone()), 20, |_| {})?;
    assert_eq!(applied.repaired_turns, 1);
    assert_eq!(applied.already_settled_turns, 0);
    assert_eq!(applied.backup_path.as_deref(), Some(backup_path.as_path()));
    let turn = db
        .turn_records()
        .by_id(Some(&agent_id), &turn_id)?
        .expect("turn");
    let terminal = turn.terminal.as_ref().expect("terminal");
    assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
    assert_eq!(terminal.no_brief_reason, None);
    assert_eq!(turn.produced_brief_ids, vec!["brief-result-a"]);
    assert_eq!(turn.completed_work_item_ids, vec!["work-completed-a"]);
    assert_eq!(
        db.queue_entries()
            .latest("message-a")?
            .expect("queue entry")
            .status,
        QueueEntryStatus::Interrupted
    );
    let protocol = db.transaction(|tx| load_state_unchecked_tx(tx, &agent_id))?;
    assert_eq!(
        protocol.attempts[&attempt_id].state,
        ExecutionAttemptState::Interrupted
    );
    assert!(protocol.attempts[&attempt_id].terminal_outcome_id.is_some());
    let agent_state = db.agent_states().latest(&agent_id)?.expect("agent state");
    assert_eq!(agent_state.status, AgentStatus::AwakeIdle);
    assert!(agent_state.current_turn_id.is_none());
    assert!(agent_state.current_execution_binding.is_none());
    assert!(db
        .evidence()
        .tool_execution_by_id(&agent_id, "tool-wait-a")?
        .is_some());
    assert!(db
        .evidence()
        .brief_by_id(&agent_id, "brief-result-a")?
        .is_some());

    let repeated = db.apply_turn_settlement_repair_plan(&plan_path, None, 20, |_| {})?;
    assert_eq!(repeated.repaired_turns, 0);
    assert_eq!(repeated.already_settled_turns, 1);
    Ok(())
}

#[test]
fn turn_settlement_repair_rejects_changed_source_fingerprint() -> Result<()> {
    let (_dir, db, plan_path) = fixture()?;
    let (agent_id, turn_id, _) = seed_orphaned_turn(&db)?;
    db.prepare_turn_settlement_repair(
        Some(&plan_path),
        Some(&agent_id),
        Some(&turn_id),
        20,
        |_| {},
    )?;

    let mut queue = db
        .queue_entries()
        .latest("message-a")?
        .expect("queue entry");
    queue.updated_at = Utc::now() + chrono::Duration::seconds(1);
    db.queue_entries().upsert(&queue)?;

    let error = db
        .apply_turn_settlement_repair_plan(&plan_path, None, 20, |_| {})
        .expect_err("changed source must reject apply");
    assert!(error.to_string().contains("fingerprint changed"));
    assert!(db
        .turn_records()
        .by_id(Some(&agent_id), &turn_id)?
        .expect("turn")
        .terminal
        .is_none());
    Ok(())
}

#[test]
fn turn_settlement_repair_rejects_ambiguous_terminal_evidence() -> Result<()> {
    let (_dir, db, _plan_path) = fixture()?;
    let (agent_id, turn_id, _) = seed_orphaned_turn(&db)?;
    let now = Utc::now();
    db.evidence().append_tool_execution(&ToolExecutionRecord {
        id: "tool-complete-a".into(),
        agent_id: agent_id.clone(),
        work_item_id: Some("work-a".into()),
        turn_index: 7,
        turn_id: Some(turn_id.clone()),
        tool_name: "CompleteWorkItem".into(),
        created_at: now,
        completed_at: Some(now),
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({ "work_item_id": "work-a" }),
        output: serde_json::json!({
            "envelope": {
                "tool_name": "CompleteWorkItem",
                "status": "success",
                "result": {
                    "completion_mode": "bound_execution",
                    "completion_phase": "prepared"
                }
            },
            "is_error": false,
            "should_sleep": true,
            "sleep_duration_ms": null,
            "error": null
        }),
        summary: "completed work item".into(),
        call_binding: None,
        invocation_surface: None,
    })?;

    let report =
        db.prepare_turn_settlement_repair(None, Some(&agent_id), Some(&turn_id), 20, |_| {})?;
    assert_eq!(report.repairable_turns, 0);
    assert_eq!(report.skipped_turns, 1);
    assert!(report.diagnostics[0]
        .reason
        .contains("exact repair requires one"));
    Ok(())
}

#[test]
fn turn_settlement_repair_ignores_nonterminal_successful_tools() -> Result<()> {
    let (_dir, db, _plan_path) = fixture()?;
    let (agent_id, turn_id, _) = seed_orphaned_turn(&db)?;
    let now = Utc::now();
    db.evidence().append_tool_execution(&ToolExecutionRecord {
        id: "tool-detached-complete-a".into(),
        agent_id: agent_id.clone(),
        work_item_id: Some("work-a".into()),
        turn_index: 7,
        turn_id: Some(turn_id.clone()),
        tool_name: "CompleteWorkItem".into(),
        created_at: now,
        completed_at: Some(now),
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({ "work_item_id": "work-a" }),
        output: serde_json::json!({
            "envelope": {
                "tool_name": "CompleteWorkItem",
                "status": "success",
                "result": {
                    "completion_mode": "detached",
                    "completion_phase": "prepared"
                }
            },
            "is_error": false,
            "should_sleep": false,
            "sleep_duration_ms": null,
            "error": null
        }),
        summary: "completed detached work item".into(),
        call_binding: None,
        invocation_surface: None,
    })?;

    let report =
        db.prepare_turn_settlement_repair(None, Some(&agent_id), Some(&turn_id), 20, |_| {})?;
    assert_eq!(report.repairable_turns, 1);
    assert_eq!(report.skipped_turns, 0);
    Ok(())
}

#[test]
fn turn_settlement_repair_rejects_existing_durable_wait() -> Result<()> {
    let (_dir, db, _plan_path) = fixture()?;
    let (agent_id, turn_id, _) = seed_orphaned_turn(&db)?;
    let now = Utc::now();
    db.wait_conditions().upsert(&WaitConditionRecord {
        id: "wait-a".into(),
        agent_id: agent_id.clone(),
        work_item_id: None,
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::External,
        source: Some("WaitFor".into()),
        subject_ref: Some("github:holon-run/holon#3055".into()),
        waiting_for: "reviewer merge".into(),
        wake_sources: Vec::new(),
        continuation: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: Some(turn_id.clone()),
        trigger_message_id: None,
        triggered_at: None,
    })?;

    let report =
        db.prepare_turn_settlement_repair(None, Some(&agent_id), Some(&turn_id), 20, |_| {})?;
    assert_eq!(report.repairable_turns, 0);
    assert_eq!(report.skipped_turns, 1);
    assert!(report.diagnostics[0]
        .reason
        .contains("durable wait evidence"));
    Ok(())
}

#[test]
fn turn_settlement_repair_audits_schema_without_dispatch_checkpoints() -> Result<()> {
    let (dir, db, _) = fixture()?;
    let (agent_id, turn_id, _) = seed_orphaned_turn(&db)?;
    db.connection()?
        .execute_batch("DROP TABLE dispatch_memory_checkpoints;")?;

    let report = RuntimeDb::prepare_turn_settlement_repair_read_only(
        &dir.path().join("runtime.sqlite"),
        None,
        Some(&agent_id),
        Some(&turn_id),
        20,
        |_| {},
    )?;
    assert_eq!(report.scanned_turns, 1);
    assert_eq!(report.repairable_turns, 1);
    assert_eq!(report.skipped_turns, 0);
    Ok(())
}

#[test]
fn turn_settlement_repair_openers_do_not_create_or_migrate_database() -> Result<()> {
    let dir = tempdir()?;
    let db_path = dir.path().join("legacy.db");
    let lock_path = dir.path().join("legacy.lock");
    Connection::open(&db_path)?.execute_batch("CREATE TABLE sentinel (id INTEGER);")?;

    let error =
        RuntimeDb::prepare_turn_settlement_repair_read_only(&db_path, None, None, None, 20, |_| {})
            .expect_err("audit must reject an incompatible database");
    let error = format!("{error:#}");
    assert!(error.contains("no such table: schema_migrations"));
    assert!(!error.contains("attempt to write a readonly database"));
    let connection = Connection::open(&db_path)?;
    let migration_table_count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'schema_migrations'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(migration_table_count, 0);
    drop(connection);

    RuntimeDb::open_for_turn_settlement_repair(&db_path, &lock_path)
        .expect_err("apply opener must reject an incompatible database");
    let connection = Connection::open(&db_path)?;
    let migration_table_count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'schema_migrations'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(migration_table_count, 0);
    Ok(())
}

#[test]
fn turn_settlement_repair_rejects_newer_agent_execution_binding() -> Result<()> {
    let (_dir, db, plan_path) = fixture()?;
    let (agent_id, turn_id, attempt_id) = seed_orphaned_turn(&db)?;
    db.prepare_turn_settlement_repair(
        Some(&plan_path),
        Some(&agent_id),
        Some(&turn_id),
        20,
        |_| {},
    )?;

    let mut agent_state = db.agent_states().latest(&agent_id)?.expect("agent state");
    agent_state.current_execution_binding = Some(WorkItemExecutionBinding {
        activation_id: Some("activation-new".into()),
        admission_provenance: None,
        source_message_id: "message-new".into(),
        turn_id: "turn-new".into(),
        owner: Some(TurnOwner::Conversation {
            interaction_id: "interaction-new".into(),
        }),
        work_item_id: None,
        claimed_work_revision: None,
    });
    db.agent_states().upsert_for_fixture(&agent_state)?;

    let error = db
        .apply_turn_settlement_repair_plan(&plan_path, None, 20, |_| {})
        .expect_err("agent state fingerprint change must reject stale plan");
    assert!(error.to_string().contains("source changed"));

    let replacement_plan = plan_path.with_file_name("replacement-plan.json");
    let report = db.prepare_turn_settlement_repair(
        Some(&replacement_plan),
        Some(&agent_id),
        Some(&turn_id),
        20,
        |_| {},
    )?;
    assert_eq!(report.repairable_turns, 0);
    assert_eq!(report.skipped_turns, 1);
    assert!(report.diagnostics[0]
        .reason
        .contains("different turn; manual review is required"));

    let agent_state = db.agent_states().latest(&agent_id)?.expect("agent state");
    assert_eq!(
        agent_state
            .current_execution_binding
            .as_ref()
            .map(|binding| binding.turn_id.as_str()),
        Some("turn-new")
    );
    assert_eq!(
        agent_state.current_turn_id.as_deref(),
        Some(turn_id.as_str())
    );
    assert!(db
        .turn_records()
        .by_id(Some(&agent_id), &turn_id)?
        .expect("turn")
        .terminal
        .is_none());
    assert_eq!(
        db.queue_entries()
            .latest("message-a")?
            .expect("queue entry")
            .status,
        QueueEntryStatus::Dequeued
    );
    let protocol = db.transaction(|tx| load_state_unchecked_tx(tx, &agent_id))?;
    assert_eq!(
        protocol.attempts[&attempt_id].state,
        ExecutionAttemptState::Open
    );
    Ok(())
}
