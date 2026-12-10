use super::*;

#[test]
fn completion_commit_replay_is_a_noop_after_agent_state_advances() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    let mut open = work_item("work-completion-replay");
    open.updated_at = now;
    db.work_items().insert_new(&open)?;
    db.agent_identities().upsert(&AgentIdentityRecord::new(
        "agent-a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))?;
    let mut initial_state = AgentState::new("agent-a");
    initial_state.current_work_item_id = Some(open.id.clone());
    initial_state.current_turn_work_item_id = Some(open.id.clone());
    db.agent_states().upsert_for_fixture(&initial_state)?;

    let queued = QueueEntryRecord {
        message_id: "message-completion-replay".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    db.transitions().commit_queue_with_execution_protocol(
        &QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(queued.clone()),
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
        &execution_admission(&queued.message_id, "attempt-completion-replay", &open.id),
    )?;
    let mut dequeued = queued.clone();
    dequeued.status = QueueEntryStatus::Dequeued;
    dequeued.updated_at = now + chrono::Duration::seconds(1);
    db.transitions().commit_queue(&QueueTransitionCommand {
        agent_id: "agent-a".into(),
        operation: QueueOperation::Claim,
        mutation: QueueMutation::Consume(dequeued.clone()),
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: Vec::new(),
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: Vec::new(),
        notify_scheduler: false,
        fault: None,
        brief_evidence: Vec::new(),
    })?;

    let turn_id = "turn-completion-replay";
    let mut brief = BriefRecord::new(
        "agent-a",
        BriefKind::Result,
        "completion replay result",
        None,
        None,
    );
    brief.work_item_id = Some(open.id.clone());
    brief.turn_id = Some(turn_id.into());
    brief.related_message_id = Some(queued.message_id.clone());
    let mut completed = open.clone();
    completed.revision = 2;
    completed.state = WorkItemState::Completed;
    completed.result_brief_id = Some(brief.id.clone());
    completed.result_summary = Some(brief.text.clone());
    completed.completion_intent = Some(WorkItemCompletionIntent {
        work_item_id: completed.id.clone(),
        source_activation_id: Some("attempt-completion-replay".into()),
        source_message_id: Some(queued.message_id.clone()),
        source_turn_id: Some(turn_id.into()),
        expected_work_revision: open.revision,
        report_requirement: CompletionReportRequirement::Required,
        report_state: CompletionReportState::Bound,
        result_brief_id: Some(brief.id.clone()),
        created_at: now,
        updated_at: now,
    });
    completed.updated_at = now + chrono::Duration::seconds(2);
    let tool_execution = ToolExecutionRecord {
        id: "tool-completion-replay".into(),
        agent_id: "agent-a".into(),
        work_item_id: Some(open.id.clone()),
        turn_index: 1,
        turn_id: Some(turn_id.into()),
        tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
        created_at: now,
        completed_at: Some(now + chrono::Duration::seconds(2)),
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({"work_item_id": open.id}),
        output: serde_json::json!({"status": "completed"}),
        summary: "completed WorkItem".into(),
        call_binding: None,
        invocation_surface: None,
    };
    let mut turn = TurnRecord::new("agent-a", turn_id, 1);
    turn.current_work_item_id = Some(open.id.clone());
    turn.input_message_ids = vec![queued.message_id.clone()];
    turn.tool_execution_ids = vec![tool_execution.id.clone()];
    turn.produced_brief_ids = vec![brief.id.clone()];
    turn.completed_work_item_ids = vec![open.id.clone()];
    turn.created_at = now;
    let mut processed = dequeued;
    processed.status = QueueEntryStatus::Processed;
    processed.updated_at = now + chrono::Duration::seconds(2);
    let mut committed_state = initial_state.clone();
    committed_state.current_work_item_id = None;
    committed_state.current_turn_work_item_id = None;
    committed_state.current_turn_id = Some(turn_id.into());
    let audit = AuditEvent::legacy(
        "completion_commit_replay",
        serde_json::json!({"work_item_id": open.id}),
    );
    let index_change = index_change("work_item", &open.id);
    let command = QueueTransitionCommand {
        agent_id: "agent-a".into(),
        operation: QueueOperation::Settle,
        mutation: QueueMutation::Upsert(processed),
        scheduler_claim_work_item: None,
        agent_state: Some(AgentStateMutation {
            expected: Some(Box::new(initial_state)),
            record: Box::new(committed_state.clone()),
        }),
        message_evidence: Vec::new(),
        transcript_entries: Vec::new(),
        turn_record: Some(turn),
        audit_events: vec![audit],
        notify_scheduler: true,
        fault: None,
        brief_evidence: vec![brief.clone()],
    };
    let execution = ExecutionProtocolTransition {
        bootstrap: None,
        commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
            outcome: ExecutionOutcomeRecord {
                outcome_id: "outcome-completion-replay".into(),
                attempt_id: "attempt-completion-replay".into(),
                outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Complete {
                    completion: brief.id.clone(),
                }),
                created_at: now.to_rfc3339(),
            },
        })],
    };
    let completion = CompletionTransition {
        requires_execution_continuation: true,
        work_items: vec![WorkItemMutation::Update {
            record: completed,
            expected_revision: open.revision,
        }],
        wait_conditions: Vec::new(),
        continuation_expectations: Vec::new(),
        continuations: Vec::new(),
        tool_execution,
        index_changes: vec![index_change],
    };

    assert!(
        db.transitions()
            .commit_queue_with_completion(&command, &execution, &completion)?
            .applied
    );
    assert!(
        !db.transitions()
            .commit_queue_with_completion(&command, &execution, &completion)?
            .applied
    );
    assert_eq!(db.agent_states().latest("agent-a")?, Some(committed_state));
    assert_eq!(db.audit_events().recent(Some("agent-a"), 10)?.len(), 1);
    assert_eq!(
        db.runtime_index_outbox()
            .read_after("agent-a", 0, 10)?
            .len(),
        1
    );
    let connection = db.connection()?;
    for (table, expected) in [
        ("queue_entries", 1_i64),
        ("work_items", 1),
        ("turn_records", 1),
        ("briefs", 1),
        ("tool_executions", 1),
        ("execution_protocol_outcomes", 1),
    ] {
        let count: i64 =
            connection.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })?;
        assert_eq!(count, expected, "{table} must remain exactly-once");
    }
    Ok(())
}

#[test]
fn wait_registration_and_execution_settlement_roll_back_together() -> Result<()> {
    for fault in [
        TransitionFaultPoint::AfterValidation,
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::AfterAuditWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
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
        let admission = execution_admission("message-wait", "attempt-wait", "work-wait");
        db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: "message-wait".into(),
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
        let wait = wait_condition("wait-execution", "work-wait", "task-wait");
        let settlement = ExecutionProtocolTransition {
            bootstrap: None,
            commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                outcome: ExecutionOutcomeRecord {
                    outcome_id: "outcome-wait".into(),
                    attempt_id: "attempt-wait".into(),
                    outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Wait {
                        wait: WaitReference {
                            wait_id: wait.id.clone(),
                        },
                    }),
                    created_at: now.to_rfc3339(),
                },
            })],
        };
        db.transitions()
            .commit_wait_with_execution_protocol(
                &WaitTransitionCommand {
                    task_result_admission: None,
                    agent_id: "agent-a".into(),
                    work_items: Vec::new(),
                    expected_wait_conditions: Vec::new(),
                    wait_conditions: vec![wait.clone()],
                    timer_wake: None,
                    agent_state: None,
                    audit_events: Vec::new(),
                    index_changes: Vec::new(),
                    notify_scheduler: false,
                    fault: Some(fault),
                },
                &settlement,
            )
            .unwrap_err();

        assert!(db.wait_conditions().latest_all()?.is_empty());
        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("admission state");
        assert_eq!(
            state.attempts["attempt-wait"].state,
            ExecutionAttemptState::Open
        );

        db.transitions().commit_wait_with_execution_protocol(
            &WaitTransitionCommand {
                task_result_admission: None,
                agent_id: "agent-a".into(),
                work_items: Vec::new(),
                expected_wait_conditions: Vec::new(),
                wait_conditions: vec![wait],
                timer_wake: None,
                agent_state: None,
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: false,
                fault: None,
            },
            &settlement,
        )?;
        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("settled state");
        assert_eq!(
            state.attempts["attempt-wait"].state,
            ExecutionAttemptState::Settled
        );
        assert_eq!(db.wait_conditions().latest_all()?.len(), 1);
    }
    Ok(())
}

// #3816 G1: a queue claim that resolves a wait and unblocks its Open
// WorkItem must synchronize the execution registration in the same
// transaction. Claims without a WorkItem-bound Admit command used to
// advance only the durable revision, stranding the registration behind
// durable state and dooming every later settlement of that WorkItem.
#[test]
fn queue_claim_wait_resolution_advances_execution_registration() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    let scope = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    };
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    db.agent_identities().upsert(&active_agent("agent-a"))?;
    let open = work_item("work-claim-wait");
    // A Ready owner has bootstrapped Task before accepting result sources.
    db.transaction(|tx| {
        crate::runtime_db::task_snapshot::prepare_task_domain_snapshot_with_budget_tx(
            tx,
            &scope,
            &crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
                record_limit: 4096,
                byte_limit: 4 * 1024 * 1024,
            },
            &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
                crate::config::StateMemoryLimits::default(),
            )?,
        )?
        .require_current()?;
        Ok(())
    })?;
    // Fixture Work must be qualified before the scoped queue claim reads it.
    let insert = PreparedInputTransition::work(
        scope.clone(),
        "insert-work-claim-wait".into(),
        now,
        WorkItemTransitionCommand {
            agent_id: "agent-a".into(),
            mutation: WorkItemMutation::Insert {
                record: open.clone(),
            },
            agent_state: None,
            brief_evidence: Vec::new(),
            audit_events: Vec::new(),
            index_changes: vec![index_change("work_item", &open.id)],
            notify_scheduler: false,
            fault: None,
        },
        ExecutionProtocolTransition::default(),
        false,
    )?;
    db.transitions_in_scope(&scope)
        .commit_prepared_transition(&insert)?;
    let admission = execution_admission(
        "message-admit-claim",
        "attempt-claim-wait",
        "work-claim-wait",
    );
    let mut source_message = MessageEnvelope::new(
        "agent-a",
        crate::types::MessageKind::InternalFollowup,
        crate::types::MessageOrigin::System {
            subsystem: "fixture".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        crate::types::MessageBody::Text {
            text: "execution that registers the wait".into(),
        },
    );
    source_message.id = "message-admit-claim".into();
    source_message.created_at = now;
    let mut turn = TurnRecord::new("agent-a", "turn-claim-wait", 1);
    turn.current_work_item_id = Some(open.id.clone());
    turn.owner = Some(crate::types::TurnOwner::WorkItem {
        work_item_id: open.id.clone(),
    });
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(
        &source_message,
    ));
    turn.input_message_ids.push(source_message.id.clone());
    db.transitions().commit_queue_with_execution_protocol(
        &QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: "message-admit-claim".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: vec![source_message],
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        },
        &admission,
    )?;
    // The settling Attempt requires an assigned Turn qualified in this
    // incarnation; an unscoped fixture write leaves only the Turn body.
    let source_claim = QueueTransitionCommand {
        agent_id: "agent-a".into(),
        operation: QueueOperation::Claim,
        mutation: QueueMutation::Consume(QueueEntryRecord {
            message_id: "message-admit-claim".into(),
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
        turn_record: Some(turn),
        audit_events: Vec::new(),
        notify_scheduler: false,
        fault: None,
        brief_evidence: Vec::new(),
    };
    let source_claim = PreparedInputTransition::queue(
        scope.clone(),
        "claim-source-claim-wait".into(),
        now,
        PreparedQueueTransition::new(source_claim),
    )?;
    db.transitions_in_scope(&scope)
        .commit_prepared_transition(&source_claim)?;
    let mut wait = wait_condition("wait-claim-wait", "work-claim-wait", "task-claim-wait");
    wait.updated_at = now;
    let register_wait = PreparedInputTransition::wait(
        scope.clone(),
        "register-wait-claim-wait".into(),
        now,
        WaitTransitionCommand {
            task_result_admission: None,
            agent_id: "agent-a".into(),
            work_items: Vec::new(),
            expected_wait_conditions: Vec::new(),
            wait_conditions: vec![wait.clone()],
            timer_wake: None,
            agent_state: None,
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: false,
            fault: None,
        },
        ExecutionProtocolTransition {
            bootstrap: None,
            commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                outcome: ExecutionOutcomeRecord {
                    outcome_id: "outcome-claim-wait".into(),
                    attempt_id: "attempt-claim-wait".into(),
                    outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Wait {
                        wait: WaitReference {
                            wait_id: wait.id.clone(),
                        },
                    }),
                    created_at: now.to_rfc3339(),
                },
            })],
        },
        None,
    )?;
    db.transitions_in_scope(&scope)
        .commit_prepared_transition(&register_wait)?;
    // The wait fires for a runtime-owned task result message.
    let mut triggered = wait.clone();
    triggered.status = WaitConditionStatus::Triggered;
    triggered.trigger_message_id = Some("message-claim-trigger".into());
    triggered.triggered_at = Some(now + chrono::Duration::seconds(1));
    triggered.updated_at = now + chrono::Duration::seconds(1);
    let trigger_wait = PreparedInputTransition::wait(
        scope.clone(),
        "trigger-wait-claim-wait".into(),
        now + chrono::Duration::seconds(1),
        WaitTransitionCommand {
            task_result_admission: None,
            agent_id: "agent-a".into(),
            work_items: Vec::new(),
            expected_wait_conditions: vec![WaitConditionExpectation {
                id: wait.id.clone(),
                agent_id: "agent-a".into(),
                status: wait.status.clone(),
                updated_at: wait.updated_at,
            }],
            wait_conditions: vec![triggered.clone()],
            timer_wake: None,
            agent_state: None,
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: false,
            fault: None,
        },
        ExecutionProtocolTransition::default(),
        None,
    )?;
    db.transitions_in_scope(&scope)
        .commit_prepared_transition(&trigger_wait)?;
    let mut trigger_message = MessageEnvelope::new(
        "agent-a",
        crate::types::MessageKind::TaskResult,
        crate::types::MessageOrigin::Task {
            task_id: "task-claim-wait".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        crate::types::MessageBody::Text {
            text: "task result triggers the registered wait".into(),
        },
    );
    trigger_message.id = "message-claim-trigger".into();
    trigger_message.task_id = Some("task-claim-wait".into());
    trigger_message.created_at = now;
    let trigger_admission = PreparedInputTransition::queue(
        scope.clone(),
        "admit-claim-trigger".into(),
        now,
        PreparedQueueTransition::new(QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: trigger_message.id.clone(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: vec![trigger_message],
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        }),
    )?;
    db.transitions_in_scope(&scope)
        .commit_prepared_transition(&trigger_admission)?;
    // The claim resolves the triggered wait and unblocks the WorkItem
    // (revision 1 -> 2) without carrying a WorkItem-bound Admit command.
    let mut resolved = triggered.clone();
    resolved.status = WaitConditionStatus::Resolved;
    resolved.updated_at = now + chrono::Duration::seconds(2);
    resolved.resolved_at = Some(now + chrono::Duration::seconds(2));
    let mut unblocked = open.clone();
    unblocked.revision = 2;
    unblocked.blocked_by = None;
    unblocked.updated_at = now + chrono::Duration::seconds(2);
    let claim = QueueTransitionCommand {
        agent_id: "agent-a".into(),
        operation: QueueOperation::Claim,
        mutation: QueueMutation::Consume(QueueEntryRecord {
            message_id: "message-claim-trigger".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Dequeued,
            created_at: now,
            updated_at: now + chrono::Duration::seconds(2),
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
    };
    let mut claim = PreparedQueueTransition::new(claim);
    claim.wait_transition = Some(QueueWaitTransition {
        expected: WaitConditionExpectation {
            id: triggered.id.clone(),
            agent_id: "agent-a".into(),
            status: triggered.status.clone(),
            updated_at: triggered.updated_at,
        },
        record: resolved,
        merged_wait_conditions: Vec::new(),
        work_item: Some(WorkItemMutation::Update {
            record: unblocked.clone(),
            expected_revision: open.revision,
        }),
        index_changes: vec![index_change("work_item", &open.id)],
    });
    let claim = PreparedInputTransition::queue(
        scope.clone(),
        "claim-trigger-with-wait-resolution".into(),
        now + chrono::Duration::seconds(2),
        claim,
    )?;
    db.transitions_in_scope(&scope)
        .commit_prepared_transition(&claim)?;
    assert_eq!(
        db.work_items()
            .latest(&open.id)?
            .expect("durable row")
            .revision,
        2
    );
    let protocol = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("execution protocol partition");
    assert_eq!(
        protocol.work_items[&open.id].source_revision, 2,
        "queue claim wait resolution must advance the execution registration \
             in the same transaction as the durable revision"
    );
    // With the invariant intact, the next settlement touching this
    // WorkItem must succeed instead of bailing on stranded revisions.
    let mut next = unblocked.clone();
    next.revision = 3;
    next.updated_at = now + chrono::Duration::seconds(3);
    let follow_up = wait_condition("wait-claim-next", "work-claim-wait", "task-claim-next");
    db.transitions().commit_wait_with_execution_protocol(
        &WaitTransitionCommand {
            task_result_admission: None,
            agent_id: "agent-a".into(),
            work_items: vec![WorkItemMutation::Update {
                record: next,
                expected_revision: unblocked.revision,
            }],
            expected_wait_conditions: Vec::new(),
            wait_conditions: vec![follow_up],
            timer_wake: None,
            agent_state: None,
            audit_events: Vec::new(),
            index_changes: vec![index_change("work_item", &open.id)],
            notify_scheduler: false,
            fault: None,
        },
        &ExecutionProtocolTransition::default(),
    )?;
    let protocol = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("execution protocol partition");
    assert_eq!(protocol.work_items[&open.id].source_revision, 3);
    Ok(())
}

// #3816 G1 (completion channel): a turn that completes one WorkItem
// while co-updating another registered Open WorkItem in the same
// completion commit must synchronize the open registration too. The
// completion channel used to bypass synchronization entirely, stranding
// the sibling registration behind its durable revision.
#[test]
fn completion_transition_advances_cotouched_open_work_item_registration() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let now = Utc::now();
    let mut completed_item = work_item("work-comp-cotouch");
    completed_item.updated_at = now;
    let mut sibling = work_item("work-open-cotouch");
    sibling.updated_at = now;
    db.work_items().insert_new(&completed_item)?;
    db.work_items().insert_new(&sibling)?;
    db.agent_identities().upsert(&active_agent("agent-a"))?;
    let mut initial_state = AgentState::new("agent-a");
    initial_state.current_work_item_id = Some(completed_item.id.clone());
    initial_state.current_turn_work_item_id = Some(completed_item.id.clone());
    db.agent_states().upsert_for_fixture(&initial_state)?;
    let queued = QueueEntryRecord {
        message_id: "message-completion-cotouch".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    let mut bootstrap = ExecutionProtocolState::empty("agent-a");
    for record in [&completed_item, &sibling] {
        bootstrap.work_items.insert(
            record.id.clone(),
            WorkItemExecutionRecord {
                source_revision: 1,
                state: WorkItemExecutionState::Runnable {
                    generation: 1,
                    recovery_ref: None,
                },
            },
        );
    }
    let admission = ExecutionProtocolTransition {
        bootstrap: Some(bootstrap),
        commands: vec![ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
            attempt: ExecutionAttempt {
                input_projection: None,
                attempt_id: "attempt-completion-cotouch".into(),
                agent_id: "agent-a".into(),
                source_message_id: Some(queued.message_id.clone()),
                source: ExecutionSource {
                    identity: ExecutionSourceIdentity::QueueMessage {
                        message_id: queued.message_id.clone(),
                    },
                    generation: 1,
                },
                binding: ExecutionBinding::WorkItem {
                    work_item_id: completed_item.id.clone(),
                },
                provenance: ExecutionProvenance {
                    origin: ExecutionOrigin::System,
                    trust: ExecutionTrust::RuntimeInstruction,
                    priority: ExecutionPriority::Normal,
                    correlation_id: None,
                    causation_id: None,
                },
                admitted_fences: AdmittedFences {
                    source_revision: 1,
                    work_item_source_revision: Some(1),
                    work_item_generation: Some(1),
                    rejoin: None,
                    agent_control_revision: 1,
                    host_registry_revision: 1,
                },
                state: ExecutionAttemptState::Open,
                run_id: None,
                turn_id: None,
                recovery_of_attempt_id: None,
                terminal_outcome_id: None,
                admitted_at: "2026-08-01T00:00:00Z".into(),
                terminal_at: None,
            },
        }))],
    };
    db.transitions().commit_queue_with_execution_protocol(
        &QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(queued.clone()),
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
    let mut brief = BriefRecord::new(
        "agent-a",
        crate::types::BriefKind::Result,
        "cotouched completion",
        None,
        None,
    );
    brief.work_item_id = Some(completed_item.id.clone());
    let mut terminal = completed_item.clone();
    terminal.revision = 2;
    terminal.state = WorkItemState::Completed;
    terminal.result_brief_id = Some(brief.id.clone());
    terminal.result_summary = Some(brief.text.clone());
    terminal.completion_intent = Some(WorkItemCompletionIntent {
        work_item_id: terminal.id.clone(),
        source_activation_id: Some("attempt-completion-cotouch".into()),
        source_message_id: Some(queued.message_id.clone()),
        source_turn_id: Some("turn-completion-cotouch".into()),
        expected_work_revision: completed_item.revision,
        report_requirement: CompletionReportRequirement::Required,
        report_state: CompletionReportState::Bound,
        result_brief_id: Some(brief.id.clone()),
        created_at: now,
        updated_at: now,
    });
    terminal.updated_at = now + chrono::Duration::seconds(2);
    let mut advanced_sibling = sibling.clone();
    advanced_sibling.revision = 2;
    advanced_sibling
        .objective
        .push_str(" co-updated in completion");
    advanced_sibling.updated_at = now + chrono::Duration::seconds(2);
    let tool_execution = ToolExecutionRecord {
        id: "tool-completion-cotouch".into(),
        agent_id: "agent-a".into(),
        work_item_id: Some(completed_item.id.clone()),
        turn_index: 1,
        turn_id: Some("turn-completion-cotouch".into()),
        tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
        created_at: now,
        completed_at: Some(now + chrono::Duration::seconds(2)),
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({"work_item_id": completed_item.id}),
        output: serde_json::json!({"status": "completed"}),
        summary: "completed WorkItem".into(),
        call_binding: None,
        invocation_surface: None,
    };
    let mut turn = TurnRecord::new("agent-a", "turn-completion-cotouch", 1);
    turn.current_work_item_id = Some(completed_item.id.clone());
    turn.input_message_ids = vec![queued.message_id.clone()];
    turn.tool_execution_ids = vec![tool_execution.id.clone()];
    turn.produced_brief_ids = vec![brief.id.clone()];
    turn.completed_work_item_ids = vec![completed_item.id.clone()];
    turn.created_at = now;
    let mut processed = queued.clone();
    processed.status = QueueEntryStatus::Processed;
    processed.updated_at = now + chrono::Duration::seconds(2);
    let initial_state = db
        .agent_states()
        .latest("agent-a")?
        .context("missing State")?;
    let mut committed_state = initial_state.clone();
    committed_state.pending = 0;
    committed_state.current_work_item_id = None;
    committed_state.current_turn_work_item_id = None;
    committed_state.current_turn_id = Some("turn-completion-cotouch".into());
    let command = QueueTransitionCommand {
        agent_id: "agent-a".into(),
        operation: QueueOperation::Settle,
        mutation: QueueMutation::Upsert(processed),
        scheduler_claim_work_item: None,
        agent_state: Some(AgentStateMutation {
            expected: Some(Box::new(initial_state)),
            record: Box::new(committed_state.clone()),
        }),
        message_evidence: Vec::new(),
        transcript_entries: Vec::new(),
        turn_record: Some(turn),
        audit_events: Vec::new(),
        notify_scheduler: false,
        fault: None,
        brief_evidence: vec![brief.clone()],
    };
    let execution = ExecutionProtocolTransition {
        bootstrap: None,
        commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
            outcome: ExecutionOutcomeRecord {
                outcome_id: "outcome-completion-cotouch".into(),
                attempt_id: "attempt-completion-cotouch".into(),
                outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Complete {
                    completion: brief.id.clone(),
                }),
                created_at: now.to_rfc3339(),
            },
        })],
    };
    let completion = CompletionTransition {
        requires_execution_continuation: false,
        work_items: vec![
            WorkItemMutation::Update {
                record: terminal.clone(),
                expected_revision: completed_item.revision,
            },
            WorkItemMutation::Update {
                record: advanced_sibling.clone(),
                expected_revision: sibling.revision,
            },
        ],
        wait_conditions: Vec::new(),
        continuation_expectations: Vec::new(),
        continuations: Vec::new(),
        tool_execution,
        index_changes: vec![index_change("work_item", &completed_item.id)],
    };
    assert!(
        db.transitions()
            .commit_queue_with_completion(&command, &execution, &completion)?
            .applied
    );
    assert_eq!(
        db.work_items()
            .latest(&sibling.id)?
            .expect("sibling row")
            .revision,
        2
    );
    let protocol = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .expect("execution protocol partition");
    assert_eq!(
        protocol.work_items[&sibling.id].source_revision, 2,
        "completion channel co-updates must advance the open sibling registration +             in the same transaction as its durable revision"
    );
    Ok(())
}

// #3816 P2: a pre-existing durable-ahead drift (for example written
// before this invariant was enforced) must keep failing closed at the
// next settlement instead of being silently adopted.
#[test]
fn settlement_rejects_preexisting_durable_ahead_drift() -> Result<()> {
    let (dir, db) = runtime_db()?;
    let now = Utc::now();
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    db.agent_identities().upsert(&active_agent("agent-a"))?;
    let open = work_item("work-drift");
    db.transitions()
        .commit_work_item(&WorkItemTransitionCommand {
            agent_id: "agent-a".into(),
            mutation: WorkItemMutation::Insert {
                record: open.clone(),
            },
            agent_state: None,
            brief_evidence: Vec::new(),
            audit_events: Vec::new(),
            index_changes: vec![index_change("work_item", &open.id)],
            notify_scheduler: false,
            fault: None,
        })?;
    let admission = execution_admission("message-admit-drift", "attempt-drift", "work-drift");
    db.transitions().commit_queue_with_execution_protocol(
        &QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: "message-admit-drift".into(),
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
    let wait = wait_condition("wait-drift", "work-drift", "task-drift");
    db.transitions().commit_wait_with_execution_protocol(
        &WaitTransitionCommand {
            task_result_admission: None,
            agent_id: "agent-a".into(),
            work_items: Vec::new(),
            expected_wait_conditions: Vec::new(),
            wait_conditions: vec![wait],
            timer_wake: None,
            agent_state: None,
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: false,
            fault: None,
        },
        &ExecutionProtocolTransition {
            bootstrap: None,
            commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                outcome: ExecutionOutcomeRecord {
                    outcome_id: "outcome-drift".into(),
                    attempt_id: "attempt-drift".into(),
                    outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Wait {
                        wait: WaitReference {
                            wait_id: "wait-drift".into(),
                        },
                    }),
                    created_at: now.to_rfc3339(),
                },
            })],
        },
    )?;
    // Simulate a legacy writer that stranded the durable revision ahead
    // of the execution registration (source=1, durable=2).
    let mut drifted = open.clone();
    drifted.revision = 2;
    drifted.updated_at = now + chrono::Duration::seconds(1);
    db.transaction(|tx| {
        tx.execute(
            "UPDATE work_items SET revision = ?1, payload_json = ?2 WHERE work_item_id = ?3",
            rusqlite::params![
                drifted.revision,
                serde_json::to_string(&drifted)?,
                drifted.id
            ],
        )?;
        Ok(())
    })?;
    let mut next = drifted.clone();
    next.revision = 3;
    next.updated_at = now + chrono::Duration::seconds(2);
    let follow_up = wait_condition("wait-drift-next", "work-drift", "task-drift-next");
    let error = db
        .transitions()
        .commit_wait_with_execution_protocol(
            &WaitTransitionCommand {
                task_result_admission: None,
                agent_id: "agent-a".into(),
                work_items: vec![WorkItemMutation::Update {
                    record: next.clone(),
                    expected_revision: drifted.revision,
                }],
                expected_wait_conditions: Vec::new(),
                wait_conditions: vec![follow_up],
                timer_wake: None,
                agent_state: None,
                audit_events: Vec::new(),
                index_changes: vec![index_change("work_item", &open.id)],
                notify_scheduler: false,
                fault: None,
            },
            &ExecutionProtocolTransition::default(),
        )
        .expect_err("pre-existing drift must fail closed");
    assert!(
        error
            .to_string()
            .contains("does not match durable revision"),
        "unexpected error: {error:#}"
    );
    // The same failure must survive a restart: reopening the database
    // cannot silently adopt the drifted revision.
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    // The rolled-back commit left durable revision 2; retry from there.
    let retry = next.clone();
    let retry_wait = wait_condition("wait-drift-retry", "work-drift", "task-drift-retry");
    let error = reopened
        .transitions()
        .commit_wait_with_execution_protocol(
            &WaitTransitionCommand {
                task_result_admission: None,
                agent_id: "agent-a".into(),
                work_items: vec![WorkItemMutation::Update {
                    record: retry,
                    expected_revision: drifted.revision,
                }],
                expected_wait_conditions: Vec::new(),
                wait_conditions: vec![retry_wait],
                timer_wake: None,
                agent_state: None,
                audit_events: Vec::new(),
                index_changes: vec![index_change("work_item", &open.id)],
                notify_scheduler: false,
                fault: None,
            },
            &ExecutionProtocolTransition::default(),
        )
        .expect_err("drift must stay rejected after restart");
    assert!(
        error
            .to_string()
            .contains("does not match durable revision"),
        "unexpected error after restart: {error:#}"
    );
    Ok(())
}

#[test]
fn execution_admission_command_is_idempotent_across_queue_commits() -> Result<()> {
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
    let conflicting =
        execution_admission("different-message", "attempt-execution", "work-execution");
    for (message_id, transition) in [
        ("queue-write-1", &transition),
        ("queue-write-2", &transition),
        ("queue-write-conflict", &conflicting),
    ] {
        let now = Utc::now();
        let commit = db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: message_id.into(),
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
            transition,
        );
        if message_id == "queue-write-conflict" {
            let error = commit.expect_err("the same command identity has a different payload");
            assert!(
                format!("{error:#}").contains("execution protocol command identity conflict"),
                "unexpected error: {error:#}"
            );
        } else {
            assert!(commit?.applied);
        }
    }

    let connection = db.connection()?;
    let attempts: i64 = connection.query_row(
        "SELECT COUNT(*) FROM execution_protocol_attempts
             WHERE agent_id = 'agent-a' AND attempt_id = 'attempt-execution'",
        [],
        |row| row.get(0),
    )?;
    let command_results: i64 = connection.query_row(
        "SELECT COUNT(*) FROM execution_protocol_command_results
             WHERE agent_id = 'agent-a'
               AND command_kind = 'admit_execution'
               AND command_identity = 'attempt-execution'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(attempts, 1);
    assert_eq!(command_results, 1);
    Ok(())
}

#[test]
fn compound_input_facts_include_actual_sequences_and_brief_linkage() -> Result<()> {
    for fault in [
        Some(TransitionFaultPoint::AfterCanonicalWrites),
        Some(TransitionFaultPoint::AfterAuditWrites),
        Some(TransitionFaultPoint::BeforeCommit),
    ] {
        let (_dir, db) = runtime_db()?;
        let message = message("message-compound-facts");
        let mut turn = TurnRecord::new("agent-a", "turn-compound-facts", 1);
        turn.created_at = message.created_at;
        turn.input_message_ids = vec![message.id.clone()];
        let transcript = TranscriptEntry::new(
            "agent-a",
            crate::types::TranscriptEntryKind::AssistantRound,
            Some(1),
            Some(message.id.clone()),
            serde_json::json!({"turn_id": turn.turn_id, "text": "result"}),
        );
        let mut brief = BriefRecord::new(
            "agent-a",
            BriefKind::Result,
            "compound result",
            Some(message.id.clone()),
            None,
        );
        brief.turn_id = Some(turn.turn_id.clone());
        turn.produced_brief_ids = vec![brief.id.clone()];
        let mut command = QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: message.id.clone(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: message.created_at,
                updated_at: message.created_at,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: vec![message.clone()],
            transcript_entries: vec![transcript.clone()],
            turn_record: Some(turn.clone()),
            audit_events: vec![crate::types::brief_created_event_for(&brief)?],
            notify_scheduler: false,
            fault,
            brief_evidence: vec![brief.clone()],
        };
        db.transitions().commit_queue(&command).unwrap_err();
        assert!(db.messages().by_id(Some("agent-a"), &message.id)?.is_none());
        assert!(db
            .transcript_entries()
            .by_id(Some("agent-a"), &transcript.id)?
            .is_none());
        assert!(db
            .turn_records()
            .by_id(Some("agent-a"), &turn.turn_id)?
            .is_none());
        assert!(db.evidence().brief_by_id("agent-a", &brief.id)?.is_none());
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        command.fault = None;
        let commit = db.transitions().commit_queue(&command)?;
        let stored_message = db.messages().by_id(Some("agent-a"), &message.id)?.unwrap();
        let stored_transcript = db
            .transcript_entries()
            .by_id(Some("agent-a"), &transcript.id)?
            .unwrap();
        let stored_brief = db.evidence().brief_by_id("agent-a", &brief.id)?.unwrap();
        assert_eq!(stored_message.message_seq, Some(1));
        assert_eq!(stored_transcript.transcript_seq, Some(1));
        assert_eq!(commit.effects.messages, vec![stored_message.clone()]);
        assert_eq!(commit.effects.queued_messages, vec![stored_message]);
        assert_eq!(commit.effects.transcript_entries, vec![stored_transcript]);
        assert_eq!(
            commit.effects.turns,
            vec![db
                .turn_records()
                .by_id(Some("agent-a"), &turn.turn_id)?
                .unwrap()]
        );
        assert_eq!(commit.effects.briefs, vec![stored_brief.clone()]);
        assert_eq!(
            stored_brief.created_event_seq,
            Some(commit.effects.audit_events[0].event_seq)
        );
        assert!(message.message_seq.is_none());
        assert!(transcript.transcript_seq.is_none());
        assert!(brief.created_event_seq.is_none());
    }
    Ok(())
}

#[test]
fn committed_turn_fact_is_sql_retained_version_not_older_command() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let mut stored_turn = TurnRecord::new("agent-a", "turn-retained-fact", 1);
    let terminal = TurnTerminalSummary {
        kind: TurnTerminalKind::Interrupted,
        reason: Some("newer durable result".into()),
        no_brief_reason: Some(TurnNoBriefReason::Interrupted),
        completed_at: stored_turn.created_at + chrono::Duration::seconds(2),
        duration_ms: 2000,
    };
    stored_turn.terminal = Some(terminal.clone());
    db.turn_records().upsert(&stored_turn)?;
    let mut older_turn = stored_turn.clone();
    older_turn.terminal.as_mut().unwrap().completed_at -= chrono::Duration::seconds(1);
    older_turn.terminal.as_mut().unwrap().reason = Some("older command".into());
    let now = Utc::now();
    let commit = db.transitions().commit_queue(&QueueTransitionCommand {
        agent_id: "agent-a".into(),
        operation: QueueOperation::Admit,
        mutation: QueueMutation::Upsert(QueueEntryRecord {
            message_id: "message-retained-fact".into(),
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
        turn_record: Some(older_turn),
        audit_events: Vec::new(),
        notify_scheduler: false,
        fault: None,
        brief_evidence: Vec::new(),
    })?;
    assert!(commit.applied);
    assert_eq!(commit.effects.turns, vec![stored_turn]);
    assert_eq!(commit.effects.turns[0].terminal, Some(terminal));
    Ok(())
}

#[test]
fn protocol_facts_are_read_from_sql_after_persist_and_rollback_with_command() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new("agent-a"))?;
    db.agent_identities().upsert(&active_agent("agent-a"))?;
    // A real SQL trigger distinguishes readback from returning the prepared
    // reducer value. The timestamp change preserves aggregate invariants.
    db.connection()?.execute_batch(
        "CREATE TRIGGER canonical_protocol_timestamp AFTER INSERT ON execution_protocol_attempts
             BEGIN
               UPDATE execution_protocol_attempts
               SET payload_json = json_set(payload_json, '$.admitted_at', '2026-08-01T00:00:01Z')
               WHERE agent_id = NEW.agent_id AND attempt_id = NEW.attempt_id;
             END;",
    )?;
    let now = Utc::now();
    let mut command = QueueTransitionCommand {
        agent_id: "agent-a".into(),
        operation: QueueOperation::Admit,
        mutation: QueueMutation::Upsert(QueueEntryRecord {
            message_id: "message-protocol-facts".into(),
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
        fault: Some(TransitionFaultPoint::BeforeCommit),
        brief_evidence: Vec::new(),
    };
    let protocol = execution_admission(
        "message-protocol-facts",
        "attempt-protocol-facts",
        "work-protocol-facts",
    );
    db.transitions()
        .commit_queue_with_execution_protocol(&command, &protocol)
        .unwrap_err();
    assert!(db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .is_none());
    assert!(db.queue_entries().latest_all()?.is_empty());
    let count: i64 = db.connection()?.query_row(
        "SELECT COUNT(*) FROM execution_protocol_command_results WHERE agent_id = 'agent-a'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(count, 0);
    command.fault = None;
    let commit = db
        .transitions()
        .commit_queue_with_execution_protocol(&command, &protocol)?;
    let stored = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .unwrap();
    assert_eq!(commit.effects.execution_protocol.as_ref(), Some(&stored));
    assert_eq!(
        stored.attempts["attempt-protocol-facts"].admitted_at,
        "2026-08-01T00:00:01Z"
    );
    let ExecutionProtocolCommand::Admit(original) = &protocol.commands[0] else {
        unreachable!()
    };
    assert_eq!(original.attempt.admitted_at, "2026-08-01T00:00:00Z");
    let replay = db
        .transitions()
        .commit_queue_with_execution_protocol(&command, &protocol)?;
    assert!(!replay.applied);
    assert!(replay.effects.execution_protocol.is_none());
    Ok(())
}
