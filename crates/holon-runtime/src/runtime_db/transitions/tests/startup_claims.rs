use super::startup_replay::poisoned_replay_turn;
use super::*;
pub(super) fn startup_recovery_snapshot(db: &RuntimeDb) -> Result<Vec<Vec<String>>> {
    db.transaction(|tx| {
        let mut snapshot = Vec::new();
        for table in [
            "queue_entries", "turn_records", "execution_protocol_attempts",
            "execution_protocol_work_items", "execution_protocol_outcomes",
            "agent_message_deliveries", "messages", "tasks", "wait_conditions", "work_items",
        ] {
            let mut statement = tx.prepare(&format!("SELECT payload_json FROM {table} ORDER BY payload_json"))?;
            snapshot.push(statement.query_map([], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?);
        }
        let mut audit = tx.prepare("SELECT audit_event_id || data_json FROM audit_events ORDER BY audit_event_id")?;
        snapshot.push(audit.query_map([], |row| row.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?);
        let mut statement = tx.prepare(
            "SELECT command_kind || command_identity || payload_hash || references_json
                 FROM execution_protocol_command_results ORDER BY agent_id, command_kind, command_identity",
        )?;
        snapshot.push(statement.query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?);
        Ok(snapshot)
    })
}

#[test]
fn startup_recovery_sweeps_all_agents_without_turn_claim_or_work_item() -> Result<()> {
    let (dir, db) = runtime_db()?;
    for agent_id in ["agent-a", "agent-b", "agent-c"] {
        let mut admission = execution_admission("message", "attempt", "work");
        let ExecutionProtocolCommand::Admit(command) = &mut admission.commands[0] else {
            unreachable!()
        };
        command.attempt.agent_id = agent_id.into();
        command.attempt.binding = ExecutionBinding::AgentLifecycle {
            agent_id: agent_id.into(),
        };
        command.attempt.admitted_fences.work_item_source_revision = None;
        command.attempt.admitted_fences.work_item_generation = None;
        let state = crate::domain::execution_protocol::admit_execution(
            &ExecutionProtocolState::empty(agent_id),
            command,
        )
        .map_err(anyhow::Error::msg)?
        .state;
        db.transaction(|tx| persist_state_tx(tx, &state))?;
    }
    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_execution_attempts, 3);
    assert_eq!(
        report.recovered_execution_agent_ids,
        vec!["agent-a", "agent-b", "agent-c"]
    );
    assert_eq!(report.interrupted_turns, 0);
    assert_eq!(report.queue_entries_changed, 0);
    let after = startup_recovery_snapshot(&db)?;
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    assert_eq!(
        reopened
            .recover_interrupted_runtime_state_at_startup()?
            .interrupted_execution_attempts,
        0
    );
    assert_eq!(startup_recovery_snapshot(&reopened)?, after);
    Ok(())
}

#[test]
fn startup_recovery_exact_task_result_claims_are_atomic_and_bounded() -> Result<()> {
    for case in [
        "equal",
        "advanced",
        "cancelled",
        "missing_wait",
        "ambiguous_wait",
        "missing_task",
        "missing_work",
        "bounded",
        "terminal",
    ] {
        let (dir, db) = runtime_db()?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        let mut result = message("result-startup");
        result.kind = crate::types::MessageKind::TaskResult;
        result.origin = crate::types::MessageOrigin::Task {
            task_id: "task-startup".into(),
        };
        result.authority_class = AuthorityClass::RuntimeInstruction;
        result.admission_context = Some(crate::types::AdmissionContext::RuntimeOwned);
        result.delivery_surface = Some(crate::types::MessageDeliverySurface::TaskRejoin);
        result.task_id = Some("task-startup".into());
        result.work_item_id = Some("work-startup".into());
        let mut task_record = task("task-startup", TaskStatus::Completed);
        task_record.work_item_id = result.work_item_id.clone();
        task_record.parent_message_id = Some(result.id.clone());
        task_record.detail = Some(serde_json::json!({
            "rejoin_obligation_id": "task-startup", "rejoin_generation": 1, "parent_turn_id": "parent-turn"
        }));
        let mut work = work_item("work-startup");
        work.revision = if case == "advanced" { 2 } else { 1 };
        let mut wait = wait_condition("wait-startup", "work-startup", "task-startup");
        wait.status = if case == "cancelled" {
            WaitConditionStatus::Cancelled
        } else {
            WaitConditionStatus::Resolved
        };
        wait.trigger_message_id = Some(result.id.clone());
        let mut admission = execution_admission(
            &result.id,
            "activation:message:result-startup",
            "work-startup",
        );
        let ExecutionProtocolCommand::Admit(command) = &mut admission.commands[0] else {
            unreachable!()
        };
        command.attempt.source.identity = ExecutionSourceIdentity::TaskResult {
            task_id: "task-startup".into(),
            result_message_id: result.id.clone(),
        };
        command.attempt.admitted_fences.rejoin =
            Some(task_record.rejoin_fence().map_err(anyhow::Error::msg)?);
        let state = crate::domain::execution_protocol::admit_execution(
            admission.bootstrap.as_ref().unwrap(),
            command,
        )
        .map_err(anyhow::Error::msg)?
        .state;
        db.transaction(|tx| {
            persist_state_tx(tx, &state)?;
            append_message_tx(tx, &result)?;
            if case != "missing_task" {
                upsert_task_tx(tx, &task_record)?;
            }
            if case != "missing_work" {
                let mut initial = work.clone();
                initial.revision = 1;
                insert_new_work_item_tx(tx, &initial)?;
                if work.revision > 1 {
                    update_expected_work_item_tx(tx, &work, 1)?;
                }
            }
            if case != "missing_wait" {
                upsert_wait_condition_tx(tx, &wait)?;
            }
            if case == "ambiguous_wait" {
                let mut second = wait.clone();
                second.id = "wait-other".into();
                second.trigger_message_id = None;
                upsert_wait_condition_tx(tx, &second)?;
                // Simulate contradictory legacy payload facts without weakening
                // the canonical unique trigger index.
                second.trigger_message_id = Some(result.id.clone());
                tx.execute(
                    "UPDATE wait_conditions SET payload_json = ?1 WHERE wait_condition_id = ?2",
                    params![serde_json::to_string(&second)?, second.id],
                )?;
            }
            if case == "bounded" {
                // A valid predecessor makes this an already-replayed exact result.
                let next = crate::domain::execution_protocol::interrupt_execution(
                    &state,
                    &crate::domain::execution_protocol::InterruptExecution {
                        attempt_id: "activation:message:result-startup".into(),
                        outcome_id: "outcome:prior".into(),
                        reason: "prior interruption".into(),
                        interrupted_at: Utc::now().to_rfc3339(),
                    },
                )
                .map_err(anyhow::Error::msg)?
                .state;
                let mut leaf = state.attempts["activation:message:result-startup"].clone();
                leaf.attempt_id = "activation:recovered:result-startup".into();
                leaf.recovery_of_attempt_id = Some("activation:message:result-startup".into());
                leaf.admitted_fences.work_item_generation = Some(2);
                let next = crate::domain::execution_protocol::admit_execution(
                    &next,
                    &AdmitExecution { attempt: leaf },
                )
                .map_err(anyhow::Error::msg)?
                .state;
                persist_state_tx(tx, &next)?;
            }
            upsert_queue_entry_tx(
                tx,
                &QueueEntryRecord {
                    message_id: result.id.clone(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Dequeued,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
            )?;
            if case == "terminal" {
                let mut turn = active_turn(
                    "agent-a",
                    "terminal-startup",
                    1,
                    Some(&result.id),
                    Utc::now(),
                );
                turn.terminal = Some(TurnTerminalSummary {
                    kind: TurnTerminalKind::Completed,
                    reason: None,
                    duration_ms: 0,
                    no_brief_reason: None,
                    completed_at: Utc::now(),
                });
                upsert_turn_record_tx(tx, &turn)?;
            }
            Ok(())
        })?;
        let before = startup_recovery_snapshot(&db)?;
        for fault in [
            TransitionFaultPoint::AfterValidation,
            TransitionFaultPoint::AfterCanonicalWrites,
            TransitionFaultPoint::AfterAuditWrites,
            TransitionFaultPoint::BeforeCommit,
        ] {
            db.recover_interrupted_runtime_state_at_startup_with_fault(Some(fault))
                .unwrap_err();
            assert_eq!(startup_recovery_snapshot(&db)?, before, "{case}: {fault:?}");
        }
        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_execution_attempts, 1, "{case}");
        let recovered = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .unwrap();
        assert!(recovered.open_attempt().is_none(), "{case}");
        if matches!(case, "equal" | "advanced") {
            assert_eq!(
                recovered.work_items["work-startup"].generation(),
                2,
                "{case}"
            );
            assert_eq!(
                recovered.work_items["work-startup"].source_revision, work.revision,
                "{case}"
            );
            let kind = if case == "equal" {
                "recover_unadvanced_task_result_claim"
            } else {
                "recover_interrupted_task_result_claim"
            };
            let count = db.transaction(|tx| Ok(tx.query_row(
                "SELECT COUNT(*) FROM execution_protocol_command_results WHERE agent_id = 'agent-a' AND command_kind = ?1",
                [kind], |row| row.get::<_, i64>(0),
            )?))?;
            assert_eq!(count, 1, "{case}");
        }
        let expected = match case {
            "equal" | "advanced" => QueueEntryStatus::Queued,
            "terminal" => QueueEntryStatus::Processed,
            _ => QueueEntryStatus::Quarantined,
        };
        assert_eq!(
            db.queue_entries().latest_all()?[0].status,
            expected,
            "{case}"
        );
        let after = startup_recovery_snapshot(&db)?;
        drop(db);
        let reopened = RuntimeDb::open_and_migrate(
            dir.path().join("state/runtime.sqlite"),
            dir.path().join("state/runtime.lock"),
        )?;
        assert_eq!(
            reopened
                .recover_interrupted_runtime_state_at_startup()?
                .interrupted_execution_attempts,
            0
        );
        assert_eq!(startup_recovery_snapshot(&reopened)?, after, "{case}");
    }
    Ok(())
}

pub(super) fn seed_startup_recovery_history(
    db: &RuntimeDb,
    turns: usize,
    interrupted: usize,
    candidates: usize,
) -> Result<()> {
    db.agent_identities().upsert(&active_agent("agent-a"))?;
    db.transaction(|tx| {
        let now = Utc::now();
        let mut unrelated = poisoned_replay_turn("unrelated-turn", TurnTerminalKind::Completed);
        unrelated.live_input_batches[0].activation_id = "unrelated-activation".into();
        for index in 0..turns {
            unrelated.turn_id = format!("history-{index}");
            unrelated.turn_index = index as u64 + 1;
            unrelated.trigger.as_mut().unwrap().message_id = Some(format!("older-{index}"));
            upsert_turn_record_tx(tx, &unrelated)?;
        }

        let mut state = ExecutionProtocolState::empty("agent-a");
        for index in 0..(interrupted + candidates) {
            let id = format!("attempt-{index:05}");
            let message = format!("source-{index:05}");
            let mut admission = execution_admission(&message, &id, "work-execution");
            let ExecutionProtocolCommand::Admit(admit) = admission.commands.remove(0) else {
                unreachable!()
            };
            let mut attempt = admit.attempt;
            let needs_repair = index >= interrupted;
            let is_open = needs_repair && index + 1 == interrupted + candidates;
            let mut turn = poisoned_replay_turn(
                &format!("attached-{index:05}"),
                if needs_repair {
                    TurnTerminalKind::Aborted
                } else {
                    TurnTerminalKind::Interrupted
                },
            );
            turn.turn_index = (turns + index + 1) as u64;
            turn.trigger.as_mut().unwrap().message_id = Some(message.clone());
            turn.input_message_ids = vec![message.clone()];
            let batch = &mut turn.live_input_batches[0];
            batch.activation_id = id.clone();
            batch.safe_point = crate::types::LiveInputSafePoint::new(&id, 1);
            batch.items[0].message_id = message.clone();
            batch.items[0].source_ref = format!("message:{message}");
            upsert_turn_record_tx(tx, &turn)?;
            if is_open {
                state.work_items.insert(
                    "work-execution".into(),
                    WorkItemExecutionRecord {
                        source_revision: 1,
                        state: WorkItemExecutionState::Runnable {
                            generation: 1,
                            recovery_ref: None,
                        },
                    },
                );
            } else {
                let outcome_id = format!("outcome-{id}");
                let timestamp = now.to_rfc3339();
                attempt.state = ExecutionAttemptState::Interrupted;
                attempt.terminal_at = Some(timestamp.clone());
                attempt.terminal_outcome_id = Some(outcome_id.clone());
                state.outcomes.insert(
                    outcome_id.clone(),
                    ExecutionOutcomeRecord {
                        outcome_id,
                        attempt_id: id.clone(),
                        outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Interrupted {
                            reason: "historical interruption".into(),
                        }),
                        created_at: timestamp,
                    },
                );
            }
            state.attempts.insert(id, attempt);
            if needs_repair {
                upsert_queue_entry_tx(
                    tx,
                    &QueueEntryRecord {
                        agent_id: "agent-a".into(),
                        message_id: message,
                        priority: Priority::Normal,
                        status: if is_open {
                            QueueEntryStatus::Dequeued
                        } else {
                            QueueEntryStatus::Interrupted
                        },
                        created_at: now,
                        updated_at: now,
                    },
                )?;
            }
        }
        crate::domain::execution_protocol::assert_invariants(&state)
            .map_err(|error| anyhow!(error))?;
        persist_state_tx(tx, &state)
    })
}
#[test]
fn startup_recovery_settles_open_attempts_for_deleting_identities() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    let mut identity = AgentIdentityRecord::new(
        "agent-a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.agent_identities().upsert(&identity)?;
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

    // Delete flows flip the registry status to Deleting before the
    // runtime unloads; a restart in that window must not skip the
    // still-open attempt, or the id blocks its next incarnation.
    identity.status = crate::types::AgentRegistryStatus::Deleting;
    db.agent_identities().upsert(&identity)?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_execution_attempts, 1);
    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("recovered state");
    assert_eq!(
        state.attempts["attempt-execution"].state,
        ExecutionAttemptState::Interrupted
    );
    Ok(())
}

#[test]
fn startup_recovery_repairs_deleting_identity_dequeued_claim_with_open_attempt() -> Result<()> {
    // A restart inside the deletion window can leave the identity
    // `Deleting` while its activation claim is still `dequeued` and the
    // execution attempt still open. Bootstrap claim reconciliation and
    // recovery-agent selection only cover active identities, so startup
    // recovery itself must settle both the claim and the attempt;
    // otherwise the pair strands together and the open attempt blocks
    // every later admission for the agent's next incarnation.
    let (_dir, db) = runtime_db()?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    let mut identity = AgentIdentityRecord::new(
        "agent-a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.agent_identities().upsert(&identity)?;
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

    // Delete flows flipped the registry status before the runtime
    // unloaded; the restart hit before the claim settled.
    identity.status = crate::types::AgentRegistryStatus::Deleting;
    db.agent_identities().upsert(&identity)?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_execution_attempts, 1);
    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("recovered state");
    assert_eq!(
        state.attempts["activation:message:message-execution"].state,
        ExecutionAttemptState::Interrupted
    );
    // The stranded dequeued claim followed the attempt to a terminal
    // status instead of lingering for an identity with no runtime.
    let claim: QueueEntryRecord = serde_json::from_str(&db.connection()?.query_row(
        "SELECT payload_json FROM queue_entries
                 WHERE agent_id = 'agent-a' AND message_id = 'message-execution'",
        [],
        |row| row.get::<_, String>(0),
    )?)?;
    assert_eq!(claim.status, QueueEntryStatus::Interrupted);
    let claim_recovery_audits = db
        .audit_events()
        .recent(Some("agent-a"), 10)?
        .iter()
        .filter(|event| {
            event.kind == "orphaned_queue_claim_recovered"
                && event.data["reason"] == "identity_inactive_attempt_interrupted_at_startup"
        })
        .count();
    assert_eq!(claim_recovery_audits, 1);

    // Recovery is idempotent: a rerun settles nothing new.
    let repeated = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(repeated.interrupted_execution_attempts, 0);
    Ok(())
}

#[test]
fn startup_recovery_fails_closed_on_unsettleable_open_attempt() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    // Orphaned open attempt row with no execution protocol partition:
    // validation cannot even prepare the interrupt, so recovery must
    // fail closed with agent/attempt context instead of silently
    // continuing with the attempt still blocking later admissions.
    db.connection()?.execute(
        "INSERT INTO execution_protocol_attempts (
               agent_id, attempt_id, lifecycle_state,
               source_identity_json, source_generation, recovery_of_attempt_id,
               terminal_outcome_id, payload_json
             ) VALUES ('agent-orphan', 'attempt-orphan', 'open', '{}', 1, NULL, NULL, '{}')",
        [],
    )?;

    let error = db
        .recover_interrupted_runtime_state_at_startup()
        .expect_err("recovery must fail closed on unsettleable open attempt");
    let message = format!("{error:#}");
    assert!(
        message.contains("agent-orphan") && message.contains("attempt-orphan"),
        "error must carry agent and attempt context: {message}"
    );
    // The failed transaction rolled back: the attempt is still open and
    // nothing was reported as settled.
    let still_open: i64 = db.connection()?.query_row(
        "SELECT COUNT(*) FROM execution_protocol_attempts
             WHERE agent_id = 'agent-orphan' AND lifecycle_state = 'open'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(still_open, 1);
    Ok(())
}

#[test]
fn startup_recovery_atomically_interrupts_orphaned_claim_turn_and_is_idempotent() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-orphaned-claim";
    let message_id = "message-startup-orphaned-claim";
    let turn_id = "turn-startup-orphaned-claim";
    let created_at = Utc::now() - chrono::Duration::seconds(5);
    db.agent_identities().upsert(&active_agent(agent_id))?;
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: message_id.into(),
        agent_id: agent_id.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at,
        updated_at: created_at,
    })?;
    db.turn_records().upsert(&active_turn(
        agent_id,
        turn_id,
        1,
        Some(message_id),
        created_at,
    ))?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.recovered_queue_agent_ids, vec![agent_id]);
    assert_eq!(report.queue_entries_changed, 1);
    assert_eq!(report.interrupted_turns, 1);
    assert_eq!(report.superseded_turns, 0);
    assert_eq!(report.orphaned_claim_turns, 1);
    assert_eq!(report.daemon_restart_turns, 0);

    let queue = db.queue_entries().latest_all()?.pop().unwrap();
    assert_eq!(queue.status, QueueEntryStatus::Interrupted);
    let turn = db.turn_records().by_id(Some(agent_id), turn_id)?.unwrap();
    let terminal = turn.terminal.as_ref().unwrap();
    assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
    assert_eq!(
        terminal.reason.as_deref(),
        Some("startup_recovery/orphaned_queue_claim")
    );
    assert_eq!(
        terminal.no_brief_reason,
        Some(TurnNoBriefReason::Interrupted)
    );
    let connection = db.connection()?;
    let revision = connection.query_row(
        "SELECT summary_revision, detail_revision, result_settled
             FROM conversation_turn_revisions
             WHERE agent_id = ?1 AND turn_id = ?2",
        params![agent_id, turn_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, bool>(2)?,
            ))
        },
    )?;
    assert!(revision.0 >= 2);
    assert!(revision.1 >= 1);
    assert!(revision.2);
    assert_eq!(
        db.audit_events()
            .recent(Some(agent_id), 20)?
            .into_iter()
            .filter(|event| event.kind == "startup_interrupted_turn_recovered")
            .count(),
        1
    );

    let second = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(second, StartupRuntimeRecoveryReport::default());
    let second_revision = connection.query_row(
        "SELECT summary_revision, detail_revision, result_settled
             FROM conversation_turn_revisions
             WHERE agent_id = ?1 AND turn_id = ?2",
        params![agent_id, turn_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, bool>(2)?,
            ))
        },
    )?;
    assert_eq!(second_revision, revision);
    assert_eq!(
        db.audit_events()
            .recent(Some(agent_id), 20)?
            .into_iter()
            .filter(|event| event.kind == "startup_interrupted_turn_recovered")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn startup_recovery_preserves_existing_brief_settlement() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-existing-brief";
    let turn_id = "turn-startup-existing-brief";
    let created_at = Utc::now() - chrono::Duration::seconds(2);
    db.turn_records()
        .upsert(&active_turn(agent_id, turn_id, 1, None, created_at))?;
    let mut brief = BriefRecord::new(
        agent_id,
        BriefKind::Result,
        "persisted before terminal transition",
        None,
        None,
    );
    brief.turn_id = Some(turn_id.into());
    brief.turn_index = Some(1);
    db.evidence().append_brief(&brief)?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_turns, 1);
    let recovered = db.turn_records().by_id(Some(agent_id), turn_id)?.unwrap();
    assert_eq!(recovered.produced_brief_ids, vec![brief.id]);
    let terminal = recovered.terminal.unwrap();
    assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
    assert_eq!(terminal.no_brief_reason, None);
    Ok(())
}

#[test]
fn startup_recovery_quarantines_external_side_effect_before_orphaned_claim() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-external-side-effect";
    let message_id = "message-startup-external-side-effect";
    let turn_id = "turn-startup-external-side-effect";
    let created_at = Utc::now() - chrono::Duration::seconds(5);
    db.agent_identities().upsert(&active_agent(agent_id))?;
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: message_id.into(),
        agent_id: agent_id.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at,
        updated_at: created_at,
    })?;
    let mut turn = active_turn(agent_id, turn_id, 1, Some(message_id), created_at);
    turn.external_side_effect_possible = true;
    turn.external_side_effect_tool_call_id = Some("external-tool-call".into());
    db.turn_records().upsert(&turn)?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_turns, 1);
    assert_eq!(report.daemon_restart_turns, 1);
    assert_eq!(report.orphaned_claim_turns, 0);
    assert_eq!(
        db.queue_entries().latest_all()?.pop().unwrap().status,
        QueueEntryStatus::Aborted
    );
    let recovered = db.turn_records().by_id(Some(agent_id), turn_id)?.unwrap();
    assert_eq!(
        recovered.terminal.unwrap().reason.as_deref(),
        Some("startup_recovery/external_side_effect_indeterminate")
    );
    assert_eq!(
        db.audit_events()
            .recent(Some(agent_id), 20)?
            .into_iter()
            .filter(
                |event| event.kind == "startup_external_side_effect_indeterminate"
                    && event.data["tool_call_id"] == "external-tool-call"
            )
            .count(),
        1
    );

    assert_eq!(
        db.recover_interrupted_runtime_state_at_startup()?,
        StartupRuntimeRecoveryReport::default()
    );
    Ok(())
}

#[test]
fn startup_recovery_ignores_terminal_history_payloads() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-bounded-history";
    let turn = active_turn(
        agent_id,
        "turn-startup-bounded-history",
        2,
        None,
        Utc::now() - chrono::Duration::seconds(2),
    );
    db.turn_records().upsert(&turn)?;
    db.connection()?.execute(
        "INSERT INTO turn_records (
                turn_id, turn_index, agent_id, terminal_kind, created_at, payload_json
             ) VALUES (?1, ?2, ?3, 'completed', ?4, 'not-json')",
        params![
            "turn-corrupt-terminal-history",
            1_i64,
            agent_id,
            crate::runtime_db::repositories::timestamp(
                turn.created_at - chrono::Duration::seconds(1),
            ),
        ],
    )?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_turns, 1);
    assert_eq!(report.daemon_restart_turns, 1);
    Ok(())
}

#[test]
fn startup_recovery_rolls_back_queue_changes_on_failure() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-rollback";
    let message_id = "message-startup-rollback";
    let created_at = Utc::now() - chrono::Duration::seconds(2);
    db.agent_identities().upsert(&active_agent(agent_id))?;
    let queue = QueueEntryRecord {
        message_id: message_id.into(),
        agent_id: agent_id.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at,
        updated_at: created_at,
    };
    db.queue_entries().upsert(&queue)?;
    let turn = active_turn(
        agent_id,
        "turn-startup-rollback",
        1,
        Some(message_id),
        created_at,
    );
    db.turn_records().upsert(&turn)?;

    db.recover_interrupted_runtime_state_at_startup_with_fault(Some(
        TransitionFaultPoint::AfterCanonicalWrites,
    ))
    .unwrap_err();

    assert_eq!(db.queue_entries().latest_all()?, vec![queue]);
    assert_eq!(
        db.turn_records().by_id(Some(agent_id), &turn.turn_id)?,
        Some(turn)
    );
    assert!(db.audit_events().recent(Some(agent_id), 20)?.is_empty());
    Ok(())
}

#[test]
fn startup_recovery_prioritizes_replay_source_and_preserves_terminal_turns() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-replay-source";
    let created_at = Utc::now() - chrono::Duration::seconds(5);
    let source = active_turn(
        agent_id,
        "turn-startup-source",
        1,
        Some("message-startup-source"),
        created_at,
    );
    let mut replacement = active_turn(
        agent_id,
        "turn-startup-replacement",
        2,
        Some("message-startup-source"),
        created_at + chrono::Duration::seconds(1),
    );
    replacement.replay = Some(crate::types::TurnReplayProvenance {
        source_message_id: "message-startup-source".into(),
        source_turn_id: source.turn_id.clone(),
        reason: "interrupted_queue_claim_reentry".into(),
        prior_terminal: None,
    });
    replacement.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: created_at + chrono::Duration::seconds(2),
        duration_ms: 1_000,
    });
    let mut aborted = active_turn(
        agent_id,
        "turn-startup-aborted",
        3,
        None,
        created_at + chrono::Duration::seconds(2),
    );
    aborted.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Aborted,
        reason: Some("operator_abort".into()),
        no_brief_reason: Some(TurnNoBriefReason::Aborted),
        completed_at: created_at + chrono::Duration::seconds(3),
        duration_ms: 1_000,
    });
    db.turn_records().upsert(&source)?;
    db.turn_records().upsert(&replacement)?;
    db.turn_records().upsert(&aborted)?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_turns, 1);
    assert_eq!(report.superseded_turns, 1);
    assert_eq!(report.orphaned_claim_turns, 0);
    assert_eq!(report.daemon_restart_turns, 0);
    let recovered_source = db
        .turn_records()
        .by_id(Some(agent_id), &source.turn_id)?
        .unwrap();
    assert_eq!(
        recovered_source
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.reason.as_deref()),
        Some("startup_recovery/superseded_by_replay")
    );
    assert_eq!(
        db.turn_records()
            .by_id(Some(agent_id), &replacement.turn_id)?,
        Some(replacement)
    );
    assert_eq!(
        db.turn_records().by_id(Some(agent_id), &aborted.turn_id)?,
        Some(aborted)
    );
    Ok(())
}

#[test]
fn startup_recovery_interrupts_unassociated_active_turns() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-daemon-restart";
    let turn = active_turn(
        agent_id,
        "turn-startup-daemon-restart",
        1,
        None,
        Utc::now() - chrono::Duration::seconds(2),
    );
    db.turn_records().upsert(&turn)?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_turns, 1);
    assert_eq!(report.daemon_restart_turns, 1);
    let recovered = db
        .turn_records()
        .by_id(Some(agent_id), &turn.turn_id)?
        .unwrap();
    assert_eq!(
        recovered
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.reason.as_deref()),
        Some("startup_recovery/daemon_restart")
    );
    Ok(())
}

#[test]
fn startup_recovery_interrupts_deferred_tool_executions_via_shared_terminal_turn_path() -> Result<()>
{
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-deferred-tool";
    let turn_id = "turn-startup-deferred-tool";
    let created_at = Utc::now() - chrono::Duration::seconds(3);
    db.agent_identities().upsert(&active_agent(agent_id))?;
    db.turn_records()
        .upsert(&active_turn(agent_id, turn_id, 1, None, created_at))?;
    let deferred = ToolExecutionRecord {
        id: "tool-deferred-complete-work".into(),
        agent_id: agent_id.into(),
        work_item_id: Some("work-deferred".into()),
        turn_index: 1,
        turn_id: Some(turn_id.into()),
        tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
        created_at,
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Deferred,
        input: serde_json::json!({"work_item_id": "work-deferred"}),
        output: serde_json::json!({"envelope": {"result": {"completion_request_id": "req-1"}}}),
        summary: "deferred completion".into(),
        call_binding: None,
        invocation_surface: None,
    };
    db.transaction(|tx| insert_tool_evidence_tx(tx, &deferred))?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(report.interrupted_turns, 1);
    assert!(report.invariant_violations.is_empty());

    let updated = db.transaction(|tx| {
        crate::runtime_db::evidence::committed_tool_tx(tx, agent_id, &deferred.id)
    })?;
    assert_eq!(updated.status, ToolExecutionStatus::Interrupted);
    assert!(updated.completed_at.is_some());
    assert_eq!(updated.output["disposition"], "interrupted");
    assert_eq!(updated.output["completion_request_id"], "req-1");
    Ok(())
}

#[test]
fn startup_recovery_settles_delivery_state_for_orphaned_and_indeterminate_claims() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-delivery-convergence";
    let created_at = Utc::now() - chrono::Duration::seconds(5);
    db.agent_identities().upsert(&active_agent(agent_id))?;

    let seed_delivery = |tx: &rusqlite::Transaction<'_>, delivery_id: &str, message_id: &str| {
        holon_storage::agent_message_delivery::insert_delivery_tx(
            tx,
            &AgentMessageDeliveryRecord {
                remote: None,
                delivery_id: delivery_id.into(),
                target_agent_id: agent_id.into(),
                message_chain_id: None,
                expected_incarnation: Some(1),
                message_id: Some(message_id.into()),
                activation_id: None,
                turn_id: None,
                correlation_id: None,
                causation_id: None,
                routing_context: None,
                idempotency_scope: format!("scope:{delivery_id}"),
                idempotency_key_digest: format!("key:{delivery_id}"),
                request_digest: format!("req:{delivery_id}"),
                caller: crate::types::AgentMessageCallerContext {
                    caller_principal: "operator:test".into(),
                    caller_agent_id: None,
                    principal_kind: crate::types::AgentMessagePrincipalKind::Operator,
                    route: "test".into(),
                    origin: crate::types::MessageOrigin::Operator {
                        actor_id: Some("operator".into()),
                        actor_display_name: None,
                    },
                    authority_class: AuthorityClass::OperatorInstruction,
                    delivery_surface: crate::types::MessageDeliverySurface::CliPrompt,
                    admission_context: crate::types::AdmissionContext::LocalProcess,
                    current_turn_id: None,
                    current_task_id: None,
                    current_work_item_id: None,
                    inherited_routing_context: None,
                    routing_activation_id: None,
                },
                message_authority_version: None,
                outcome: crate::types::AgentMessageDeliveryOutcome::Accepted,
                state: AgentMessageDeliveryState::Dispatched,
                state_version: 2,
                admission_evidence: crate::types::AgentMessageAdmissionEvidence {
                    identity_revision: Some(1),
                    identity_status: Some(crate::types::AgentIdentityLifecycle::Active),
                    runtime_status: Some("awake_running".into()),
                    message_policy_revision: None,
                    principal_kind: crate::types::AgentMessagePrincipalKind::Operator,
                    principal_id: Some("operator".into()),
                    route: "test".into(),
                    matched_rule_index: None,
                    derived_grant: None,
                },
                rejection_code: None,
                retryable: false,
                diagnostic: None,
                accepted_at: Some(created_at),
                terminal_at: None,
                created_at,
                updated_at: created_at,
            },
        )
    };

    // Case 1: orphaned dequeued claim with completed terminal turn -> Processed + Consumed.
    let orphaned_msg = "msg-orphaned-completed";
    let mut completed_turn = active_turn(
        agent_id,
        "turn-orphaned-completed",
        1,
        Some(orphaned_msg),
        created_at,
    );
    completed_turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: Some("completed".into()),
        no_brief_reason: None,
        completed_at: created_at + chrono::Duration::seconds(1),
        duration_ms: 1_000,
    });
    db.turn_records().upsert(&completed_turn)?;
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: orphaned_msg.into(),
        agent_id: agent_id.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at,
        updated_at: created_at,
    })?;

    // Case 2: active turn with indeterminate external side effect -> Aborted + Failed.
    let external_msg = "msg-indeterminate-external";
    let mut external_turn = active_turn(
        agent_id,
        "turn-indeterminate-external",
        2,
        Some(external_msg),
        created_at,
    );
    external_turn.external_side_effect_possible = true;
    external_turn.external_side_effect_tool_call_id = Some("ext-call-1".into());
    db.turn_records().upsert(&external_turn)?;
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: external_msg.into(),
        agent_id: agent_id.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at,
        updated_at: created_at,
    })?;

    db.transaction(|tx| {
        seed_delivery(tx, "deliv-orphaned", orphaned_msg)?;
        seed_delivery(tx, "deliv-external", external_msg)?;
        Ok(())
    })?;

    let report = db.recover_interrupted_runtime_state_at_startup()?;
    assert!(report.invariant_violations.is_empty());
    assert_eq!(
        db.queue_entries().latest(orphaned_msg)?.unwrap().status,
        QueueEntryStatus::Processed
    );
    assert_eq!(
        db.queue_entries().latest(external_msg)?.unwrap().status,
        QueueEntryStatus::Aborted
    );
    assert_eq!(
        db.agent_message_deliveries()
            .latest("deliv-orphaned")?
            .unwrap()
            .state,
        AgentMessageDeliveryState::Consumed
    );
    let external_delivery = db
        .agent_message_deliveries()
        .latest("deliv-external")?
        .unwrap();
    assert_eq!(external_delivery.state, AgentMessageDeliveryState::Failed);
    assert!(external_delivery.terminal_at.is_some());
    Ok(())
}

#[test]
fn post_recovery_invariant_self_check_detects_all_residual_violation_classes() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let active_id = "invariant-active";
    let retired_id = "invariant-retired";
    let now = Utc::now();
    db.agent_identities().upsert(&active_agent(active_id))?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new(active_id))?;
    let mut retired = active_agent(retired_id);
    retired.status = crate::types::AgentRegistryStatus::Deleted;
    db.agent_identities().upsert(&retired)?;

    // Seed an active drifted WorkItem (durable rev 2, execution source_revision 1),
    // a retired drifted WorkItem (must be ignored), a non-terminal turn, an open
    // attempt, a dangling dequeued claim, and an interrupted attempt attached to
    // an aborted turn.
    let active_work = WorkItemRecord::new(active_id, "active drift", WorkItemState::Open);
    let retired_work = WorkItemRecord::new(retired_id, "retired drift", WorkItemState::Open);
    db.transaction(|tx| {
        insert_new_work_item_tx(tx, &active_work)?;
        let mut advanced_active = active_work.clone();
        advanced_active.revision = 2;
        update_expected_work_item_tx(tx, &advanced_active, 1)?;

        insert_new_work_item_tx(tx, &retired_work)?;
        let mut advanced_retired = retired_work.clone();
        advanced_retired.revision = 2;
        update_expected_work_item_tx(tx, &advanced_retired, 1)?;

        for (agent, work_id) in [(active_id, &active_work.id), (retired_id, &retired_work.id)] {
            let mut state = ExecutionProtocolState::empty(agent);
            state.work_items.insert(
                work_id.clone(),
                crate::domain::execution_protocol::WorkItemExecutionRecord {
                    source_revision: 1,
                    state: crate::domain::execution_protocol::WorkItemExecutionState::Runnable {
                        generation: 1,
                        recovery_ref: None,
                    },
                },
            );
            persist_state_tx(tx, &state)?;
        }

        // Dangling non-terminal turn
        upsert_turn_record_tx(tx, &active_turn(active_id, "turn-dangling", 1, None, now))?;

        // Dangling open attempt + interrupted attempt paired with aborted turn
        let ExecutionProtocolCommand::Admit(open_admit) =
            execution_admission("msg-open", "attempt-dangling-open", &active_work.id)
                .commands
                .pop()
                .unwrap()
        else {
            unreachable!()
        };
        let ExecutionProtocolCommand::Admit(mismatch_admit) = execution_admission(
            "msg-mismatch",
            "attempt-interrupted-mismatch",
            &active_work.id,
        )
        .commands
        .pop()
        .unwrap() else {
            unreachable!()
        };
        // First admit + interrupt `attempt-interrupted-mismatch`, then admit
        // a conversation-bound open attempt so all 5 violation classes coexist.
        let mut interrupted_admit = mismatch_admit;
        interrupted_admit.attempt.agent_id = active_id.into();
        interrupted_admit.attempt.turn_id = Some("turn-aborted-mismatch".into());
        let mut open_admit = open_admit;
        open_admit.attempt.agent_id = active_id.into();
        open_admit.attempt.turn_id = None;
        open_admit.attempt.binding = ExecutionBinding::Conversation {
            interaction_id: "conv-open".into(),
        };
        open_admit.attempt.admitted_fences.work_item_generation = None;
        open_admit.attempt.admitted_fences.work_item_source_revision = None;
        let commands = vec![
            ExecutionProtocolCommand::Admit(interrupted_admit),
            ExecutionProtocolCommand::Interrupt(
                crate::domain::execution_protocol::InterruptExecution {
                    attempt_id: "attempt-interrupted-mismatch".into(),
                    outcome_id: "outcome-interrupted-mismatch".into(),
                    reason: "synthetic interruption".into(),
                    interrupted_at: now.to_rfc3339(),
                },
            ),
            ExecutionProtocolCommand::Admit(open_admit),
        ];
        let prepared = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            active_id,
            None,
            &commands,
            &[],
            &[],
            &[],
        )?;
        execution_protocol_repository::persist_execution_commands_tx(tx, prepared)?;

        let mut aborted_turn =
            poisoned_replay_turn("turn-aborted-mismatch", TurnTerminalKind::Aborted);
        aborted_turn.agent_id = active_id.into();
        aborted_turn.live_input_batches[0].activation_id = "attempt-interrupted-mismatch".into();
        upsert_turn_record_tx(tx, &aborted_turn)?;

        // Dangling dequeued queue claim
        upsert_queue_entry_tx(
            tx,
            &QueueEntryRecord {
                message_id: "msg-dangling-dequeued".into(),
                agent_id: active_id.into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Dequeued,
                created_at: now,
                updated_at: now,
            },
        )?;

        // Closed WorkItem with malformed JSON payload must be ignored in SQL
        // before any payload deserialization.
        tx.execute(
            "INSERT INTO work_items (
                work_item_id, agent_id, state, objective, revision, created_at, updated_at, payload_json
             ) VALUES ('work-closed-corrupt', ?1, 'completed', 'done', 2, ?2, ?2, 'not-json')",
            params![active_id, now.to_rfc3339()],
        )?;
        tx.execute(
            "INSERT INTO execution_protocol_work_items (
                agent_id, work_item_id, source_revision, generation, lifecycle_state, payload_json
             ) VALUES (?1, 'work-closed-corrupt', 1, 1, 'terminal', 'not-json')",
            params![active_id],
        )?;

        let violations = startup_recovery::verify_post_recovery_invariants_tx(tx, None)?;
        assert_eq!(violations.len(), 5, "violations: {violations:?}");
        assert!(violations.iter().all(|v| v.agent_id == active_id));
        assert!(violations.iter().any(|v| {
            v.kind == StartupRecoveryInvariantViolationKind::WorkItemSourceRevisionDrift
                && v.entity_id == active_work.id
                && v.detail == "source_revision=1 durable_revision=2"
        }));
        assert!(violations.iter().any(|v| {
            v.kind == StartupRecoveryInvariantViolationKind::DanglingNonTerminalTurn
                && v.entity_id == "turn-dangling"
        }));
        assert!(violations.iter().any(|v| {
            v.kind == StartupRecoveryInvariantViolationKind::DanglingOpenExecutionAttempt
                && v.entity_id == "attempt-dangling-open"
        }));
        assert!(violations.iter().any(|v| {
            v.kind == StartupRecoveryInvariantViolationKind::DanglingDequeuedQueueClaim
                && v.entity_id == "msg-dangling-dequeued"
        }));
        assert!(violations.iter().any(|v| {
            v.kind == StartupRecoveryInvariantViolationKind::InterruptedAttemptTerminalTurnMismatch
                && v.entity_id == "attempt-interrupted-mismatch"
        }));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn startup_source_revision_reconcile_propagates_persistence_failure_and_rolls_back() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let agent_id = "startup-reconcile-persist-fail";
    let now = Utc::now();
    db.agent_identities().upsert(&active_agent(agent_id))?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new(agent_id))?;
    let work = WorkItemRecord::new(agent_id, "persist failure rollback", WorkItemState::Open);
    db.transaction(|tx| {
        insert_new_work_item_tx(tx, &work)?;
        let mut advanced = work.clone();
        advanced.revision = 2;
        update_expected_work_item_tx(tx, &advanced, 1)?;
        let mut state = ExecutionProtocolState::empty(agent_id);
        state.work_items.insert(
            work.id.clone(),
            crate::domain::execution_protocol::WorkItemExecutionRecord {
                source_revision: 1,
                state: crate::domain::execution_protocol::WorkItemExecutionState::Runnable {
                    generation: 1,
                    recovery_ref: None,
                },
            },
        );
        persist_state_tx(tx, &state)?;
        append_audit_event_tx(
            tx,
            Some(agent_id),
            &AuditEvent {
                id: "audit:work-written:rev2".into(),
                event_seq: 0,
                event_log_epoch: String::new(),
                created_at: now,
                kind: "work_item_written".into(),
                contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                payload_schema_version: 1,
                data: serde_json::json!({
                    "agent_id": agent_id,
                    "work_item_id": &work.id,
                    "revision": 2,
                }),
            },
        )?;
        tx.execute_batch(
            "CREATE TRIGGER fail_reconcile_receipt_insert
             BEFORE INSERT ON execution_protocol_command_results
             WHEN NEW.command_kind = 'reconcile_work_item_source_revision'
             BEGIN SELECT RAISE(ABORT, 'injected receipt persistence failure'); END;",
        )?;
        Ok(())
    })?;

    let error = db
        .recover_interrupted_runtime_state_at_startup()
        .expect_err("persistence failure must propagate and roll back the startup transaction");
    assert!(
        format!("{error:#}").contains("injected receipt persistence failure"),
        "unexpected error: {error:#}"
    );
    let source_revision: u64 = db.connection()?.query_row(
        "SELECT source_revision FROM execution_protocol_work_items
         WHERE agent_id = ?1 AND work_item_id = ?2",
        params![agent_id, &work.id],
        |row| row.get(0),
    )?;
    assert_eq!(
        source_revision, 1,
        "partial protocol update must roll back when receipt persistence fails"
    );
    Ok(())
}
