use super::*;
use crate::runtime::scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor};
use crate::runtime::tests::support::{
    assert_injected_transition_fault, persist_completed_task_parent_fixture, CountingProvider,
    LifecycleHarness, POST_COMMIT_FAULTS, PRE_COMMIT_FAULTS,
};
use crate::runtime_db::task_result_settlement::TaskResultSettlementState;
use crate::types::{TaskKind, TaskRecord, TaskStatus};

async fn pending_result(
    runtime: &RuntimeHandle,
    now: DateTime<Utc>,
    task_id: &str,
    owner: Option<&str>,
) -> MessageEnvelope {
    pending_result_with_child_fence(runtime, now, task_id, owner, None).await
}

async fn pending_result_with_child_fence(
    runtime: &RuntimeHandle,
    now: DateTime<Utc>,
    task_id: &str,
    owner: Option<&str>,
    compact_child: Option<bool>,
) -> MessageEnvelope {
    if runtime
        .storage()
        .read_turn_by_id("parent")
        .unwrap()
        .is_none()
    {
        persist_completed_task_parent_fixture(runtime, "parent", owner)
            .await
            .unwrap();
    }
    let mut result = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task_id.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "completed command".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    result.created_at = now;
    result.task_id = Some(task_id.into());
    result.work_item_id = owner.map(str::to_owned);
    let mut task = TaskRecord {
        id: task_id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: now,
        updated_at: now,
        parent_message_id: Some(result.id.clone()),
        work_item_id: owner.map(str::to_owned),
        summary: None,
        detail: Some(serde_json::json!({
            "rejoin_obligation_id": task_id,
            "rejoin_generation": 1,
            "parent_turn_id": "parent",
            "terminal_reentry": true
        })),
        recovery: None,
    };
    if let Some(compact) = compact_child {
        task.kind = TaskKind::ActorInvocation;
        let detail = task.detail.as_mut().unwrap().as_object_mut().unwrap();
        detail.insert("created_new_subagent".into(), true.into());
        detail.insert("child_agent_id".into(), "new-child".into());
        if compact {
            detail.remove("rejoin_obligation_id");
            detail.remove("rejoin_generation");
            detail.insert("task_rejoin".into(), true.into());
        }
    }
    result.metadata = Some(serde_json::json!({
        "task_id": task.id,
        "task_kind": task.kind,
        "task_status": "completed",
        "task_detail": task.detail,
    }));
    if compact_child.is_some() {
        // Retain a durable source without also scheduling original ingress.
        runtime
            .persist_task_transition_with_message(&task, "task_status_updated", &result)
            .await
            .unwrap();
        result = runtime
            .storage()
            .read_message_by_id(&result.id)
            .unwrap()
            .unwrap();
        runtime
            .apply_task_result_operation((&task.id, &result, now), || {
                crate::runtime_db::transitions::TaskResultOperation::EnsurePending {
                    task_id: task.id.clone(),
                    message: Box::new(result.clone()),
                    at: now,
                }
            })
            .await
            .unwrap();
    } else {
        runtime
            .commit_terminal_task_result(&task, "task_completed", &result)
            .await
            .unwrap();
    }
    // The terminal writer starts its deadline at runtime.now(), not Message time.
    // Model the already-aged recheck through the same qualified Result writer.
    let deadline = now + chrono::Duration::seconds(30);
    let at = runtime.now();
    let applied = runtime
        .apply_task_result_operation((&result.id, "historical_recheck", at, deadline), || {
            crate::runtime_db::transitions::TaskResultOperation::Defer {
                message_id: result.id.clone(),
                reason: "historical_recheck".into(),
                at,
                deadline,
            }
        })
        .await
        .unwrap();
    let record = applied.record().unwrap().as_ref().unwrap();
    assert_eq!(record.state, TaskResultSettlementState::PersistedPending);
    assert_eq!(record.message_id, result.id);
    assert_eq!(record.work_item_id, task.work_item_id);
    assert_eq!(record.next_recheck_at, Some(deadline));
    assert_eq!(record.recovery_attempts, 0);
    result
}

pub(in crate::runtime) async fn queued_recovery(
    runtime: &RuntimeHandle,
    now: DateTime<Utc>,
) -> (String, String) {
    queued_recovery_for_owner(runtime, now, None).await
}

async fn queued_recovery_for_owner(
    runtime: &RuntimeHandle,
    now: DateTime<Utc>,
    owner: Option<&str>,
) -> (String, String) {
    let result = pending_result(runtime, now, "stale-source-task", owner).await;
    let record = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&result.id)
        .unwrap()
        .unwrap();
    assert!(runtime.emit_due_task_result_recovery().await.unwrap());
    let recovery_id =
        outstanding_recovery_message_id(runtime, "default", owner, &recovery_owner_key(&record))
            .unwrap()
            .unwrap();
    (result.id, recovery_id)
}

pub(in crate::runtime) async fn settled_recovery(harness: &LifecycleHarness) -> (String, String) {
    let runtime = harness.runtime();
    let (result_id, recovery_id) =
        queued_recovery(runtime, harness.now() - chrono::Duration::seconds(60)).await;
    let result = runtime
        .storage()
        .read_message_by_id(&result_id)
        .unwrap()
        .unwrap();
    runtime.enqueue(result).await.unwrap();
    process_next(runtime).await;
    assert_eq!(
        runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&result_id)
            .unwrap()
            .unwrap()
            .state,
        TaskResultSettlementState::Settled,
    );
    (result_id, recovery_id)
}

async fn process_next(runtime: &RuntimeHandle) {
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(runtime)
        .poll()
        .await
        .unwrap()
    else {
        return;
    };
    let message = scheduled.message;
    let terminal = Box::pin(runtime.process_message_with_plan_deferred(
        message.clone(),
        scheduled.dispatch_plan,
        &scheduled.scheduler_decision,
    ))
    .await
    .unwrap();
    runtime
        .commit_queue_terminal_settlement(
            QueueEntryRecord {
                message_id: message.id,
                agent_id: message.agent_id,
                priority: message.priority,
                status: QueueEntryStatus::Processed,
                created_at: message.created_at,
                updated_at: Utc::now(),
            },
            Vec::new(),
            true,
            Some(&terminal),
        )
        .await
        .unwrap();
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn recovery_settled_before_claim_consumes_source_without_creating_turn() {
    let provider = Arc::new(CountingProvider {
        calls: Mutex::new(0),
        reply: "delivered",
    });
    let harness = LifecycleHarness::with_provider(provider.clone());
    let runtime = harness.runtime();
    let (result_id, recovery_id) =
        queued_recovery(runtime, harness.now() - chrono::Duration::seconds(60)).await;
    let result = runtime
        .storage()
        .read_message_by_id(&result_id)
        .unwrap()
        .unwrap();
    runtime.enqueue(result).await.unwrap();
    process_next(runtime).await;
    assert_eq!(
        runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&result_id)
            .unwrap()
            .unwrap()
            .state,
        TaskResultSettlementState::Settled,
    );
    let turns = runtime.storage().read_recent_turns(20).unwrap();
    assert_eq!(turns.len(), 2); // Historical parent plus one result dispatch.
    assert_eq!(*provider.calls.lock().await, 1);

    process_next(runtime).await;
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&recovery_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed,
    );
    assert_eq!(runtime.storage().read_recent_turns(20).unwrap(), turns);
    assert_eq!(*provider.calls.lock().await, 1);
    assert!(runtime
        .storage()
        .read_recent_events(100)
        .unwrap()
        .iter()
        .any(|event| event.kind == "task_result_recovery_source_consumed"
            && event.data["message_id"] == recovery_id));
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn settled_recovery_precommit_faults_replay_without_losing_source_or_creating_turn() {
    for fault in PRE_COMMIT_FAULTS {
        let mut harness = LifecycleHarness::new();
        let (_, recovery_id) = settled_recovery(&harness).await;
        let turns = harness.runtime().storage().read_recent_turns(20).unwrap();
        let before = harness.snapshot();
        harness.arm_fault(fault);
        let error = SchedulerDecisionExecutor::new(harness.runtime())
            .poll()
            .await
            .err()
            .expect("injected no-op transaction must roll back");
        assert_injected_transition_fault(&error);
        harness.assert_unchanged(&before);

        harness.restart();
        process_next(harness.runtime()).await;
        assert_eq!(
            harness.runtime().storage().read_recent_turns(20).unwrap(),
            turns
        );
        assert_eq!(
            harness
                .runtime()
                .runtime_db()
                .queue_entries()
                .latest(&recovery_id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Processed,
        );
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn settled_recovery_postcommit_faults_and_competing_polls_consume_once() {
    for (fault, effect) in POST_COMMIT_FAULTS {
        let mut harness = LifecycleHarness::new();
        let (_, recovery_id) = settled_recovery(&harness).await;
        let turns = harness.runtime().storage().read_recent_turns(20).unwrap();
        harness.arm_fault(fault);
        let first = SchedulerDecisionExecutor::new(harness.runtime());
        let second = SchedulerDecisionExecutor::new(harness.runtime());
        let (a, b) = tokio::join!(Box::pin(first.poll()), Box::pin(second.poll()));
        let mut reconciliation_errors = 0;
        for result in [a, b] {
            match result {
                Ok(poll) => assert!(!matches!(poll, RunLoopPoll::Message(_))),
                Err(error) => {
                    assert_eq!(
                        fault,
                        crate::runtime_db::transitions::TransitionFaultPoint::BeforeCacheUpdate
                    );
                    assert!(error
                        .to_string()
                        .contains("publication requires reconciliation"));
                    reconciliation_errors += 1;
                }
            }
        }
        if fault == crate::runtime_db::transitions::TransitionFaultPoint::BeforeCacheUpdate {
            assert_eq!(reconciliation_errors, 1);
        } else {
            harness.assert_post_commit_warning(effect);
        }
        harness.restart();
        process_next(harness.runtime()).await;
        assert_eq!(
            harness.runtime().storage().read_recent_turns(20).unwrap(),
            turns
        );
        let events = harness.runtime().storage().read_recent_events(200).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| {
                    event.kind == "task_result_recovery_source_consumed"
                        && event.data["message_id"] == recovery_id
                })
                .count(),
            1,
        );
    }
}

fn planned_source_consumption(
    runtime: &RuntimeHandle,
    recovery_id: &str,
) -> crate::runtime_db::transitions::QueueTransitionCommand {
    use crate::runtime_db::transitions::{QueueMutation, QueueOperation, QueueTransitionCommand};
    let source = runtime
        .storage()
        .read_message_by_id(recovery_id)
        .unwrap()
        .unwrap();
    assert!(runtime
        .runtime_db()
        .task_result_settlements()
        .settled_recovery_source(&source)
        .unwrap());
    let expected = runtime
        .runtime_db()
        .queue_entries()
        .latest(recovery_id)
        .unwrap()
        .unwrap();
    let mut record = expected.clone();
    record.status = QueueEntryStatus::Processed;
    record.updated_at = runtime.now();
    QueueTransitionCommand {
        agent_id: source.agent_id.clone(),
        operation: QueueOperation::Settle,
        mutation: QueueMutation::ConsumeSettledTaskResultRecovery {
            expected,
            record,
            source: Box::new(source),
        },
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: Vec::new(),
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: vec![AuditEvent::legacy(
            "planned_source_consumption",
            serde_json::json!({}),
        )],
        notify_scheduler: true,
        fault: None,
        brief_evidence: Vec::new(),
    }
}

pub(super) async fn replace_terminal_task_fixture(runtime: &RuntimeHandle, task: &TaskRecord) {
    use crate::runtime::resident_task::{TaskFamily, TaskKey};
    let keys = std::collections::BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
    // The public repository forbids terminal rewrites. Model a newer durable
    // generation/owner in this temporary DB, with original Task qualification
    // and the resident delta in the same original transaction.
    let task = task.clone();
    super::budget_tests::owned_task_fixture_write(runtime, keys, move |tx| {
        assert_eq!(
            tx.execute(
                "UPDATE tasks SET payload_json = ?1 WHERE task_id = ?2",
                rusqlite::params![serde_json::to_string(&task)?, task.id],
            )?,
            1,
        );
        Ok(())
    })
    .await;
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn settled_recovery_rechecks_new_owner_results_inside_queue_transaction() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let (_, recovery_id) = settled_recovery(&harness).await;
    let command = planned_source_consumption(runtime, &recovery_id);
    // A new result appears after planning but before the queue CAS.
    let pending = pending_result(runtime, harness.now(), "new-owner-result", None).await;
    let before = harness.snapshot();
    assert!(
        !runtime
            .runtime_db()
            .transitions()
            .commit_queue(&command)
            .unwrap()
            .applied
    );
    harness.assert_unchanged(&before);
    process_next(runtime).await;
    assert_eq!(
        runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&pending.id)
            .unwrap()
            .unwrap()
            .state,
        TaskResultSettlementState::Settled,
    );
    assert_eq!(runtime.storage().read_recent_turns(20).unwrap().len(), 3);
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn settled_recovery_requires_durable_source_identity_and_excludes_exact_waits() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let (_, recovery_id) = settled_recovery(&harness).await;
    let source = runtime
        .storage()
        .read_message_by_id(&recovery_id)
        .unwrap()
        .unwrap();
    let settlements = runtime.runtime_db().task_result_settlements();
    assert!(settlements.settled_recovery_source(&source).unwrap());
    for key in [
        "task_result_identity",
        "task_result_parent_turn_id",
        "task_result_rejoin_generation",
        "task_result_message_id",
        "task_result_owner_key",
    ] {
        let mut altered = source.clone();
        altered.source_refs.insert(key.into(), "mismatched".into());
        assert!(
            !settlements.settled_recovery_source(&altered).unwrap(),
            "{key}"
        );
    }
    let mut exact = source.clone();
    exact
        .source_refs
        .insert("wait_id".into(), "independent-waiter".into());
    assert!(!settlements.settled_recovery_source(&exact).unwrap());
    let mut foreign = source.clone();
    foreign.work_item_id = Some("other-owner".into());
    assert!(!settlements.settled_recovery_source(&foreign).unwrap());
    let mut untrusted = source;
    untrusted.authority_class = AuthorityClass::ExternalEvidence;
    assert!(!settlements.settled_recovery_source(&untrusted).unwrap());
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn supervised_invocation_recovery_admits_both_fences() {
    for compact in [true, false] {
        let provider = Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "recovered",
        });
        let harness = LifecycleHarness::with_provider(provider.clone());
        let runtime = harness.runtime();
        let result = pending_result_with_child_fence(
            runtime,
            harness.now() - chrono::Duration::seconds(60),
            "child",
            None,
            Some(compact),
        )
        .await;
        assert!(runtime.emit_due_task_result_recovery().await.unwrap());
        process_next(runtime).await;
        assert_eq!(*provider.calls.lock().await, 1);
        let row = runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&result.id)
            .unwrap()
            .unwrap();
        assert_eq!(row.state, TaskResultSettlementState::Settled);
        assert_eq!(row.recovery_attempts, 1);
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn queued_recovery_cannot_run_a_model_after_pause() {
    let provider = Arc::new(CountingProvider {
        calls: Mutex::new(0),
        reply: "unexpected",
    });
    let harness = LifecycleHarness::with_provider(provider.clone());
    let runtime = harness.runtime();
    let id = pending_result_with_child_fence(
        runtime,
        harness.now() - chrono::Duration::seconds(60),
        "pause-child",
        None,
        Some(false),
    )
    .await
    .id;
    assert!(runtime.emit_due_task_result_recovery().await.unwrap());
    let mut row = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&id)
        .unwrap()
        .unwrap();
    row.recovery_paused_at = Some(harness.now());
    row.next_recheck_at = None;
    row.deferred_reason = Some("non_reply_source_not_admissible".into());
    let identity = row.result_identity.clone();
    super::budget_tests::owned_settlement_write(runtime, &identity, move |tx| {
        holon_storage::task_result_settlement::update_tx(tx, &row)?;
        Ok(())
    })
    .await;
    process_next(runtime).await;
    assert_eq!(*provider.calls.lock().await, 0);
    let row = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&id)
        .unwrap()
        .unwrap();
    assert_eq!(row.state, TaskResultSettlementState::PersistedPending);
    assert_eq!(row.recovery_attempts, 0);
    assert!(row.recovery_paused_at.is_some());
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn pending_recovery_retains_model_delivery_instead_of_system_only_consumption() {
    let provider = Arc::new(CountingProvider {
        calls: Mutex::new(0),
        reply: "recovered",
    });
    let harness = LifecycleHarness::with_provider(provider.clone());
    let runtime = harness.runtime();
    let (result_id, _) =
        queued_recovery(runtime, harness.now() - chrono::Duration::seconds(60)).await;
    process_next(runtime).await;
    assert_eq!(*provider.calls.lock().await, 1);
    assert_eq!(runtime.storage().read_recent_turns(20).unwrap().len(), 2);
    assert_eq!(
        runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&result_id)
            .unwrap()
            .unwrap()
            .state,
        TaskResultSettlementState::Settled,
    );
    assert!(!runtime
        .storage()
        .read_recent_events(100)
        .unwrap()
        .iter()
        .any(|event| event.kind == "task_result_recovery_source_consumed"));
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn settled_recovery_does_not_complete_or_admit_its_work_item_owner() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let work = runtime
        .create_work_item("owner remains open".into(), None, None, Vec::new())
        .await
        .unwrap();
    let (result_id, recovery_id) = queued_recovery_for_owner(
        runtime,
        harness.now() - chrono::Duration::seconds(60),
        Some(&work.id),
    )
    .await;
    let result = runtime
        .storage()
        .read_message_by_id(&result_id)
        .unwrap()
        .unwrap();
    runtime.enqueue(result).await.unwrap();
    process_next(runtime).await;
    let before = harness.snapshot();
    process_next(runtime).await;
    let after = harness.snapshot();
    assert_eq!(after.work_items, before.work_items);
    assert_eq!(after.execution_protocol, before.execution_protocol);
    assert_eq!(runtime.storage().read_recent_turns(20).unwrap().len(), 2);
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&recovery_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed,
    );
}

async fn persist_independent_wait_fixture(
    runtime: &RuntimeHandle,
    wait: &crate::types::WaitConditionRecord,
) {
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation
        .commit_wait_transition(
            crate::ids::audit_event_id(),
            crate::runtime_db::transitions::WaitTransitionCommand {
                agent_id: wait.agent_id.clone(),
                work_items: Vec::new(),
                expected_wait_conditions: Vec::new(),
                wait_conditions: vec![wait.clone()],
                timer_wake: None,
                task_result_admission: None,
                agent_state: None,
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: false,
                fault: None,
            },
            Default::default(),
            None,
        )
        .await
        .unwrap();
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn settled_recovery_retains_independent_wait_reconciliation_and_generation_fences() {
    use crate::types::{WaitConditionKind, WaitConditionRecord, WaitConditionStatus, WakeSource};
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let (_, recovery_id) = settled_recovery(&harness).await;
    // The independent wait must reference an originally qualified Work body.
    let waiter_owner = runtime
        .create_work_item("independent waiter owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let source = runtime
        .storage()
        .read_message_by_id(&recovery_id)
        .unwrap()
        .unwrap();
    let command = planned_source_consumption(runtime, &recovery_id);
    let mut wait = WaitConditionRecord {
        id: "independent-wait".into(),
        agent_id: "default".into(),
        work_item_id: Some(waiter_owner.id),
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::Task,
        source: None,
        subject_ref: None,
        waiting_for: "stale-source-task".into(),
        wake_sources: vec![WakeSource::TaskResult {
            task_id: "stale-source-task".into(),
        }],
        continuation: None,
        created_at: harness.now(),
        updated_at: harness.now(),
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: None,
        triggered_at: None,
    };
    persist_independent_wait_fixture(runtime, &wait).await;
    assert!(!runtime
        .runtime_db()
        .task_result_settlements()
        .settled_recovery_source(&source)
        .unwrap());
    let before = harness.snapshot();
    assert!(
        !runtime
            .runtime_db()
            .transitions()
            .commit_queue(&command)
            .unwrap()
            .applied
    );
    harness.assert_unchanged(&before);
    wait.status = WaitConditionStatus::Cancelled;
    wait.cancelled_at = Some(harness.now());
    persist_independent_wait_fixture(runtime, &wait).await;
    assert!(runtime
        .runtime_db()
        .task_result_settlements()
        .settled_recovery_source(&source)
        .unwrap());

    // Replace the durable generation after planning, before the queue CAS.
    let mut task = runtime
        .storage()
        .latest_task_record("stale-source-task")
        .unwrap()
        .unwrap();
    task.detail.as_mut().unwrap()["rejoin_generation"] = serde_json::json!(2);
    replace_terminal_task_fixture(runtime, &task).await;
    assert!(!runtime
        .runtime_db()
        .task_result_settlements()
        .settled_recovery_source(&source)
        .unwrap());
    let before = harness.snapshot();
    assert!(
        !runtime
            .runtime_db()
            .transitions()
            .commit_queue(&command)
            .unwrap()
            .applied
    );
    harness.assert_unchanged(&before);
    process_next(runtime).await;
    assert_eq!(runtime.storage().read_recent_turns(20).unwrap().len(), 3);
    assert!(!runtime
        .storage()
        .read_recent_events(100)
        .unwrap()
        .iter()
        .any(|event| event.kind == "task_result_recovery_source_consumed"));
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn settled_recovery_rechecks_durable_task_owner_before_queue_commit() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let (_, recovery_id) = settled_recovery(&harness).await;
    let command = planned_source_consumption(runtime, &recovery_id);
    let mut task = runtime
        .storage()
        .latest_task_record("stale-source-task")
        .unwrap()
        .unwrap();
    task.work_item_id = Some("replacement-owner".into());
    replace_terminal_task_fixture(runtime, &task).await;
    let before = harness.snapshot();
    assert!(
        !runtime
            .runtime_db()
            .transitions()
            .commit_queue(&command)
            .unwrap()
            .applied
    );
    harness.assert_unchanged(&before);
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&recovery_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued,
    );
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn stopped_agent_retains_settled_recovery_source_without_any_consumption() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let (_, recovery_id) = settled_recovery(&harness).await;
    {
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation.state.status = AgentStatus::Stopped;
        mutation
            .persist_state(&runtime.inner.storage)
            .await
            .unwrap();
    }
    let before = harness.snapshot();
    assert!(matches!(
        SchedulerDecisionExecutor::new(runtime)
            .poll()
            .await
            .unwrap(),
        RunLoopPoll::Stopped(..),
    ));
    harness.assert_unchanged(&before);
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&recovery_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued,
    );
}
