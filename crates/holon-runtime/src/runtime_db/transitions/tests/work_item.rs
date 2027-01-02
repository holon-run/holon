use super::*;

#[test]
fn work_item_transition_faults_roll_back_all_durable_facts() -> Result<()> {
    for fault in [
        TransitionFaultPoint::AfterValidation,
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::AfterAuditWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        let (_dir, db) = runtime_db()?;
        let record = work_item("work-fault");
        let error = db
            .transitions()
            .commit_work_item(&WorkItemTransitionCommand {
                agent_id: "agent-a".into(),
                mutation: WorkItemMutation::Insert {
                    record: record.clone(),
                },
                agent_state: None,
                brief_evidence: Vec::new(),
                audit_events: vec![AuditEvent::legacy("work_item_test", serde_json::json!({}))],
                index_changes: vec![index_change("work_item", &record.id)],
                notify_scheduler: true,
                fault: Some(fault),
            })
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("injected runtime transition fault"));
        assert!(db.work_items().latest(&record.id)?.is_none());
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        assert_eq!(
            db.runtime_index_outbox()
                .high_watermark_for_agent("agent-a")?,
            0
        );
    }
    Ok(())
}

#[test]
fn work_item_transition_links_brief_created_event_evidence() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let record = work_item("work-brief-link");
    let mut brief = BriefRecord::new(
        "agent-a",
        crate::types::BriefKind::Result,
        "transition linked brief",
        None,
        None,
    );
    brief.work_item_id = Some(record.id.clone());
    let event = crate::types::brief_created_event_for(&brief)?;

    let commit = db
        .transitions()
        .commit_work_item(&WorkItemTransitionCommand {
            agent_id: "agent-a".into(),
            mutation: WorkItemMutation::Insert {
                record: record.clone(),
            },
            agent_state: None,
            brief_evidence: vec![brief.clone()],
            audit_events: vec![event],
            index_changes: vec![index_change("work_item", &record.id)],
            notify_scheduler: true,
            fault: None,
        })?;

    let stored = db
        .evidence()
        .brief_by_id("agent-a", &brief.id)?
        .expect("brief evidence stored");
    assert_eq!(commit.effects.briefs, vec![stored.clone()]);
    assert!(brief.created_event_seq.is_none());
    let linkage = stored.created_event_seq.expect("brief linked to event");
    let events = db.audit_events().recent(Some("agent-a"), 10)?;
    let brief_created: Vec<&crate::types::AuditEvent> = events
        .iter()
        .filter(|event| event.kind == "brief_created")
        .collect();
    assert_eq!(brief_created.len(), 1);
    assert_eq!(brief_created[0].event_seq, linkage);
    Ok(())
}

#[test]
fn work_item_transition_brief_linkage_faults_roll_back_record_and_event() -> Result<()> {
    // Crash points before commit cover: before the record write
    // (AfterValidation), after the record but before event/seq writes
    // (AfterCanonicalWrites), after the event and sequence writes
    // (AfterAuditWrites), and immediately before commit (BeforeCommit).
    // Every one must leave neither the Brief, its event, nor its
    // linkage behind; a retry then reuses the stable identity.
    for fault in [
        TransitionFaultPoint::AfterValidation,
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::AfterAuditWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        let (_dir, db) = runtime_db()?;
        let record = work_item("work-brief-fault");
        let mut brief = BriefRecord::new(
            "agent-a",
            crate::types::BriefKind::Result,
            "faulted brief",
            None,
            None,
        );
        brief.work_item_id = Some(record.id.clone());
        let event = crate::types::brief_created_event_for(&brief)?;
        let error = db
            .transitions()
            .commit_work_item(&WorkItemTransitionCommand {
                agent_id: "agent-a".into(),
                mutation: WorkItemMutation::Insert {
                    record: record.clone(),
                },
                agent_state: None,
                brief_evidence: vec![brief.clone()],
                audit_events: vec![event],
                index_changes: Vec::new(),
                notify_scheduler: true,
                fault: Some(fault),
            })
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("injected runtime transition fault"));
        assert!(db.evidence().brief_by_id("agent-a", &brief.id)?.is_none());
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());

        // The retry after the simulated crash commits exactly one
        // linked event.
        db.transitions()
            .commit_work_item(&WorkItemTransitionCommand {
                agent_id: "agent-a".into(),
                mutation: WorkItemMutation::Insert {
                    record: record.clone(),
                },
                agent_state: None,
                brief_evidence: vec![brief.clone()],
                audit_events: vec![crate::types::brief_created_event_for(&brief)?],
                index_changes: Vec::new(),
                notify_scheduler: true,
                fault: None,
            })?;
        let stored = db
            .evidence()
            .brief_by_id("agent-a", &brief.id)?
            .expect("brief stored after retry");
        let events = db.audit_events().recent(Some("agent-a"), 10)?;
        let brief_created: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "brief_created")
            .collect();
        assert_eq!(brief_created.len(), 1);
        assert_eq!(stored.created_event_seq, Some(brief_created[0].event_seq));
    }
    Ok(())
}

#[test]
fn work_item_transition_replay_does_not_duplicate_audit_or_outbox() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let record = work_item("work-replay");
    let command = WorkItemTransitionCommand {
        agent_id: "agent-a".into(),
        mutation: WorkItemMutation::Insert {
            record: record.clone(),
        },
        agent_state: None,
        brief_evidence: Vec::new(),
        audit_events: vec![AuditEvent::legacy("work_item_test", serde_json::json!({}))],
        index_changes: vec![index_change("work_item", &record.id)],
        notify_scheduler: true,
        fault: None,
    };
    assert!(db.transitions().commit_work_item(&command)?.applied);
    assert!(!db.transitions().commit_work_item(&command)?.applied);
    assert_eq!(db.audit_events().recent(Some("agent-a"), 10)?.len(), 1);
    assert_eq!(
        db.runtime_index_outbox()
            .read_after("agent-a", 0, 10)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn agent_deletion_focus_transition_is_atomic_fenced_and_idempotent() -> Result<()> {
    use crate::domain::execution_protocol::{
        ExecutionProtocolState, WorkItemExecutionRecord, WorkItemExecutionState,
    };
    for fault in [
        Some(TransitionFaultPoint::AfterValidation),
        Some(TransitionFaultPoint::AfterCanonicalWrites),
        Some(TransitionFaultPoint::AfterAuditWrites),
        Some(TransitionFaultPoint::BeforeCommit),
        None,
    ] {
        let (_dir, db) = runtime_db()?;
        let identity = active_agent("agent-a");
        db.agent_identities().upsert(&identity)?;
        let work = work_item("delete-focused-work");
        db.work_items().insert_new(&work)?;
        let mut initial = AgentState::new("agent-a");
        initial.current_work_item_id = Some(work.id.clone());
        initial.current_turn_work_item_id = Some(work.id.clone());
        db.agent_states().upsert_for_fixture(&initial)?;
        // A turn projection without turn evidence cannot be retired as idle focus.
        let err = db
            .agent_deletions()
            .begin("agent-a", identity.revision, "operator", false)
            .unwrap_err();
        assert!(err.to_string().contains("unknown_execution"), "{err}");
        assert_eq!(db.agent_states().latest("agent-a")?, Some(initial.clone()));
        initial.current_turn_work_item_id = None;
        db.agent_states().upsert_for_fixture(&initial)?;
        let mut execution = ExecutionProtocolState::empty("agent-a");
        execution.work_items.insert(
            work.id.clone(),
            WorkItemExecutionRecord {
                source_revision: work.revision,
                state: WorkItemExecutionState::Runnable {
                    generation: 1,
                    recovery_ref: None,
                },
            },
        );
        db.transaction(|tx| persist_state_tx(tx, &execution))?;
        let mut released = initial.clone();
        released.current_work_item_id = None;
        let mut brief = BriefRecord::new("agent-a", BriefKind::Result, "agent deleted", None, None);
        brief.work_item_id = Some(work.id.clone());
        let mut completed = work.clone();
        completed.revision += 1;
        completed.state = WorkItemState::Completed;
        completed.result_brief_id = Some(brief.id.clone());
        completed.result_summary = Some(brief.text.clone());
        let now = Utc::now();
        completed.completion_intent = Some(WorkItemCompletionIntent {
            work_item_id: work.id.clone(),
            source_activation_id: None,
            source_message_id: None,
            source_turn_id: None,
            expected_work_revision: work.revision,
            report_requirement: CompletionReportRequirement::Required,
            report_state: CompletionReportState::Bound,
            result_brief_id: Some(brief.id.clone()),
            created_at: now,
            updated_at: now,
        });
        let mutation = WorkItemMutation::Update {
            record: completed.clone(),
            expected_revision: work.revision,
        };
        // The normal path must still reject terminalizing a focused item.
        assert!(db
            .transitions()
            .commit_work_item(&WorkItemTransitionCommand {
                agent_id: "agent-a".into(),
                mutation: mutation.clone(),
                agent_state: None,
                brief_evidence: vec![brief.clone()],
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: false,
                fault: None,
            })
            .is_err());
        let mut command = WorkItemFocusTransitionCommand {
            agent_id: "agent-a".into(),
            work_items: vec![mutation],
            wait_conditions: Vec::new(),
            active_continuation_expectations: None,
            continuation_expectations: Vec::new(),
            continuations: Vec::new(),
            agent_state: AgentStateMutation {
                expected: Some(Box::new(initial.clone())),
                record: Box::new(released.clone()),
            },
            brief_evidence: vec![brief.clone()],
            audit_events: vec![AuditEvent::legacy("deleted_work", serde_json::json!({}))],
            index_changes: vec![index_change("work_item", &work.id)],
            notify_scheduler: true,
            fault,
        };
        assert!(
            db.transitions()
                .commit_agent_deletion_work_item(&command)
                .is_err(),
            "deletion retirement cannot be used by a running agent"
        );
        db.agent_deletions()
            .begin("agent-a", identity.revision, "operator", false)?;
        let audits = db.audit_events().recent(Some("agent-a"), 100)?;
        let mut stale = command.clone();
        stale.agent_state.expected.as_mut().unwrap().pending += 1;
        assert!(db
            .transitions()
            .commit_agent_deletion_work_item(&stale)
            .is_err());
        let result = db.transitions().commit_agent_deletion_work_item(&command);
        if fault.is_some() {
            assert!(result.is_err());
            assert_eq!(db.agent_states().latest("agent-a")?, Some(initial));
            assert_eq!(db.work_items().latest(&work.id)?, Some(work));
            assert_eq!(
                db.transitions()
                    .load_execution_protocol_state_if_initialized("agent-a")?,
                Some(execution)
            );
            assert!(db.evidence().brief_by_id("agent-a", &brief.id)?.is_none());
            assert_eq!(db.audit_events().recent(Some("agent-a"), 100)?, audits);
            assert!(db
                .runtime_index_outbox()
                .read_after("agent-a", 0, 100)?
                .is_empty());
        } else {
            assert!(result?.applied);
            command.fault = None;
            assert!(
                !db.transitions()
                    .commit_agent_deletion_work_item(&command)?
                    .applied
            );
            assert_eq!(db.agent_states().latest("agent-a")?, Some(released));
            assert_eq!(db.work_items().latest(&work.id)?, Some(completed));
            let state = db
                .transitions()
                .load_execution_protocol_state_if_initialized("agent-a")?
                .unwrap();
            assert!(matches!(&state.work_items[&work.id].state,
                WorkItemExecutionState::Terminal { completion, .. } if completion == &brief.id));
            assert_eq!(
                db.runtime_index_outbox()
                    .read_after("agent-a", 0, 100)?
                    .len(),
                1
            );
            assert_eq!(
                db.audit_events().recent(Some("agent-a"), 100)?.len(),
                audits.len() + 1
            );
        }
    }
    Ok(())
}

#[test]
fn agent_deletion_focus_transition_does_not_backfill_absent_deleted_agent_state() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let mut identity = active_agent("agent-a");
    identity.status = crate::types::AgentRegistryStatus::Deleted;
    identity.deleted_at = Some(Utc::now());
    db.agent_identities().upsert(&identity)?;
    db.agent_deletions()
        .begin("agent-a", identity.revision, "operator", false)?;
    assert!(db.agent_states().latest("agent-a")?.is_none());

    let mut stopped = AgentState::new("agent-a");
    stopped.status = crate::types::AgentStatus::Stopped;
    let command = WorkItemFocusTransitionCommand {
        agent_id: "agent-a".into(),
        work_items: Vec::new(),
        wait_conditions: Vec::new(),
        active_continuation_expectations: Some(Vec::new()),
        continuation_expectations: Vec::new(),
        continuations: Vec::new(),
        agent_state: AgentStateMutation {
            expected: None,
            record: Box::new(stopped),
        },
        brief_evidence: Vec::new(),
        audit_events: Vec::new(),
        index_changes: Vec::new(),
        notify_scheduler: true,
        fault: None,
    };

    let commit = db.transitions().commit_agent_deletion_work_item(&command)?;
    assert!(!commit.applied);
    assert!(
        db.agent_states().latest("agent-a")?.is_none(),
        "deletion scheduler phase must not backfill agent_states on a Deleted tombstone"
    );
    Ok(())
}

#[test]
fn work_item_focus_transition_faults_roll_back_focus_and_continuation() -> Result<()> {
    for fault in [
        TransitionFaultPoint::AfterValidation,
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::AfterAuditWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        let (_dir, db) = runtime_db()?;
        let first = work_item("work-first");
        let second = work_item("work-second");
        db.work_items().insert_new(&first)?;
        db.work_items().insert_new(&second)?;
        let mut initial_state = AgentState::new("agent-a");
        initial_state.current_work_item_id = Some(first.id.clone());
        db.agent_states().upsert_for_fixture(&initial_state)?;
        let mut next_state = initial_state.clone();
        next_state.current_work_item_id = Some(second.id.clone());
        let continuation = WorkItemContinuationFrame::new_on_completed(
            "agent-a",
            first.id.clone(),
            second.id.clone(),
            None,
        );

        db.transitions()
            .commit_work_item_focus(&WorkItemFocusTransitionCommand {
                agent_id: "agent-a".into(),
                work_items: Vec::new(),
                wait_conditions: Vec::new(),
                active_continuation_expectations: None,
                continuation_expectations: Vec::new(),
                continuations: vec![continuation],
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(initial_state.clone())),
                    record: Box::new(next_state),
                },
                brief_evidence: Vec::new(),
                audit_events: vec![AuditEvent::legacy(
                    "work_item_picked",
                    serde_json::json!({}),
                )],
                index_changes: Vec::new(),
                notify_scheduler: true,
                fault: Some(fault),
            })
            .unwrap_err();

        assert_eq!(db.agent_states().latest("agent-a")?, Some(initial_state));
        assert!(db.work_item_continuations().latest_all()?.is_empty());
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
    }
    Ok(())
}

#[test]
fn work_item_focus_transition_restores_caller_atomically_with_completion() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let caller = work_item("work-caller");
    let mut active = work_item("work-active");
    let now = Utc::now();
    active.state = WorkItemState::Completing;
    active.completion_intent = Some(WorkItemCompletionIntent {
        work_item_id: active.id.clone(),
        source_activation_id: None,
        source_message_id: None,
        source_turn_id: None,
        expected_work_revision: active.revision,
        report_requirement: CompletionReportRequirement::Required,
        report_state: CompletionReportState::Pending,
        result_brief_id: None,
        created_at: now,
        updated_at: now,
    });
    active.updated_at = now;
    db.work_items().insert_new(&caller)?;
    db.work_items().insert_new(&active)?;
    let frame = WorkItemContinuationFrame::new_on_completed(
        "agent-a",
        caller.id.clone(),
        active.id.clone(),
        None,
    );
    db.work_item_continuations().upsert(&frame)?;
    let initial_state = AgentState::new("agent-a");
    db.agent_states().upsert_for_fixture(&initial_state)?;
    let mut next_state = initial_state.clone();
    next_state.current_work_item_id = Some(caller.id.clone());
    next_state.current_turn_work_item_id = Some(caller.id.clone());
    let mut result_brief = BriefRecord::new(
        "agent-a",
        BriefKind::Result,
        "transition completed",
        None,
        None,
    );
    result_brief.work_item_id = Some(active.id.clone());
    let mut completed = active.clone();
    completed.revision = 2;
    completed.state = WorkItemState::Completed;
    completed.result_brief_id = Some(result_brief.id.clone());
    completed.result_summary = Some(result_brief.text.clone());
    completed.completion_intent = Some(WorkItemCompletionIntent {
        work_item_id: active.id.clone(),
        source_activation_id: None,
        source_message_id: None,
        source_turn_id: None,
        expected_work_revision: active.revision,
        report_requirement: CompletionReportRequirement::Required,
        report_state: CompletionReportState::Bound,
        result_brief_id: Some(result_brief.id.clone()),
        created_at: now,
        updated_at: now,
    });
    completed.updated_at = now;
    let resumed = frame.clone().resume("active_work_item_completed");

    db.transitions()
        .commit_work_item_focus(&WorkItemFocusTransitionCommand {
            agent_id: "agent-a".into(),
            work_items: vec![WorkItemMutation::Update {
                record: completed.clone(),
                expected_revision: active.revision,
            }],
            wait_conditions: Vec::new(),
            active_continuation_expectations: None,
            continuation_expectations: vec![frame],
            continuations: vec![resumed],
            agent_state: AgentStateMutation {
                expected: Some(Box::new(initial_state)),
                record: Box::new(next_state.clone()),
            },
            brief_evidence: vec![result_brief],
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: true,
            fault: None,
        })?;

    assert_eq!(db.agent_states().latest("agent-a")?, Some(next_state));
    assert_eq!(
        db.work_items().latest(&active.id)?.unwrap().state,
        WorkItemState::Completed
    );
    assert_eq!(
        db.work_item_continuations().latest_all()?[0].state,
        WorkItemContinuationState::Resumed
    );
    Ok(())
}

#[test]
fn completion_transition_accepts_matching_active_continuation_cancellation() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let active = work_item("work-active");
    let mut completed = active.clone();
    completed.state = WorkItemState::Completed;
    completed.revision += 1;
    let frame = WorkItemContinuationFrame::new_on_completed(
        "agent-a",
        "work-completed-caller",
        active.id.clone(),
        None,
    );
    db.work_item_continuations().upsert(&frame)?;
    let now = Utc::now();
    let completion = CompletionTransition {
        requires_execution_continuation: true,
        work_items: vec![WorkItemMutation::Update {
            record: completed,
            expected_revision: active.revision,
        }],
        wait_conditions: Vec::new(),
        continuation_expectations: vec![frame.clone()],
        continuations: vec![frame.cancel("suspended_work_item_not_open")],
        tool_execution: ToolExecutionRecord {
            id: "tool-cancel-orphan-continuation".into(),
            agent_id: "agent-a".into(),
            work_item_id: Some(active.id),
            turn_index: 1,
            turn_id: Some("turn-cancel-orphan-continuation".into()),
            tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
            created_at: now,
            completed_at: Some(now),
            duration_ms: 1,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({}),
            output: serde_json::json!({}),
            summary: "completed WorkItem".into(),
            call_binding: None,
            invocation_surface: None,
        },
        index_changes: Vec::new(),
    };
    let mut connection = db.connection()?;
    let tx = connection.transaction()?;

    validate_completion_transition_tx(&tx, "agent-a", &completion)?;
    Ok(())
}

#[test]
fn continuation_update_rejects_stale_expected_frame() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let frame =
        WorkItemContinuationFrame::new_on_completed("agent-a", "work-parent", "work-active", None);
    db.work_item_continuations().upsert(&frame)?;
    let concurrent = frame.clone().resume("concurrent_resolution");
    db.work_item_continuations().upsert(&concurrent)?;
    let stale_update = frame.clone().cancel("stale_resolution");
    let mut connection = db.connection()?;
    let tx = connection.transaction()?;

    let error = validate_work_item_continuation_tx(&tx, &stale_update, &[frame]).unwrap_err();

    let conflict = error
        .downcast_ref::<RuntimeStateTransitionConflict>()
        .expect("stale continuation frame should return typed conflict");
    assert_eq!(conflict.domain(), "work_item_continuation");
    assert_eq!(conflict.record_id(), stale_update.id);
    assert_eq!(conflict.code(), "revision_conflict");
    assert!(conflict.retryable());
    assert_eq!(db.work_item_continuations().recent(1)?, vec![concurrent]);
    Ok(())
}

#[test]
fn focus_transition_rejects_stale_active_continuation_topology() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let initial_state = AgentState::new("agent-a");
    db.agent_states().upsert_for_fixture(&initial_state)?;
    let frame =
        WorkItemContinuationFrame::new_on_completed("agent-a", "work-parent", "work-active", None);
    db.work_item_continuations().upsert(&frame)?;
    let competing = WorkItemContinuationFrame::new_on_completed(
        "agent-a",
        "work-parent",
        "work-competing",
        None,
    );
    db.work_item_continuations().upsert(&competing)?;
    let mut next_state = initial_state.clone();
    next_state.current_work_item_id = Some("work-parent".into());

    let error = db
        .transitions()
        .commit_work_item_focus(&WorkItemFocusTransitionCommand {
            agent_id: "agent-a".into(),
            work_items: Vec::new(),
            wait_conditions: Vec::new(),
            active_continuation_expectations: Some(vec![frame.clone()]),
            continuation_expectations: vec![frame.clone()],
            continuations: vec![frame.clone().resume("explicit_pick")],
            agent_state: AgentStateMutation {
                expected: Some(Box::new(initial_state.clone())),
                record: Box::new(next_state),
            },
            brief_evidence: Vec::new(),
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: true,
            fault: None,
        })
        .unwrap_err();

    let conflict = error
        .downcast_ref::<RuntimeStateTransitionConflict>()
        .expect("stale topology should return typed conflict");
    assert_eq!(conflict.domain(), "work_item_continuation_topology");
    assert_eq!(conflict.record_id(), "agent-a");
    assert_eq!(conflict.code(), "revision_conflict");
    assert!(conflict.retryable());
    assert_eq!(db.agent_states().latest("agent-a")?, Some(initial_state));
    assert_eq!(
        db.work_item_continuations()
            .active_for_agent("agent-a")?
            .len(),
        2
    );
    Ok(())
}

#[test]
fn focus_transition_active_continuation_topology_fence_is_idempotent() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let parent = work_item("work-parent");
    let active = work_item("work-active");
    db.work_items().insert_new(&parent)?;
    db.work_items().insert_new(&active)?;
    let mut initial_state = AgentState::new("agent-a");
    initial_state.current_work_item_id = Some(active.id.clone());
    db.agent_states().upsert_for_fixture(&initial_state)?;
    let frame =
        WorkItemContinuationFrame::new_on_completed("agent-a", parent.id.clone(), active.id, None);
    db.work_item_continuations().upsert(&frame)?;
    let mut next_state = initial_state.clone();
    next_state.current_work_item_id = Some(parent.id);
    let command = WorkItemFocusTransitionCommand {
        agent_id: "agent-a".into(),
        work_items: Vec::new(),
        wait_conditions: Vec::new(),
        active_continuation_expectations: Some(vec![frame.clone()]),
        continuation_expectations: vec![frame.clone()],
        continuations: vec![frame.resume("explicit_pick")],
        agent_state: AgentStateMutation {
            expected: Some(Box::new(initial_state)),
            record: Box::new(next_state.clone()),
        },
        brief_evidence: Vec::new(),
        audit_events: Vec::new(),
        index_changes: Vec::new(),
        notify_scheduler: true,
        fault: None,
    };

    db.transitions().commit_work_item_focus(&command)?;
    db.transitions().commit_work_item_focus(&command)?;

    assert_eq!(db.agent_states().latest("agent-a")?, Some(next_state));
    assert!(db
        .work_item_continuations()
        .active_for_agent("agent-a")?
        .is_empty());
    Ok(())
}

#[test]
fn concurrent_focus_commands_require_the_same_expected_agent_state() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let first = work_item("work-first");
    let second = work_item("work-second");
    db.work_items().insert_new(&first)?;
    db.work_items().insert_new(&second)?;
    let initial_state = AgentState::new("agent-a");
    db.agent_states().upsert_for_fixture(&initial_state)?;
    let command = |target: &WorkItemRecord| {
        let mut next_state = initial_state.clone();
        next_state.current_work_item_id = Some(target.id.clone());
        WorkItemFocusTransitionCommand {
            agent_id: "agent-a".into(),
            work_items: Vec::new(),
            wait_conditions: Vec::new(),
            active_continuation_expectations: None,
            continuation_expectations: Vec::new(),
            continuations: Vec::new(),
            agent_state: AgentStateMutation {
                expected: Some(Box::new(initial_state.clone())),
                record: Box::new(next_state),
            },
            brief_evidence: Vec::new(),
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: true,
            fault: None,
        }
    };

    assert!(
        db.transitions()
            .commit_work_item_focus(&command(&first))?
            .applied
    );
    let error = db
        .transitions()
        .commit_work_item_focus(&command(&second))
        .unwrap_err();
    let conflict = error
        .downcast_ref::<RuntimeStateTransitionConflict>()
        .expect("concurrent agent state mutation should return typed conflict");
    assert_eq!(conflict.domain(), "agent_state");
    assert_eq!(conflict.record_id(), "agent-a");
    assert_eq!(conflict.code(), "revision_conflict");
    assert!(conflict.retryable());
    assert_eq!(
        db.agent_states()
            .latest("agent-a")?
            .and_then(|state| state.current_work_item_id),
        Some(first.id)
    );
    Ok(())
}
