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
