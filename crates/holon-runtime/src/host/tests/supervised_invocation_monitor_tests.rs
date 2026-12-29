#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_waits_for_readers_and_does_not_block_async() {
    let (_home, host, task) = source_bound_invocation_fixture();
    let held = saturate_runtime_readers(&host);
    let read_host = host.clone();
    let read_task = task.clone();
    let mut resolution = tokio::spawn(async move {
        read_host
            .resolve_supervised_invocation(&read_task, "source-bound-child", false)
            .await
    });
    let started = std::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let heartbeat = started.elapsed();
    let pending = tokio::time::timeout(Duration::from_millis(350), &mut resolution).await;
    drop(held);
    assert!(
        heartbeat < saturation_heartbeat_budget(),
        "{heartbeat:?} exceeds saturation heartbeat budget"
    );
    assert!(
        pending.is_err(),
        "unscoped invocation must remain pending while readers are held"
    );
    let result = tokio::time::timeout(Duration::from_secs(3), resolution)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(result, ChildInvocationResolution::Ready(_)));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn invocation_and_message_monitors_retry_saturated_readers() {
    let (_home, host, task) = source_bound_invocation_fixture();
    let held = saturate_runtime_readers(&host);
    let read_host = host.clone();
    let invocation = tokio::spawn(async move {
        read_host
            .await_invocation_delivery_terminal_result(
                "source-bound-child",
                "missing-delivery",
                &task.id,
                false,
            )
            .await
    });
    let read_host = host.clone();
    let parent = host.config().default_agent_id.clone();
    let message = tokio::spawn(async move {
        read_host
            .await_agent_message(&parent, "unrelated-sender", 0, None, None)
            .await
    });
    tokio::time::sleep(Duration::from_millis(600)).await;
    let invocation_pending = !invocation.is_finished();
    let message_pending = !message.is_finished();
    drop(held);
    let result = tokio::time::timeout(Duration::from_secs(3), invocation)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    message.abort();
    let _ = message.await;
    assert!(invocation_pending && message_pending);
    // Only the successful ledger read, not saturation, may report missing delivery.
    assert_eq!(result.status, TaskStatus::Failed);
    assert!(result.text.contains("missing from the durable ledger"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_resolution_is_source_bound_and_fail_closed() {
    use crate::domain::execution_protocol::*;
    let (_home, host, task) = source_bound_invocation_fixture();
    let child_id = "source-bound-child";
    let execution = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(child_id)
        .unwrap()
        .unwrap();
    let root = execution.attempts.values().next().unwrap().clone();
    let outcome_id = root.terminal_outcome_id.clone().unwrap();
    let store = |execution: &ExecutionProtocolState| {
        host.runtime_db()
            .transaction(|tx| {
                // Independent adversarial fixtures, not legal runtime rewinds.
                for table in [
                    "execution_protocol_outcomes",
                    "execution_protocol_attempts",
                    "execution_protocol_work_items",
                ] {
                    tx.execute(
                        &format!("DELETE FROM {table} WHERE agent_id = ?1"),
                        [child_id],
                    )?;
                }
                crate::runtime_db::transitions::persist_state_tx(tx, execution)
            })
            .unwrap()
    };
    // Missing legacy baseline/linkage is recoverable from unique authoritative input.
    let resolved = host
        .resolve_supervised_invocation(&task, child_id, false)
        .await
        .unwrap();
    assert!(
        matches!(&resolved, ChildInvocationResolution::Ready(result) if result.text == "original-source-result"),
        "{resolved:?}"
    );
    let mut bad = task.clone();
    bad.detail.as_mut().unwrap()["target"]["incarnation"] = json!(2);
    assert!(matches!(
        host.resolve_supervised_invocation(&bad, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(ChildInvocationReason::IdentityMismatch)
    ));
    bad = task.clone();
    bad.detail.as_mut().unwrap()["child_turn_baseline"] = json!(1);
    assert!(matches!(
        host.resolve_supervised_invocation(&bad, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(ChildInvocationReason::SourceMismatch)
    ));
    bad = task.clone();
    bad.detail.as_mut().unwrap()["source_message_id"] = json!("missing-source");
    assert!(matches!(
        host.resolve_supervised_invocation(&bad, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(ChildInvocationReason::MissingInvocationBinding)
    ));

    let mut changed = execution.clone();
    let pending = changed.attempts.get_mut(&root.attempt_id).unwrap();
    pending.state = ExecutionAttemptState::Open;
    pending.terminal_outcome_id = None;
    pending.terminal_at = None;
    changed.outcomes.clear();
    store(&changed);
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::Pending(ChildInvocationReason::AwaitingContinuation)
    ));
    store(&execution);
    let original_turn = host
        .runtime_db()
        .turn_records()
        .by_id(Some(child_id), root.turn_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "DELETE FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
                rusqlite::params![child_id, original_turn.turn_id],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(ChildInvocationReason::MissingCanonicalTerminal)
    ));
    host.runtime_db()
        .turn_records()
        .upsert(&original_turn)
        .unwrap();
    host.agent_storage(child_id)
        .unwrap()
        .append_event(&crate::types::AuditEvent::legacy(
            "runtime_error",
            json!({"turn_id":"unrelated-historical-turn","message":"unrelated historical failure"}),
        ))
        .unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false).await.unwrap(),
        ChildInvocationResolution::Ready(result) if result.status == TaskStatus::Completed
            && result.text == "original-source-result"
    ));
    for (kind, expected) in [
        (
            crate::types::TurnTerminalKind::Aborted,
            Some(TaskStatus::Cancelled),
        ),
        (crate::types::TurnTerminalKind::DeferredToFallback, None),
        (
            crate::types::TurnTerminalKind::ProviderFailedNeedsRecovery,
            None,
        ),
    ] {
        let mut turn = original_turn.clone();
        turn.terminal.as_mut().unwrap().kind = kind;
        host.runtime_db()
            .transaction(|tx| {
                tx.execute(
                    "DELETE FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
                    rusqlite::params![child_id, turn.turn_id],
                )?;
                Ok(())
            })
            .unwrap();
        host.runtime_db().turn_records().upsert(&turn).unwrap();
        let resolved = host
            .resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap();
        match expected {
            Some(expected) => assert!(matches!(
                resolved, ChildInvocationResolution::Ready(result) if result.status == expected
                    && !result.text.contains("unrelated historical failure")
            )),
            None => assert!(matches!(resolved, ChildInvocationResolution::Pending(_))),
        }
    }
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "DELETE FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
                rusqlite::params![child_id, original_turn.turn_id],
            )?;
            Ok(())
        })
        .unwrap();
    host.runtime_db()
        .turn_records()
        .upsert(&original_turn)
        .unwrap();
    changed = execution.clone();
    let mut duplicate = root.clone();
    duplicate.attempt_id = "duplicate-root".into();
    duplicate.terminal_outcome_id = Some("duplicate-outcome".into());
    let mut duplicate_outcome = execution.outcomes[&outcome_id].clone();
    duplicate_outcome.outcome_id = "duplicate-outcome".into();
    duplicate_outcome.attempt_id = duplicate.attempt_id.clone();
    changed
        .outcomes
        .insert(duplicate_outcome.outcome_id.clone(), duplicate_outcome);
    changed
        .attempts
        .insert(duplicate.attempt_id.clone(), duplicate);
    store(&changed);
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(
            ChildInvocationReason::AmbiguousInvocationBinding
        )
    ));

    changed = execution.clone();
    changed.attempts.get_mut(&root.attempt_id).unwrap().state = ExecutionAttemptState::Interrupted;
    store(&changed);
    let storage = host.agent_storage(child_id).unwrap();
    let source_id = root.source_message_id.as_deref().unwrap();
    let mut queue = crate::types::QueueEntryRecord {
        message_id: source_id.into(),
        agent_id: child_id.into(),
        priority: crate::types::Priority::Normal,
        status: QueueEntryStatus::Interrupted,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    storage.append_queue_entry(&queue).unwrap();
    let mut unrelated = queue.clone();
    unrelated.message_id = "other-failed-source".into();
    unrelated.status = QueueEntryStatus::Aborted;
    storage.append_queue_entry(&unrelated).unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::Pending(ChildInvocationReason::AwaitingContinuation)
    ));
    let mut failure = crate::types::BriefRecord::new(
        child_id,
        crate::types::BriefKind::Failure,
        "original source failed",
        Some(source_id.into()),
        None,
    );
    failure.turn_id = root.turn_id.clone();
    storage.append_brief(&failure).unwrap();
    for status in [QueueEntryStatus::Aborted, QueueEntryStatus::Quarantined] {
        // Independent terminal fixtures, not an aborted -> quarantined transition.
        host.runtime_db()
            .transaction(|tx| {
                tx.execute(
                    "DELETE FROM queue_entries WHERE message_id = ?1",
                    [source_id],
                )?;
                Ok(())
            })
            .unwrap();
        queue.status = status;
        storage.append_queue_entry(&queue).unwrap();
        assert!(matches!(
            host.resolve_supervised_invocation(&task, child_id, false).await.unwrap(),
            ChildInvocationResolution::Ready(result)
                if result.status == TaskStatus::Failed && result.text == "original source failed"
        ));
    }
    for suffix in ["a", "b"] {
        let mut recovery = root.clone();
        recovery.attempt_id = format!("recovery-{suffix}");
        recovery.recovery_of_attempt_id = Some(root.attempt_id.clone());
        recovery.terminal_outcome_id = Some(format!("outcome-recovery-{suffix}"));
        let mut recovered_outcome = execution.outcomes[&outcome_id].clone();
        recovered_outcome.outcome_id = recovery.terminal_outcome_id.clone().unwrap();
        recovered_outcome.attempt_id = recovery.attempt_id.clone();
        changed
            .outcomes
            .insert(recovered_outcome.outcome_id.clone(), recovered_outcome);
        changed
            .attempts
            .insert(recovery.attempt_id.clone(), recovery);
        if suffix == "a" {
            store(&changed);
            assert!(matches!(
                host.resolve_supervised_invocation(&task, child_id, false).await.unwrap(),
                ChildInvocationResolution::Ready(result)
                if result.text == "original-source-result"
                    && result.task_detail.as_ref().unwrap()["activation_id"] == "recovery-a"
            ));
        }
    }
    store(&changed);
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(ChildInvocationReason::AmbiguousContinuation)
    ));
    changed = execution.clone();
    changed.outcomes.get_mut(&outcome_id).unwrap().outcome =
        ExecutionOutcome::Conversation(ConversationOutcome::HandoffToWorkItemContinue {
            work_item_id: "cyclic-work".into(),
        });
    changed.work_items.insert(
        "cyclic-work".into(),
        WorkItemExecutionRecord {
            source_revision: 1,
            state: WorkItemExecutionState::Waiting {
                generation: 1,
                wait: WaitReference {
                    wait_id: "cycle-wait".into(),
                },
            },
        },
    );
    store(&changed);
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::Pending(ChildInvocationReason::AwaitingContinuation)
    ));
    let waiting = changed.work_items["cyclic-work"].state.clone();
    for state in [
        WorkItemExecutionState::Runnable {
            generation: 2,
            recovery_ref: None,
        },
        WorkItemExecutionState::Paused {
            generation: 2,
            reason: "yielded_to:other-work".into(),
        },
    ] {
        changed.work_items.get_mut("cyclic-work").unwrap().state = state;
        store(&changed);
        assert!(matches!(
            host.resolve_supervised_invocation(&task, child_id, false)
                .await
                .unwrap(),
            ChildInvocationResolution::Pending(ChildInvocationReason::AwaitingContinuation)
        ));
    }
    changed.work_items.get_mut("cyclic-work").unwrap().state = waiting;
    let mut next = root.clone();
    next.attempt_id = "cycle-successor".into();
    next.binding = ExecutionBinding::WorkItem {
        work_item_id: "cyclic-work".into(),
    };
    next.source.identity = ExecutionSourceIdentity::TriggeredWait {
        wait_id: "cycle-wait".into(),
        trigger_message_id: "cycle-trigger".into(),
        ingress: None,
    };
    next.terminal_outcome_id = Some("cycle-outcome".into());
    changed.outcomes.insert(
        "cycle-outcome".into(),
        ExecutionOutcomeRecord {
            outcome_id: "cycle-outcome".into(),
            attempt_id: next.attempt_id.clone(),
            outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Continue),
            created_at: Utc::now().to_rfc3339(),
        },
    );
    changed.attempts.insert(next.attempt_id.clone(), next);
    store(&changed);
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(ChildInvocationReason::CyclicContinuation)
    ));
    changed = execution.clone();
    changed.outcomes.get_mut(&outcome_id).unwrap().outcome =
        ExecutionOutcome::Conversation(ConversationOutcome::Interrupted {
            reason: "exact-source-stop".into(),
        });
    store(&changed);
    assert!(
        matches!(host.resolve_supervised_invocation(&task, child_id, false).await.unwrap(),
            ChildInvocationResolution::Ready(result) if result.status == TaskStatus::Interrupted)
    );
    store(&execution);
    let source_id = root.source_message_id.unwrap();
    let mut source = host
        .runtime_db()
        .messages()
        .by_id(Some(child_id), &source_id)
        .unwrap()
        .unwrap();
    source.id = "another-task-origin-input".into();
    host.agent_storage(child_id)
        .unwrap()
        .append_message(&source)
        .unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(
            ChildInvocationReason::AmbiguousInvocationBinding
        )
    ));
    bad = task.clone();
    bad.detail.as_mut().unwrap()["source_message_id"] = json!(source_id);
    assert!(matches!(
        host.resolve_supervised_invocation(&bad, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::Ready(_)
    ));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_batched_results_share_one_consumer() {
    let (_home, host, invocation) = batched_invocation_fixture(2);
    let resolution = host
        .resolve_supervised_invocation(&invocation, "source-bound-child", false)
        .await
        .unwrap();
    assert!(
        matches!(&resolution, ChildInvocationResolution::Ready(result)
                if result.status == TaskStatus::Completed && result.text == "batch-consumer-result"),
        "both exact ModelDelivered results share the anchor's consumer: {resolution:?}"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_batched_consumers_join_before_completion() {
    use crate::domain::execution_protocol::ExecutionAttemptState;

    let (_home, host, invocation) = batched_invocation_fixture(17);
    let child_id = "source-bound-child";
    let complete = host
        .resolve_supervised_invocation(&invocation, child_id, false)
        .await
        .unwrap();
    assert!(
        matches!(&complete, ChildInvocationResolution::Ready(result)
                if result.status == TaskStatus::Completed
                    && result.text == "batch-consumer-result-2"),
        "all three closed batches retain the newest result: {complete:?}"
    );
    let mut execution = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(child_id)
        .unwrap()
        .unwrap();
    let first = execution.attempts.get_mut("batch-consumer").unwrap();
    first.state = ExecutionAttemptState::Open;
    let outcome_id = first.terminal_outcome_id.take().unwrap();
    first.terminal_at = None;
    execution.outcomes.remove(&outcome_id);
    host.runtime_db()
        .transaction(|tx| {
            for table in ["execution_protocol_outcomes", "execution_protocol_attempts"] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE agent_id = ?1"),
                    [child_id],
                )?;
            }
            crate::runtime_db::transitions::persist_state_tx(tx, &execution)
        })
        .unwrap();
    let resolution = host
        .resolve_supervised_invocation(&invocation, child_id, false)
        .await
        .unwrap();
    assert!(
        matches!(
            resolution,
            ChildInvocationResolution::Pending(ChildInvocationReason::AwaitingContinuation)
        ),
        "a newer completed batch cannot discharge an earlier open consumer: {resolution:?}"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_batched_failure_is_not_hidden_by_newer_success() {
    use crate::domain::execution_protocol::{ConversationOutcome, ExecutionOutcome};

    let (_home, host, invocation) = batched_invocation_fixture(17);
    let child_id = "source-bound-child";
    let mut execution = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(child_id)
        .unwrap()
        .unwrap();
    execution
        .outcomes
        .get_mut("batch-consumer-outcome")
        .unwrap()
        .outcome = ExecutionOutcome::Conversation(ConversationOutcome::Failed {
        policy: "earlier consumer failed".into(),
    });
    host.runtime_db()
        .transaction(|tx| {
            for table in ["execution_protocol_outcomes", "execution_protocol_attempts"] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE agent_id = ?1"),
                    [child_id],
                )?;
            }
            crate::runtime_db::transitions::persist_state_tx(tx, &execution)
        })
        .unwrap();
    let resolution = host
        .resolve_supervised_invocation(&invocation, child_id, false)
        .await
        .unwrap();
    assert!(
        matches!(&resolution, ChildInvocationResolution::Ready(result)
                if result.status == TaskStatus::Failed
                    && result.text.contains("earlier consumer failed")),
        "all branches must close without hiding failure: {resolution:?}"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn supervised_invocation_batch_follower_preserves_consumption_fences() {
    use crate::domain::execution_protocol::*;
    use crate::runtime_db::task_result_settlement::{
        TaskResultSettlementDisposition, TaskResultSettlementState,
    };

    let (_home, host, _) = batched_invocation_fixture(2);
    let child_id = "source-bound-child";
    let storage = host.agent_storage(child_id).unwrap();
    let execution = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(child_id)
        .unwrap()
        .unwrap();
    let root = execution
        .attempts
        .values()
        .min_by_key(|attempt| attempt.source.generation)
        .unwrap();
    let parent_turn = storage
        .read_turn_by_id(root.turn_id.as_ref().unwrap())
        .unwrap()
        .unwrap();
    let anchor = storage.latest_task_record("batch-task-0").unwrap().unwrap();
    let follower = storage.latest_task_record("batch-task-1").unwrap().unwrap();
    let settlements = host.runtime_db().task_result_settlements();
    let anchor_record = settlements
        .latest_for_message(anchor.parent_message_id.as_ref().unwrap())
        .unwrap()
        .unwrap();
    let follower_record = settlements
        .latest_for_message(follower.parent_message_id.as_ref().unwrap())
        .unwrap()
        .unwrap();
    for mismatch in 0..15 {
        let mut task = follower.clone();
        let mut record = follower_record.clone();
        let mut sibling = anchor_record.clone();
        let mut state = execution.clone();
        match mismatch {
            0 => task.agent_id = "unrelated-agent".into(),
            1 => task.id = "unrelated-task".into(),
            2 => task.work_item_id = Some("unrelated-owner".into()),
            3 => task.detail.as_mut().unwrap()["parent_turn_id"] = json!("unrelated-turn"),
            4 => task.detail.as_mut().unwrap()["rejoin_generation"] = json!(2),
            5 => record.state = TaskResultSettlementState::CallerAdmitted,
            6 => record.disposition = Some(TaskResultSettlementDisposition::OwnerClosed),
            7 => record.activation_id = Some("unrelated-consumer".into()),
            8 => record.task_id = "unrelated-task".into(),
            9 => sibling.activation_id = Some("unrelated-consumer".into()),
            10 => sibling.disposition = Some(TaskResultSettlementDisposition::OwnerClosed),
            11 => {
                state.attempts.get_mut("batch-consumer").unwrap().binding =
                    ExecutionBinding::WorkItem {
                        work_item_id: "unrelated-owner".into(),
                    }
            }
            12 => {
                state
                    .attempts
                    .get_mut("batch-consumer")
                    .unwrap()
                    .provenance
                    .trust = ExecutionTrust::ExternalEvidence
            }
            13 => {
                state
                    .attempts
                    .get_mut("batch-consumer")
                    .unwrap()
                    .admitted_fences
                    .source_revision = u64::MAX
            }
            14 => {
                state
                    .attempts
                    .get_mut("batch-consumer")
                    .unwrap()
                    .source
                    .identity = ExecutionSourceIdentity::QueueMessage {
                    message_id: anchor.parent_message_id.clone().unwrap(),
                }
            }
            _ => unreachable!(),
        }
        let result = host.invocation_task_result_continuation(
            &storage,
            &state,
            root,
            &parent_turn,
            &task,
            Some(&record),
            &[(&anchor, Some(&sibling))],
        );
        assert!(
            !matches!(result, Ok(Some(_))),
            "mismatch {mismatch} must not authorize a shared source edge: {result:?}"
        );
    }
    let turn = storage
        .read_turn_by_id("batch-consumer-turn")
        .unwrap()
        .unwrap();
    for mismatch in 0..3 {
        let mut changed = turn.clone();
        match mismatch {
            0 => changed
                .input_message_ids
                .retain(|id| Some(id) != follower.parent_message_id.as_ref()),
            1 => {
                changed.idle_input_batch.as_mut().unwrap().items.pop();
            }
            2 => {
                changed.idle_input_batch.as_mut().unwrap().items[1].source_ref =
                    "message:unrelated".into()
            }
            _ => unreachable!(),
        }
        host.runtime_db().turn_records().upsert(&changed).unwrap();
        let result = host.invocation_task_result_continuation(
            &storage,
            &execution,
            root,
            &parent_turn,
            &follower,
            Some(&follower_record),
            &[(&anchor, Some(&anchor_record))],
        );
        assert!(
            !matches!(result, Ok(Some(_))),
            "invalid batch {mismatch}: {result:?}"
        );
    }
}

#[cfg(holon_lib_test_shard = "d")]
fn batched_invocation_fixture(result_count: usize) -> (tempfile::TempDir, RuntimeHost, TaskRecord) {
    use crate::domain::execution_protocol::*;
    use crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition;
    use crate::types::{IdleInputBatchItem, IdleInputBatchRecord, TurnOwner, TurnTriggerSummary};

    let (home, host, invocation) = source_bound_invocation_fixture();
    let child_id = "source-bound-child";
    let storage = host.agent_storage(child_id).unwrap();
    let mut execution = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(child_id)
        .unwrap()
        .unwrap();
    let root = execution.attempts.values().next().unwrap().clone();
    let mut messages = Vec::new();
    for index in 0..result_count {
        let task_id = format!("batch-task-{index}");
        let message = MessageEnvelope::new(
            child_id,
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task_id.clone(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: format!("batch result {index}"),
            },
        );
        let task = TaskRecord {
            id: task_id,
            agent_id: child_id.into(),
            kind: if index == 0 {
                TaskKind::CommandTask
            } else {
                TaskKind::ActorInvocation
            },
            status: TaskStatus::Completed,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: Some(message.id.clone()),
            work_item_id: None,
            summary: None,
            detail: Some(json!({
                "parent_turn_id": root.turn_id,
                "rejoin_obligation_id": format!("batch-task-{index}"),
                "rejoin_generation": 1
            })),
            recovery: None,
        };
        storage.append_task(&task).unwrap();
        storage.append_message(&message).unwrap();
        host.runtime_db()
            .task_result_settlements()
            .ensure_pending(&task, &message, Utc::now())
            .unwrap()
            .unwrap();
        messages.push(storage.read_message_by_id(&message.id).unwrap().unwrap());
    }
    for (batch_index, batch) in messages.chunks(8).enumerate() {
        let anchor = &batch[0];
        let suffix = if batch_index == 0 {
            String::new()
        } else {
            format!("-{batch_index}")
        };
        let mut consumer = root.clone();
        consumer.attempt_id = format!("batch-consumer{suffix}");
        consumer.source_message_id = Some(anchor.id.clone());
        consumer.source = ExecutionSource {
            identity: ExecutionSourceIdentity::TaskResult {
                task_id: format!("batch-task-{}", batch_index * 8),
                result_message_id: anchor.id.clone(),
            },
            generation: anchor.message_seq.unwrap(),
        };
        consumer.admitted_fences.source_revision = consumer.source.generation;
        consumer.binding = ExecutionBinding::AgentLifecycle {
            agent_id: child_id.into(),
        };
        consumer.provenance.trust = ExecutionTrust::RuntimeInstruction;
        consumer.turn_id = Some(format!("batch-consumer-turn{suffix}"));
        consumer.terminal_outcome_id = Some(format!("batch-consumer-outcome{suffix}"));
        let mut turn = storage
            .read_turn_by_id(root.turn_id.as_ref().unwrap())
            .unwrap()
            .unwrap();
        turn.turn_id = consumer.turn_id.clone().unwrap();
        turn.turn_index += batch_index as u64 + 1;
        turn.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: child_id.into(),
        });
        turn.trigger = Some(TurnTriggerSummary::from_message(anchor));
        turn.input_message_ids = batch.iter().map(|message| message.id.clone()).collect();
        turn.terminal.as_mut().unwrap().reason = Some(format!("batch-consumer-result{suffix}"));
        turn.idle_input_batch = Some(IdleInputBatchRecord {
            anchor_message_id: anchor.id.clone(),
            activation_id: Some(consumer.attempt_id.clone()),
            sender_agent_id: child_id.into(),
            cutoff: Utc::now(),
            max_items: 8,
            max_bytes: 65536,
            rendered_bytes: 0,
            items: batch
                .iter()
                .map(|message| IdleInputBatchItem {
                    message_id: message.id.clone(),
                    source_ref: format!("message:{}", message.id),
                    rendered: "nested result".into(),
                })
                .collect(),
        });
        host.runtime_db().turn_records().upsert(&turn).unwrap();
        execution.outcomes.insert(
            consumer.terminal_outcome_id.clone().unwrap(),
            ExecutionOutcomeRecord {
                outcome_id: consumer.terminal_outcome_id.clone().unwrap(),
                attempt_id: consumer.attempt_id.clone(),
                outcome: ExecutionOutcome::Conversation(ConversationOutcome::Replied),
                created_at: Utc::now().to_rfc3339(),
            },
        );
        execution
            .attempts
            .insert(consumer.attempt_id.clone(), consumer.clone());
        host.runtime_db()
            .transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &execution))
            .unwrap();
        let settlements = host.runtime_db().task_result_settlements();
        for message in batch {
            settlements
                .admit_message(child_id, &message.id, &consumer.attempt_id, Utc::now())
                .unwrap()
                .unwrap();
        }
        assert_eq!(
            settlements
                .settle_activation(
                    child_id,
                    &consumer.attempt_id,
                    TaskResultSettlementDisposition::ModelDelivered,
                    Utc::now()
                )
                .unwrap(),
            batch.len()
        );
    }
    (home, host, invocation)
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_inline_consumption_requires_exact_settled_delivery() {
    use crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition;
    use crate::types::{IdleInputBatchItem, LiveInputBatchRecord, LiveInputSafePoint};

    for disposition in [
        TaskResultSettlementDisposition::ModelDelivered,
        TaskResultSettlementDisposition::ReplyConsumedElsewhere,
        TaskResultSettlementDisposition::OwnerClosed,
        TaskResultSettlementDisposition::OwnerMissing,
        TaskResultSettlementDisposition::InvalidOrStale,
        TaskResultSettlementDisposition::InterruptedReplaySourceFinal,
    ] {
        let (_home, host, invocation) = source_bound_invocation_fixture();
        let child_id = "source-bound-child";
        let storage = host.agent_storage(child_id).unwrap();
        let mut turn = storage
            .read_turn_by_id("original-source-turn")
            .unwrap()
            .unwrap();
        let execution = host
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized(child_id)
            .unwrap()
            .unwrap();
        let activation_id = &execution.attempts.values().next().unwrap().attempt_id;
        let message = MessageEnvelope::new(
            child_id,
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: "nested-command".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "nested result".into(),
            },
        );
        let nested = TaskRecord {
            id: "nested-command".into(),
            agent_id: child_id.into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Completed,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: Some(message.id.clone()),
            work_item_id: None,
            summary: None,
            detail: Some(json!({
                "parent_turn_id": turn.turn_id,
                "rejoin_obligation_id": "nested-command",
                "rejoin_generation": 1
            })),
            recovery: None,
        };
        storage.append_task(&nested).unwrap();
        storage.append_message(&message).unwrap();
        let settlements = host.runtime_db().task_result_settlements();
        let record = settlements
            .ensure_pending(&nested, &message, Utc::now())
            .unwrap()
            .unwrap();
        turn.live_input_batches.push(LiveInputBatchRecord {
            activation_id: activation_id.clone(),
            safe_point: LiveInputSafePoint::new(activation_id, 1),
            cutoff: Utc::now(),
            max_items: 1,
            max_bytes: 1024,
            rendered_bytes: 0,
            result_identities: vec![record.result_identity],
            ordinary_message_ids: Vec::new(),
            items: vec![IdleInputBatchItem {
                message_id: message.id.clone(),
                source_ref: format!("message:{}", message.id),
                rendered: "nested result".into(),
            }],
        });
        host.runtime_db().turn_records().upsert(&turn).unwrap();
        // Both a terminal task and an attachment are insufficient until
        // the canonical delivery actually settles for this execution.
        for admitted in [false, true] {
            if admitted {
                settlements
                    .admit_message(child_id, &message.id, activation_id, Utc::now())
                    .unwrap()
                    .unwrap();
            }
            assert!(matches!(
                host.resolve_supervised_invocation(&invocation, child_id, false)
                    .await
                    .unwrap(),
                ChildInvocationResolution::Pending(ChildInvocationReason::AwaitingContinuation)
            ));
        }
        assert_eq!(
            settlements
                .settle_activation(child_id, activation_id, disposition, Utc::now())
                .unwrap(),
            1
        );
        let resolution = host
            .resolve_supervised_invocation(&invocation, child_id, false)
            .await
            .unwrap();
        if disposition != TaskResultSettlementDisposition::ModelDelivered {
            assert!(matches!(
                resolution,
                ChildInvocationResolution::Pending(ChildInvocationReason::AwaitingContinuation)
            ));
            continue;
        }
        assert!(matches!(
            resolution,
            ChildInvocationResolution::Ready(result) if result.text == "original-source-result"
        ));
        let rebound_activation = "recovered-activation";
        let mut rebound_turn = turn.clone();
        rebound_turn.live_input_batches[0].activation_id = rebound_activation.into();
        for candidate_turn in [&turn, &rebound_turn] {
            assert!(
                !host
                    .invocation_task_result_consumed_in_turn(
                        &nested,
                        Some(candidate_turn),
                        rebound_activation,
                        host.runtime_db()
                            .task_result_settlements()
                            .latest_for_message(nested.parent_message_id.as_deref().unwrap())
                            .unwrap()
                            .as_ref(),
                    )
                    .unwrap(),
                "an old settlement cannot prove delivery for a rebound activation"
            );
        }
        for mismatch in 0..10 {
            let mut changed_turn = turn.clone();
            let mut changed_task = nested.clone();
            match mismatch {
                0 => changed_turn.live_input_batches.clear(),
                1 => changed_turn.live_input_batches[0].activation_id = "unrelated".into(),
                2 => changed_turn.live_input_batches[0].result_identities.clear(),
                3 => {
                    changed_turn.live_input_batches[0].items[0].message_id = "unrelated".into()
                }
                4 => changed_task.work_item_id = Some("unrelated-owner".into()),
                5 => changed_task.detail.as_mut().unwrap()["rejoin_generation"] = json!(2),
                6 => changed_task.parent_message_id = Some("unrelated-result".into()),
                7 => {
                    changed_task.detail.as_mut().unwrap()["parent_turn_id"] = json!("unrelated")
                }
                8 => changed_task.agent_id = "unrelated-agent".into(),
                9 => changed_task.id = "unrelated-task".into(),
                _ => unreachable!(),
            }
            if mismatch >= 4 {
                // Terminal task ownership/fences are immutable; exercise
                // rejection without attempting an illegal task transition.
                assert!(
                    !host
                        .invocation_task_result_consumed_in_turn(
                            &changed_task,
                            Some(&turn),
                            activation_id,
                            host.runtime_db()
                                .task_result_settlements()
                                .latest_for_message(
                                    nested.parent_message_id.as_deref().unwrap()
                                )
                                .unwrap()
                                .as_ref(),
                        )
                        .unwrap(),
                    "mismatch {mismatch} must not prove consumption"
                );
                continue;
            }
            host.runtime_db()
                .turn_records()
                .upsert(&changed_turn)
                .unwrap();
            assert!(
                matches!(
                    host.resolve_supervised_invocation(&invocation, child_id, false)
                        .await
                        .unwrap(),
                    ChildInvocationResolution::RecoveryBlocked(
                        ChildInvocationReason::MissingTaskResultContinuation
                    )
                ),
                "mismatch {mismatch} must expose missing consumption as repair evidence"
            );
        }
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_distinguishes_original_later_and_unknown_activity() {
    let (_home, host, task) = source_bound_invocation_fixture();
    let child_id = "source-bound-child";
    let storage = host.agent_storage(child_id).unwrap();
    let mut nested = TaskRecord {
        id: "nested-command".into(),
        agent_id: child_id.into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: Some(json!({"parent_turn_id": "original-source-turn"})),
        recovery: None,
    };
    storage.append_task(&nested).unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::Pending(ChildInvocationReason::AwaitingContinuation)
    ));
    // Known later activity must not suppress a proven original result.
    nested.detail = Some(json!({"parent_turn_id": "later-turn"}));
    storage.append_task(&nested).unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false).await.unwrap(),
        ChildInvocationResolution::Ready(result) if result.text == "original-source-result"
    ));
    nested.detail = None;
    storage.append_task(&nested).unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(ChildInvocationReason::MissingInvocationBinding)
    ));
    nested.status = TaskStatus::Completed;
    storage.append_task(&nested).unwrap();
    let now = Utc::now();
    let mut wait = WaitConditionRecord {
        id: "nested-wait".into(),
        agent_id: child_id.into(),
        work_item_id: None,
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::Task,
        source: None,
        subject_ref: Some(nested.id.clone()),
        waiting_for: "nested result".into(),
        wake_sources: vec![WakeSource::TaskResult { task_id: nested.id }],
        continuation: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: Some("original-source-turn".into()),
        trigger_message_id: None,
        triggered_at: None,
    };
    storage.append_wait_condition(&wait).unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::Pending(ChildInvocationReason::AwaitingContinuation)
    ));
    wait.status = WaitConditionStatus::Cancelled;
    wait.cancelled_at = Some(Utc::now());
    storage.append_wait_condition(&wait).unwrap();
    wait.id = "later-wait".into();
    wait.status = WaitConditionStatus::Active;
    wait.cancelled_at = None;
    wait.turn_id = Some("later-turn".into());
    storage.append_wait_condition(&wait).unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false).await.unwrap(),
        ChildInvocationResolution::Ready(result) if result.text == "original-source-result"
    ));
    wait.status = WaitConditionStatus::Cancelled;
    wait.cancelled_at = Some(Utc::now());
    storage.append_wait_condition(&wait).unwrap();
    wait.id = "unknown-wait".into();
    wait.status = WaitConditionStatus::Active;
    wait.cancelled_at = None;
    wait.turn_id = None;
    storage.append_wait_condition(&wait).unwrap();
    assert!(matches!(
        host.resolve_supervised_invocation(&task, child_id, false)
            .await
            .unwrap(),
        ChildInvocationResolution::RecoveryBlocked(ChildInvocationReason::MissingInvocationBinding)
    ));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_diagnostic_retries_after_storage_recovers() {
    use tracing::instrument::WithSubscriber;

    let output = Arc::new(InvocationDiagnosticLog::default());
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(output.clone())
        .finish();
    let (_home, host, mut task) = source_bound_invocation_fixture();
    let parent = host.default_runtime().await.unwrap();
    task.detail.as_mut().unwrap()["source_message_id"] = json!("missing-source");
    task.recovery = Some(TaskRecoverySpec::ChildAgentTask {
        summary: "reattach without replay".into(),
        prompt: "must never be replayed".into(),
        authority_class: AuthorityClass::OperatorInstruction,
        workspace_mode: ChildAgentWorkspaceMode::Inherit,
        lifecycle_disposition: crate::types::AgentLifecycleDisposition::Retain,
    });
    crate::runtime::write_child_task_for_test(&parent, &task)
        .await
        .unwrap();
    // Fail only diagnostic writes, not the preceding Running projection.
    host.runtime_db()
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_recovery_diagnostic BEFORE INSERT ON tasks
             WHEN NEW.task_id = 'task-source-bound'
               AND json_extract(NEW.payload_json, '$.detail.recovery_diagnostic') IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'private trigger detail'); END;",
        )
        .unwrap();
    parent
        .recover_supervised_child_tasks(vec![task.clone()])
        .with_subscriber(subscriber)
        .await
        .unwrap();
    let logs = || output.text();
    let persist_message = "could not persist supervised invocation diagnostic";
    tokio::time::timeout(Duration::from_secs(5), async {
        while !logs().contains(persist_message) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("diagnostic persistence failure should be logged");
    // Give the monitor a second poll with the trigger still active.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let captured = logs();
    let mut failures = captured
        .lines()
        .filter(|line| line.contains(persist_message));
    let failure = failures.next().unwrap();
    for field in [
        "operation=\"persist\"",
        "stage=\"resolve\"",
        "persist_step=\"task_transition\"",
        "persist_status=\"failed\"",
        "resolution_reason=MissingInvocationBinding",
        "domain=Storage",
        "code=\"runtime_db_constraint\"",
        "retryable=false",
        "sqlite_code=19",
        "sqlite_extended_code=1811",
    ] {
        assert!(failure.contains(field), "missing {field}: {failure}");
    }
    assert!(failures.next().is_none(), "{captured}");
    assert!(!failure.contains("private trigger detail"));
    let blocked = parent
        .storage()
        .latest_task_record(&task.id)
        .unwrap()
        .unwrap();
    assert_eq!(blocked.status, TaskStatus::Running);
    assert!(blocked.detail.unwrap().get("recovery_diagnostic").is_none());
    host.runtime_db()
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_recovery_diagnostic;")
        .unwrap();
    let diagnostic = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = parent
                .storage()
                .latest_task_record(&task.id)
                .unwrap()
                .unwrap();
            if let Some(diagnostic) = current
                .detail
                .as_ref()
                .and_then(|detail| detail.get("recovery_diagnostic"))
            {
                break diagnostic.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("unchanged diagnostic must retry after storage recovery");
    assert_eq!(diagnostic["reason"], "missing_invocation_binding");
    assert_eq!(diagnostic["state"], "recovery_blocked");
    let recovered_message = "persisted supervised invocation diagnostic after retry";
    tokio::time::timeout(Duration::from_secs(2), async {
        while !logs().contains(recovered_message) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("diagnostic backfill recovery should be logged");
    let captured_after_recovery = logs();
    let recovery_line = captured_after_recovery
        .lines()
        .find(|line| line.contains(recovered_message))
        .unwrap();
    for field in [
        "operation=\"persist\"",
        "stage=\"resolve\"",
        "persist_status=\"recovered\"",
        "resolution_reason=MissingInvocationBinding",
    ] {
        assert!(
            recovery_line.contains(field),
            "missing {field}: {recovery_line}"
        );
    }
    // Persisted diagnostics are deduplicated across subsequent polls.
    let persisted = parent.storage().latest_task_record(&task.id).unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(
        parent.storage().latest_task_record(&task.id).unwrap(),
        persisted
    );
    assert_eq!(logs().matches(persist_message).count(), 1);
    assert_eq!(logs().matches(recovered_message).count(), 1);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_resolve_failure_persists_sanitized_diagnostic_after_storage_recovers()
{
    use tracing::instrument::WithSubscriber;

    let output = Arc::new(InvocationDiagnosticLog::default());
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(output.clone())
        .finish();
    let (_home, host, mut task) = source_bound_invocation_fixture();
    let parent = host.default_runtime().await.unwrap();
    task.recovery = Some(TaskRecoverySpec::ChildAgentTask {
        summary: "reattach without replay".into(),
        prompt: "must never be replayed".into(),
        authority_class: AuthorityClass::OperatorInstruction,
        workspace_mode: ChildAgentWorkspaceMode::Inherit,
        lifecycle_disposition: crate::types::AgentLifecycleDisposition::Retain,
    });
    crate::runtime::write_child_task_for_test(&parent, &task)
        .await
        .unwrap();
    // Corrupt the child execution attempt payload (valid JSON for SQLite's
    // expression index, invalid ExecutionAttempt) so both resolve and
    // supervised_invocation_observation fail with ResolutionFailed.
    let original_payload: String = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT payload_json FROM execution_protocol_attempts WHERE agent_id = 'source-bound-child' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE execution_protocol_attempts SET payload_json = '{}' WHERE agent_id = 'source-bound-child'",
            [],
        )
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_recovery_diagnostic BEFORE INSERT ON tasks
             WHEN NEW.task_id = 'task-source-bound'
               AND json_extract(NEW.payload_json, '$.detail.recovery_diagnostic') IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'private resolve persist trigger detail'); END;",
        )
        .unwrap();
    parent
        .recover_supervised_child_tasks(vec![task.clone()])
        .with_subscriber(subscriber)
        .await
        .unwrap();
    let logs = || output.text();
    let persist_message = "could not persist supervised invocation diagnostic";
    tokio::time::timeout(Duration::from_secs(5), async {
        while !logs().contains(persist_message) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("persist-resolve ResolutionFailed failure should be logged");
    let captured = logs();
    let failure = captured
        .lines()
        .find(|line| line.contains(persist_message))
        .unwrap();
    for field in [
        "operation=\"persist\"",
        "stage=\"resolve\"",
        "persist_step=\"task_transition\"",
        "persist_status=\"failed\"",
        "resolution_reason=ResolutionFailed",
        "domain=Storage",
        "code=\"runtime_db_constraint\"",
        "retryable=false",
        "sqlite_code=19",
        "sqlite_extended_code=1811",
    ] {
        assert!(failure.contains(field), "missing {field}: {failure}");
    }
    assert!(!failure.contains("private resolve persist trigger detail"));

    // Restore parent task writes while child resolution is still broken:
    // the monitor must still backfill recovery_diagnostic with a sanitized
    // degraded canonical_observation rather than losing recovery evidence.
    host.runtime_db()
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_recovery_diagnostic;")
        .unwrap();
    let diagnostic = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = parent
                .storage()
                .latest_task_record(&task.id)
                .unwrap()
                .unwrap();
            if let Some(diagnostic) = current
                .detail
                .as_ref()
                .and_then(|detail| detail.get("recovery_diagnostic"))
            {
                break diagnostic.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("ResolutionFailed diagnostic must backfill once parent storage recovers");
    assert_eq!(diagnostic["reason"], "resolution_failed");
    assert_eq!(diagnostic["state"], "recovery_blocked");
    assert_eq!(diagnostic["stage"], "resolve");
    assert_eq!(
        diagnostic["canonical_observation"]["observation_unavailable"],
        true
    );
    assert_eq!(diagnostic["canonical_observation"]["error_domain"], "unknown");
    assert_eq!(
        diagnostic["canonical_observation"]["error_code"],
        "runtime_error"
    );
    let recovered_message = "persisted supervised invocation diagnostic after retry";
    tokio::time::timeout(Duration::from_secs(2), async {
        while !logs().contains(recovered_message) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("ResolutionFailed backfill recovery should be logged");
    let recovery_line = logs()
        .lines()
        .find(|line| line.contains(recovered_message))
        .unwrap()
        .to_string();
    assert!(
        recovery_line.contains("resolution_reason=ResolutionFailed")
            && recovery_line.contains("persist_status=\"recovered\""),
        "{recovery_line}"
    );
    // Restore the child execution payload: the monitor still owns recovery
    // and converges the task to Completed without duplicate delivery.
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE execution_protocol_attempts SET payload_json = ?1 WHERE agent_id = 'source-bound-child'",
            rusqlite::params![original_payload],
        )
        .unwrap();
    let terminal = wait_for_terminal_task(&parent, &task.id).await;
    assert_eq!(terminal.status, TaskStatus::Completed);
    assert!(terminal
        .detail
        .as_ref()
        .unwrap()
        .get("recovery_diagnostic")
        .is_none());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_terminal_race_skips_diagnostic_without_resurrection_or_error_log() {
    use tracing::instrument::WithSubscriber;

    let output = Arc::new(InvocationDiagnosticLog::default());
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(output.clone())
        .finish();
    let (_home, host, mut task) = source_bound_invocation_fixture();
    let parent = host.default_runtime().await.unwrap();
    task.detail.as_mut().unwrap()["source_message_id"] = json!("missing-source");
    task.recovery = Some(TaskRecoverySpec::ChildAgentTask {
        summary: "terminal race must not resurrect".into(),
        prompt: "must never be replayed".into(),
        authority_class: AuthorityClass::OperatorInstruction,
        workspace_mode: ChildAgentWorkspaceMode::Inherit,
        lifecycle_disposition: crate::types::AgentLifecycleDisposition::Retain,
    });
    crate::runtime::write_child_task_for_test(&parent, &task)
        .await
        .unwrap();
    // Complete the task before recovery starts while both child resolution and
    // diagnostic writes would otherwise fail.
    let mut completed = task.clone();
    completed.status = TaskStatus::Completed;
    completed.updated_at = Utc::now();
    crate::runtime::write_child_task_for_test(&parent, &completed)
        .await
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE execution_protocol_attempts SET payload_json = '{}' WHERE agent_id = 'source-bound-child'",
            [],
        )
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_recovery_diagnostic BEFORE INSERT ON tasks
             WHEN NEW.task_id = 'task-source-bound'
               AND json_extract(NEW.payload_json, '$.detail.recovery_diagnostic') IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'should never fire on terminal task'); END;",
        )
        .unwrap();
    parent
        .recover_supervised_child_tasks(vec![task.clone()])
        .with_subscriber(subscriber)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let current = parent
        .storage()
        .latest_task_record(&task.id)
        .unwrap()
        .unwrap();
    assert_eq!(current.status, TaskStatus::Completed);
    assert!(current
        .detail
        .as_ref()
        .unwrap()
        .get("recovery_diagnostic")
        .is_none());
    let captured = output.text();
    assert!(
        !captured.contains("could not persist supervised invocation diagnostic"),
        "{captured}"
    );
    assert!(
        !captured.contains("could not resolve supervised invocation"),
        "{captured}"
    );

    // Mid-poll terminal race: task starts Running with a rejecting diagnostic
    // trigger, then transitions to terminal (Cancelled via stop_task) while
    // the monitor is active; once terminal, no further persist errors or
    // backfill recovery are emitted and the terminal task is never resurrected.
    let (_home2, host2, mut task2) = source_bound_invocation_fixture();
    let parent2 = host2.default_runtime().await.unwrap();
    task2.detail.as_mut().unwrap()["source_message_id"] = json!("missing-source");
    task2.recovery = Some(TaskRecoverySpec::ChildAgentTask {
        summary: "mid-poll terminal race".into(),
        prompt: "must never be replayed".into(),
        authority_class: AuthorityClass::OperatorInstruction,
        workspace_mode: ChildAgentWorkspaceMode::Inherit,
        lifecycle_disposition: crate::types::AgentLifecycleDisposition::Retain,
    });
    crate::runtime::write_child_task_for_test(&parent2, &task2)
        .await
        .unwrap();
    let output2 = Arc::new(InvocationDiagnosticLog::default());
    let subscriber2 = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(output2.clone())
        .finish();
    host2
        .runtime_db()
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_recovery_diagnostic BEFORE INSERT ON tasks
             WHEN NEW.task_id = 'task-source-bound'
               AND json_extract(NEW.payload_json, '$.detail.recovery_diagnostic') IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'mid-poll reject trigger'); END;",
        )
        .unwrap();
    parent2
        .recover_supervised_child_tasks(vec![task2.clone()])
        .with_subscriber(subscriber2)
        .await
        .unwrap();
    let stopped2 = parent2
        .stop_task(&task2.id, &AuthorityClass::OperatorInstruction)
        .await
        .unwrap();
    assert_eq!(stopped2.status, TaskStatus::Cancelled);
    host2
        .runtime_db()
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_recovery_diagnostic;")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let final_task2 = parent2
        .storage()
        .latest_task_record(&task2.id)
        .unwrap()
        .unwrap();
    assert_eq!(final_task2.status, TaskStatus::Cancelled);
    assert!(final_task2
        .detail
        .as_ref()
        .unwrap()
        .get("recovery_diagnostic")
        .is_none());
    let captured2 = output2.text();
    assert!(
        !captured2.contains("persisted supervised invocation diagnostic after retry"),
        "terminal task must not log diagnostic recovery: {captured2}"
    );
    host2.shutdown().await.unwrap();
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_diagnostic_persist_retries_are_bounded_and_retain_monitor() {
    use tracing::instrument::WithSubscriber;

    let output = Arc::new(InvocationDiagnosticLog::default());
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(output.clone())
        .finish();
    let (_home, host, mut task) = source_bound_invocation_fixture();
    let parent = host.default_runtime().await.unwrap();
    task.recovery = Some(TaskRecoverySpec::ChildAgentTask {
        summary: "bounded diagnostic retry".into(),
        prompt: "must never be replayed".into(),
        authority_class: AuthorityClass::OperatorInstruction,
        workspace_mode: ChildAgentWorkspaceMode::Inherit,
        lifecycle_disposition: crate::types::AgentLifecycleDisposition::Retain,
    });
    crate::runtime::write_child_task_for_test(&parent, &task)
        .await
        .unwrap();
    let original_payload: String = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT payload_json FROM execution_protocol_attempts WHERE agent_id = 'source-bound-child' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE execution_protocol_attempts SET payload_json = '{}' WHERE agent_id = 'source-bound-child'",
            [],
        )
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_recovery_diagnostic BEFORE INSERT ON tasks
             WHEN NEW.task_id = 'task-source-bound'
               AND json_extract(NEW.payload_json, '$.detail.recovery_diagnostic') IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'persistent diagnostic storage fault'); END;",
        )
        .unwrap();
    parent
        .recover_supervised_child_tasks(vec![task.clone()])
        .with_subscriber(subscriber)
        .await
        .unwrap();
    let logs = || output.text();
    let exhausted_message = "exhausted supervised invocation diagnostic persistence retries";
    tokio::time::timeout(Duration::from_secs(8), async {
        while !logs().contains(exhausted_message) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("diagnostic persistence retries must reach bounded exhaustion");
    // Give additional poll cycles after exhaustion to confirm no unbounded retry storm.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let captured = logs();
    assert_eq!(
        captured
            .matches("could not persist supervised invocation diagnostic")
            .count(),
        1,
        "{captured}"
    );
    assert_eq!(captured.matches(exhausted_message).count(), 1, "{captured}");
    let exhausted_line = captured
        .lines()
        .find(|line| line.contains(exhausted_message))
        .unwrap();
    for field in [
        "operation=\"persist\"",
        "stage=\"resolve\"",
        "persist_step=\"task_transition\"",
        "persist_status=\"abandoned\"",
        "persist_attempts=4",
        "persist_max_attempts=4",
        "resolution_reason=ResolutionFailed",
        "domain=Storage",
        "code=\"runtime_db_constraint\"",
    ] {
        assert!(
            exhausted_line.contains(field),
            "missing {field}: {exhausted_line}"
        );
    }
    let failure_line = captured
        .lines()
        .find(|line| line.contains("could not persist supervised invocation diagnostic"))
        .unwrap();
    assert!(
        !failure_line.contains("persistent diagnostic storage fault"),
        "{failure_line}"
    );
    assert!(
        !exhausted_line.contains("persistent diagnostic storage fault"),
        "{exhausted_line}"
    );
    for line in captured
        .lines()
        .filter(|line| line.contains("supervised invocation diagnostic"))
    {
        assert!(
            !line.contains("persistent diagnostic storage fault"),
            "supervised invocation diagnostic log leaked raw SQLite text: {line}"
        );
    }

    // Restore child execution payload and drop the diagnostic trigger; the
    // retained monitor finishes the task once with zero duplicate deliveries.
    host.runtime_db()
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_recovery_diagnostic;")
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE execution_protocol_attempts SET payload_json = ?1 WHERE agent_id = 'source-bound-child'",
            rusqlite::params![original_payload],
        )
        .unwrap();
    let terminal = wait_for_terminal_task(&parent, &task.id).await;
    assert_eq!(terminal.status, TaskStatus::Completed);
    let results = host
        .runtime_db()
        .messages()
        .all(Some(&task.agent_id))
        .unwrap()
        .into_iter()
        .filter(|message| {
            message.kind == crate::types::MessageKind::TaskResult
                && matches!(&message.origin, crate::types::MessageOrigin::Task { task_id } if task_id == &task.id)
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_alternating_diagnostic_targets_stay_bounded_and_converge_on_ready() {
    use tracing::instrument::WithSubscriber;

    let output = Arc::new(InvocationDiagnosticLog::default());
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(output.clone())
        .finish();
    let (_home, host, mut task) = source_bound_invocation_fixture();
    let parent = host.default_runtime().await.unwrap();
    task.recovery = Some(TaskRecoverySpec::ChildAgentTask {
        summary: "alternating diagnostic targets stay bounded".into(),
        prompt: "must never be replayed".into(),
        authority_class: AuthorityClass::OperatorInstruction,
        workspace_mode: ChildAgentWorkspaceMode::Inherit,
        lifecycle_disposition: crate::types::AgentLifecycleDisposition::Retain,
    });
    crate::runtime::write_child_task_for_test(&parent, &task)
        .await
        .unwrap();
    let original_payload: String = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT payload_json FROM execution_protocol_attempts WHERE agent_id = 'source-bound-child' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut non_matching_value: serde_json::Value = serde_json::from_str(&original_payload).unwrap();
    non_matching_value["source_message_id"] = json!("other-source-message");
    let non_matching_payload = serde_json::to_string(&non_matching_value).unwrap();

    // Start in Target A (Pending / AwaitingAdmission) while all diagnostic writes fail.
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE execution_protocol_attempts SET payload_json = ?1 WHERE agent_id = 'source-bound-child'",
            rusqlite::params![non_matching_payload],
        )
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_recovery_diagnostic BEFORE INSERT ON tasks
             WHEN NEW.task_id = 'task-source-bound'
               AND json_extract(NEW.payload_json, '$.detail.recovery_diagnostic') IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'alternating persist storage fault'); END;",
        )
        .unwrap();
    parent
        .recover_supervised_child_tasks(vec![task.clone()])
        .with_subscriber(subscriber)
        .await
        .unwrap();

    let logs = || output.text();
    let persist_failed = "could not persist supervised invocation diagnostic";
    let persist_retrying = "retrying supervised invocation diagnostic persistence";
    let persist_exhausted = "exhausted supervised invocation diagnostic persistence retries";
    let persist_attempt_count = |text: &str, reason: &str| {
        text.lines()
            .filter(|line| {
                line.contains(reason)
                    && (line.contains(persist_failed)
                        || line.contains(persist_retrying)
                        || line.contains(persist_exhausted))
            })
            .count()
    };
    let set_child_payload = |payload: &str| {
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "UPDATE execution_protocol_attempts SET payload_json = ?1 WHERE agent_id = 'source-bound-child'",
                rusqlite::params![payload],
            )
            .unwrap();
    };

    // 1. Observe Target A's first failure (sets A's 500ms backoff).
    tokio::time::timeout(Duration::from_secs(5), async {
        while persist_attempt_count(&logs(), "resolution_reason=AwaitingAdmission") < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("target A should log its first persist failure");

    // 2. Switch to Target B and observe B's first failure (allowed immediately).
    set_child_payload("{}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while persist_attempt_count(&logs(), "resolution_reason=ResolutionFailed") < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("target B should log its first persist failure");

    // 3. Switch back to Target A immediately and wait briefly (< A's 500ms backoff):
    // returning to A must NOT reset A's failure state or bypass its backoff.
    set_child_payload(&non_matching_payload);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        persist_attempt_count(&logs(), "resolution_reason=AwaitingAdmission"),
        1,
        "returning to target A within its backoff window must not bypass backoff: {}",
        logs()
    );

    // 4. Continue alternating between A and B until both exhaust their 4-attempt budgets.
    let mut use_target_b = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let captured = logs();
        let exhausted_a = captured
            .lines()
            .filter(|line| {
                line.contains(persist_exhausted)
                    && line.contains("resolution_reason=AwaitingAdmission")
            })
            .count();
        let exhausted_b = captured
            .lines()
            .filter(|line| {
                line.contains(persist_exhausted)
                    && line.contains("resolution_reason=ResolutionFailed")
            })
            .count();
        if exhausted_a >= 1 && exhausted_b >= 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "both alternating targets must exhaust within budget: {captured}"
        );
        // Only spend polls on a target that still has remaining retry budget,
        // while alternating whenever both remain active.
        use_target_b = match (exhausted_a >= 1, exhausted_b >= 1) {
            (false, false) => !use_target_b,
            (true, false) => true,
            (false, true) => false,
            (true, true) => break,
        };
        if use_target_b {
            set_child_payload("{}");
        } else {
            set_child_payload(&non_matching_payload);
        }
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }

    // 5. Continue alternating A and B after exhaustion; no further writes or logs may fire.
    for step in 0..4 {
        if step % 2 == 0 {
            set_child_payload(&non_matching_payload);
        } else {
            set_child_payload("{}");
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    let captured = logs();
    for reason in [
        "resolution_reason=AwaitingAdmission",
        "resolution_reason=ResolutionFailed",
    ] {
        assert_eq!(
            captured
                .lines()
                .filter(|line| line.contains(persist_failed) && line.contains(reason))
                .count(),
            1,
            "first-failure error must be logged exactly once for {reason}: {captured}"
        );
        assert_eq!(
            captured
                .lines()
                .filter(|line| line.contains(persist_exhausted) && line.contains(reason))
                .count(),
            1,
            "exhaustion must be logged exactly once for {reason}: {captured}"
        );
        assert_eq!(
            persist_attempt_count(&captured, reason),
            4,
            "total diagnostic persist attempts must stay strictly bounded to 4 for {reason}: {captured}"
        );
    }

    // Even while reject_recovery_diagnostic stays installed, restoring valid
    // child resolution lets the retained monitor settle Ready -> Completed once.
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE execution_protocol_attempts SET payload_json = ?1 WHERE agent_id = 'source-bound-child'",
            rusqlite::params![original_payload],
        )
        .unwrap();
    let terminal = wait_for_terminal_task(&parent, &task.id).await;
    assert_eq!(terminal.status, TaskStatus::Completed);
    let results = host
        .runtime_db()
        .messages()
        .all(Some(&task.agent_id))
        .unwrap()
        .into_iter()
        .filter(|message| {
            message.kind == crate::types::MessageKind::TaskResult
                && matches!(&message.origin, crate::types::MessageOrigin::Task { task_id } if task_id == &task.id)
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn supervised_invocation_monitor_retains_responsibility_after_commit_retry_exhaustion() {
    let (_home, host, mut task) = source_bound_invocation_fixture();
    let parent = host.default_runtime().await.unwrap();
    task.recovery = Some(TaskRecoverySpec::ChildAgentTask {
        summary: "retry original terminal publication".into(),
        prompt: "must never be replayed".into(),
        authority_class: AuthorityClass::OperatorInstruction,
        workspace_mode: ChildAgentWorkspaceMode::Inherit,
        lifecycle_disposition: crate::types::AgentLifecycleDisposition::Retain,
    });
    crate::runtime::write_child_task_for_test(&parent, &task)
        .await
        .unwrap();
    let resolved = host
        .resolve_supervised_invocation(&task, "source-bound-child", false)
        .await
        .unwrap();
    assert!(
        matches!(resolved, ChildInvocationResolution::Ready(_)),
        "{resolved:?}"
    );
    parent.inject_terminal_task_transition_conflicts(3);
    let (reattached, remaining) = parent
        .recover_supervised_child_tasks(vec![task.clone()])
        .await
        .unwrap();
    let audit = (|| -> anyhow::Result<String> {
            let connection = parent.runtime_db().connection()?;
            Ok(connection.query_row(
                "SELECT COALESCE(group_concat(data_json, ' | '), '') FROM audit_events WHERE kind='supervised_child_task_recovery_failed'",
                [],
                |row| row.get::<_, String>(0),
            )?)
        })()
        .unwrap_or_else(|error| format!("audit_unavailable:{error}"));
    assert_eq!(
        reattached.len(),
        1,
        "remaining={} audit={audit}",
        remaining.len()
    );
    assert!(remaining.is_empty());
    let diagnostic = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let current = parent
                .storage()
                .latest_task_record(&task.id)
                .unwrap()
                .unwrap();
            if let Some(diagnostic) = current
                .detail
                .as_ref()
                .and_then(|detail| detail.get("recovery_diagnostic"))
                .filter(|diagnostic| diagnostic["stage"] == "commit")
            {
                assert!(!matches!(
                    current.status,
                    TaskStatus::Completed | TaskStatus::Failed
                ));
                break diagnostic.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|error| {
        panic!(
            "exhaustion diagnostic missing: {error}; task={:?}",
            parent.storage().latest_task_record(&task.id).unwrap()
        )
    });
    assert_eq!(diagnostic["reason"], "monitor_commit_failed");
    assert_eq!(diagnostic["state"], "recovery_blocked");
    assert_eq!(diagnostic["supervision_task_id"], task.id);
    assert_eq!(diagnostic["parent_agent_id"], task.agent_id);
    assert_eq!(diagnostic["child_agent_id"], "source-bound-child");
    assert_eq!(diagnostic["retry_attempt"], 3);
    let original = parent
        .original_child_monitor_source_for_test(&task.id)
        .await
        .unwrap();
    assert_eq!(original.original_terminal_conflict_attempts_for_test(), 3);
    let frozen = original.frozen_terminal().unwrap().unwrap();
    assert_eq!(diagnostic["original_mutation_nonce"], frozen.nonce);
    assert_eq!(diagnostic["original_lease_id"], original.address().lease_id);
    let before: (usize,usize,usize) = host.runtime_db().connection().unwrap().query_row(
            "SELECT (SELECT COUNT(*) FROM input_mutation_receipts WHERE command_nonce=?1),(SELECT COUNT(*) FROM messages WHERE kind='task_result' AND json_extract(payload_json,'$.task_id')=?2),(SELECT COUNT(*) FROM input_mutation_receipts WHERE command_nonce=?3)",
            rusqlite::params![frozen.nonce, task.id,format!("child-terminal-diagnostic:{}",original.address().lease_id)],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).unwrap();
    assert_eq!(
        before,
        (0, 0, 1),
        "three rolled-back terminal attempts leave only the original diagnostic ACK"
    );
    let roots = diagnostic["canonical_observation"]["steps"]
        .as_array()
        .unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0]["turn_id"], "original-source-turn");
    assert_eq!(roots[0]["outcome_kind"], "replied");
    assert!(!diagnostic.to_string().contains("original-source-result"));
    // A second recovery must not replace the effective monitor.
    parent
        .recover_supervised_child_tasks(vec![task.clone(), task.clone()])
        .await
        .unwrap();
    let terminal = wait_for_terminal_task(&parent, &task.id).await;
    assert!(
        original.is_durable_finished(),
        "second recovery must acknowledge the very same producer"
    );
    assert_eq!(original.original_terminal_conflict_attempts_for_test(), 3);
    assert_eq!(terminal.status, TaskStatus::Completed);
    assert_eq!(
        terminal.parent_message_id.as_deref(),
        Some(format!("message:child-invocation-result:{}", task.id).as_str())
    );
    assert!(terminal
        .detail
        .as_ref()
        .unwrap()
        .get("recovery_diagnostic")
        .is_none());
    let results = host.runtime_db().messages().all(Some(&task.agent_id)).unwrap().into_iter()
            .filter(|message| message.kind == crate::types::MessageKind::TaskResult
                && matches!(&message.origin, crate::types::MessageOrigin::Task { task_id } if task_id == &task.id))
            .collect::<Vec<_>>();
    assert_eq!(results.len(), 1);
    assert!(
        matches!(&results[0].body, crate::types::MessageBody::Text { text } if text == "original-source-result")
    );
    assert_eq!(
        host.agent_identity_record("source-bound-child")
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn recovered_runtime_reattaches_supervised_child_monitor() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let parent_agent_id = config.default_agent_id.clone();
    let child = AgentIdentityRecord::new(
        "child_recover",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_agent_id.clone()),
        Some("task-recover-child".into()),
    )
    .with_lineage_parent_agent_id(Some(parent_agent_id.clone()));
    let parent_storage = host.agent_storage(&parent_agent_id).unwrap();
    // Bootstrap the original empty domain before its real first Task ACK.
    let original_parent = host.default_runtime().await.unwrap();
    let original_task = TaskRecord {
        id: "task-recover-child".into(),
        agent_id: parent_agent_id.clone(),
        kind: crate::types::TaskKind::ChildAgentTask,
        status: TaskStatus::Running,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("delegated child".into()),
        detail: Some(serde_json::json!({
            "child_agent_id": "child_recover",
            "target": {
                "kind": "child_agent",
                "agent_id": child.agent_id,
                "incarnation": child.incarnation,
            },
            "child_turn_baseline": 0,
            "task_status": "running",
        })),
        recovery: Some(TaskRecoverySpec::ChildAgentTask {
            summary: "delegated child".into(),
            prompt: "continue delegated child".into(),
            authority_class: AuthorityClass::OperatorInstruction,
            workspace_mode: crate::types::ChildAgentWorkspaceMode::Inherit,
            lifecycle_disposition: crate::types::AgentLifecycleDisposition::DeleteOnTerminal,
        }),
    };
    crate::runtime::tests::support::persist_task_transition(
        &original_parent,
        &original_task,
        "recovered_child_original_task_fixture",
    )
    .await
    .unwrap();
    assert!(original_parent
        .active_tasks(usize::MAX)
        .await
        .unwrap()
        .iter()
        .any(|task| task == &original_task));
    let qualified: bool = host.runtime_db().connection().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE owner_agent_id=?1 AND identity_incarnation=?2 AND task_id=?3 AND task_publication_revision>0)",
            rusqlite::params![parent_agent_id, original_parent.instance_incarnation(), original_task.id],
            |row| row.get(0),
        ).unwrap();
    assert!(qualified, "original Task must be admitted before restart");

    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();

    let child_storage = host.agent_storage("child_recover").unwrap();
    let mut child_state = AgentState::new("child_recover");
    child_state.turn_index = 1;
    child_state.status = AgentStatus::AwakeIdle;
    child_state.last_turn_terminal = Some(crate::types::TurnTerminalRecord {
        turn_index: 1,
        turn_id: "test".into(),
        kind: crate::types::TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: Some("child finished after restart".into()),
        no_brief_reason: None,
        checkpoint: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 1,
    });
    child_storage.write_agent_for_fixture(&child_state).unwrap();

    seed_supervised_child_terminal(&host, "task-recover-child", "child_recover");

    // Retire only the old instance; the canonical running Task survives.
    drop(original_parent);
    host.shutdown().await.unwrap();
    assert_eq!(
        parent_storage
            .latest_task_record(&original_task.id)
            .unwrap(),
        Some(original_task),
    );
    assert_eq!(
        host.agent_identity_record("child_recover")
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active,
    );
    assert_eq!(child_storage.read_agent().unwrap(), Some(child_state));
    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    restarted.spawn_daemon_deletion_coordinator();
    let runtime = restarted.default_runtime().await.unwrap();
    let runtime_task = tokio::spawn(runtime.clone().run());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let task = runtime
            .storage()
            .latest_task_record("task-recover-child")
            .unwrap()
            .expect("recovered task should remain recorded");
        if task.status == TaskStatus::Completed {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for recovered child monitor to converge: task={task:?}, \
                 parent_events={:?}, parent_state={:?}, child_state={:?}, child_identity={:?}, \
                 runtime_finished={}, original_source={}",
            runtime.storage().read_recent_events(100),
            restarted
                .runtime_db()
                .agent_states()
                .latest(&parent_agent_id),
            restarted
                .runtime_db()
                .agent_states()
                .latest("child_recover"),
            restarted.agent_identity_record("child_recover"),
            runtime_task.is_finished(),
            runtime.recovered_child_monitor_diagnostics_for_test("task-recover-child"),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let task = runtime
        .storage()
        .latest_task_record("task-recover-child")
        .unwrap()
        .expect("completed task should remain recorded");
    assert_eq!(task.status, TaskStatus::Completed);
    let output = runtime
        .task_output("task-recover-child", false, 0)
        .await
        .unwrap();
    assert!(output
        .task
        .output_preview
        .contains("child finished after restart"));
    let events = runtime.storage().read_recent_events(100).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "supervised_child_task_monitor_reattached"
            && event
                .data
                .get("task_ids")
                .and_then(|value| value.as_array())
                .is_some_and(|ids| ids.iter().any(|value| value == "task-recover-child"))
    }));
    assert!(!events.iter().any(|event| {
        event.kind == "task_interrupted_on_restart"
            && event.data.get("id").and_then(|value| value.as_str()) == Some("task-recover-child")
    }));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let deletion_job = loop {
        let child_identity = restarted
            .agent_identity_record("child_recover")
            .unwrap()
            .expect("child identity should remain recorded");
        let deletion_job = restarted
                .runtime_db()
                .agent_deletions()
                .latest_for_agent("child_recover")
                .unwrap()
                .unwrap_or_else(|| {
                    let receipts: anyhow::Result<Vec<(String, String)>> = (|| {
                        let connection = restarted.runtime_db().connection()?;
                        let mut statement = connection.prepare(
                            "SELECT command_nonce,outcome_json FROM input_mutation_receipts
                             WHERE family='task'
                               AND json_extract(outcome_json,'$.result.kind')='child_task_terminal'
                               AND json_extract(outcome_json,'$.result.ack.original.admitted.key.id')=?1
                             ORDER BY committed_at DESC LIMIT 8",
                        )?;
                        let rows = statement.query_map(["task-recover-child"], |row| {
                            Ok((row.get(0)?, row.get(1)?))
                        })?;
                        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
                    })();
                    panic!(
                        "terminal child cleanup should use a canonical deletion job: \
                         task={task:?}, child_identity={child_identity:?}, canonical_relations={:?}, \
                         terminal_receipts={receipts:?}, parent_events={events:?}, original_source={}",
                        restarted.runtime_db().agent_canonical_relations().latest("child_recover"),
                        runtime.recovered_child_monitor_diagnostics_for_test("task-recover-child"),
                    );
                });
        if child_identity.status == AgentRegistryStatus::Deleted
            && deletion_job.status == crate::types::AgentDeletionStatus::Completed
        {
            break deletion_job;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for canonical terminal child deletion to complete: {deletion_job:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(
        deletion_job.status,
        crate::types::AgentDeletionStatus::Completed
    );
    assert_eq!(deletion_job.mode, crate::types::AgentDeletionMode::Delete);
    assert_eq!(
        runtime
            .task_output("task-recover-child", false, 0)
            .await
            .unwrap()
            .task
            .output_preview,
        output.task.output_preview
    );

    runtime_task.abort();
    restarted.shutdown_daemon_deletion_coordinator().await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn recovered_child_monitor_waits_for_active_child_tasks() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let parent_agent_id = config.default_agent_id.clone();
    let parent_storage = host.agent_storage(&parent_agent_id).unwrap();
    parent_storage
        .append_task(&TaskRecord {
            id: "task-recover-active-child-task".into(),
            agent_id: parent_agent_id.clone(),
            kind: crate::types::TaskKind::ChildAgentTask,
            status: TaskStatus::Running,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("delegated child".into()),
            detail: Some(serde_json::json!({
                "child_agent_id": "child_recover_active_task",
                "child_turn_baseline": 0,
                "task_status": "running",
            })),
            recovery: Some(TaskRecoverySpec::ChildAgentTask {
                summary: "delegated child".into(),
                prompt: "continue delegated child".into(),
                authority_class: AuthorityClass::OperatorInstruction,
                workspace_mode: crate::types::ChildAgentWorkspaceMode::Inherit,
                lifecycle_disposition: crate::types::AgentLifecycleDisposition::DeleteOnTerminal,
            }),
        })
        .unwrap();

    let child = AgentIdentityRecord::new(
        "child_recover_active_task",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_agent_id.clone()),
        Some("task-recover-active-child-task".into()),
    )
    .with_lineage_parent_agent_id(Some(parent_agent_id.clone()));
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();

    let child_storage = host.agent_storage("child_recover_active_task").unwrap();
    let mut child_state = AgentState::new("child_recover_active_task");
    child_state.turn_index = 1;
    child_state.status = AgentStatus::AwakeIdle;
    child_state.last_turn_terminal = Some(crate::types::TurnTerminalRecord {
        turn_index: 1,
        turn_id: "test".into(),
        kind: crate::types::TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: Some("child says done before command finished".into()),
        no_brief_reason: None,
        checkpoint: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 1,
    });
    child_storage.write_agent_for_fixture(&child_state).unwrap();
    child_storage
        .append_task(&TaskRecord {
            id: "child-command-still-running".into(),
            agent_id: "child_recover_active_task".into(),
            kind: crate::types::TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("verification".into()),
            detail: Some(json!({"parent_turn_id": "test"})),
            recovery: None,
        })
        .unwrap();

    // Also add an active Task wait condition so the lifecycle blocker
    // persists through recovery. The orphaned command task above is
    // interrupted by the child's own bootstrap_recovery, but a wait
    // condition survives restart, keeping the parent monitor running
    // deterministically rather than racing with task cleanup.
    let now = chrono::Utc::now();
    child_storage
        .append_wait_condition(&crate::types::WaitConditionRecord {
            id: "wait-child-command".into(),
            agent_id: "child_recover_active_task".into(),
            work_item_id: None,
            status: crate::types::WaitConditionStatus::Active,
            kind: crate::types::WaitConditionKind::Task,
            source: None,
            subject_ref: Some("child-command-still-running".into()),
            waiting_for: "command result".into(),
            wake_sources: vec![crate::types::WakeSource::TaskResult {
                task_id: "child-command-still-running".into(),
            }],
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: Some("test".into()),
            trigger_message_id: None,
            triggered_at: None,
        })
        .unwrap();

    seed_supervised_child_terminal(
        &host,
        "task-recover-active-child-task",
        "child_recover_active_task",
    );

    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let runtime = restarted.default_runtime().await.unwrap();
    let runtime_task = tokio::spawn(runtime.clone().run());
    tokio::time::sleep(Duration::from_millis(250)).await;

    let task = runtime
        .storage()
        .latest_task_record("task-recover-active-child-task")
        .unwrap()
        .expect("recovered task should remain recorded");
    assert_eq!(task.status, TaskStatus::Running);
    let child_identity = restarted
        .agent_identity_record("child_recover_active_task")
        .unwrap()
        .expect("child identity should remain recorded");
    assert_eq!(child_identity.status, AgentRegistryStatus::Active);

    runtime_task.abort();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn recovered_child_monitor_waits_for_active_child_task_result_wait() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let parent_agent_id = config.default_agent_id.clone();
    let parent_storage = host.agent_storage(&parent_agent_id).unwrap();
    parent_storage
        .append_task(&TaskRecord {
            id: "task-recover-active-child-wait".into(),
            agent_id: parent_agent_id.clone(),
            kind: crate::types::TaskKind::ChildAgentTask,
            status: TaskStatus::Running,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("delegated child".into()),
            detail: Some(serde_json::json!({
                "child_agent_id": "child_recover_active_wait",
                "child_turn_baseline": 0,
                "task_status": "running",
            })),
            recovery: Some(TaskRecoverySpec::ChildAgentTask {
                summary: "delegated child".into(),
                prompt: "continue delegated child".into(),
                authority_class: AuthorityClass::OperatorInstruction,
                workspace_mode: crate::types::ChildAgentWorkspaceMode::Inherit,
                lifecycle_disposition: crate::types::AgentLifecycleDisposition::DeleteOnTerminal,
            }),
        })
        .unwrap();

    let child = AgentIdentityRecord::new(
        "child_recover_active_wait",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_agent_id.clone()),
        Some("task-recover-active-child-wait".into()),
    )
    .with_lineage_parent_agent_id(Some(parent_agent_id.clone()));
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();

    let child_storage = host.agent_storage("child_recover_active_wait").unwrap();
    let mut child_state = AgentState::new("child_recover_active_wait");
    child_state.turn_index = 1;
    child_state.status = AgentStatus::AwakeIdle;
    child_state.last_turn_terminal = Some(crate::types::TurnTerminalRecord {
        turn_index: 1,
        turn_id: "test".into(),
        kind: crate::types::TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: Some("child says done before wait resolved".into()),
        no_brief_reason: None,
        checkpoint: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 1,
    });
    child_storage.write_agent_for_fixture(&child_state).unwrap();
    let now = chrono::Utc::now();
    child_storage
        .append_wait_condition(&crate::types::WaitConditionRecord {
            id: "wait-child-task-result".into(),
            agent_id: "child_recover_active_wait".into(),
            work_item_id: None,
            status: crate::types::WaitConditionStatus::Active,
            kind: crate::types::WaitConditionKind::Task,
            source: None,
            subject_ref: Some("child-command".into()),
            waiting_for: "task result".into(),
            wake_sources: vec![crate::types::WakeSource::TaskResult {
                task_id: "child-command".into(),
            }],
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: Some("test".into()),
            trigger_message_id: None,
            triggered_at: None,
        })
        .unwrap();

    seed_supervised_child_terminal(
        &host,
        "task-recover-active-child-wait",
        "child_recover_active_wait",
    );

    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let runtime = restarted.default_runtime().await.unwrap();
    let runtime_task = tokio::spawn(runtime.clone().run());
    tokio::time::sleep(Duration::from_millis(250)).await;

    let task = runtime
        .storage()
        .latest_task_record("task-recover-active-child-wait")
        .unwrap()
        .expect("recovered task should remain recorded");
    assert_eq!(task.status, TaskStatus::Running);
    let child_identity = restarted
        .agent_identity_record("child_recover_active_wait")
        .unwrap()
        .expect("child identity should remain recorded");
    assert_eq!(child_identity.status, AgentRegistryStatus::Active);

    runtime_task.abort();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_bootstrap_preserves_private_children_and_blocks_archived_restart() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let parent_agent_id = config.default_agent_id.clone();

    let orphan_child = AgentIdentityRecord::new(
        "child_orphan",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_agent_id.clone()),
        Some("missing-task".into()),
    );
    host.append_agent_identity(&orphan_child).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&orphan_child)
        .unwrap();
    AppStorage::new_for_agent_for_test(host.agent_data_dir("child_orphan"), "child_orphan")
        .unwrap()
        .write_agent_for_fixture(&AgentState::new("child_orphan"))
        .unwrap();

    let archived_child = AgentIdentityRecord::new(
        "child_archived",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_agent_id),
        Some("task-1".into()),
    );
    host.append_agent_identity(&archived_child).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&archived_child)
        .unwrap();
    host.archive_private_agent("child_archived").await.unwrap();

    let missing_parent = AgentIdentityRecord::new(
        "parent_missing",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PrivateChild,
        None,
        None,
    );
    host.append_agent_identity(&missing_parent).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&missing_parent)
        .unwrap();
    let child_missing_parent = AgentIdentityRecord::new(
        "child_parent_missing",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent_missing".into()),
        Some("task-1".into()),
    );
    host.append_agent_identity(&child_missing_parent).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&child_missing_parent)
        .unwrap();
    AppStorage::new_for_agent_for_test(
        host.agent_data_dir("child_parent_missing"),
        "child_parent_missing",
    )
    .unwrap()
    .write_agent_for_fixture(&AgentState::new("child_parent_missing"))
    .unwrap();

    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();

    let orphan_identity = restarted
        .agent_identity_record("child_orphan")
        .unwrap()
        .expect("case=missing_task: child identity should still be recorded");
    assert_eq!(
        orphan_identity.status,
        AgentRegistryStatus::Active,
        "case=missing_task"
    );
    assert!(
        restarted.agent_data_dir("child_orphan").exists(),
        "case=missing_task"
    );

    let archived_err = restarted
        .get_or_create_agent("child_archived")
        .await
        .err()
        .expect("case=archived_child_blocks_restart: archived child should not restart");
    assert!(
        archived_err.to_string().contains("archived"),
        "case=archived_child_blocks_restart: unexpected error {archived_err}"
    );
    assert!(
        !restarted.agent_data_dir("child_archived").exists(),
        "case=archived_child_blocks_restart"
    );

    let missing_parent_child_identity = restarted
        .agent_identity_record("child_parent_missing")
        .unwrap()
        .expect("case=missing_parent_storage: child identity should remain recorded");
    assert_eq!(
        missing_parent_child_identity.status,
        AgentRegistryStatus::Active,
        "case=missing_parent_storage"
    );
    assert!(
        restarted.agent_data_dir("child_parent_missing").exists(),
        "case=missing_parent_storage"
    );
    assert!(
        !restarted.agent_data_dir("parent_missing").exists(),
        "case=missing_parent_storage: must not recreate missing parent storage"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn stop_task_cleans_up_interrupted_supervised_child_after_restart() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let parent_agent_id = config.default_agent_id.clone();
    let identity = host.ensure_default_agent_identity().unwrap();
    let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
        agent_id: parent_agent_id.clone(),
        identity_incarnation: identity.incarnation,
    };
    host.runtime_db()
        .transaction(|tx| {
            let state = AgentState::new(&parent_agent_id);
            crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)?;
            // This unloaded-owner fixture initializes Task just as bootstrap
            // would before admitting the original qualified Task.
            crate::runtime_db::task_recovery::prepare_bootstrap_task_domains_tx(
                tx,
                &scope,
                &state,
                &crate::runtime::resident_task::TaskCaptureRequest::current(),
                &[],
                4096,
                16 * 1024 * 1024,
                &host.inner.input_evidence_budget,
            )?;
            Ok(())
        })
        .unwrap();
    let task = TaskRecord {
        id: "task-stop".into(),
        agent_id: parent_agent_id.clone(),
        kind: crate::types::TaskKind::SubagentTask,
        status: TaskStatus::Interrupted,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("delegated child".into()),
        detail: Some(serde_json::json!({
            "child_agent_id": "child_stop",
            "task_status": "interrupted",
        })),
        recovery: None,
    };
    let command = crate::runtime_db::transitions::TaskTransitionCommand {
        agent_id: parent_agent_id.clone(),
        expected_owner_incarnation: identity.incarnation,
        task,
        agent_deletion: None,
        task_result_settlement: None,
        queue_entry: None,
        work_items: vec![],
        expected_wait_conditions: vec![],
        wait_conditions: vec![],
        agent_state: None,
        message_evidence: vec![],
        audit_events: vec![],
        index_changes: vec![],
        notify_scheduler: false,
        commit_on_idempotent: false,
        fault: None,
    };
    let prepared = crate::runtime_db::transitions::PreparedInputTransition::task(
        scope.clone(),
        "restart-original-interrupted-task".into(),
        chrono::Utc::now(),
        crate::runtime_db::transitions::PreparedTaskTransition::new(
            command,
            Default::default(),
            false,
            None,
            None,
        )
        .unwrap(),
    )
    .unwrap();
    // Persist the original qualified Task before restart; a raw modern
    // storage tail is intentionally ineligible for runtime execution.
    host.runtime_db()
        .transitions_in_scope(&scope)
        .commit_prepared_transition_with_work_request_and_memory_budget(
            &prepared,
            &crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
                capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                record_limit: 4096,
                byte_limit: 16 * 1024 * 1024,
            },
            &host.inner.input_evidence_budget,
            &crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
                record_limit: 4096,
                byte_limit: 16 * 1024 * 1024,
            },
        )
        .unwrap();

    let child = AgentIdentityRecord::new(
        "child_stop",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_agent_id),
        Some("task-stop".into()),
    );
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();

    let child_storage =
        AppStorage::new_for_agent_for_test(host.agent_data_dir("child_stop"), "child_stop")
            .unwrap();
    child_storage
        .write_agent_for_fixture(&AgentState::new("child_stop"))
        .unwrap();

    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let runtime = restarted.default_runtime().await.unwrap();

    let stopped = runtime
        .stop_task("task-stop", &AuthorityClass::OperatorInstruction)
        .await
        .unwrap();
    assert_eq!(stopped.status, TaskStatus::Cancelled);
    tokio::time::timeout(Duration::from_secs(10), runtime.join_owned_mutations())
        .await
        .unwrap()
        .unwrap();

    let identity = restarted
        .agent_identity_record("child_stop")
        .unwrap()
        .expect("child identity should remain recorded after archive");
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert!(!restarted.agent_data_dir("child_stop").exists());
    restarted.shutdown().await.unwrap();
}
