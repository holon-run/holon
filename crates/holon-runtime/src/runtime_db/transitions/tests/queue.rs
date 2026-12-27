use super::super::provider_recovery_budget::legacy_provider_recovery_baseline_tx;
use super::*;

fn provider_recovery_budget_commands(
    source: &MessageEnvelope,
    root: &str,
    index: u64,
) -> (QueueTransitionCommand, QueueTransitionCommand) {
    use crate::types::{
        AdmissionContext, MessageBody, MessageDeliverySurface, MessageKind, MessageOrigin,
        TurnTerminalKind, TurnTerminalSummary,
    };

    let now = source.created_at;
    let mut queue = QueueEntryRecord {
        message_id: source.id.clone(),
        agent_id: source.agent_id.clone(),
        priority: source.priority.clone(),
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    let mut command = QueueTransitionCommand {
        agent_id: source.agent_id.clone(),
        operation: QueueOperation::Admit,
        mutation: QueueMutation::Upsert(queue.clone()),
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: vec![source.clone()],
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: Vec::new(),
        notify_scheduler: false,
        fault: None,
        brief_evidence: Vec::new(),
    };
    let admission = command.clone();
    queue.status = QueueEntryStatus::Processed;
    queue.updated_at += chrono::Duration::seconds(1);
    let mut turn = active_turn(
        &source.agent_id,
        &format!("turn-{index}"),
        index,
        Some(&source.id),
        now,
    );
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(source));
    turn.input_message_ids = vec![source.id.clone()];
    turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::DeferredToFallback,
        reason: None,
        no_brief_reason: None,
        completed_at: queue.updated_at,
        duration_ms: 1000,
    });
    let mut recovery = MessageEnvelope::new(
        &source.agent_id,
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "recover".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    recovery.causation_id = Some(source.id.clone());
    recovery
        .source_refs
        .insert("source_message_id".into(), source.id.clone());
    recovery
        .source_refs
        .insert("source_turn_id".into(), turn.turn_id.clone());
    recovery.metadata = Some(serde_json::json!({"provider_recovery": {
        "fallback_model_ref": "anthropic/claude-sonnet-4-6",
        "fallback_attempt": 1,
        "root_message_id": root,
        "source_turn_id": turn.turn_id,
        "source_message_id": queue.message_id,
        "source_terminal_kind": "deferred_to_fallback",
        "source_round": 1
    }}));
    command.operation = QueueOperation::Settle;
    command.mutation = QueueMutation::SettleWithProviderRecovery {
        record: queue,
        recovery: Box::new(recovery.clone()),
    };
    command.message_evidence = vec![recovery];
    command.turn_record = Some(turn);
    (admission, command)
}

fn failed_result_consumer(
    db: &RuntimeDb,
) -> Result<(QueueTransitionCommand, ExecutionProtocolTransition)> {
    failed_result_consumer_with_reentry(db, false, None)
}

fn failed_result_consumer_with_reentry(
    db: &RuntimeDb,
    terminal_reentry: bool,
    scope: Option<&InputEvidenceScope>,
) -> Result<(QueueTransitionCommand, ExecutionProtocolTransition)> {
    use crate::{
        domain::execution_protocol::ConversationOutcome,
        types::{IdleInputBatchItem, IdleInputBatchRecord, TurnOwner, TurnTerminalKind},
    };
    let source = message("consumer");
    let (admit, mut command) = provider_recovery_budget_commands(&source, &source.id, 9);
    db.transitions().commit_queue(&admit)?;
    let turn = command.turn_record.as_mut().unwrap();
    turn.owner = Some(TurnOwner::AgentLifecycle {
        agent_id: "agent-a".into(),
    });
    turn.idle_input_batch = Some(IdleInputBatchRecord {
        anchor_message_id: source.id.clone(),
        activation_id: Some("attempt-execution".into()),
        sender_agent_id: source.agent_id.clone(),
        cutoff: source.created_at,
        max_items: 8,
        max_bytes: 1024,
        rendered_bytes: 0,
        items: ["consumer", "result"]
            .into_iter()
            .map(|id| IdleInputBatchItem {
                message_id: id.into(),
                source_ref: format!("message:{id}"),
                rendered: String::new(),
            })
            .collect(),
    });
    turn.input_message_ids.push("result".into());
    let mut parent = TurnRecord::new("agent-a", "turn-parent", 1);
    parent.terminal = turn.terminal.clone();
    parent.terminal.as_mut().unwrap().kind = TurnTerminalKind::Completed;
    db.turn_records().upsert(&parent)?;
    admit_failed_consumer_result(
        db,
        &source,
        "result",
        "task-execution",
        terminal_reentry,
        scope,
    )?;
    let mut admission = execution_admission(&source.id, "attempt-execution", "unused");
    let ExecutionProtocolCommand::Admit(grant) = admission.commands.remove(0) else {
        unreachable!()
    };
    let mut attempt = grant.attempt;
    attempt.binding = ExecutionBinding::AgentLifecycle {
        agent_id: source.agent_id.clone(),
    };
    attempt.turn_id = Some(turn.turn_id.clone());
    let mut bootstrap = ExecutionProtocolState::empty("agent-a");
    bootstrap
        .attempts
        .insert(attempt.attempt_id.clone(), attempt);
    let execution = ExecutionProtocolTransition {
        bootstrap: Some(bootstrap),
        commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
            outcome: ExecutionOutcomeRecord {
                outcome_id: "failed-outcome".into(),
                attempt_id: "attempt-execution".into(),
                outcome: ExecutionOutcome::Conversation(ConversationOutcome::Paused {
                    reason: "deferred_to_fallback".into(),
                }),
                created_at: source.created_at.to_rfc3339(),
            },
        })],
    };
    Ok((command, execution))
}

fn admit_failed_consumer_result(
    db: &RuntimeDb,
    source: &MessageEnvelope,
    message_id: &str,
    task_id: &str,
    terminal_reentry: bool,
    scope: Option<&InputEvidenceScope>,
) -> Result<()> {
    let mut result = message(message_id);
    result.kind = crate::types::MessageKind::TaskResult;
    result.origin = crate::types::MessageOrigin::Task {
        task_id: task_id.into(),
    };
    result.authority_class = AuthorityClass::RuntimeInstruction;
    result.task_id = Some(task_id.into());
    result.admission_context = Some(crate::types::AdmissionContext::RuntimeOwned);
    result.delivery_surface = Some(crate::types::MessageDeliverySurface::TaskRejoin);
    let mut completed = task(task_id, TaskStatus::Completed);
    completed.work_item_id = None;
    completed.parent_message_id = Some(result.id.clone());
    completed.detail = Some(serde_json::json!({
        "rejoin_obligation_id": completed.id,
        "rejoin_generation": 1,
        "parent_turn_id": "turn-parent",
        "terminal_reentry": terminal_reentry,
    }));
    db.evidence().append_message(&result)?;
    use crate::runtime::resident_task::{TaskCaptureRequest, TaskFamily, TaskKey};
    use crate::runtime_db::{repositories, task_result_settlement as results, task_snapshot};
    let pending =
        results::TaskResultSettlementRecord::pending(&completed, &result, source.created_at)?
            .unwrap();
    let keys = std::collections::BTreeSet::from([
        TaskKey::new(TaskFamily::Task, &completed.id),
        TaskKey::new(TaskFamily::ResultSettlement, &pending.result_identity),
    ]);
    let state = db.agent_states().latest(&source.agent_id)?;
    db.transaction(|tx| {
        // A prepared Queue observes only rows published in its own incarnation.
        let proof = scope.map(|scope| task_snapshot::prepare_task_write_tx(tx, scope, &keys)).transpose()?;
        repositories::upsert_task_tx(tx, &completed)?;
        results::upsert_pending_tx(tx, &pending)?;
        tx.execute("UPDATE task_result_settlements SET state='caller_admitted',activation_id='attempt-execution',admitted_at=?1,next_recheck_at=NULL,payload_json=json_set(payload_json,'$.state','caller_admitted','$.activation_id','attempt-execution','$.admitted_at',?1,'$.next_recheck_at',NULL) WHERE message_id=?2", params![source.created_at.to_rfc3339(), message_id])?;
        if let Some(proof) = proof {
            task_snapshot::register_task_writes_tx(tx, &proof, &keys, state.as_ref().unwrap(), &task_snapshot::TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: TaskCaptureRequest::current(),
                record_limit: 4096,
                byte_limit: 4 * 1024 * 1024,
            })?;
        }
        Ok(())
    })
}

fn suppress_successor(db: &RuntimeDb) -> Result<()> {
    db.transaction(|tx| {
        tx.execute("INSERT INTO provider_recovery_budget_baselines(agent_id, root_message_id, legacy_used, stop_reason) VALUES ('agent-a','consumer',8,'limit')", [])?;
        Ok(())
    })
}

#[test]
fn provider_recovery_suppression_releases_failed_consumer() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let (mut command, execution) = failed_result_consumer(&db)?;
    suppress_successor(&db)?;
    command.fault = Some(TransitionFaultPoint::BeforeCommit);
    assert!(db
        .transitions()
        .commit_queue_with_execution_protocol(&command, &execution)
        .is_err());
    assert!(db
        .task_result_settlements()
        .latest_for_message("result")?
        .unwrap()
        .disposition
        .is_none());
    assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
    command.fault = None;
    let commit = db
        .transitions()
        .commit_queue_with_execution_protocol(&command, &execution)?;
    assert!(commit.applied && commit.effects.queued_messages.is_empty());
    let grant = db
        .task_result_settlements()
        .latest_for_message("result")?
        .unwrap();
    assert_eq!(
        grant.disposition,
        Some(crate::runtime_db::TaskResultSettlementDisposition::InvalidOrStale)
    );
    db.transaction(|tx| {
        crate::runtime_db::agent_deletion_cleanup::assert_execution_settled_tx(tx, "agent-a")
    })?;
    assert!(commit
        .effects
        .task_write_keys
        .contains(&crate::runtime::resident_task::TaskKey::new(
            crate::runtime::resident_task::TaskFamily::ResultSettlement,
            &grant.result_identity
        )));
    db.transitions().commit_queue(&command)?;
    assert_eq!(
        db.recover_interrupted_runtime_state_at_startup()?
            .historical_admissions_settled,
        0
    );
    let audits = db.audit_events().recent(Some("agent-a"), 10)?;
    let releases: Vec<_> = audits
        .iter()
        .filter(|a| a.kind == "provider_result_responsibility_released")
        .collect();
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].data["activation_id"], "attempt-execution");
    assert_eq!(releases[0].data["count"], 1);
    assert_eq!(releases[0].data["disposition"], "invalid_or_stale");
    Ok(())
}

#[test]
fn provider_recovery_release_waits_for_unclaimed_successor_to_terminate() -> Result<()> {
    use crate::runtime_db::evidence::{upsert_agent_identity_tx, upsert_agent_state_tx};
    let (_dir, db) = runtime_db()?;
    let scope = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    };
    db.transaction(|tx| {
        upsert_agent_identity_tx(
            tx,
            &AgentIdentityRecord::new(
                &scope.agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ),
        )?;
        upsert_agent_state_tx(tx, &AgentState::new(&scope.agent_id))
    })?;
    let (command, execution) = failed_result_consumer_with_reentry(&db, false, Some(&scope))?;
    let commit = db
        .transitions()
        .commit_queue_with_execution_protocol(&command, &execution)?;
    assert_eq!(commit.effects.queued_messages.len(), 1);
    let grant = db
        .task_result_settlements()
        .latest_for_message("result")?
        .unwrap();
    assert_eq!(grant.disposition, None);
    assert_eq!(grant.next_recheck_at, None);
    let successor = &command.message_evidence[0];
    let (mut drop, _) = provider_recovery_budget_commands(successor, "consumer", 10);
    drop.operation = QueueOperation::Settle;
    drop.message_evidence.clear();
    let QueueMutation::Upsert(record) = &mut drop.mutation else {
        unreachable!()
    };
    record.status = QueueEntryStatus::Dropped;
    let state = db.agent_states().latest(&scope.agent_id)?.unwrap();
    let budget =
        crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(Default::default())?;
    let before = db.transaction(|tx| {
        crate::runtime_db::task_recovery::prepare_bootstrap_task_domains_tx(
            tx,
            &scope,
            &state,
            &crate::runtime::resident_task::TaskCaptureRequest::current(),
            &[],
            4096,
            4 * 1024 * 1024,
            &budget,
        )
        .map(|domains| domains.resident)
    })?;
    assert!(before
        .coverage()
        .unsettled_result_ids
        .contains(&grant.result_identity));
    let prepared = PreparedInputTransition::queue(
        scope.clone(),
        "drop-unclaimed-successor".into(),
        record.updated_at,
        PreparedQueueTransition::new(drop),
    )?;
    let InputMutationExecution::Committed { value, .. } = db
        .transitions_in_scope(&scope)
        .commit_prepared_transition(&prepared)?
    else {
        panic!("expected an original successor drop")
    };
    let durable = db
        .task_result_settlements()
        .latest_for_message("result")?
        .unwrap();
    assert_eq!(
        durable.disposition,
        Some(crate::runtime_db::TaskResultSettlementDisposition::InvalidOrStale)
    );
    let after = before.with_committed(&value.effects.task_delta.unwrap())?;
    assert!(after.coverage().unsettled_complete);
    assert!(!after
        .coverage()
        .unsettled_result_ids
        .contains(&durable.result_identity));
    assert!(!after
        .coverage()
        .activation_result_ids
        .contains_key("attempt-execution"));
    Ok(())
}

#[test]
fn provider_recovery_release_returns_independent_reentry_to_due_results() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let (command, execution) = failed_result_consumer_with_reentry(&db, true, None)?;
    suppress_successor(&db)?;
    let commit = db
        .transitions()
        .commit_queue_with_execution_protocol(&command, &execution)?;
    assert!(commit.effects.queued_messages.is_empty());
    let now = command.turn_record.unwrap().terminal.unwrap().completed_at;
    let due = db
        .task_result_settlements()
        .due_deferred("agent-a", now, 8)?;
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].message_id, "result");
    assert_eq!(due[0].activation_id.as_deref(), Some("attempt-execution"));
    assert_eq!(due[0].disposition, None);
    assert_eq!(due[0].recovery_attempts, 0);
    assert_eq!(
        db.task_result_settlements()
            .next_recheck_at("agent-a")?
            .map(|at| at.timestamp_millis()),
        Some(now.timestamp_millis())
    );
    Ok(())
}

#[test]
fn provider_recovery_release_rechecks_unsettled_members_of_mixed_activation() -> Result<()> {
    use crate::runtime_db::TaskResultSettlementDisposition::InvalidOrStale;
    let (_dir, db) = runtime_db()?;
    let (mut command, execution) = failed_result_consumer(&db)?;
    let turn = command.turn_record.as_mut().unwrap();
    let batch = turn.idle_input_batch.as_mut().unwrap();
    let mut second = batch.items[1].clone();
    second.message_id = "result-b".into();
    second.source_ref = "message:result-b".into();
    turn.input_message_ids.push(second.message_id.clone());
    batch.items.push(second);
    admit_failed_consumer_result(&db, &message("consumer"), "result-b", "task-b", true, None)?;

    db.transitions()
        .commit_queue_with_execution_protocol(&command, &execution)?;
    let results = db.task_result_settlements();
    let successor = &command.message_evidence[0];
    let (mut drop, _) = provider_recovery_budget_commands(successor, "consumer", 10);
    drop.operation = QueueOperation::Settle;
    drop.message_evidence.clear();
    let QueueMutation::Upsert(record) = &mut drop.mutation else {
        unreachable!()
    };
    record.status = QueueEntryStatus::Dropped;
    let now = record.updated_at;
    assert!(results.due_deferred("agent-a", now, 8)?.is_empty());
    db.transitions().commit_queue(&drop)?;

    let due = results.due_deferred("agent-a", now, 8)?;
    assert_eq!(due.len(), 2);
    assert!(due.iter().all(|row| row.disposition.is_none()
        && row.activation_id.as_deref() == Some("attempt-execution")));
    // The scanner's message-scoped terminal write must not consume B's grant.
    let a = due.iter().find(|row| row.message_id == "result").unwrap();
    assert!(results.settle_owner_unavailable(&a.message_id, InvalidOrStale, now)?);
    assert_eq!(
        results.latest_for_message("result")?.unwrap().disposition,
        Some(InvalidOrStale)
    );
    let remaining = results.due_deferred("agent-a", now, 8)?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].message_id, "result-b");
    assert_eq!(remaining[0].recovery_attempts, 0);
    Ok(())
}

#[test]
fn provider_recovery_release_protects_replay_waiter_and_changed_generation() -> Result<()> {
    for guard in ["replay", "waiter", "generation", "mixed"] {
        let (_dir, db) = runtime_db()?;
        let (command, execution) = failed_result_consumer(&db)?;
        suppress_successor(&db)?;
        match guard {
            "replay" => {
                let mut queue = queue_mutation_record(&command.mutation).clone();
                queue.message_id = "result".into();
                queue.status = QueueEntryStatus::Interrupted;
                db.queue_entries().upsert(&queue)?;
            }
            "waiter" => {
                db.work_items().insert_new(&work_item("other"))?;
                db.wait_conditions()
                    .upsert(&wait_condition("wait", "other", "task-execution"))?;
            }
            "generation" => {
                db.transaction(|tx| {
                    tx.execute(
                        "UPDATE tasks SET payload_json=json_set(payload_json,
                         '$.detail.rejoin_generation',2) WHERE task_id='task-execution'",
                        [],
                    )?;
                    Ok(())
                })?;
            }
            _ => {
                let mut other = db
                    .task_result_settlements()
                    .latest_for_message("result")?
                    .unwrap();
                other.result_identity = "other-identity".into();
                other.task_id = "other-task".into();
                other.message_id = "other-result".into();
                other.next_recheck_at = Some(Utc::now());
                db.transaction(|tx| {
                    holon_storage::task_result_settlement::insert_pending_tx(tx, &other)?;
                    Ok(())
                })?;
            }
        }
        db.transitions()
            .commit_queue_with_execution_protocol(&command, &execution)?;
        let grant = db
            .task_result_settlements()
            .latest_for_message("result")?
            .unwrap();
        assert_eq!(grant.disposition, None, "{guard}");
        if guard == "mixed" {
            assert_eq!(
                grant.next_recheck_at,
                Some(queue_mutation_record(&command.mutation).updated_at)
            );
        } else {
            assert_eq!(grant.next_recheck_at, None, "{guard}");
        }
    }
    Ok(())
}

#[test]
fn provider_recovery_release_keeps_consumer_with_already_scheduled_deadline() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let (command, execution) = failed_result_consumer(&db)?;
    suppress_successor(&db)?;
    db.transaction(|tx| {
        let deadline = "2099-01-01T00:00:00Z";
        tx.execute(
            "UPDATE task_result_settlements SET next_recheck_at=?1,
               payload_json=json_set(payload_json,'$.next_recheck_at',?1)
             WHERE message_id='result'",
            [deadline],
        )?;
        Ok(())
    })?;
    let commit = db
        .transitions()
        .commit_queue_with_execution_protocol(&command, &execution)?;
    assert!(commit.applied && commit.effects.queued_messages.is_empty());
    let latest = db
        .task_result_settlements()
        .latest_for_message("result")?
        .unwrap();
    // An existing owner-scheduled deadline is never preempted by the release.
    assert_eq!(latest.disposition, None);
    assert_eq!(
        latest.next_recheck_at.map(|at| at.to_rfc3339()),
        Some("2099-01-01T00:00:00+00:00".to_string())
    );
    Ok(())
}

#[test]
fn provider_recovery_release_keeps_paused_consumer() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let (command, execution) = failed_result_consumer(&db)?;
    suppress_successor(&db)?;
    db.transaction(|tx| {
        let now = "2026-01-01T00:00:00Z";
        tx.execute(
            "UPDATE task_result_settlements SET recovery_paused_at=?1,
               deferred_reason='recovery_budget_exhausted',
               payload_json=json_set(payload_json,'$.recovery_paused_at',?1,'$.deferred_reason','recovery_budget_exhausted')
             WHERE message_id='result'",
            [now],
        )?;
        Ok(())
    })?;
    let commit = db
        .transitions()
        .commit_queue_with_execution_protocol(&command, &execution)?;
    assert!(commit.applied && commit.effects.queued_messages.is_empty());
    let latest = db
        .task_result_settlements()
        .latest_for_message("result")?
        .unwrap();
    assert_eq!(latest.disposition, None);
    assert!(latest.recovery_paused_at.is_some());
    Ok(())
}

#[test]
fn provider_recovery_release_keeps_live_consumer_attempt() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let (command, mut execution) = failed_result_consumer(&db)?;
    suppress_successor(&db)?;
    // A still-open execution attempt owns the admitted Result; the release
    // cannot prove a failed consumer turn.
    execution.commands.clear();
    let commit = db
        .transitions()
        .commit_queue_with_execution_protocol(&command, &execution)?;
    assert!(commit.applied);
    assert_eq!(
        db.task_result_settlements()
            .latest_for_message("result")?
            .unwrap()
            .disposition,
        None
    );
    Ok(())
}

#[test]
fn provider_recovery_successor_budget_survives_restart_and_settlement_retry() -> Result<()> {
    fn settle(
        db: &RuntimeDb,
        root: &str,
        index: u64,
    ) -> Result<(QueueTransitionCommand, TransitionCommit)> {
        let source = message(&format!("source-{index}"));
        let (admission, command) = provider_recovery_budget_commands(&source, root, index);
        assert!(db.transitions().commit_queue(&admission)?.applied);
        let committed = db.transitions().commit_queue(&command)?;
        assert!(committed.applied);
        Ok((command, committed))
    }

    let (dir, db) = runtime_db()?;
    for index in 1..=7 {
        let (command, commit) = settle(&db, "stable-root", index)?;
        assert_eq!(commit.effects.queued_messages.len(), 1);
        assert!(!db.transitions().commit_queue(&command)?.applied);
    }
    drop(db);
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    let (_, eighth) = settle(&db, "stable-root", 8)?;
    assert_eq!(eighth.effects.queued_messages.len(), 1);
    let (ninth, exhausted) = settle(&db, "stable-root", 9)?;
    assert!(exhausted.effects.queued_messages.is_empty());
    let event = exhausted
        .effects
        .audit_events
        .iter()
        .find(|event| event.kind == "provider_recovery_budget_exhausted")
        .context("missing budget diagnostic from committed settlement")?;
    assert_eq!(event.data["agent_id"], "agent-a");
    assert_eq!(event.data["root_message_id"], "stable-root");
    assert_eq!(event.data["used"], 8);
    assert_eq!(event.data["limit"], 8);
    assert!(db
        .messages()
        .by_id(Some("agent-a"), &ninth.message_evidence[0].id)?
        .is_none());
    assert_eq!(
        db.queue_entries().latest("source-9")?.unwrap().status,
        QueueEntryStatus::Processed,
    );
    assert!(!db.transitions().commit_queue(&ninth)?.applied);
    let (_, independent) = settle(&db, "independent-root", 10)?;
    assert_eq!(independent.effects.queued_messages.len(), 1);
    Ok(())
}

#[test]
fn provider_recovery_budget_counts_v125_history_on_first_settlement() -> Result<()> {
    let (dir, db) = runtime_db()?;
    drop(db);
    let path = dir.path().join("state/runtime.sqlite");
    let lock = dir.path().join("state/runtime.lock");
    let mut seed = rusqlite::Connection::open(&path)?;
    let mut legacy = message("legacy-root");
    // Use the canonical v125 writes without the v126 budget seam. The
    // last historical successor remains queued until the first settlement.
    let tx = seed.transaction()?;
    crate::runtime_db::migrations::rewind_to_v125_schema_for_test(&tx)?;
    tx.execute_batch(
        "DELETE FROM schema_migrations WHERE version > 125;
             PRAGMA user_version = 125;",
    )?;
    append_message_tx(&tx, &legacy)?;
    for index in 1..=8 {
        let (_, command) = provider_recovery_budget_commands(&legacy, "legacy-root", index);
        let QueueMutation::SettleWithProviderRecovery { record, recovery } = command.mutation
        else {
            unreachable!()
        };
        crate::runtime_db::repositories::upsert_queue_entry_tx(&tx, &record)?;
        crate::runtime_db::repositories::upsert_turn_record_tx(
            &tx,
            command.turn_record.as_ref().unwrap(),
        )?;
        legacy = append_message_tx(&tx, &recovery)?.0;
    }
    let (admission, denied) = provider_recovery_budget_commands(&legacy, "legacy-root", 9);
    let QueueMutation::Upsert(queued) = admission.mutation else {
        unreachable!()
    };
    crate::runtime_db::repositories::upsert_queue_entry_tx(&tx, &queued)?;
    tx.execute_batch("SAVEPOINT baseline_gap")?;
    assert_eq!(
        tx.execute(
            "DELETE FROM conversation_input_assignments WHERE message_id='legacy-root'",
            [],
        )?,
        1,
    );
    assert_eq!(
        legacy_provider_recovery_baseline_tx(&tx, "agent-a", "legacy-root", &legacy.id)?,
        (7, Some("unproven_source_assignment_or_terminal")),
    );
    tx.execute_batch("ROLLBACK TO baseline_gap; RELEASE baseline_gap;")?;
    tx.commit()?;
    drop(seed);

    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    let baseline = |db: &RuntimeDb| {
        db.transaction(|tx| {
            Ok(tx
                .query_row(
                    "SELECT legacy_used, stop_reason FROM provider_recovery_budget_baselines
                     WHERE agent_id='agent-a' AND root_message_id='legacy-root'",
                    [],
                    |row| Ok((row.get::<_, u32>(0)?, row.get::<_, Option<String>>(1)?)),
                )
                .optional()?)
        })
    };
    assert_eq!(baseline(&db)?, None);
    let commit = db.transitions().commit_queue(&denied)?;
    assert!(commit.applied);
    assert!(commit.effects.queued_messages.is_empty());
    assert_eq!(baseline(&db)?, Some((8, None)));
    assert_eq!(
        db.queue_entries().latest(&legacy.id)?.unwrap().status,
        QueueEntryStatus::Processed,
    );
    assert!(db
        .messages()
        .by_id(Some("agent-a"), &denied.message_evidence[0].id)?
        .is_none());
    let exhausted = |commit: &TransitionCommit, root: &str| {
        assert!(commit.effects.audit_events.iter().any(|event| {
            event.kind == "provider_recovery_budget_exhausted"
                && event.data["root_message_id"] == root
                && event.data["used"] == 8
                && event.data["limit"] == 8
        }));
    };
    exhausted(&commit, "legacy-root");

    let mut fresh = message("fresh-root");
    let (admission, _) = provider_recovery_budget_commands(&fresh, "fresh-root", 20);
    assert!(db.transitions().commit_queue(&admission)?.applied);
    for index in 20..28 {
        let (_, command) = provider_recovery_budget_commands(&fresh, "fresh-root", index);
        let commit = db.transitions().commit_queue(&command)?;
        assert_eq!(commit.effects.queued_messages.len(), 1);
        fresh = command.message_evidence[0].clone();
    }
    drop(db);
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    assert_eq!(baseline(&db)?, Some((8, None)));
    assert!(!db.transitions().commit_queue(&denied)?.applied);
    let (_, fresh_ninth) = provider_recovery_budget_commands(&fresh, "fresh-root", 28);
    let commit = db.transitions().commit_queue(&fresh_ninth)?;
    assert!(commit.applied);
    assert!(commit.effects.queued_messages.is_empty());
    exhausted(&commit, "fresh-root");
    Ok(())
}

#[test]
fn queue_transition_indexes_new_message_evidence_once() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    let mut input = message("message-index-queue");
    input
        .source_refs
        .insert("origin".into(), "trusted-origin:fixed".into());
    let command = QueueTransitionCommand {
        agent_id: "agent-a".into(),
        operation: QueueOperation::Admit,
        mutation: QueueMutation::Upsert(QueueEntryRecord {
            message_id: "message-index-queue".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        }),
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: vec![input],
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: Vec::new(),
        notify_scheduler: false,
        fault: None,
        brief_evidence: Vec::new(),
    };

    let first = db.transitions().commit_queue(&command)?;
    assert!(first.applied);
    assert!(first.effects.notify_memory_index);
    let stored = db
        .messages()
        .by_id(Some("agent-a"), "message-index-queue")?
        .unwrap();
    assert!(command.message_evidence[0].message_seq.is_none());
    assert_eq!(stored.message_seq, Some(1));
    assert_eq!(first.effects.messages, vec![stored.clone()]);
    assert_eq!(first.effects.queued_messages, vec![stored]);
    let rows = db.runtime_index_outbox().read_after("agent-a", 0, 10)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].source_ref, "message:message-index-queue");
    assert_eq!(rows[0].reason.as_deref(), Some("message_written"));

    let replay = db.transitions().commit_queue(&command)?;
    assert!(!replay.applied);
    assert!(replay.effects.messages.is_empty());
    assert!(replay.effects.queued_messages.is_empty());
    assert_eq!(
        db.runtime_index_outbox()
            .read_after("agent-a", 0, 10)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn queue_settlement_fault_preserves_claimable_queue_entry() -> Result<()> {
    for fault in [
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::AfterAuditWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
        let queued = QueueEntryRecord {
            message_id: "message-1".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        };
        db.queue_entries().upsert(&queued)?;
        let mut initial_state = AgentState::new("agent-a");
        initial_state.pending = 1;
        db.agent_states().upsert_for_fixture(&initial_state)?;
        let mut settled_state = initial_state.clone();
        settled_state.pending = 0;
        let transcript = TranscriptEntry::new(
            "agent-a",
            crate::types::TranscriptEntryKind::IncomingMessage,
            None,
            Some(queued.message_id.clone()),
            serde_json::json!({}),
        );
        let mut processed = queued.clone();
        processed.status = QueueEntryStatus::Processed;
        processed.updated_at = now + chrono::Duration::seconds(1);

        db.transitions()
            .commit_queue(&QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Settle,
                mutation: QueueMutation::Upsert(processed),
                scheduler_claim_work_item: None,
                agent_state: Some(AgentStateMutation {
                    expected: Some(Box::new(initial_state.clone())),
                    record: Box::new(settled_state),
                }),
                message_evidence: Vec::new(),
                transcript_entries: vec![transcript],
                turn_record: None,
                audit_events: vec![AuditEvent::legacy("queue_settled", serde_json::json!({}))],
                notify_scheduler: true,
                fault: Some(fault),
                brief_evidence: Vec::new(),
            })
            .unwrap_err();

        let latest = db.queue_entries().latest_all()?;
        assert_eq!(latest.len(), 1);
        assert_eq!(latest[0].status, QueueEntryStatus::Queued);
        assert_eq!(db.agent_states().latest("agent-a")?, Some(initial_state));
        assert!(db.transcript_entries().all(Some("agent-a"))?.is_empty());
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
    }
    Ok(())
}

#[test]
fn queue_terminal_settlement_interrupts_deferred_completion_tool_for_all_exit_reasons() -> Result<()>
{
    for (case, reason, queue_status) in [
        ("cancel", "operator_aborted", QueueEntryStatus::Interrupted),
        ("shutdown", "daemon_shutdown", QueueEntryStatus::Interrupted),
        ("runtime-error", "runtime_error", QueueEntryStatus::Aborted),
        ("restart", "runtime_restart", QueueEntryStatus::Interrupted),
    ] {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
        let message_id = format!("message-deferred-completion-{case}");
        let turn_id = format!("turn-deferred-completion-{case}");
        let queued = QueueEntryRecord {
            message_id,
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Dequeued,
            created_at: now,
            updated_at: now,
        };
        db.queue_entries().upsert(&queued)?;
        let deferred = deferred_completion_tool(&turn_id, now);
        db.evidence().append_tool_execution(&deferred)?;
        let terminal = crate::types::TurnTerminalRecord {
            turn_id,
            turn_index: 1,
            kind: crate::types::TurnTerminalKind::Aborted,
            reason: Some(reason.into()),
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: now + chrono::Duration::seconds(2),
            duration_ms: 2_000,
        };
        let mut turn = TurnRecord::new("agent-a", &terminal.turn_id, terminal.turn_index);
        turn.tool_execution_ids = vec![deferred.id.clone()];
        turn.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(&terminal));
        let mut settled_queue = queued;
        settled_queue.status = queue_status;
        settled_queue.updated_at = terminal.completed_at;

        let commit = db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Settle,
                mutation: QueueMutation::Upsert(settled_queue),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: Some(turn),
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &ExecutionProtocolTransition::default(),
        )?;
        assert!(commit.applied);

        let interrupted = db
            .evidence()
            .tool_execution_by_id("agent-a", &deferred.id)?
            .expect("terminal settlement must retain the tool execution");
        assert_eq!(commit.effects.tool_executions, vec![interrupted.clone()]);
        assert_eq!(
            commit.effects.turns,
            vec![db
                .turn_records()
                .by_id(Some("agent-a"), &terminal.turn_id)?
                .unwrap()]
        );
        assert_eq!(interrupted.status, ToolExecutionStatus::Interrupted);
        assert_eq!(interrupted.completed_at, Some(terminal.completed_at));
        assert_eq!(interrupted.output["reason"], reason);
        assert_eq!(
            interrupted.output["completion_request_id"],
            "completion-request-a"
        );
    }
    Ok(())
}

#[test]
fn queue_terminal_fault_rolls_back_deferred_tool_interruption() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    let queued = QueueEntryRecord {
        message_id: "message-deferred-completion-fault".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    };
    db.queue_entries().upsert(&queued)?;
    let deferred = deferred_completion_tool("turn-deferred-completion-fault", now);
    db.evidence().append_tool_execution(&deferred)?;
    let terminal = crate::types::TurnTerminalRecord {
        turn_id: "turn-deferred-completion-fault".into(),
        turn_index: 1,
        kind: crate::types::TurnTerminalKind::Aborted,
        reason: Some("runtime_restart".into()),
        last_assistant_message: None,
        no_brief_reason: None,
        checkpoint: None,
        completed_at: now + chrono::Duration::seconds(2),
        duration_ms: 2_000,
    };
    let mut turn = TurnRecord::new("agent-a", &terminal.turn_id, terminal.turn_index);
    turn.tool_execution_ids = vec![deferred.id.clone()];
    turn.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(&terminal));
    let mut interrupted_queue = queued.clone();
    interrupted_queue.status = QueueEntryStatus::Interrupted;
    interrupted_queue.updated_at = terminal.completed_at;

    db.transitions()
        .commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Settle,
                mutation: QueueMutation::Upsert(interrupted_queue),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: Some(turn),
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: Some(TransitionFaultPoint::AfterCanonicalWrites),
                brief_evidence: Vec::new(),
            },
            &ExecutionProtocolTransition::default(),
        )
        .unwrap_err();

    assert_eq!(db.queue_entries().latest_all()?, vec![queued]);
    assert_eq!(
        db.evidence()
            .tool_execution_by_id("agent-a", &deferred.id)?
            .expect("deferred record must remain after rollback"),
        deferred
    );
    assert!(db
        .turn_records()
        .recent_for_agent("agent-a", 10)?
        .is_empty());
    Ok(())
}

#[test]
fn queue_claim_and_execution_admission_roll_back_together() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    let queued = QueueEntryRecord {
        message_id: "message-execution-fault".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    db.queue_entries().upsert(&queued)?;
    let mut claimed = queued.clone();
    claimed.status = QueueEntryStatus::Dequeued;
    claimed.updated_at += chrono::Duration::seconds(1);

    db.transitions()
        .commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Claim,
                mutation: QueueMutation::Consume(claimed),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: Some(TransitionFaultPoint::AfterCanonicalWrites),
                brief_evidence: Vec::new(),
            },
            &execution_admission(
                &queued.message_id,
                "attempt-execution-fault",
                "work-execution-fault",
            ),
        )
        .unwrap_err();

    assert_eq!(db.queue_entries().latest_all()?, vec![queued]);
    let connection = db.connection()?;
    let partitions: i64 = connection.query_row(
        "SELECT COUNT(*) FROM execution_protocol_partitions",
        [],
        |row| row.get(0),
    )?;
    let attempts: i64 = connection.query_row(
        "SELECT COUNT(*) FROM execution_protocol_attempts",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(partitions, 0);
    assert_eq!(attempts, 0);
    Ok(())
}

#[test]
fn queue_compare_and_set_rejects_changed_claim_without_side_effects() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    let expected = QueueEntryRecord {
        message_id: "message-recovery-cas".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    };
    db.queue_entries().upsert(&expected)?;
    let mut refreshed = expected.clone();
    refreshed.updated_at += chrono::Duration::seconds(1);
    db.queue_entries().upsert(&refreshed)?;
    let mut processed = expected.clone();
    processed.status = QueueEntryStatus::Processed;
    processed.updated_at += chrono::Duration::seconds(2);

    let commit = db.transitions().commit_queue(&QueueTransitionCommand {
        agent_id: "agent-a".into(),
        operation: QueueOperation::Settle,
        mutation: QueueMutation::CompareAndSet {
            expected,
            record: processed,
        },
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: Vec::new(),
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: vec![AuditEvent::legacy(
            "stale_recovery_claim_settled",
            serde_json::json!({}),
        )],
        notify_scheduler: true,
        fault: None,
        brief_evidence: Vec::new(),
    })?;

    assert!(!commit.applied);
    assert_eq!(db.queue_entries().latest_all()?, vec![refreshed]);
    assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
    Ok(())
}

#[test]
fn queue_claim_revalidates_runnable_work_item_inside_transaction() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let work_item = work_item("work-stale-claim");
    db.work_items().insert_new(&work_item)?;
    db.wait_conditions()
        .upsert(&wait_condition("wait-stale-claim", &work_item.id, "task-1"))?;
    let now = Utc::now();
    let queued = QueueEntryRecord {
        message_id: "message-stale-claim".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    db.queue_entries().upsert(&queued)?;
    let mut claimed = queued.clone();
    claimed.status = QueueEntryStatus::Dequeued;
    claimed.updated_at += chrono::Duration::seconds(1);

    let error = db
        .transitions()
        .commit_queue(&QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Claim,
            mutation: QueueMutation::Consume(claimed),
            scheduler_claim_work_item: Some(SchedulerClaimWorkItemExpectation::Runnable(
                work_item.clone(),
            )),
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: vec![AuditEvent::legacy(
                "queue_entry_claimed",
                serde_json::json!({}),
            )],
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        })
        .unwrap_err();

    let conflict = error
        .downcast_ref::<RuntimeStateTransitionConflict>()
        .expect("non-runnable WorkItem claim should return typed conflict");
    assert_eq!(conflict.domain(), "scheduler_claim_work_item");
    assert_eq!(conflict.record_id(), work_item.id);
    assert!(conflict.retryable());
    assert_eq!(db.queue_entries().latest_all()?, vec![queued]);
    assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
    Ok(())
}

#[test]
fn pure_cas_or_claim_miss_and_hit_preserve_conflicting_evidence_rejection_without_hot_path_precheck(
) -> Result<()> {
    use crate::{
        runtime::resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
        },
        runtime_db::{
            evidence::{upsert_agent_identity_tx, upsert_agent_state_tx},
            input_evidence_snapshot::{
                capture_input_evidence_upgrade_tx, prune_input_evidence_for_test_tx,
                InputEvidenceSnapshotError, INPUT_EVIDENCE_SCHEMA,
            },
        },
        types::{
            AgentState, MessageBody, MessageKind, MessageOrigin, TranscriptEntry,
            TranscriptEntryKind, TurnTerminalKind, TurnTerminalSummary,
        },
    };

    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    db.transaction(|tx| {
        tx.execute_batch(INPUT_EVIDENCE_SCHEMA)?;
        capture_input_evidence_upgrade_tx(tx, now)?;
        let mut agent_a = active_agent("agent-a");
        agent_a.incarnation = 2;
        upsert_agent_identity_tx(tx, &agent_a)?;
        upsert_agent_state_tx(tx, &AgentState::new("agent-a"))?;
        upsert_agent_identity_tx(tx, &active_agent("agent-b"))?;
        upsert_agent_state_tx(tx, &AgentState::new("agent-b"))
    })?;
    let scope_a_v1 = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    };
    let scope_a_v2 = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 2,
    };
    let scope_b = InputEvidenceScope {
        agent_id: "agent-b".into(),
        identity_incarnation: 1,
    };

    // Seed 4 conflicting transcript IDs and 1 conflicting message ID:
    // 1) foreign agent (`agent-b`), 2) prior incarnation (`incarnation = 1`),
    // 3) historical unowned `NULL`, 4) pruned bodyless tombstone on `scope_a_v2`.
    let make_transcript = |agent: &str, id: &str| {
        let mut t = TranscriptEntry::new(
            agent,
            TranscriptEntryKind::IncomingMessage,
            None,
            None,
            serde_json::json!({"id": id}),
        );
        t.id = id.into();
        t
    };
    db.transcript_entries()
        .append_in_scope(&scope_b, &make_transcript("agent-b", "conflict-foreign"))?;
    db.transcript_entries()
        .upsert(&make_transcript("agent-a", "conflict-null"))?;
    db.transaction(|tx| {
        let prior = make_transcript("agent-a", "conflict-old-inc");
        crate::runtime_db::evidence::upsert_transcript_entry_tx(tx, &prior)?;
        tx.execute(
            "UPDATE transcript_entries SET identity_incarnation = 1, input_evidence_revision = 1 WHERE evidence_id = ?1",
            [&prior.id],
        )?;
        Ok(())
    })?;
    db.transcript_entries().append_in_scope(
        &scope_a_v2,
        &make_transcript("agent-a", "conflict-pruned-bodyless"),
    )?;
    db.transaction(|tx| {
        prune_input_evidence_for_test_tx(
            tx,
            &scope_a_v2,
            &[Key::new(Family::Transcript, "conflict-pruned-bodyless")],
        )?;
        tx.execute(
            "DELETE FROM transcript_entries WHERE evidence_id = 'conflict-pruned-bodyless'",
            [],
        )?;
        Ok(())
    })?;

    // Also seed an unowned historical `NULL` message ID for Admit / ProviderRecovery side-effect tests.
    let mut null_msg = message("conflict-null-msg");
    null_msg.id = "conflict-null-msg".into();
    db.messages().upsert(&null_msg)?;

    let dequeued = QueueEntryRecord {
        message_id: "active-queue-msg".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    };
    db.queue_entries().upsert(&dequeued)?;
    let stale_expected = QueueEntryRecord {
        updated_at: now - chrono::Duration::seconds(10),
        ..dequeued.clone()
    };
    let mut settled_target = dequeued.clone();
    settled_target.status = QueueEntryStatus::Processed;
    settled_target.updated_at += chrono::Duration::seconds(1);

    let seq_snapshot = |db: &RuntimeDb| -> Result<(i64, i64, i64)> {
        let conn = db.connection()?;
        let receipts: i64 =
            conn.query_row("SELECT COUNT(*) FROM input_mutation_receipts", [], |r| {
                r.get(0)
            })?;
        let birth: i64 = conn.query_row(
            "SELECT COALESCE((SELECT last_value FROM runtime_sequences WHERE domain='input_evidence_birth' AND scope_key='agent-a'), 0)",
            [],
            |r| r.get(0),
        )?;
        let mutation: i64 = conn.query_row(
            "SELECT COALESCE((SELECT last_value FROM runtime_sequences WHERE domain='input_evidence_mutation' AND scope_key='agent:agent-a'), 0)",
            [],
            |r| r.get(0),
        )?;
        Ok((receipts, birth, mutation))
    };
    let baseline_seqs = seq_snapshot(&db)?;

    // Baseline: a valid unused candidate ID on pure CAS/Claim miss still returns
    // `applied == false` with zero writes, zero receipts, empty delta, and zero cursor advance.
    let valid_unused = make_transcript("agent-a", "valid-unused-candidate");
    let clean_cas_miss =
        db.transitions_in_scope(&scope_a_v2)
            .commit_queue(&QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Settle,
                mutation: QueueMutation::CompareAndSet {
                    expected: stale_expected.clone(),
                    record: settled_target.clone(),
                },
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: vec![valid_unused.clone()],
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            })?;
    assert!(!clean_cas_miss.applied);
    assert!(clean_cas_miss
        .effects
        .input_evidence_delta
        .records
        .is_empty());
    assert!(clean_cas_miss
        .effects
        .input_evidence_delta
        .query_advance
        .is_none());
    assert!(db
        .transcript_entries()
        .by_id(None, &valid_unused.id)?
        .is_none());
    assert_eq!(seq_snapshot(&db)?, baseline_seqs);

    for (conflict_id, expected_substring) in [
        ("conflict-foreign", "belongs to another agent"),
        ("conflict-old-inc", "not owned by this incarnation"),
        ("conflict-null", "needs qualified preparation"),
        (
            "conflict-pruned-bodyless",
            "cannot reuse a pruned evidence ID",
        ),
    ] {
        let candidate = make_transcript("agent-a", conflict_id);

        // A. Active pure CAS miss: unused conflicting candidate evidence ID is NOT
        // prechecked; the miss performs zero writes, zero receipts, empty delta,
        // zero cursor advance, and zero audit/publication.
        let cas_miss =
            db.transitions_in_scope(&scope_a_v2)
                .commit_queue(&QueueTransitionCommand {
                    agent_id: "agent-a".into(),
                    operation: QueueOperation::Settle,
                    mutation: QueueMutation::CompareAndSet {
                        expected: stale_expected.clone(),
                        record: settled_target.clone(),
                    },
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: vec![candidate.clone()],
                    turn_record: None,
                    audit_events: vec![AuditEvent::legacy(
                        "should_not_commit",
                        serde_json::json!({}),
                    )],
                    notify_scheduler: false,
                    fault: None,
                    brief_evidence: Vec::new(),
                })?;
        assert!(!cas_miss.applied, "case={conflict_id}");
        assert!(cas_miss.delivery_receipt.is_none(), "case={conflict_id}");
        assert!(
            cas_miss.effects.input_evidence_delta.records.is_empty(),
            "case={conflict_id}"
        );
        assert!(
            cas_miss
                .effects
                .input_evidence_delta
                .query_advance
                .is_none(),
            "case={conflict_id}"
        );
        assert!(
            cas_miss.effects.audit_events.is_empty(),
            "case={conflict_id}"
        );
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        assert_eq!(seq_snapshot(&db)?, baseline_seqs, "case={conflict_id}");
        assert_eq!(
            db.queue_entries().latest(&dequeued.message_id)?,
            Some(dequeued.clone())
        );

        // B. Active pure Claim miss (already `Dequeued`, so `QueueOperation::Claim` fails `Consume`):
        // unused conflicting candidate ID is skipped with zero writes/receipts/delta/cursor advance.
        let mut claim_record = dequeued.clone();
        claim_record.updated_at += chrono::Duration::seconds(2);
        let claim_miss =
            db.transitions_in_scope(&scope_a_v2)
                .commit_queue(&QueueTransitionCommand {
                    agent_id: "agent-a".into(),
                    operation: QueueOperation::Claim,
                    mutation: QueueMutation::Consume(claim_record),
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: vec![candidate.clone()],
                    turn_record: None,
                    audit_events: Vec::new(),
                    notify_scheduler: false,
                    fault: None,
                    brief_evidence: Vec::new(),
                })?;
        assert!(!claim_miss.applied, "case={conflict_id}");
        assert!(
            claim_miss.effects.input_evidence_delta.records.is_empty(),
            "case={conflict_id}"
        );
        assert!(
            claim_miss
                .effects
                .input_evidence_delta
                .query_advance
                .is_none(),
            "case={conflict_id}"
        );
        assert_eq!(seq_snapshot(&db)?, baseline_seqs, "case={conflict_id}");

        // C. CAS hit with the exact same conflicting ID: fails at the SQL write boundary
        // and rolls back the entire transaction!
        let hit_err = db
            .transitions_in_scope(&scope_a_v2)
            .commit_queue(&QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Settle,
                mutation: QueueMutation::CompareAndSet {
                    expected: dequeued.clone(),
                    record: settled_target.clone(),
                },
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: vec![candidate],
                turn_record: None,
                audit_events: vec![AuditEvent::legacy(
                    "rolled_back_event",
                    serde_json::json!({}),
                )],
                notify_scheduler: true,
                fault: None,
                brief_evidence: Vec::new(),
            })
            .expect_err("CAS hit with conflicting evidence ID must fail and roll back");
        assert!(
            format!("{hit_err:#}").contains(expected_substring),
            "case={conflict_id}: expected `{expected_substring}`, got `{hit_err:#}`"
        );
        assert_eq!(
            db.queue_entries().latest(&dequeued.message_id)?,
            Some(dequeued.clone()),
            "case={conflict_id}: queue mutation must roll back on evidence conflict"
        );
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        assert_eq!(seq_snapshot(&db)?, baseline_seqs, "case={conflict_id}");
    }

    // D. `QueueOperation::Admit` (`trigger_wait_and_enqueue`) and `SettleWithProviderRecovery`
    // must validate referenced/side-effect-deriving IDs BEFORE deriving waits or recovery budget!
    let admit_err = db
        .transitions_in_scope(&scope_a_v2)
        .commit_queue(&QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: null_msg.id.clone(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: vec![null_msg.clone()],
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        })
        .expect_err("Admit with historical NULL message ID must fail with NeedsPreparation");
    assert!(admit_err
        .downcast_ref::<InputEvidenceSnapshotError>()
        .is_some_and(|e| matches!(e, InputEvidenceSnapshotError::NeedsPreparation { .. })));
    assert!(db.queue_entries().latest(&null_msg.id)?.is_none());

    // `SettleWithProviderRecovery` referencing a terminal Turn owned by an older incarnation
    // must reject even when `!mutation_applied` (queue entry already `Processed`) would
    // otherwise enter the settlement-retry branch!
    let source = message("rec-source");
    let (rec_admit, rec_settle) = provider_recovery_budget_commands(&source, "rec-root", 77);
    assert!(
        db.transitions_in_scope(&scope_a_v2)
            .commit_queue(&rec_admit)?
            .applied
    );
    if let QueueMutation::SettleWithProviderRecovery { record, .. } = &rec_settle.mutation {
        db.queue_entries().upsert(record)?;
    }
    let old_terminal_turn = rec_settle.turn_record.as_ref().unwrap().clone();
    db.transaction(|tx| {
        upsert_turn_record_tx(tx, &old_terminal_turn)?;
        tx.execute(
            "UPDATE turn_records SET identity_incarnation = 1, input_evidence_revision = 1 WHERE turn_id = ?1",
            [&old_terminal_turn.turn_id],
        )?;
        Ok(())
    })?;
    let rec_err = db
        .transitions_in_scope(&scope_a_v2)
        .commit_queue(&rec_settle)
        .expect_err("SettleWithProviderRecovery must reject foreign-incarnation turn fence");
    assert!(
        format!("{rec_err:#}").contains("not owned by this incarnation"),
        "expected incarnation ownership error, got: {rec_err:#}"
    );

    // E. Active unapplied `WorkItem` no-op (`!applied`) skips unused candidate `brief_evidence`
    // with zero writes, empty delta, and zero publication.
    let mut existing_work = work_item("work-noop");
    existing_work.agent_id = "agent-a".into();
    db.work_items().insert_new(&existing_work)?;
    let mut foreign_brief = BriefRecord::new(
        "agent-b",
        crate::types::BriefKind::Result,
        "foreign",
        None,
        None,
    );
    foreign_brief.id = "brief-foreign-on-noop".into();
    db.evidence()
        .append_brief_in_scope(&scope_b, &foreign_brief, &[])?;
    let mut conflicting_brief = foreign_brief.clone();
    conflicting_brief.agent_id = "agent-a".into();
    let work_noop =
        db.transitions_in_scope(&scope_a_v2)
            .commit_work_item(&WorkItemTransitionCommand {
                agent_id: "agent-a".into(),
                mutation: WorkItemMutation::Insert {
                    record: existing_work,
                },
                agent_state: None,
                brief_evidence: vec![conflicting_brief],
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: false,
                fault: None,
            })?;
    assert!(!work_noop.applied);
    assert!(work_noop.effects.input_evidence_delta.records.is_empty());
    assert_eq!(
        db.evidence()
            .brief_by_id("agent-b", "brief-foreign-on-noop")?
            .unwrap()
            .agent_id,
        "agent-b"
    );

    // F. `Deleting` cleanup admission is NOT exempt even on a pure CAS miss:
    // unauthorized candidate IDs are rejected upfront by `ExistingAdmissionInputProof`.
    let mut deleting_identity = db.agent_identities().latest("agent-a")?.unwrap();
    deleting_identity.status = crate::types::AgentRegistryStatus::Deleting;
    deleting_identity.updated_at = now + chrono::Duration::seconds(20);
    db.transaction(|tx| upsert_agent_identity_tx(tx, &deleting_identity))?;
    let cleanup_proof = db.transaction(|tx| {
        crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(
            tx,
            &scope_a_v2,
            std::collections::BTreeSet::from([Key::new(Family::Message, &source.id)]),
            std::collections::BTreeSet::new(),
        )
    })?;
    let deleting_repo = RuntimeTransitionRepository {
        db: &db,
        input_scope: Some(scope_a_v2.clone()),
        cleanup_input: Some(&cleanup_proof),
    };
    let deleting_miss_err = deleting_repo
        .commit_queue(&QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Settle,
            mutation: QueueMutation::CompareAndSet {
                expected: stale_expected,
                record: settled_target,
            },
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: vec![make_transcript("agent-a", "unadmitted-cleanup-transcript")],
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        })
        .expect_err("Deleting cleanup admission must still reject unauthorized candidate IDs even on CAS miss");
    assert!(
        format!("{deleting_miss_err:#}").contains("outside the original cleanup footprint"),
        "expected cleanup footprint rejection, got: {deleting_miss_err:#}"
    );
    let _ = scope_a_v1;
    Ok(())
}

#[test]
fn terminal_turn_open_tool_interruption_validates_each_row_in_single_scan_and_rolls_back_midway(
) -> Result<()> {
    use crate::{
        runtime::resident_input_evidence::InputEvidenceScope,
        runtime_db::{
            evidence::{upsert_agent_identity_tx, upsert_agent_state_tx},
            input_evidence_snapshot::{
                capture_input_evidence_upgrade_tx, InputEvidenceSnapshotError,
                INPUT_EVIDENCE_SCHEMA,
            },
        },
        types::{AgentState, ToolExecutionRecord, TurnTerminalKind, TurnTerminalSummary},
    };

    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    let scope = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    };
    db.transaction(|tx| {
        tx.execute_batch(INPUT_EVIDENCE_SCHEMA)?;
        capture_input_evidence_upgrade_tx(tx, now)?;
        upsert_agent_identity_tx(tx, &active_agent("agent-a"))?;
        upsert_agent_state_tx(tx, &AgentState::new("agent-a"))
    })?;

    let msg = message("turn-tool-msg");
    db.messages()
        .append_with_index_changes_in_scope(&scope, &msg, &[])?;
    let dequeued = QueueEntryRecord {
        message_id: msg.id.clone(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    };
    db.queue_entries().upsert(&dequeued)?;

    let turn = active_turn("agent-a", "turn-open-tools", 1, Some(&msg.id), now);
    db.turn_records().upsert_in_scope(&scope, &turn)?;

    let make_deferred_tool = |id: &str, offset_ms: i64| ToolExecutionRecord {
        id: id.into(),
        agent_id: "agent-a".into(),
        work_item_id: None,
        turn_index: 1,
        turn_id: Some(turn.turn_id.clone()),
        tool_name: "delegate_test".into(),
        created_at: now + chrono::Duration::milliseconds(offset_ms),
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Deferred,
        input: serde_json::json!({}),
        output: serde_json::json!({}),
        summary: "deferred".into(),
        call_binding: None,
        invocation_surface: None,
    };
    // `tool-1` (ordered first) is properly owned by `scope`; `tool-2` (ordered second)
    // is an unowned historical `identity_incarnation IS NULL` row.
    let tool_1 = make_deferred_tool("open-tool-1", 1);
    let tool_2 = make_deferred_tool("open-tool-2", 2);
    db.evidence()
        .append_tool_execution_in_scope(&scope, &tool_1, &[])?;
    db.evidence().append_tool_execution(&tool_2)?;

    let mut terminal_turn = turn.clone();
    terminal_turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: now + chrono::Duration::seconds(5),
        duration_ms: 5000,
    });
    let mut processed = dequeued.clone();
    processed.status = QueueEntryStatus::Processed;
    processed.updated_at = now + chrono::Duration::seconds(5);

    let err = db
        .transitions_in_scope(&scope)
        .commit_queue(&QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Settle,
            mutation: QueueMutation::CompareAndSet {
                expected: dequeued.clone(),
                record: processed,
            },
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: Some(terminal_turn),
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        })
        .expect_err("mid-scan unowned open tool execution must abort terminal settlement");
    assert!(
        err.downcast_ref::<InputEvidenceSnapshotError>()
            .is_some_and(|e| matches!(e, InputEvidenceSnapshotError::NeedsPreparation { .. })),
        "expected NeedsPreparation on tool-2, got: {err:#}"
    );

    // Verify atomic rollback: `tool-1` must still be `Deferred`, `turn` non-terminal, `queue` `Dequeued`.
    assert_eq!(
        db.evidence()
            .tool_execution_by_id(&scope.agent_id, &tool_1.id)?
            .unwrap()
            .status,
        ToolExecutionStatus::Deferred
    );
    assert!(db
        .turn_records()
        .by_id(Some("agent-a"), &turn.turn_id)?
        .unwrap()
        .terminal
        .is_none());
    assert_eq!(
        db.queue_entries().latest(&dequeued.message_id)?,
        Some(dequeued)
    );
    Ok(())
}
