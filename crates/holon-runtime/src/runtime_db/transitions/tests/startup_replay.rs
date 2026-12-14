use super::super::startup_recovery::StartupTerminalLookups;
use super::startup_claims::seed_startup_recovery_history;
use super::startup_claims::startup_recovery_snapshot;
use super::*;
#[test]
fn startup_recovery_settles_open_execution_attempts() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    db.agent_identities().upsert(&AgentIdentityRecord::new(
        "agent-a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))?;
    let transition =
        execution_admission("message-execution", "attempt-execution", "work-execution");
    let now = Utc::now();
    let commit = db.transitions().commit_queue_with_execution_protocol(
        &QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: "message-execution".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        },
        &transition,
    )?;
    assert!(commit.applied);
    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("admission state");
    assert_eq!(
        state.attempts["attempt-execution"].state,
        ExecutionAttemptState::Open
    );

    // Guard the failure mode being fixed: while the restart-interrupted
    // attempt stays open, the domain rejects any later admission for the
    // agent with a non-retryable protocol error.
    let blocked = execution_admission("message-blocked", "attempt-blocked", "work-execution");
    let blocked_command = match &blocked.commands[0] {
        ExecutionProtocolCommand::Admit(command) => command.as_ref().clone(),
        other => panic!("expected admit command, got {other:?}"),
    };
    let rejection = crate::domain::execution_protocol::admit_execution(&state, &blocked_command)
        .expect_err("open attempt must block later admissions before recovery");
    assert!(rejection.contains("already owns an open execution attempt"));

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_turns, 0);
    assert_eq!(report.interrupted_execution_attempts, 1);

    assert_eq!(report.recovered_execution_agent_ids, vec!["agent-a"]);

    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("recovered state");
    assert_eq!(
        state.attempts["attempt-execution"].state,
        ExecutionAttemptState::Interrupted
    );
    match &state.work_items["work-execution"].state {
        WorkItemExecutionState::Runnable { recovery_ref, .. } => {
            assert_eq!(recovery_ref.as_deref(), Some("interrupted"));
        }
        other => panic!("recovered work item should be runnable, got {other:?}"),
    }

    // After recovery the same admission passes the domain guard once the
    // scheduling generation fence matches the interrupted hand-off.
    let unblocked = execution_admission("message-blocked", "attempt-blocked", "work-execution");
    let mut unblocked_command = match &unblocked.commands[0] {
        ExecutionProtocolCommand::Admit(command) => command.as_ref().clone(),
        other => panic!("expected admit command, got {other:?}"),
    };
    unblocked_command
        .attempt
        .admitted_fences
        .work_item_generation = Some(2);
    crate::domain::execution_protocol::admit_execution(&state, &unblocked_command)
        .expect("admission must succeed after startup recovery settles the open attempt");

    // Recovery is idempotent: a second run settles nothing new.
    let repeated = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(repeated.interrupted_execution_attempts, 0);
    assert!(repeated.recovered_execution_agent_ids.is_empty());
    let recovery_audits = db
        .audit_events()
        .recent(Some("agent-a"), 10)?
        .iter()
        .filter(|event| event.kind == "startup_interrupted_execution_attempt_recovered")
        .count();
    assert_eq!(recovery_audits, 1);
    Ok(())
}

pub(super) fn poisoned_replay_turn(turn_id: &str, terminal_kind: TurnTerminalKind) -> TurnRecord {
    let now = Utc::now();
    let mut turn = TurnRecord::new("agent-a", turn_id, 2);
    turn.created_at = now;
    turn.current_work_item_id = Some("work-execution".into());
    turn.trigger = Some(crate::types::TurnTriggerSummary {
        message_id: Some("message-execution".into()),
        kind: crate::types::MessageKind::OperatorPrompt,
        origin: crate::types::MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        authority_class: AuthorityClass::OperatorInstruction,
        priority: Priority::Normal,
        trigger_kind: None,
        task_id: None,
    });
    turn.input_message_ids = vec!["message-execution".into()];
    let mut batch = crate::types::LiveInputBatchRecord {
        activation_id: "attempt-execution".into(),
        safe_point: crate::types::LiveInputSafePoint::new("attempt-execution", 1),
        cutoff: now,
        max_items: 8,
        max_bytes: 24 * 1024,
        rendered_bytes: 0,
        result_identities: vec!["result:task-execution:1".into()],
        ordinary_message_ids: Vec::new(),
        items: vec![crate::types::IdleInputBatchItem {
            message_id: "message-execution".into(),
            source_ref: "message:message-execution".into(),
            rendered: String::new(),
        }],
    };
    batch.rendered_bytes = batch.rendered_text().len();
    turn.live_input_batches.push(batch);
    turn.terminal = Some(TurnTerminalSummary {
        kind: terminal_kind,
        reason: Some("fixture_terminal".into()),
        no_brief_reason: None,
        completed_at: now,
        duration_ms: 5,
    });
    turn
}

/// Run with HOLON_LIB_TEST_SHARD=b cargo test --lib startup_recovery_history_cost
/// -- --ignored --nocapture. Counts SQLite work in the actual recovery transaction.
#[test]
#[ignore = "synthetic startup recovery baseline"]
fn startup_recovery_history_cost() -> Result<()> {
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_test_writer()
        .finish();
    let dispatch = tracing::Dispatch::new(subscriber);
    tracing::dispatcher::with_default(&dispatch, || {
        for candidates in [0, 3] {
            for (turns, interrupted) in [(256, 8), (16_384, 8), (16_384, 128)] {
                let (_dir, db) = runtime_db()?;
                seed_startup_recovery_history(&db, turns, interrupted, candidates)?;
                let ticks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                db.writer
                    .connection_mutex()
                    .lock()
                    .unwrap()
                    .progress_handler(
                        100,
                        Some({
                            let ticks = ticks.clone();
                            move || {
                                ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                false
                            }
                        }),
                    );
                let result = db.recover_interrupted_runtime_state_at_startup();
                db.writer
                    .connection_mutex()
                    .lock()
                    .unwrap()
                    .progress_handler(0, None::<fn() -> bool>);
                let report = result?;
                assert_eq!(report.interrupted_attempts_finalized, candidates);
                assert_eq!(report.queue_entries_changed, candidates);
                assert_eq!(
                    report.interrupted_execution_attempts,
                    usize::from(candidates > 0)
                );
                let vm_steps = ticks.load(std::sync::atomic::Ordering::Relaxed) * 100;
                // At most two Turn walks per affected Agent, even with
                // many interrupted attempts. Keep the bound independent of wall time.
                let step_bound = 32_000 + turns * 80 + (interrupted + candidates) * 1_000;
                assert!(
                    vm_steps < step_bound,
                    "{vm_steps} steps exceeds {step_bound}"
                );
                println!(
                    "startup_recovery_history turns={turns} interrupted={interrupted} \
                         candidates={candidates} vm_steps_rounded_down={vm_steps}"
                );
                let repeated = db.recover_interrupted_runtime_state_at_startup()?;
                assert_eq!(repeated.interrupted_attempts_finalized, 0);
                assert_eq!(repeated.queue_entries_changed, 0);
            }
        }
        Ok(())
    })
}

#[test]
fn startup_terminal_lookup_uses_trigger_index_and_excludes_interrupted() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    db.transaction(|tx| {
        let now = Utc::now();
        for (agent, id, kind, offset, trigger) in [
            ("agent-a", "t-z", TurnTerminalKind::Aborted, 0, "source"),
            ("agent-a", "t-a", TurnTerminalKind::Completed, 0, "source"),
            (
                "agent-a",
                "t-mid",
                TurnTerminalKind::Interrupted,
                1,
                "source",
            ),
            (
                "agent-b",
                "t-other-agent",
                TurnTerminalKind::Aborted,
                2,
                "source",
            ),
            (
                "agent-a",
                "t-other-trigger",
                TurnTerminalKind::Aborted,
                2,
                "different",
            ),
        ] {
            let mut turn = active_turn(agent, id, 1, Some(trigger), now);
            turn.terminal = Some(TurnTerminalSummary {
                kind,
                reason: None,
                no_brief_reason: None,
                completed_at: now + chrono::Duration::seconds(offset),
                duration_ms: 1,
            });
            upsert_turn_record_tx(tx, &turn)?;
        }
        let mut lookups = StartupTerminalLookups::default();
        assert_eq!(
            lookups.lookup(tx, "agent-a", "source")?,
            Some(QueueEntryStatus::Processed)
        );
        assert_eq!(
            lookups.lookup(tx, "agent-b", "source")?,
            Some(QueueEntryStatus::Aborted)
        );
        assert_eq!(lookups.lookup(tx, "agent-a", "missing")?, None);
        let plan = tx.query_row(
            &format!("EXPLAIN QUERY PLAN {}", StartupTerminalLookups::SQL),
            ["agent-a", "source"],
            |row| row.get::<_, String>(3),
        )?;
        assert!(
            plan.contains("idx_turn_records_startup_terminal_source"),
            "{plan}"
        );
        Ok(())
    })
}

#[test]
fn startup_recovery_requires_unique_attachment_before_checking_terminal() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_startup_recovery_history(&db, 0, 0, 3)?;
    db.transaction(|tx| {
        // Even a second Turn with a different source and an Interrupted
        // terminal makes the raw attachment ambiguous.
        let mut duplicate = poisoned_replay_turn("duplicate", TurnTerminalKind::Interrupted);
        duplicate.live_input_batches[0].activation_id = "attempt-00000".into();
        upsert_turn_record_tx(tx, &duplicate)?;

        let payload: String = tx.query_row(
            "SELECT payload_json FROM turn_records WHERE turn_id = 'attached-00001'",
            [],
            |row| row.get(0),
        )?;
        let mut idle: TurnRecord = serde_json::from_str(&payload)?;
        let batch = idle.live_input_batches.remove(0);
        idle.idle_input_batch = Some(crate::types::IdleInputBatchRecord {
            activation_id: Some(batch.activation_id),
            anchor_message_id: batch.items[0].message_id.clone(),
            sender_agent_id: "sender".into(),
            cutoff: batch.cutoff,
            max_items: batch.max_items,
            max_bytes: batch.max_bytes,
            rendered_bytes: batch.rendered_bytes,
            items: batch.items,
        });
        upsert_turn_record_tx(tx, &idle)?;
        Ok(())
    })?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_attempts_finalized, 2);
    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("recovered partition");
    assert_eq!(
        state.attempts["attempt-00000"].state,
        ExecutionAttemptState::Interrupted
    );
    assert_eq!(
        state.attempts["attempt-00001"].state,
        ExecutionAttemptState::Settled
    );
    assert_eq!(
        state.attempts["attempt-00002"].state,
        ExecutionAttemptState::Settled
    );
    assert_eq!(
        db.recover_interrupted_runtime_state_at_startup()?
            .interrupted_attempts_finalized,
        0
    );
    Ok(())
}

fn insert_admitted_replay_settlement(
    db: &RuntimeDb,
    now: chrono::DateTime<Utc>,
    message_id: &str,
    next_recheck_at: Option<chrono::DateTime<Utc>>,
) -> Result<()> {
    let record = crate::runtime_db::task_result_settlement::TaskResultSettlementRecord {
        source_projection: None,
        reply_projection: None,
        result_identity: "result:task-execution:1".into(),
        agent_id: "agent-a".into(),
        task_id: "task-execution".into(),
        message_id: message_id.into(),
        work_item_id: Some("work-execution".into()),
        rejoin_generation: 1,
        source: crate::domain::execution_protocol::TaskRejoinSource::ParentTurn {
            parent_turn_id: "turn-parent".into(),
        },
        task_status: "completed".into(),
        state: crate::runtime_db::task_result_settlement::TaskResultSettlementState::CallerAdmitted,
        activation_id: Some("attempt-execution".into()),
        disposition: None,
        created_at: now,
        updated_at: now,
        admitted_at: Some(now),
        settled_at: None,
        deferred_reason: None,
        deferred_at: None,
        next_recheck_at,
        recovery_epoch: 0,
        recovery_attempts: 0,
        last_recovery_root_attempt_id: None,
        last_recovery_admitted_at: None,
        recovery_paused_at: None,
        recovery_diagnostic_at: None,
    };
    db.transaction(|tx| {
        let payload = serde_json::to_string(&record)?;
        tx.execute(
            "INSERT INTO task_result_settlements (
                   result_identity, agent_id, task_id, message_id, work_item_id,
                   rejoin_generation, parent_turn_id, state, activation_id, disposition,
                   created_at, updated_at, admitted_at, settled_at,
                   deferred_reason, deferred_at, next_recheck_at, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            rusqlite::params![
                record.result_identity,
                record.agent_id,
                record.task_id,
                record.message_id,
                record.work_item_id,
                record.rejoin_generation,
                record.source.parent_turn_id().unwrap(),
                "caller_admitted",
                record.activation_id,
                record.disposition.map(crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition::as_str),
                now.to_rfc3339(),
                now.to_rfc3339(),
                now.to_rfc3339(),
                record.settled_at.map(|at| at.to_rfc3339()),
                record.deferred_reason,
                record.deferred_at.map(|at| at.to_rfc3339()),
                record.next_recheck_at.map(|at| at.to_rfc3339()),
                payload,
            ],
        )?;
        Ok(())
    })?;
    Ok(())
}

#[test]
fn startup_finalization_keeps_qualified_execution_source_in_sync() -> Result<()> {
    startup_finalization_input_case(false, true)
}

#[test]
fn startup_interrupt_then_finalize_publishes_only_final_input_facts() -> Result<()> {
    startup_finalization_input_case(true, true)
}

#[test]
fn startup_finalization_does_not_qualify_untracked_history() -> Result<()> {
    startup_finalization_input_case(false, false)
}

fn startup_finalization_input_case(initially_open: bool, qualify_attempt: bool) -> Result<()> {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key,
    };
    use crate::runtime_db::input_evidence_snapshot::{
        legacy_recovery::ExclusiveStartupInputRecovery, register_committed_input_evidence_tx,
        validate_existing_input_evidence_tx, CanonicalInputEvidence as Fact,
    };
    let (dir, db) = runtime_db()?;
    let scope = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    };
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    db.agent_identities().upsert(&active_agent("agent-a"))?;
    db.transaction(|tx| {
        let mut message = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::OperatorPrompt,
            crate::types::MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            crate::types::MessageBody::Text {
                text: "synthetic startup input".into(),
            },
        );
        message.id = "message-execution".into();
        message.turn_id = Some("turn-execution".into());
        let message = append_message_tx(tx, &message)?.0;
        let mut turn = poisoned_replay_turn("turn-execution", TurnTerminalKind::Aborted);
        turn.current_work_item_id = None;
        turn.owner = Some(crate::types::TurnOwner::Conversation {
            interaction_id: message.id.clone(),
        });
        upsert_turn_record_tx(tx, &turn)?;
        let mut admission = execution_admission("message-execution", "attempt-execution", "unused");
        admission.bootstrap = Some(ExecutionProtocolState::empty("agent-a"));
        let ExecutionProtocolCommand::Admit(admit) = &mut admission.commands[0] else {
            unreachable!()
        };
        admit.attempt.binding = ExecutionBinding::Conversation {
            interaction_id: message.id.clone(),
        };
        admit.attempt.turn_id = Some(turn.turn_id.clone());
        admit.attempt.admitted_fences.work_item_generation = None;
        admit.attempt.admitted_fences.work_item_source_revision = None;
        if !initially_open {
            admission.commands.push(ExecutionProtocolCommand::Interrupt(
                crate::domain::execution_protocol::InterruptExecution {
                    attempt_id: "attempt-execution".into(),
                    outcome_id: "original-interruption".into(),
                    reason: "synthetic interruption".into(),
                    interrupted_at: Utc::now().to_rfc3339(),
                },
            ));
        }
        let prepared = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            "agent-a",
            admission.bootstrap.as_ref(),
            &admission.commands,
            &[],
            &[],
            &[],
        )?;
        let (_, mut facts) =
            execution_protocol_repository::persist_execution_commands_with_touched_facts_tx(
                tx, prepared,
            )?;
        if !qualify_attempt {
            facts.clear();
        }
        facts.extend([Fact::Message(message), Fact::Turn(turn)]);
        register_committed_input_evidence_tx(tx, &scope, &facts)?;
        Ok(())
    })?;
    let lease_path = dir.path().join("state/runtime-maintenance.lock");
    let lease = crate::runtime_db::RuntimeDbLock::try_lock(&lease_path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    let capability =
        ExclusiveStartupInputRecovery::for_pre_activation_host(&db, &lease, &lease_path, &guard)?;
    let scopes = db.startup_input_recovery_scopes(&["agent-a".into()])?;
    let ledger = crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
        crate::config::StateMemoryLimits::default(),
    )?;
    let before = db.connection()?.query_row("SELECT payload_json FROM execution_protocol_attempts WHERE agent_id='agent-a' AND attempt_id='attempt-execution'", [], |row| row.get::<_, String>(0))?;
    let failed = db.recover_interrupted_runtime_state_at_startup_inner(
        Some(TransitionFaultPoint::BeforeCommit),
        Some(&scopes),
        Some((&capability, &ledger, None)),
        None,
    );
    assert!(format!("{:#}", failed.expect_err("fault must roll back"))
        .contains("injected runtime transition fault"));
    assert_eq!(db.connection()?.query_row("SELECT payload_json FROM execution_protocol_attempts WHERE agent_id='agent-a' AND attempt_id='attempt-execution'", [], |row| row.get::<_, String>(0))?, before);
    let result = db.recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes(
        &scopes,
        &capability,
        &ledger,
        None,
    )?;
    assert_eq!(result.report.interrupted_attempts_finalized, 1);
    db.transaction(|tx| {
        if !qualify_attempt {
            assert!(!crate::runtime_db::input_evidence_snapshot::existing_input_evidence_member_tx(tx, &scope, &Key::new(Family::Attempt, "attempt-execution"))?);
            return Ok(());
        }
        validate_existing_input_evidence_tx(tx, &scope, &Key::new(Family::Attempt, "attempt-execution"))?;
        let state: String = tx.query_row(
            "SELECT lifecycle_state FROM execution_protocol_attempts WHERE agent_id='agent-a' AND identity_incarnation=1 AND attempt_id='attempt-execution'",
            [], |row| row.get(0),
        )?;
        assert_eq!(state, "settled");
        Ok(())
    })?;
    let repeated =
        db.recover_interrupted_runtime_state_at_startup_in_scopes(&scopes, &capability)?;
    assert_eq!(repeated.report.interrupted_attempts_finalized, 0);
    Ok(())
}

#[test]
fn startup_recovery_finalizes_poisoned_interrupted_replay_pair() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    db.agent_identities().upsert(&active_agent("agent-a"))?;
    let now = Utc::now();

    // Production drift shape: an open attempt claims a task-result message
    // whose attached turn already aborted without settling the attempt.
    let admission = execution_admission("message-execution", "attempt-execution", "work-execution");
    db.transitions().commit_queue_with_execution_protocol(
        &QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: "message-execution".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        },
        &admission,
    )?;
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: "message-execution".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    })?;
    db.turn_records().upsert(&poisoned_replay_turn(
        "turn-execution",
        TurnTerminalKind::Aborted,
    ))?;
    insert_admitted_replay_settlement(
        &db,
        now,
        "message-execution",
        Some(now - chrono::Duration::hours(1)),
    )?;

    // One startup both interrupts the open attempt for the aborted source
    // and finalizes the poisoned pair instead of leaving a replay anchor
    // that would hard-fail every later claim (#3607).
    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_execution_attempts, 1);
    assert_eq!(report.interrupted_attempts_finalized, 1);

    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("recovered state");
    assert_eq!(
        state.attempts["attempt-execution"].state,
        ExecutionAttemptState::Settled
    );
    assert_eq!(
        db.queue_entries()
            .latest("message-execution")?
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    let settled = db
        .task_result_settlements()
        .latest_for_message("message-execution")?
        .expect("settlement record");
    assert_eq!(
        settled.state,
        crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
    );
    assert_eq!(
        settled.disposition,
        Some(
            crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition::InterruptedReplaySourceFinal
        )
    );
    let finalized_audits = db
        .audit_events()
        .recent(Some("agent-a"), 20)?
        .iter()
        .filter(|event| event.kind == "startup_interrupted_attempt_finalized")
        .count();
    assert_eq!(finalized_audits, 1);

    // Idempotent: nothing left to finalize on the next restart.
    let repeated = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(repeated.interrupted_attempts_finalized, 0);
    assert_eq!(
        db.task_result_settlements()
            .latest_for_message("message-execution")?
            .unwrap()
            .disposition,
        Some(
            crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition::InterruptedReplaySourceFinal
        )
    );
    Ok(())
}

fn seed_completed_replay_pair(db: &RuntimeDb, now: chrono::DateTime<Utc>) -> Result<()> {
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    db.agent_identities().upsert(&active_agent("agent-a"))?;
    let admission = execution_admission("message-execution", "attempt-execution", "work-execution");
    db.transitions().commit_queue_with_execution_protocol(
        &QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: "message-execution".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        },
        &admission,
    )?;
    // Legacy poison shape: queue entry stuck Interrupted while the
    // attached turn already completed.
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: "message-execution".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Interrupted,
        created_at: now,
        updated_at: now,
    })?;
    db.turn_records().upsert(&poisoned_replay_turn(
        "turn-execution",
        TurnTerminalKind::Completed,
    ))?;
    Ok(())
}

#[test]
fn startup_reconciles_historical_admission_once_across_restarts() -> Result<()> {
    use crate::runtime_db::task_result_settlement::{
        TaskResultSettlementDisposition as Disposition, TaskResultSettlementState as State,
    };
    let (dir, db) = runtime_db()?;
    let now = Utc::now();
    seed_completed_replay_pair(&db, now)?;
    // Reproduce a legacy admission left behind by a finished activation.
    assert_eq!(
        db.recover_interrupted_runtime_state_at_startup()?
            .interrupted_attempts_finalized,
        1
    );
    let result_id = "message-task-result";
    insert_admitted_replay_settlement(&db, now, result_id, None)?;
    let mut parent = TurnRecord::new("agent-a", "turn-parent", 1);
    db.turn_records().upsert(&parent)?;
    assert_eq!(
        db.recover_interrupted_runtime_state_at_startup()?
            .historical_admissions_settled,
        0
    );
    assert_eq!(
        db.task_result_settlements()
            .latest_for_message(result_id)?
            .unwrap()
            .state,
        State::CallerAdmitted
    );
    parent.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Interrupted,
        reason: None,
        no_brief_reason: None,
        completed_at: now,
        duration_ms: 5,
    });
    db.turn_records().upsert(&parent)?;
    // The trigger is processed, but the result itself is still queued.
    let mut source = QueueEntryRecord {
        message_id: result_id.into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    db.queue_entries().upsert(&source)?;
    assert_eq!(
        db.recover_interrupted_runtime_state_at_startup()?
            .historical_admissions_settled,
        0
    );
    source.status = QueueEntryStatus::Dequeued;
    db.queue_entries().upsert(&source)?;
    source.status = QueueEntryStatus::Processed;
    db.queue_entries().upsert(&source)?;
    drop(db);
    for expected in [1, 0] {
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("state/runtime.sqlite"),
            dir.path().join("state/runtime.lock"),
        )?;
        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.historical_admissions_settled, expected);
        let record = db
            .task_result_settlements()
            .latest_for_message(result_id)?
            .unwrap();
        assert_eq!(record.state, State::Settled);
        assert_eq!(record.disposition, Some(Disposition::InvalidOrStale));
        assert!(record.settled_at.is_some());
        let events = db.audit_events().recent(Some("agent-a"), 20)?;
        let mut audits = events
            .iter()
            .filter(|e| e.kind == "startup_historical_admission_settled");
        let audit = audits.next().expect("historical repair audit");
        assert_eq!(audit.data["attempt_id"], "attempt-execution");
        assert_eq!(audit.data["settled_settlements"], 1);
        assert_eq!(
            audit.data["settlement_disposition"],
            Disposition::InvalidOrStale.as_str()
        );
        assert!(audits.next().is_none());
    }
    Ok(())
}

#[test]
fn startup_recovery_finalizes_completed_replay_pair_as_processed() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    seed_completed_replay_pair(&db, now)?;
    insert_admitted_replay_settlement(
        &db,
        now,
        "message-execution",
        Some(now - chrono::Duration::hours(1)),
    )?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_attempts_finalized, 1);
    assert_eq!(
        db.queue_entries()
            .latest("message-execution")?
            .unwrap()
            .status,
        QueueEntryStatus::Processed
    );
    let settled = db
        .task_result_settlements()
        .latest_for_message("message-execution")?
        .expect("settlement record");
    assert_eq!(
        settled.disposition,
        Some(
            crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition::ModelDelivered
        )
    );
    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("recovered state");
    assert_eq!(
        state.attempts["attempt-execution"].state,
        ExecutionAttemptState::Settled
    );
    Ok(())
}

#[test]
fn startup_recovery_interrupts_and_quarantines_retained_claim_without_message() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    db.agent_identities().upsert(&AgentIdentityRecord::new(
        "agent-a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))?;
    // A previous startup interrupted this source, but never consumed it.
    // Its historical terminal marker must not abort the next retained claim.
    db.turn_records().upsert(&active_turn(
        "agent-a",
        "turn-previous-startup",
        1,
        Some("message-execution"),
        Utc::now(),
    ))?;
    assert_eq!(
        db.recover_interrupted_runtime_state_at_startup()?
            .interrupted_turns,
        1
    );
    assert_eq!(
        db.turn_records()
            .by_id(Some("agent-a"), "turn-previous-startup")?
            .expect("historical turn")
            .terminal
            .map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Interrupted)
    );
    let transition = execution_admission(
        "message-execution",
        "activation:message:message-execution",
        "work-execution",
    );
    let now = Utc::now();
    let commit = db.transitions().commit_queue_with_execution_protocol(
        &QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: "message-execution".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        },
        &transition,
    )?;
    assert!(commit.applied);
    let claimed = db.transitions().commit_queue_with_execution_protocol(
        &QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Claim,
            mutation: QueueMutation::Consume(QueueEntryRecord {
                message_id: "message-execution".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Dequeued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        },
        &ExecutionProtocolTransition::default(),
    )?;
    assert!(claimed.applied);

    let before = startup_recovery_snapshot(&db)?;
    for fault in [
        TransitionFaultPoint::AfterValidation,
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::AfterAuditWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        db.recover_interrupted_runtime_state_at_startup_with_fault(Some(fault))
            .unwrap_err();
        assert_eq!(startup_recovery_snapshot(&db)?, before);
    }
    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_execution_attempts, 1);
    assert_eq!(report.recovered_execution_agent_ids, vec!["agent-a"]);
    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("admission state");
    assert_eq!(
        state.attempts["activation:message:message-execution"].state,
        ExecutionAttemptState::Interrupted
    );
    assert_eq!(
        db.queue_entries().latest_all()?[0].status,
        QueueEntryStatus::Quarantined
    );
    let after = startup_recovery_snapshot(&db)?;
    assert_eq!(
        db.recover_interrupted_runtime_state_at_startup()?
            .interrupted_execution_attempts,
        0
    );
    assert_eq!(startup_recovery_snapshot(&db)?, after);
    Ok(())
}
