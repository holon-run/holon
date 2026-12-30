use super::*;
use crate::runtime::tests::support::context_config;
use crate::runtime_db::task_result_settlement::TaskResultSettlementState;
use crate::types::QueueEntryStatus;
use std::sync::Arc;
use tempfile::tempdir;

fn recovery_message(owner_key: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "task_result_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: "recovery".into(),
        },
    );
    message
        .source_refs
        .insert("task_result_owner_key".into(), owner_key.into());
    message
}

#[test]
fn recovery_owner_key_ignores_result_fence_fields() {
    let mut record = crate::runtime_db::TaskResultSettlementRecord {
        source_projection: None,
        reply_projection: None,
        result_identity: "result-1".into(),
        agent_id: "agent-a".into(),
        task_id: "task-1".into(),
        message_id: "message-1".into(),
        work_item_id: Some("work-a".into()),
        rejoin_generation: 1,
        source: crate::domain::execution_protocol::TaskRejoinSource::ParentTurn {
            parent_turn_id: "turn-1".into(),
        },
        task_status: "completed".into(),
        state: TaskResultSettlementState::PersistedPending,
        activation_id: None,
        disposition: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        admitted_at: None,
        settled_at: None,
        deferred_reason: None,
        deferred_at: None,
        next_recheck_at: None,
        recovery_epoch: 0,
        recovery_attempts: 0,
        last_recovery_root_attempt_id: None,
        last_recovery_admitted_at: None,
        recovery_paused_at: None,
        recovery_diagnostic_at: None,
    };
    let owner_key = recovery_owner_key(&record);
    record.rejoin_generation = 2;
    record.source = crate::domain::execution_protocol::TaskRejoinSource::ParentTurn {
        parent_turn_id: "turn-2".into(),
    };
    record.result_identity = "result-2".into();
    assert_eq!(owner_key, recovery_owner_key(&record));
}

#[tokio::test]
async fn processed_recovery_wake_can_be_rearmed() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let owner_key = "recovery_owner_test";
    let first = recovery_message(owner_key);
    let first_id = first.id.clone();
    runtime.enqueue(first).await.unwrap();
    assert_eq!(
        {
            let mut mutation = runtime.begin_mutation().await.unwrap();
            prepare_outstanding_recovery_message_id(&runtime, &mut mutation, None, owner_key)
                .await
                .unwrap()
                .map(|observation| observation.id().to_owned())
        },
        Some(first_id.clone())
    );

    let mut entry = runtime
        .runtime_db()
        .queue_entries()
        .latest(&first_id)
        .unwrap()
        .unwrap();
    entry.status = QueueEntryStatus::Processed;
    entry.updated_at = Utc::now();
    {
        use crate::runtime_db::transitions::{
            PreparedQueueTransition, QueueMutation, QueueOperation, QueueTransitionCommand,
        };
        let mut mutation = runtime.begin_mutation().await.unwrap();
        let commit = mutation
            .commit_prepared_queue(
                crate::ids::audit_event_id(),
                PreparedQueueTransition::new(QueueTransitionCommand {
                    agent_id: entry.agent_id.clone(),
                    operation: QueueOperation::Settle,
                    mutation: QueueMutation::Upsert(entry),
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: None,
                    audit_events: Vec::new(),
                    notify_scheduler: false,
                    fault: None,
                    brief_evidence: Vec::new(),
                }),
            )
            .await
            .unwrap();
        assert!(commit.applied);
    }

    assert_eq!(
        {
            let mut mutation = runtime.begin_mutation().await.unwrap();
            prepare_outstanding_recovery_message_id(&runtime, &mut mutation, None, owner_key)
                .await
                .unwrap()
                .map(|observation| observation.id().to_owned())
        },
        None
    );
}
#[tokio::test(start_paused = true)]
async fn consumed_reply_settles_other_owner_observations_without_rearming() {
    use crate::runtime::tests::support::LifecycleHarness;
    use crate::types::{TaskKind, TaskRecord, TaskStatus};
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let work = runtime
        .create_work_item("non-selected reply observer".into(), None, None, Vec::new())
        .await
        .unwrap();
    let reply = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "agent_message".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "peer reply".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    assert!(reply.is_runtime_owned_internal_followup());
    // The original reply was actually consumed by another dispatch.
    // Retain its real qualification/assignment rather than a raw Processed row.
    {
        runtime.enqueue(reply.clone()).await.unwrap();
        let scheduler_executor::RunLoopPoll::Message(consumed) =
            scheduler_executor::SchedulerDecisionExecutor::new(runtime)
                .poll()
                .await
                .unwrap()
        else {
            panic!("actual original reply claim")
        };
        assert_eq!(consumed.message.id, reply.id);
        let (turn, _) = runtime
            .begin_dispatch_turn(
                &consumed.message,
                None,
                None,
                consumed
                    .dispatch_plan
                    .execution_admission_provenance
                    .clone(),
                &consumed.dispatch_plan.prior_closure,
            )
            .await
            .unwrap();
        let mut source = consumed.message.clone();
        source.turn_id = Some(turn);
        let terminal =
            crate::runtime::tests::support::terminal_transition_from_started_turn(runtime, &source);
        runtime
            .finish_scheduled_message_processing(
                &consumed.message,
                consumed.running_state.current_run_id.as_deref().unwrap(),
                std::time::Instant::now(),
                Ok(terminal),
            )
            .await
            .unwrap();
        drop(consumed);
        assert_eq!(
            runtime
                .runtime_db()
                .queue_entries()
                .latest(&reply.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Processed
        );
    }
    let mut signal = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "observer-task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "reply received".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    signal.task_id = Some("observer-task".into());
    signal.work_item_id = Some(work.id.clone());
    signal.metadata = Some(
        serde_json::json!({"task_id":"observer-task", "task_kind":"agent_message_wait",
        "task_status":"completed", "task_detail":{"message_id":reply.id, "reply_content_source":"original_message"}}),
    );
    let mut parent = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "original task producer".into(),
        },
    );
    parent.work_item_id = Some(work.id.clone());
    runtime.enqueue(parent).await.unwrap();
    let scheduler_executor::RunLoopPoll::Message(scheduled) =
        scheduler_executor::SchedulerDecisionExecutor::new(runtime)
            .poll()
            .await
            .unwrap()
    else {
        panic!("actual parent claim")
    };
    let (parent_turn, _) = runtime
        .begin_dispatch_turn(
            &scheduled.message,
            None,
            None,
            scheduled
                .dispatch_plan
                .execution_admission_provenance
                .clone(),
            &scheduled.dispatch_plan.prior_closure,
        )
        .await
        .unwrap();
    let task = TaskRecord {
        id: "observer-task".into(),
        agent_id: "default".into(),
        kind: TaskKind::AgentMessageWait,
        status: TaskStatus::Completed,
        created_at: harness.now(),
        updated_at: harness.now(),
        parent_message_id: Some(signal.id.clone()),
        work_item_id: Some(work.id),
        summary: None,
        detail: Some(
            serde_json::json!({"rejoin_obligation_id":"observer-task", "rejoin_generation":1, "parent_turn_id":parent_turn,
                "message_id":reply.id,"reply_content_source":"original_message"}),
        ),
        recovery: None,
    };
    signal.metadata.as_mut().unwrap()["task_detail"] = task.detail.clone().unwrap();
    runtime
        .persist_task_transition_with_message(&task, "task_status_updated", &signal)
        .await
        .unwrap();
    // The original Task writer allocated the canonical source sequence.
    // Freeze EnsurePending from that qualified ACK, not its pre-write input.
    let signal_capture = {
        let mutation = runtime.begin_mutation().await.unwrap();
        let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy().unwrap();
        let request = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
            query: None,
            mandatory_roots: std::collections::BTreeSet::from([
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                    &signal.id,
                ),
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                    &reply.id,
                ),
            ]),
            windows: Vec::new(),
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        mutation
            .capture_scoped_input_roots_read(
                "test.task_result_recovery",
                request.mandatory_roots,
                Default::default(),
                false,
                None,
                None,
            )
            .unwrap()
    };
    let row = signal_capture
        .lookup(
            &crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                &signal.id,
            ),
        )
        .unwrap()
        .unwrap();
    let crate::runtime::resident_input_evidence::PreparedInputEvidence::Message(actual_signal) =
        &row.record
    else {
        panic!("qualified source family")
    };
    assert_eq!(actual_signal.id, signal.id);
    assert!(actual_signal.message_seq.is_some());
    let signal = actual_signal;
    let at = harness.now() - chrono::Duration::seconds(31);
    runtime
        .apply_task_result_operation((&task.id, signal, at), || {
            crate::runtime_db::transitions::TaskResultOperation::EnsurePending {
                task_id: task.id.clone(),
                message: Box::new((*signal).clone()),
                at,
            }
        })
        .await
        .unwrap()
        .record()
        .unwrap()
        .as_ref()
        .unwrap();
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    let settled = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&signal.id)
        .unwrap()
        .unwrap();
    assert_eq!(settled.state, TaskResultSettlementState::Settled);
    assert_eq!(
        settled.disposition,
        Some(TaskResultSettlementDisposition::ReplyConsumedElsewhere)
    );
    assert!(settled.next_recheck_at.is_none());
    harness.advance(std::time::Duration::from_secs(60)).await;
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    assert_eq!(
        runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&signal.id)
            .unwrap()
            .unwrap()
            .updated_at,
        settled.updated_at
    );
    let mut started_source = scheduled.message.clone();
    started_source.turn_id = Some(parent_turn);
    let terminal = crate::runtime::tests::support::terminal_transition_from_started_turn(
        runtime,
        &started_source,
    );
    runtime
        .finish_scheduled_message_processing(
            &scheduled.message,
            scheduled.running_state.current_run_id.as_deref().unwrap(),
            std::time::Instant::now(),
            Ok(terminal),
        )
        .await
        .unwrap();
    drop(scheduled);
}
