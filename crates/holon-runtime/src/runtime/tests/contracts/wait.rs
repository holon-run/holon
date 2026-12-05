use super::super::support::*;
use crate::runtime::{WaitForRegistrationOutcome, WaitForWakeKind};
use crate::types::{
    AdmissionContext, MessageEnvelope, QueueEntryRecord, WaitConditionKind, WaitConditionStatus,
    WorkItemState,
};
use chrono::DateTime;

mod obligation;
mod reader_pressure;

fn task_result_message(task_id: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task_id.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "task completed".into(),
        },
    )
}

fn running_task(
    task_id: &str,
    work_item_id: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> TaskRecord {
    TaskRecord {
        id: task_id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some(work_item_id.into()),
        summary: Some(task_id.into()),
        detail: None,
        recovery: None,
    }
}

fn terminal_task_with_result(
    task: &TaskRecord,
    result_message: &MessageEnvelope,
    now: chrono::DateTime<chrono::Utc>,
) -> TaskRecord {
    TaskRecord {
        status: TaskStatus::Completed,
        updated_at: now,
        parent_message_id: Some(result_message.id.clone()),
        detail: Some(serde_json::json!({
            "rejoin_obligation_id": task.id,
            "rejoin_generation": 1,
            "parent_turn_id": "turn-late-task-parent",
        })),
        ..task.clone()
    }
}

fn late_task_result_message(task_id: &str, work_item_id: &str) -> MessageEnvelope {
    let mut message = task_result_message(task_id).with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    message.task_id = Some(task_id.into());
    message.work_item_id = Some(work_item_id.into());
    message.turn_id = Some("turn-late-task-result".into());
    message
}

async fn persist_unqueued_terminal_result(
    harness: &LifecycleHarness,
    task: &TaskRecord,
    message: &MessageEnvelope,
) {
    harness
        .runtime()
        .persist_task_transition_with_message(task, "task_status_updated", message)
        .await
        .unwrap();
    // Model the durable result before queue admission, including its obligation.
    let message = harness
        .runtime()
        .storage()
        .read_message_by_id(&message.id)
        .unwrap()
        .expect("Task writer committed the canonical result Message");
    harness
        .runtime()
        .apply_task_result_operation((&message.id, harness.now()), || {
            crate::runtime_db::transitions::TaskResultOperation::EnsurePending {
                task_id: task.id.clone(),
                message: Box::new(message.clone()),
                at: harness.now(),
            }
        })
        .await
        .unwrap()
        .record()
        .unwrap()
        .as_ref()
        .expect("terminal fixture has a result obligation");
}

async fn persist_open_work_execution(
    harness: &LifecycleHarness,
    work_item: &WorkItemRecord,
    attempt_id: &str,
) {
    use crate::domain::execution_protocol::{
        AdmittedFences, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding, ExecutionOrigin,
        ExecutionPriority, ExecutionProtocolState, ExecutionProvenance, ExecutionSource,
        ExecutionSourceIdentity, ExecutionTrust, WorkItemExecutionRecord, WorkItemExecutionState,
    };

    let generation = work_item.revision.max(1);
    let mut execution = ExecutionProtocolState::empty("default");
    execution.work_items.insert(
        work_item.id.clone(),
        WorkItemExecutionRecord {
            source_revision: generation,
            state: WorkItemExecutionState::Runnable {
                generation,
                recovery_ref: None,
            },
        },
    );
    execution.attempts.insert(
        attempt_id.into(),
        ExecutionAttempt {
            input_projection: None,
            attempt_id: attempt_id.into(),
            agent_id: "default".into(),
            source_message_id: Some(format!("message:{attempt_id}")),
            source: ExecutionSource {
                identity: ExecutionSourceIdentity::WorkItemContinuation {
                    work_item_id: work_item.id.clone(),
                },
                generation,
            },
            binding: ExecutionBinding::WorkItem {
                work_item_id: work_item.id.clone(),
            },
            provenance: ExecutionProvenance {
                origin: ExecutionOrigin::System,
                trust: ExecutionTrust::RuntimeInstruction,
                priority: ExecutionPriority::Normal,
                correlation_id: None,
                causation_id: None,
            },
            admitted_fences: AdmittedFences {
                source_revision: generation,
                work_item_source_revision: Some(generation),
                work_item_generation: Some(generation),
                rejoin: None,
                agent_control_revision: 1,
                host_registry_revision: 1,
            },
            state: ExecutionAttemptState::Open,
            run_id: None,
            turn_id: Some("turn-late-wait".into()),
            recovery_of_attempt_id: None,
            terminal_outcome_id: None,
            admitted_at: harness.now().to_rfc3339(),
            terminal_at: None,
        },
    );
    publish_contract_execution(harness, execution, true).await;
}

async fn persist_waiting_work_execution(
    harness: &LifecycleHarness,
    work_item_id: &str,
    wait_id: &str,
) {
    use crate::domain::execution_protocol::{
        ExecutionProtocolState, WaitReference, WorkItemExecutionRecord, WorkItemExecutionState,
    };

    let work_item = harness
        .runtime()
        .latest_work_item(work_item_id)
        .await
        .unwrap()
        .expect("waiting execution requires a durable WorkItem");
    let generation = work_item.revision.max(1);
    let mut execution = ExecutionProtocolState::empty("default");
    execution.work_items.insert(
        work_item.id,
        WorkItemExecutionRecord {
            source_revision: generation,
            state: WorkItemExecutionState::Waiting {
                generation,
                wait: WaitReference {
                    wait_id: wait_id.into(),
                },
            },
        },
    );
    publish_contract_execution(harness, execution, false).await;
}

// Current-schema protocol fixtures are actual original-owner writes. Open
// attempts also need a real source/started Turn, not fabricated preallocation.
fn publish_contract_execution(
    harness: &LifecycleHarness,
    execution: crate::domain::execution_protocol::ExecutionProtocolState,
    with_started_sources: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
    Box::pin(async move {
        use crate::runtime_db::{
            evidence::{append_message_tx, upsert_agent_state_tx},
            input_evidence_snapshot::{
                register_committed_input_evidence_tx, CanonicalInputEvidence as Fact,
            },
            repositories::{committed_turn_record_tx, upsert_turn_record_tx},
            transitions::{
                execution_protocol_repository, AgentStateMutation, PostCommitEffects,
                TransitionCommit,
            },
        };
        let runtime = harness.runtime();
        let mut mutation = runtime.begin_mutation().await.unwrap();
        let before = mutation.state.clone();
        mutation
            .commit_transition(crate::ids::audit_event_id(), |scope| {
                runtime.inner.runtime_db.transaction(|tx| {
                    let previous =
                        execution_protocol_repository::load_state_unchecked_tx(tx, "default")?;
                    let mut final_execution = previous.clone();
                    let mut state = before.clone();
                    let mut messages = Vec::new();
                    let mut turns = Vec::new();
                    if with_started_sources {
                        for attempt in execution.attempts.values() {
                            let mut source = MessageEnvelope::new(
                                "default",
                                MessageKind::InternalFollowup,
                                MessageOrigin::System {
                                    subsystem: "contract_work_continuation".into(),
                                },
                                AuthorityClass::RuntimeInstruction,
                                Priority::Normal,
                                MessageBody::Text {
                                    text: "already-started contract work".into(),
                                },
                            )
                            .with_admission(
                                MessageDeliverySurface::RuntimeSystem,
                                AdmissionContext::RuntimeOwned,
                            );
                            source.id = attempt.source_message_id.clone().expect("fixture source");
                            source.work_item_id = match &attempt.binding {
                                crate::domain::execution_protocol::ExecutionBinding::WorkItem {
                                    work_item_id,
                                } => Some(work_item_id.clone()),
                                _ => None,
                            };
                            source.turn_id = attempt.turn_id.clone();
                            source.created_at = harness.now();
                            let source = append_message_tx(tx, &source)?.0;
                            state.turn_index += 1;
                            let mut turn = crate::types::TurnRecord::new(
                                "default",
                                attempt.turn_id.clone().expect("fixture Turn"),
                                state.turn_index,
                            );
                            turn.owner = source.work_item_id.as_ref().map(|id| {
                                crate::types::TurnOwner::WorkItem {
                                    work_item_id: id.clone(),
                                }
                            });
                            turn.current_work_item_id = source.work_item_id.clone();
                            turn.trigger =
                                Some(crate::types::TurnTriggerSummary::from_message(&source));
                            turn.input_message_ids = vec![source.id.clone()];
                            upsert_turn_record_tx(tx, &turn)?;
                            turns.push(
                                committed_turn_record_tx(tx, "default", &turn.turn_id)?.record,
                            );
                            messages.push(source);
                        }
                    }
                    final_execution
                        .work_items
                        .extend(execution.work_items.clone());
                    final_execution.attempts.extend(execution.attempts.clone());
                    final_execution.outcomes.extend(execution.outcomes.clone());
                    execution_protocol_repository::persist_repaired_state_tx(
                        tx,
                        &previous,
                        &final_execution,
                    )?;
                    let final_execution =
                        execution_protocol_repository::load_state_tx(tx, "default")?;
                    let mut facts = messages
                        .iter()
                        .cloned()
                        .map(Fact::Message)
                        .chain(turns.iter().cloned().map(Fact::Turn))
                        .collect::<Vec<_>>();
                    facts.extend(
                        execution
                            .attempts
                            .keys()
                            .map(|id| Fact::Attempt(final_execution.attempts[id].clone())),
                    );
                    facts.extend(execution.work_items.keys().map(|id| Fact::WorkExecution {
                        work_item_id: id.clone(),
                        record: final_execution.work_items[id].clone(),
                    }));
                    upsert_agent_state_tx(tx, &state)?;
                    let input_evidence_delta =
                        register_committed_input_evidence_tx(tx, scope, &facts)?;
                    Ok(TransitionCommit {
                        applied: true,
                        effects: Box::new(PostCommitEffects {
                            agent_state: Some(AgentStateMutation {
                                expected: Some(Box::new(before.clone())),
                                record: Box::new(state),
                            }),
                            messages,
                            turns,
                            execution_protocol: Some(final_execution),
                            input_evidence_delta,
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                })
            })
            .await
            .unwrap();
    })
}

fn publish_original_reply<'a>(
    harness: &'a LifecycleHarness,
    reply: &'a MessageEnvelope,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = MessageEnvelope> + Send + 'a>> {
    Box::pin(async move {
        use crate::runtime_db::{
            evidence::{append_message_tx, upsert_agent_state_tx},
            input_evidence_snapshot::{
                register_committed_input_evidence_tx, CanonicalInputEvidence as Fact,
            },
            repositories::{committed_turn_record_tx, upsert_turn_record_tx},
            transitions::{AgentStateMutation, PostCommitEffects, TransitionCommit},
        };
        let runtime = harness.runtime();
        let mut mutation = runtime.begin_mutation().await.unwrap();
        let before = mutation.state.clone();
        let mut stored = None;
        mutation
            .commit_transition(crate::ids::audit_event_id(), |scope| {
                runtime.inner.runtime_db.transaction(|tx| {
                    let reply = append_message_tx(tx, reply)?.0;
                    let mut state = before.clone();
                    state.turn_index += 1;
                    let mut turn = crate::types::TurnRecord::new(
                        "default",
                        reply.turn_id.clone().expect("original reply Turn"),
                        state.turn_index,
                    );
                    turn.owner = Some(crate::types::TurnOwner::AgentLifecycle {
                        agent_id: "default".into(),
                    });
                    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&reply));
                    turn.input_message_ids = vec![reply.id.clone()];
                    turn.terminal = Some(crate::types::TurnTerminalSummary {
                        kind: crate::types::TurnTerminalKind::Completed,
                        reason: None,
                        no_brief_reason: None,
                        completed_at: harness.now(),
                        duration_ms: 1,
                    });
                    upsert_turn_record_tx(tx, &turn)?;
                    let turn = committed_turn_record_tx(tx, "default", &turn.turn_id)?.record;
                    upsert_agent_state_tx(tx, &state)?;
                    let input_evidence_delta = register_committed_input_evidence_tx(
                        tx,
                        scope,
                        &[Fact::Message(reply.clone()), Fact::Turn(turn.clone())],
                    )?;
                    stored = Some(reply.clone());
                    Ok(TransitionCommit {
                        applied: true,
                        effects: Box::new(PostCommitEffects {
                            agent_state: Some(AgentStateMutation {
                                expected: Some(Box::new(before.clone())),
                                record: Box::new(state),
                            }),
                            messages: vec![reply],
                            turns: vec![turn],
                            input_evidence_delta,
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                })
            })
            .await
            .unwrap();
        let reply = stored.expect("original reply committed");
        drop(mutation);
        persist_native_queue_fixture(
            runtime,
            QueueEntryRecord {
                message_id: reply.id.clone(),
                agent_id: reply.agent_id.clone(),
                priority: reply.priority.clone(),
                status: QueueEntryStatus::Queued,
                created_at: reply.created_at,
                updated_at: harness.now(),
            },
        )
        .await;
        reply
    })
}

#[tokio::test]
async fn wait_runtime_path_rolls_back_each_pre_commit_fault() {
    for fault in PRE_COMMIT_FAULTS {
        let harness = LifecycleHarness::new();
        let work_item = harness
            .runtime()
            .create_work_item("wait fault contract".into(), None, None, Vec::new())
            .await
            .unwrap();
        let before = harness.snapshot();
        harness.arm_fault(fault);

        let error = harness
            .runtime()
            .register_wait_for(
                "default",
                Some(work_item.id.clone()),
                WaitForWakeKind::External,
                Some("github:holon-run/holon#2258".into()),
                "waiting for lifecycle contract".into(),
                None,
            )
            .await
            .unwrap_err();

        assert_injected_transition_fault(&error);
        harness.assert_unchanged(&before);

        let registered = harness
            .runtime()
            .register_wait_for(
                "default",
                Some(work_item.id.clone()),
                WaitForWakeKind::External,
                Some("github:holon-run/holon#2258".into()),
                "waiting for lifecycle contract".into(),
                None,
            )
            .await
            .unwrap();
        let after = harness.snapshot();
        let mut expected_condition = registered.condition;
        expected_condition.created_at =
            DateTime::from_timestamp_millis(expected_condition.created_at.timestamp_millis())
                .unwrap();
        expected_condition.updated_at =
            DateTime::from_timestamp_millis(expected_condition.updated_at.timestamp_millis())
                .unwrap();
        assert_eq!(after.wait_conditions, vec![expected_condition]);
        assert_eq!(after.work_items[0].revision, work_item.revision + 1);
        assert_eq!(
            after.index_outbox_high_watermark,
            before.index_outbox_high_watermark + 1
        );
    }
}

#[tokio::test]
async fn wait_post_commit_fault_recovers_active_wait_after_restart() {
    for (fault, expected_effect) in POST_COMMIT_FAULTS {
        let mut harness = LifecycleHarness::new();
        let work_item = harness
            .runtime()
            .create_work_item("post-commit wait".into(), None, None, Vec::new())
            .await
            .unwrap();
        harness.arm_fault(fault);

        let result = harness
            .runtime()
            .register_wait_for(
                "default",
                Some(work_item.id.clone()),
                WaitForWakeKind::External,
                Some("github:holon-run/holon#2258".into()),
                "waiting for lifecycle recovery".into(),
                None,
            )
            .await;
        let condition = harness
            .assert_post_commit_result(result, fault, expected_effect)
            .map(|registered| registered.condition)
            .unwrap_or_else(|| {
                harness
                    .snapshot()
                    .wait_conditions
                    .into_iter()
                    .find(|wait| wait.work_item_id.as_deref() == Some(work_item.id.as_str()))
                    .unwrap()
            });
        assert_eq!(
            harness
                .runtime()
                .storage()
                .active_wait_conditions_for_work_item("default", &work_item.id)
                .unwrap(),
            vec![condition.clone()]
        );
        let committed = harness.snapshot();

        harness.restart();

        assert_eq!(harness.snapshot(), committed);
        assert_eq!(
            harness
                .runtime()
                .storage()
                .active_wait_conditions_for_work_item("default", &work_item.id)
                .unwrap(),
            vec![condition]
        );
        assert_eq!(
            harness
                .runtime()
                .latest_work_item(&work_item.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            WorkItemState::Open
        );
    }
}

#[tokio::test]
async fn wait_trigger_and_message_enqueue_are_atomic_across_pre_commit_faults() {
    for fault in PRE_COMMIT_FAULTS {
        let harness = LifecycleHarness::new();
        let work_item = harness
            .runtime()
            .create_work_item("atomic wait trigger".into(), None, None, Vec::new())
            .await
            .unwrap();
        harness
            .runtime()
            .storage()
            .append_task(&running_task(
                "task-atomic-trigger",
                &work_item.id,
                harness.now(),
            ))
            .unwrap();
        let registration = harness
            .runtime()
            .register_wait_for(
                "default",
                Some(work_item.id.clone()),
                WaitForWakeKind::TaskResult,
                Some("task-atomic-trigger".into()),
                "waiting for atomic task result".into(),
                None,
            )
            .await
            .unwrap();
        let before = harness.snapshot();
        let mut message = task_result_message("task-atomic-trigger");
        message.work_item_id = Some(work_item.id.clone());
        harness.arm_fault(fault);

        let error = harness
            .runtime()
            .enqueue(message.clone())
            .await
            .unwrap_err();

        assert_injected_transition_fault(&error);
        harness.assert_unchanged(&before);

        let queued = harness.runtime().enqueue(message).await.unwrap();
        let after = harness.snapshot();
        let triggered = after
            .wait_conditions
            .iter()
            .find(|condition| condition.id == registration.condition.id)
            .unwrap();
        assert_eq!(triggered.status, WaitConditionStatus::Triggered);
        assert_eq!(triggered.trigger_message_id(), Some(queued.id.as_str()));
        assert_eq!(triggered.triggered_at(), Some(harness.now()));
        assert!(after.queue_entries.iter().any(|entry| {
            entry.message_id == queued.id && entry.status == QueueEntryStatus::Queued
        }));
        assert!(after.audit_events.iter().any(|event| {
            event.kind == "wait_condition_triggered"
                && event.data["wait_condition_id"].as_str()
                    == Some(registration.condition.id.as_str())
                && event.data["trigger_message_id"].as_str() == Some(queued.id.as_str())
        }));
    }
}

#[tokio::test]
async fn late_task_result_queue_and_execution_settlement_are_atomic() {
    for fault in PRE_COMMIT_FAULTS {
        let harness = LifecycleHarness::new();
        let work_item = harness
            .runtime()
            .create_work_item("late task result atomicity".into(), None, None, Vec::new())
            .await
            .unwrap();
        let running = running_task("task-late-atomic", &work_item.id, harness.now());
        harness
            .runtime()
            .persist_task_transition(&running, "task_created")
            .await
            .unwrap();
        let result_message = late_task_result_message("task-late-atomic", &work_item.id);
        let terminal = terminal_task_with_result(&running, &result_message, harness.now());
        persist_unqueued_terminal_result(&harness, &terminal, &result_message).await;
        persist_open_work_execution(&harness, &work_item, "attempt-late-atomic").await;
        let before = harness.snapshot();
        let execution_before = harness
            .runtime()
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        harness.arm_fault(fault);

        let error = harness
            .runtime()
            .register_wait_for_outcome(
                "default",
                Some(work_item.id.clone()),
                WaitForWakeKind::TaskResult,
                Some(terminal.id.clone()),
                "late result should continue".into(),
                None,
            )
            .await
            .unwrap_err();

        assert_injected_transition_fault(&error);
        harness.assert_unchanged(&before);
        assert_eq!(
            harness
                .runtime()
                .inner
                .runtime_db
                .transitions()
                .load_execution_protocol_state_if_initialized("default")
                .unwrap()
                .unwrap(),
            execution_before
        );

        let outcome = harness
            .runtime()
            .register_wait_for_outcome(
                "default",
                Some(work_item.id.clone()),
                WaitForWakeKind::TaskResult,
                Some(terminal.id.clone()),
                "late result should continue".into(),
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            WaitForRegistrationOutcome::TaskResultQueued {
                task_id,
                result_message_id,
                wait_condition_id: _,
            } if task_id == terminal.id && result_message_id == result_message.id
        ));
        let after = harness.snapshot();
        let triggered_waits = after
            .wait_conditions
            .iter()
            .filter(|condition| condition.status == WaitConditionStatus::Triggered)
            .collect::<Vec<_>>();
        assert_eq!(triggered_waits.len(), 1);
        assert_eq!(
            triggered_waits[0].trigger_message_id().as_deref(),
            Some(result_message.id.as_str())
        );
        assert_eq!(
            triggered_waits[0].subject_ref.as_deref(),
            Some(terminal.id.as_str())
        );
        assert!(after.audit_events.iter().any(|event| {
            event.kind == "wait_condition_registered"
                && event.data["trigger_message_id"].as_str() == Some(result_message.id.as_str())
        }));
        assert!(after.queue_entries.iter().any(|entry| {
            entry.message_id == result_message.id && entry.status == QueueEntryStatus::Queued
        }));
        assert_eq!(
            after
                .messages
                .iter()
                .filter(|message| message.id == result_message.id)
                .count(),
            1
        );
        let execution = harness
            .runtime()
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        let attempt = &execution.attempts["attempt-late-atomic"];
        assert_eq!(
            attempt.state,
            crate::domain::execution_protocol::ExecutionAttemptState::Settled
        );
        assert!(matches!(
            &execution.outcomes[attempt.terminal_outcome_id.as_deref().unwrap()].outcome,
            crate::domain::execution_protocol::ExecutionOutcome::Turn(
                crate::domain::execution_protocol::TurnSettlement {
                    // #3463: the late fast path settles with the same Wait
                    // semantics as a normal registration so the exact wake keeps
                    // its canonical model re-entry.
                    outcome: crate::domain::execution_protocol::TurnOutcome::Wait { .. },
                    work_item_effect: Some(
                        crate::domain::execution_protocol::TurnWorkItemEffect::Wait
                    ),
                }
            )
        ));
        assert!(matches!(
            &execution.work_items[work_item.id.as_str()].state,
            crate::domain::execution_protocol::WorkItemExecutionState::Waiting { .. }
        ));
    }
}

#[tokio::test]
async fn invalid_final_wait_returns_error_without_requesting_report() {
    let harness = LifecycleHarness::new();
    let before = harness.snapshot();
    let result = crate::tool::tools::wait_for::execute(
        harness.runtime(),
        "default",
        &AuthorityClass::OperatorInstruction,
        &serde_json::json!({
            "wake": "timer",
            "resource": "missing-timer",
            "reason": "invalid wait must not request a report",
            "delivery": "final",
        }),
        &crate::tool::spec::ToolExecutionContext::default(),
    )
    .await
    .unwrap();
    assert!(result.is_error());
    assert!(!result.should_sleep);
    assert!(!result.terminal_transition);
    assert!(result.loop_directive.is_none());
    assert!(result.runtime_state.prepared_wait_for.is_none());
    harness.assert_unchanged(&before);
}

#[tokio::test]
async fn wait_for_rejects_bad_resources_before_requesting_a_final_report() {
    let harness = LifecycleHarness::new();
    let before = harness.snapshot();
    for (input, expected_kind, validation) in [
        (
            serde_json::json!({"wake": "timer", "resource": "task_wrong", "delivery": "final"}),
            "invalid_tool_input",
            Some("resource_type_mismatch"),
        ),
        (
            serde_json::json!({"wake": "timer", "delivery": "final"}),
            "invalid_tool_input",
            Some("required"),
        ),
        (
            serde_json::json!({"resource": "task_missing", "delivery": "final"}),
            "task_not_found",
            None,
        ),
        (
            serde_json::json!({"resource": "trigger_missing", "delivery": "final"}),
            "external_trigger_not_found",
            None,
        ),
    ] {
        let result = crate::tool::tools::wait_for::execute(
            harness.runtime(),
            "default",
            &AuthorityClass::OperatorInstruction,
            &input,
            &crate::tool::spec::ToolExecutionContext::default(),
        )
        .await;
        let error = match result {
            Ok(result) => {
                assert!(result.loop_directive.is_none());
                assert!(result.runtime_state.prepared_wait_for.is_none());
                result.envelope.error.unwrap()
            }
            Err(error) => crate::tool::tool_error_from_anyhow(&error),
        };
        assert_eq!(error.kind, expected_kind);
        assert!(error.recovery_hint.is_some());
        if let Some(validation) = validation {
            assert_eq!(error.details.unwrap()["validation_error"], validation);
        } else {
            assert_eq!(
                error.domain,
                Some(crate::runtime_error::RuntimeErrorDomain::NotFound)
            );
        }
        harness.assert_unchanged(&before);
    }
}

#[tokio::test]
async fn wait_for_external_resolution_respects_explicit_wake_and_owned_triggers() {
    use serde_json::json;
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let trigger = runtime
        .default_external_trigger(holon_domain::CallbackDeliveryMode::WakeHint)
        .await
        .unwrap();
    for (input, wake, resolution, reason, reason_resolution) in [
        (
            json!({"resource": trigger.external_trigger_id, "delivery": "silent"}),
            "external",
            "inferred_from_resource",
            format!(
                "waiting for external signal: {}",
                trigger.external_trigger_id
            ),
            "generated",
        ),
        (
            json!({"resource": "github:owner/repo#1", "reason": "  scheduled review  ", "delivery": "silent"}),
            "external",
            "inferred_from_resource",
            "scheduled review".into(),
            "explicit",
        ),
        (
            json!({"wake": "operator_input", "resource": trigger.external_trigger_id, "reason": "  ", "delivery": "silent"}),
            "operator_input",
            "explicit",
            "waiting for operator input".into(),
            "generated",
        ),
        (
            json!({"reason": "please wait for task task_missing", "delivery": "silent"}),
            "external",
            "default_external",
            "please wait for task task_missing".into(),
            "explicit",
        ),
    ] {
        let result = crate::tool::tools::wait_for::execute(
            runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &input,
            &crate::tool::spec::ToolExecutionContext::default(),
        )
        .await
        .unwrap();
        assert!(result.should_sleep, "{:?}", result.envelope);
        let payload = result.envelope.result.unwrap();
        assert_eq!(payload["wake"], wake);
        assert_eq!(payload["wake_resolution"], resolution);
        assert_eq!(payload["reason"], reason);
        assert_eq!(payload["reason_resolution"], reason_resolution);
    }
}

#[tokio::test]
async fn wait_for_inferred_task_classifies_before_requesting_final_report_without_mutation() {
    for completed in [false, true] {
        let harness = LifecycleHarness::new();
        let work_item = harness
            .runtime()
            .create_work_item("classify wait".into(), None, None, Vec::new())
            .await
            .unwrap();
        let running = running_task("task_classify", &work_item.id, harness.now());
        harness
            .runtime()
            .persist_task_transition(&running, "task_created")
            .await
            .unwrap();
        if completed {
            let message = late_task_result_message(&running.id, &work_item.id);
            let terminal = terminal_task_with_result(&running, &message, harness.now());
            persist_unqueued_terminal_result(&harness, &terminal, &message).await;
        }
        let before = harness.snapshot();
        for delivery in ["silent", "final"] {
            let input = serde_json::json!({
                "resource": running.id,
                "delivery": delivery,
            });
            let result = crate::tool::tools::wait_for::execute(
                harness.runtime(),
                "default",
                &AuthorityClass::OperatorInstruction,
                &input,
                &crate::tool::spec::ToolExecutionContext::default(),
            )
            .await
            .unwrap();
            harness.assert_unchanged(&before);
            let result = if delivery == "final" {
                assert_eq!(
                    result.envelope.result.as_ref().unwrap()["disposition"],
                    "awaiting_final_report"
                );
                let deferred_summary = result
                    .envelope
                    .summary_text
                    .as_deref()
                    .expect("deferred WaitFor summary_text");
                assert!(deferred_summary.contains("no wait is registered yet"));
                assert!(deferred_summary.contains(
                    "do not call WaitFor, CompleteWorkItem, PickWorkItem, or Sleep while this report is pending"
                ));
                assert!(result
                    .envelope
                    .result
                    .as_ref()
                    .unwrap()
                    .get("continuation")
                    .is_none());
                assert!(!result.should_sleep);
                assert!(!result.terminal_transition);
                assert!(result.runtime_state.prepared_wait_for.is_none());
                assert!(matches!(
                    result.loop_directive,
                    Some(crate::tool::spec::ToolLoopDirective::AwaitWaitReport(_))
                ));
                // Report completion prepares again; it still must not commit.
                crate::tool::tools::wait_for::prepare_settlement(
                    harness.runtime(),
                    "default",
                    &AuthorityClass::OperatorInstruction,
                    crate::tool::tools::wait_for::parse_wait_for_args(&input).unwrap(),
                )
                .await
                .unwrap()
            } else {
                result
            };
            let payload = result.envelope.result.as_ref().unwrap();
            assert_eq!(payload["wake"], "task_result");
            assert_eq!(payload["wake_resolution"], "inferred_from_resource");
            assert_eq!(payload["reason_resolution"], "generated");
            let reason_key = if completed { "wait_reason" } else { "reason" };
            assert_eq!(
                payload[reason_key],
                format!("waiting for task {}", running.id)
            );
            assert_eq!(
                payload["continuation"],
                if completed {
                    "yield_and_reenter"
                } else {
                    "yield_and_wait"
                }
            );
            assert!(result.should_sleep);
            assert!(result.terminal_transition);
            let prepared = result.runtime_state.prepared_wait_for.as_ref().unwrap();
            let registered = prepared
                .command
                .audit_events
                .iter()
                .find(|event| event.kind == "wait_condition_registered")
                .unwrap();
            assert_eq!(
                registered.data["continuation"],
                result.envelope.result.as_ref().unwrap()["continuation"]
            );
            assert!(result.loop_directive.is_none());
            harness.assert_unchanged(&before);
        }
    }
}

#[tokio::test]
async fn revoked_task_result_queue_states_are_unavailable_not_consumed() {
    for status in [
        QueueEntryStatus::Aborted,
        QueueEntryStatus::Dropped,
        QueueEntryStatus::Quarantined,
    ] {
        let harness = LifecycleHarness::new();
        let work_item = harness
            .runtime()
            .create_work_item("late task consumed".into(), None, None, Vec::new())
            .await
            .unwrap();
        let running = running_task("task-late-consumed", &work_item.id, harness.now());
        let result_message = late_task_result_message("task-late-consumed", &work_item.id);
        let terminal = terminal_task_with_result(&running, &result_message, harness.now());
        persist_unqueued_terminal_result(&harness, &terminal, &result_message).await;
        harness
            .runtime()
            .storage()
            .append_queue_entry(&QueueEntryRecord {
                message_id: result_message.id.clone(),
                agent_id: "default".into(),
                priority: result_message.priority.clone(),
                status: status.clone(),
                created_at: result_message.created_at,
                updated_at: harness.now(),
            })
            .unwrap();
        let before = harness.snapshot();

        let outcome = harness
            .runtime()
            .register_wait_for_outcome(
                "default",
                Some(work_item.id.clone()),
                WaitForWakeKind::TaskResult,
                Some(terminal.id.clone()),
                "already consumed".into(),
                None,
            )
            .await
            .unwrap();

        assert!(matches!(
            outcome,
            WaitForRegistrationOutcome::TaskResultUnavailable {
                task_id,
                result_message_id,
                reason,
            } if task_id == terminal.id && result_message_id == result_message.id
                && reason == "invalid_or_stale_result"
        ));
        harness.assert_unchanged(&before);
        for delivery in ["silent", "final"] {
            let result = crate::tool::tools::wait_for::execute(
                harness.runtime(),
                "default",
                &AuthorityClass::OperatorInstruction,
                &serde_json::json!({
                    "wake": "task_result",
                    "resource": terminal.id,
                    "work_item_id": work_item.id,
                    "reason": "already consumed",
                    "delivery": delivery,
                }),
                &crate::tool::spec::ToolExecutionContext::default(),
            )
            .await
            .unwrap();
            assert_eq!(
                result.envelope.result.as_ref().unwrap()["continuation"],
                "continue_turn"
            );
            assert!(!result.should_sleep);
            assert!(!result.terminal_transition);
            assert!(result.loop_directive.is_none());
            assert!(result.runtime_state.prepared_wait_for.is_none());
            harness.assert_unchanged(&before);
        }
    }
}

#[tokio::test]
async fn late_task_result_agent_scope_registers_triggered_wait_and_replaces_stale_waits() {
    let harness = LifecycleHarness::new();
    // A stale agent-scope wait from an earlier turn pollutes closure facts;
    // the fast path must replace it exactly like a normal registration.
    harness
        .runtime()
        .register_wait_for(
            "default",
            None,
            WaitForWakeKind::OperatorInput,
            None,
            "stale operator wait".into(),
            None,
        )
        .await
        .unwrap();
    let running = TaskRecord {
        id: "task-late-agent-scope".into(),
        work_item_id: None,
        ..running_task("task-late-agent-scope", "unused", harness.now())
    };
    harness
        .runtime()
        .persist_task_transition(&running, "task_created")
        .await
        .unwrap();
    let mut result_message = task_result_message("task-late-agent-scope").with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    result_message.task_id = Some("task-late-agent-scope".into());
    result_message.turn_id = Some("turn-late-task-agent-scope".into());
    let terminal = terminal_task_with_result(&running, &result_message, harness.now());
    persist_unqueued_terminal_result(&harness, &terminal, &result_message).await;

    let outcome = harness
        .runtime()
        .register_wait_for_outcome(
            "default",
            None,
            WaitForWakeKind::TaskResult,
            Some(terminal.id.clone()),
            "late agent-scope result should continue".into(),
            None,
        )
        .await
        .unwrap();

    let wait_condition_id = match outcome {
        WaitForRegistrationOutcome::TaskResultQueued {
            task_id,
            result_message_id,
            wait_condition_id,
        } => {
            assert_eq!(task_id, terminal.id);
            assert_eq!(result_message_id, result_message.id);
            wait_condition_id
        }
        other => panic!("expected queued late task result, got {other:?}"),
    };
    let after = harness.snapshot();
    let cancelled = after
        .wait_conditions
        .iter()
        .filter(|condition| condition.status == WaitConditionStatus::Cancelled)
        .collect::<Vec<_>>();
    assert_eq!(cancelled.len(), 1, "stale agent-scope wait is replaced");
    assert_eq!(cancelled[0].kind, WaitConditionKind::Operator);
    let triggered = after
        .wait_conditions
        .iter()
        .find(|condition| condition.id == wait_condition_id)
        .expect("triggered fast-path wait is registered");
    assert_eq!(triggered.status, WaitConditionStatus::Triggered);
    assert_eq!(triggered.kind, WaitConditionKind::Task);
    assert_eq!(
        triggered.trigger_message_id().as_deref(),
        Some(result_message.id.as_str())
    );
    assert!(after.queue_entries.iter().any(|entry| {
        entry.message_id == result_message.id && entry.status == QueueEntryStatus::Queued
    }));
    assert!(after
        .audit_events
        .iter()
        .any(|event| event.kind == "wait_conditions_cancelled"
            && event.data["reason"].as_str() == Some("wait_for_replaced")));
    assert!(after.audit_events.iter().any(|event| {
        event.kind == "wait_condition_triggered"
            && event.data["wait_condition_id"].as_str() == Some(wait_condition_id.as_str())
    }));
}

#[tokio::test]
async fn late_task_result_missing_message_evidence_is_validation_only() {
    let harness = LifecycleHarness::new();
    let work_item = harness
        .runtime()
        .create_work_item("late task missing evidence".into(), None, None, Vec::new())
        .await
        .unwrap();
    let mut terminal = running_task("task-late-missing", &work_item.id, harness.now());
    terminal.status = TaskStatus::Completed;
    terminal.parent_message_id = Some("message-late-missing".into());
    harness
        .runtime()
        .persist_task_transition(&terminal, "task_status_updated")
        .await
        .unwrap();
    let before = harness.snapshot();

    let error = harness
        .runtime()
        .register_wait_for_outcome(
            "default",
            Some(work_item.id),
            WaitForWakeKind::TaskResult,
            Some(terminal.id),
            "missing evidence".into(),
            None,
        )
        .await
        .unwrap_err();

    assert_eq!(
        crate::runtime_error::describe_runtime_error(&error).code,
        "task_result_evidence_missing"
    );
    harness.assert_unchanged(&before);
}

#[tokio::test]
async fn explicit_task_result_waiter_decouples_from_task_owner() {
    let harness = LifecycleHarness::new();
    let task_owner = harness
        .runtime()
        .create_work_item("task owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let waiter = harness
        .runtime()
        .create_work_item("waiter".into(), None, None, Vec::new())
        .await
        .unwrap();
    let task = running_task("task-cross-owner", &task_owner.id, harness.now());
    harness
        .runtime()
        .persist_task_transition(&task, "task_created")
        .await
        .unwrap();

    // An explicit waiter different from the task owner is legal (#3124):
    // the wait settles the requesting WorkItem, never the task owner.
    let outcome = harness
        .runtime()
        .register_wait_for_outcome(
            "default",
            Some(waiter.id.clone()),
            WaitForWakeKind::TaskResult,
            Some(task.id.clone()),
            "dependency on another work item's task".into(),
            None,
        )
        .await
        .unwrap();

    let WaitForRegistrationOutcome::Registered { registration } = outcome else {
        panic!("cross-owner task wait must register");
    };
    assert_eq!(
        registration.condition.work_item_id.as_deref(),
        Some(waiter.id.as_str())
    );
    assert!(registration
        .work_item
        .as_ref()
        .is_some_and(|record| record.id == waiter.id));

    let after = harness.snapshot();
    assert_eq!(
        after
            .tasks
            .iter()
            .find(|record| record.id == task.id)
            .expect("task record")
            .work_item_id
            .as_deref(),
        Some(task_owner.id.as_str()),
        "task ownership never changes"
    );
    assert!(
        after
            .work_items
            .iter()
            .find(|record| record.id == task_owner.id)
            .expect("task owner work item")
            .blocked_by
            .is_none(),
        "the task owner work item is not blocked by the waiter's wait"
    );
    assert!(
        after
            .work_items
            .iter()
            .find(|record| record.id == waiter.id)
            .expect("waiter work item")
            .blocked_by
            .is_none(),
        "WaitFor must not write the waiter's blocker description"
    );
    assert_eq!(
        registration.condition.waiting_for,
        "dependency on another work item's task"
    );
}

#[tokio::test]
async fn execution_bound_waiter_ignores_conflicting_explicit_selector_for_cross_owner_task_wait() {
    let harness = LifecycleHarness::new();
    let task_owner = harness
        .runtime()
        .create_work_item("task owner B".into(), None, None, Vec::new())
        .await
        .unwrap();
    let waiter = harness
        .runtime()
        .create_work_item("execution-bound waiter A".into(), None, None, Vec::new())
        .await
        .unwrap();
    let task = running_task("task-owned-by-b", &task_owner.id, harness.now());
    harness
        .runtime()
        .persist_task_transition(&task, "task_created")
        .await
        .unwrap();

    persist_open_work_execution(&harness, &waiter, "attempt-waiter-a").await;
    {
        let mut guard = harness.runtime().begin_mutation().await.unwrap();
        guard.state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
            activation_id: Some("attempt-waiter-a".into()),
            admission_provenance: None,
            source_message_id: "message:attempt-waiter-a".into(),
            turn_id: "turn-late-wait".into(),
            owner: None,
            work_item_id: Some(waiter.id.clone()),
            claimed_work_revision: Some(waiter.revision.max(1)),
        });
        guard
            .persist_state(&harness.runtime().inner.storage)
            .await
            .unwrap();
    }

    let result = crate::tool::tools::wait_for::execute(
        harness.runtime(),
        "default",
        &AuthorityClass::OperatorInstruction,
        &serde_json::json!({
            "wake": "task_result",
            "resource": task.id,
            "work_item_id": task_owner.id,
            "delivery": "silent",
            "reason": "waiter A depends on task owned by B",
        }),
        &crate::tool::spec::ToolExecutionContext::default(),
    )
    .await
    .unwrap();

    let payload = result
        .envelope
        .result
        .as_ref()
        .expect("wait_for result payload");
    assert_eq!(payload["owner_selection"], "execution_binding");
    assert_eq!(payload["requested_work_item_id"], task_owner.id);
    assert_eq!(payload["work_item_id"], waiter.id);
    assert!(
        result
            .envelope
            .summary_text
            .as_deref()
            .is_some_and(|summary| summary.contains(&task_owner.id) && summary.contains(&waiter.id)),
        "summary_text should disclose ignored explicit work_item_id: {:?}",
        result.envelope.summary_text
    );

    let prepared = result
        .runtime_state
        .prepared_wait_for
        .expect("prepared wait registration");
    assert_eq!(
        prepared.registration.condition.work_item_id.as_deref(),
        Some(waiter.id.as_str())
    );
    assert_eq!(
        harness
            .snapshot()
            .tasks
            .iter()
            .find(|record| record.id == task.id)
            .expect("task record")
            .work_item_id
            .as_deref(),
        Some(task_owner.id.as_str()),
        "task ownership must remain on B"
    );
}

#[tokio::test]
async fn cross_agent_task_result_wait_is_still_rejected() {
    let harness = LifecycleHarness::new();
    let work_item = harness
        .runtime()
        .create_work_item("waiter".into(), None, None, Vec::new())
        .await
        .unwrap();
    let mut task = running_task("task-foreign-agent", &work_item.id, harness.now());
    task.agent_id = "other-agent".into();
    harness.runtime().storage().append_task(&task).unwrap();
    let before = harness.snapshot();

    let error = harness
        .runtime()
        .register_wait_for_outcome(
            "default",
            Some(work_item.id),
            WaitForWakeKind::TaskResult,
            Some(task.id),
            "foreign agent task".into(),
            None,
        )
        .await
        .unwrap_err();

    assert_eq!(
        crate::runtime_error::describe_runtime_error(&error).code,
        "task_agent_mismatch"
    );
    harness.assert_unchanged(&before);
}

#[tokio::test]
async fn terminal_task_result_fast_path_registers_requested_waiter() {
    let harness = LifecycleHarness::new();
    let task_owner = harness
        .runtime()
        .create_work_item("task owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let waiter = harness
        .runtime()
        .create_work_item("waiter".into(), None, None, Vec::new())
        .await
        .unwrap();
    let running = running_task("task-terminal-cross-owner", &task_owner.id, harness.now());
    harness
        .runtime()
        .persist_task_transition(&running, "task_created")
        .await
        .unwrap();
    let mut result_message = task_result_message("task-terminal-cross-owner").with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    result_message.task_id = Some("task-terminal-cross-owner".into());
    result_message.work_item_id = Some(task_owner.id.clone());
    result_message.turn_id = Some("turn-terminal-cross-owner".into());
    let terminal = terminal_task_with_result(&running, &result_message, harness.now());
    persist_unqueued_terminal_result(&harness, &terminal, &result_message).await;

    // The terminal fast path settles the requested waiter even when the
    // task belongs to another WorkItem (#3124).
    let outcome = harness
        .runtime()
        .register_wait_for_outcome(
            "default",
            Some(waiter.id.clone()),
            WaitForWakeKind::TaskResult,
            Some(terminal.id.clone()),
            "late dependency on another work item's task".into(),
            None,
        )
        .await
        .unwrap();

    let WaitForRegistrationOutcome::TaskResultQueued {
        result_message_id,
        wait_condition_id,
        ..
    } = outcome
    else {
        panic!("terminal cross-owner task wait must queue the exact result");
    };
    assert_eq!(result_message_id, result_message.id);
    let after = harness.snapshot();
    let triggered = after
        .wait_conditions
        .iter()
        .find(|condition| condition.id == wait_condition_id)
        .expect("triggered fast-path wait is registered");
    assert_eq!(triggered.status, WaitConditionStatus::Triggered);
    assert_eq!(
        triggered.work_item_id.as_deref(),
        Some(waiter.id.as_str()),
        "the waiter — not the task owner — holds the dependency wait"
    );
    assert!(after.queue_entries.iter().any(|entry| {
        entry.message_id == result_message.id && entry.status == QueueEntryStatus::Queued
    }));
    assert_eq!(
        after
            .tasks
            .iter()
            .find(|record| record.id == terminal.id)
            .expect("task record")
            .work_item_id
            .as_deref(),
        Some(task_owner.id.as_str()),
        "terminal fast path never migrates the task owner"
    );
}

#[tokio::test]
async fn terminal_fast_path_validates_requested_waiter_before_registering() {
    let harness = LifecycleHarness::new();
    let task_owner = harness
        .runtime()
        .create_work_item("task owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let running = running_task(
        "task-terminal-unknown-waiter",
        &task_owner.id,
        harness.now(),
    );
    harness
        .runtime()
        .persist_task_transition(&running, "task_created")
        .await
        .unwrap();
    let mut result_message = task_result_message("task-terminal-unknown-waiter").with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    result_message.task_id = Some("task-terminal-unknown-waiter".into());
    result_message.work_item_id = Some(task_owner.id.clone());
    result_message.turn_id = Some("turn-terminal-unknown-waiter".into());
    let terminal = terminal_task_with_result(&running, &result_message, harness.now());
    persist_unqueued_terminal_result(&harness, &terminal, &result_message).await;

    // The terminal fast path keeps the explicit-waiter ownership and
    // open-state restrictions of a normal registration (#3124).
    let before = harness.snapshot();
    let error = harness
        .runtime()
        .register_wait_for_outcome(
            "default",
            Some("work_item_does_not_exist".into()),
            WaitForWakeKind::TaskResult,
            Some(terminal.id.clone()),
            "unknown explicit waiter".into(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        crate::runtime_error::describe_runtime_error(&error).code,
        "work_item_not_found"
    );
    harness.assert_unchanged(&before);
}

#[tokio::test]
async fn second_terminal_waiter_reports_claimed_waiter_without_duplicate_trigger() {
    let harness = LifecycleHarness::new();
    let task_owner = harness
        .runtime()
        .create_work_item("task owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let first_waiter = harness
        .runtime()
        .create_work_item("first waiter".into(), None, None, Vec::new())
        .await
        .unwrap();
    let second_waiter = harness
        .runtime()
        .create_work_item("second waiter".into(), None, None, Vec::new())
        .await
        .unwrap();
    let running = running_task("task-terminal-two-waiters", &task_owner.id, harness.now());
    harness
        .runtime()
        .persist_task_transition(&running, "task_created")
        .await
        .unwrap();
    let mut result_message = task_result_message("task-terminal-two-waiters").with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    result_message.task_id = Some("task-terminal-two-waiters".into());
    result_message.work_item_id = Some(task_owner.id.clone());
    result_message.turn_id = Some("turn-terminal-two-waiters".into());
    let terminal = terminal_task_with_result(&running, &result_message, harness.now());
    persist_unqueued_terminal_result(&harness, &terminal, &result_message).await;

    let first = harness
        .runtime()
        .register_wait_for_outcome(
            "default",
            Some(first_waiter.id.clone()),
            WaitForWakeKind::TaskResult,
            Some(terminal.id.clone()),
            "first dependency".into(),
            None,
        )
        .await
        .unwrap();
    let WaitForRegistrationOutcome::TaskResultQueued {
        wait_condition_id: first_condition_id,
        ..
    } = first
    else {
        panic!("first terminal waiter must queue the exact result");
    };

    // The wake layer admits one wait per result message
    // (UNIQUE(agent_id, trigger_message_id)); the second waiter gets a
    // non-fatal disposition instead of a duplicate trigger (#3124).
    let second = harness
        .runtime()
        .register_wait_for_outcome(
            "default",
            Some(second_waiter.id.clone()),
            WaitForWakeKind::TaskResult,
            Some(terminal.id.clone()),
            "second dependency".into(),
            None,
        )
        .await
        .unwrap();
    let WaitForRegistrationOutcome::TaskResultClaimedByOtherWaiter {
        wait_condition_id,
        claimed_by_work_item_id,
        result_message_id: claimed_result_message_id,
        ..
    } = second
    else {
        panic!("second terminal waiter must report the claiming waiter");
    };
    assert_eq!(wait_condition_id, first_condition_id);
    assert_eq!(
        claimed_by_work_item_id.as_deref(),
        Some(first_waiter.id.as_str())
    );
    assert_eq!(claimed_result_message_id, result_message.id);

    let after = harness.snapshot();
    for delivery in ["silent", "final"] {
        let result = crate::tool::tools::wait_for::execute(
            harness.runtime(),
            "default",
            &AuthorityClass::OperatorInstruction,
            &serde_json::json!({
                "wake": "task_result",
                "resource": terminal.id,
                "work_item_id": second_waiter.id,
                "reason": "already claimed",
                "delivery": delivery,
            }),
            &crate::tool::spec::ToolExecutionContext::default(),
        )
        .await
        .unwrap();
        let value = result.envelope.result.as_ref().unwrap();
        assert_eq!(value["continuation"], "continue_turn");
        assert_eq!(value["disposition"], "task_result_claimed_by_other_waiter");
        assert_eq!(value["wait_condition_id"], first_condition_id);
        assert!(!result.should_sleep);
        assert!(!result.terminal_transition);
        assert!(result.loop_directive.is_none());
        assert!(result.runtime_state.prepared_wait_for.is_none());
        harness.assert_unchanged(&after);
    }
    let triggered: Vec<_> = after
        .wait_conditions
        .iter()
        .filter(|condition| condition.trigger_message_id() == Some(result_message.id.as_str()))
        .collect();
    assert_eq!(triggered.len(), 1, "exactly one wait carries the trigger");
    assert!(
        !after
            .wait_conditions
            .iter()
            .any(|condition| condition.work_item_id.as_deref() == Some(second_waiter.id.as_str())),
        "the second waiter keeps no wait registered"
    );
}

#[tokio::test(start_paused = true)]
async fn duplicate_historical_waits_do_not_reject_current_trigger_message() {
    let harness = LifecycleHarness::new();
    let historical_work = harness
        .runtime()
        .create_work_item("historical task wait".into(), None, None, Vec::new())
        .await
        .unwrap();
    let current_work = harness
        .runtime()
        .create_work_item("current task wait".into(), None, None, Vec::new())
        .await
        .unwrap();
    harness
        .runtime()
        .storage()
        .append_task(&running_task(
            "task-duplicate-wait",
            &current_work.id,
            harness.now(),
        ))
        .unwrap();
    let current = harness
        .runtime()
        .register_wait_for(
            "default",
            Some(current_work.id.clone()),
            WaitForWakeKind::TaskResult,
            Some("task-duplicate-wait".into()),
            "current wait".into(),
            None,
        )
        .await
        .unwrap();
    let mut historical = current.condition.clone();
    historical.id = format!("{}-historical", current.condition.id);
    historical.work_item_id = Some(historical_work.id);
    historical.waiting_for = "historical wait".into();
    historical.created_at -= chrono::Duration::milliseconds(1);
    historical.updated_at = historical.created_at;
    harness
        .runtime()
        .storage()
        .append_wait_condition(&historical)
        .unwrap();

    let mut message = task_result_message("task-duplicate-wait");
    message.work_item_id = Some(current_work.id);
    let queued = harness.runtime().enqueue(message).await.unwrap();

    let waits = harness.snapshot().wait_conditions;
    let historical = waits
        .iter()
        .find(|condition| condition.id == historical.id)
        .unwrap();
    let current = waits
        .iter()
        .find(|condition| condition.id == current.condition.id)
        .unwrap();
    assert_eq!(historical.status, WaitConditionStatus::Active);
    assert_eq!(current.status, WaitConditionStatus::Triggered);
    assert_eq!(current.trigger_message_id(), Some(queued.id.as_str()));
}

#[tokio::test(start_paused = true)]
async fn replayed_message_does_not_trigger_a_newly_armed_wait() {
    let harness = LifecycleHarness::new();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::CallbackEvent,
        MessageOrigin::Callback {
            descriptor_id: "callback-replay".into(),
            source: Some("test".into()),
        },
        AuthorityClass::IntegrationSignal,
        Priority::Next,
        MessageBody::Text {
            text: "callback body".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpCallbackWake,
        AdmissionContext::ExternalTriggerCapability,
    );
    message
        .source_refs
        .insert("external_trigger_id".into(), "trigger-replay".into());
    let message = harness.runtime().enqueue(message).await.unwrap();
    let registration = harness
        .runtime()
        .register_wait_for(
            "default",
            None,
            WaitForWakeKind::External,
            Some("github:holon-run/holon#replay".into()),
            "new wait after old callback".into(),
            None,
        )
        .await
        .unwrap();

    harness.runtime().enqueue(message.clone()).await.unwrap();

    let replayed = harness.snapshot();
    let wait = replayed
        .wait_conditions
        .iter()
        .find(|condition| condition.id == registration.condition.id)
        .unwrap();
    assert_eq!(wait.status, WaitConditionStatus::Active);
    assert_eq!(wait.trigger_message_id(), None);
    assert_eq!(
        replayed
            .queue_entries
            .iter()
            .filter(|entry| entry.message_id == message.id)
            .count(),
        1
    );
}

#[tokio::test]
async fn wait_resolution_and_execution_admission_are_atomic_across_pre_commit_faults() {
    for fault in PRE_COMMIT_FAULTS {
        let harness = LifecycleHarness::new();
        let work_item = harness
            .runtime()
            .create_work_item("atomic wait admission".into(), None, None, Vec::new())
            .await
            .unwrap();
        let registration = harness
            .runtime()
            .register_wait_for(
                "default",
                Some(work_item.id.clone()),
                WaitForWakeKind::OperatorInput,
                None,
                "waiting for operator admission".into(),
                None,
            )
            .await
            .unwrap();
        persist_waiting_work_execution(&harness, &work_item.id, &registration.condition.id).await;
        let mut message = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("control".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "resume atomically".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        );
        message.work_item_id = Some(work_item.id.clone());
        let queued = harness.runtime().enqueue(message).await.unwrap();
        let triggered = harness
            .snapshot()
            .wait_conditions
            .into_iter()
            .find(|condition| condition.id == registration.condition.id)
            .unwrap();
        assert_eq!(triggered.status, WaitConditionStatus::Triggered);
        let before_claim = harness.snapshot();
        harness.runtime().inject_next_claim_transition_fault(fault);

        let error = match super::super::super::scheduler_executor::SchedulerDecisionExecutor::new(
            harness.runtime(),
        )
        .poll()
        .await
        {
            Ok(_) => panic!(
                "faulted claim should fail before commit: {:?}",
                harness
                    .runtime()
                    .runtime_db()
                    .audit_events()
                    .recent(Some("default"), 6)
                    .unwrap()
            ),
            Err(error) => error,
        };

        assert_injected_transition_fault(&error);
        let after_fault = harness.snapshot();
        assert!(format!("{error:#}").contains(&format!("at {fault:?}")));
        assert_eq!(after_fault.agent_state, before_claim.agent_state);
        assert_eq!(after_fault.work_items, before_claim.work_items);
        assert_eq!(
            after_fault.work_item_continuations,
            before_claim.work_item_continuations
        );
        assert_eq!(after_fault.wait_conditions, before_claim.wait_conditions);
        assert_eq!(after_fault.queue_entries, before_claim.queue_entries);
        assert_eq!(after_fault.tasks, before_claim.tasks);
        assert_eq!(after_fault.messages, before_claim.messages);
        assert_eq!(after_fault.briefs, before_claim.briefs);
        assert_eq!(
            after_fault.transcript_entries,
            before_claim.transcript_entries
        );
        assert_eq!(
            after_fault.index_outbox_high_watermark,
            before_claim.index_outbox_high_watermark
        );
        assert!(after_fault
            .audit_events
            .iter()
            .skip(before_claim.audit_events.len())
            .all(|event| event.kind == "scheduling_advisory"));
        let execution_after_fault = harness
            .runtime()
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .expect("failed claim must preserve waiting execution authority");
        assert!(execution_after_fault.attempts.is_empty());
        assert!(matches!(
            &execution_after_fault.work_items[&work_item.id].state,
            crate::domain::execution_protocol::WorkItemExecutionState::Waiting { wait, .. }
                if wait.wait_id == registration.condition.id
        ));

        let poll = super::super::super::scheduler_executor::SchedulerDecisionExecutor::new(
            harness.runtime(),
        )
        .poll()
        .await
        .unwrap();
        let super::super::super::scheduler_executor::RunLoopPoll::Message(scheduled) = poll else {
            panic!("retry should atomically admit the triggered wait");
        };
        assert_eq!(scheduled.message.id, queued.id);
        let after_claim = harness.snapshot();
        let resolved = after_claim
            .wait_conditions
            .iter()
            .find(|condition| condition.id == registration.condition.id)
            .unwrap();
        assert_eq!(resolved.status, WaitConditionStatus::Resolved);
        assert_eq!(resolved.trigger_message_id(), Some(queued.id.as_str()));
        assert_eq!(after_claim.work_items[0].blocked_by, None);
        assert!(after_claim.queue_entries.iter().any(|entry| {
            entry.message_id == queued.id && entry.status == QueueEntryStatus::Dequeued
        }));
        let execution = harness
            .runtime()
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .expect("successful claim should initialize execution protocol");
        assert!(execution
            .attempts
            .values()
            .any(|attempt| attempt.source_message_id.as_deref() == Some(queued.id.as_str())));
    }
}

#[tokio::test]
async fn terminal_task_replay_repairs_wait_once_across_restart() {
    let mut harness = LifecycleHarness::new();
    let work = harness
        .runtime()
        .create_work_item("repair task wait".into(), None, None, Vec::new())
        .await
        .unwrap();
    let running = running_task("task-replay", &work.id, harness.now());
    harness
        .runtime()
        .persist_task_transition(&running, "replay_running_fixture")
        .await
        .unwrap();
    let registration = harness
        .runtime()
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::TaskResult,
            Some("task-replay".into()),
            "waiting for task-replay".into(),
            None,
        )
        .await
        .unwrap();
    persist_waiting_work_execution(&harness, &work.id, &registration.condition.id).await;
    let mut message = task_result_message("task-replay").with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    message.task_id = Some("task-replay".into());
    message.work_item_id = Some(work.id.clone());
    persist_completed_task_parent_fixture(
        harness.runtime(),
        "turn-late-task-parent",
        Some(&work.id),
    )
    .await
    .unwrap();
    let terminal = terminal_task_with_result(&running, &message, harness.now());
    harness
        .runtime()
        .persist_task_transition(&terminal, "replay_already_terminal_fixture")
        .await
        .unwrap();
    let before = harness
        .runtime()
        .inner
        .runtime_db
        .runtime_index_outbox()
        .high_watermark_for_agent("default")
        .unwrap();

    harness
        .runtime()
        .commit_terminal_task_result(&terminal, "task_result_received", &message)
        .await
        .unwrap();
    let repaired = harness.snapshot();
    let triggered = repaired
        .wait_conditions
        .iter()
        .find(|condition| condition.id == registration.condition.id)
        .unwrap();
    assert_eq!(triggered.status, WaitConditionStatus::Triggered);
    assert_eq!(triggered.trigger_message_id(), Some(message.id.as_str()));
    assert_eq!(triggered.waiting_for, "waiting for task-replay");
    assert!(repaired.work_items[0].blocked_by.is_none());
    harness.restart();
    harness
        .runtime()
        .commit_terminal_task_result(&terminal, "task_result_received", &message)
        .await
        .unwrap();
    let replayed = harness.snapshot();
    assert_eq!(replayed.tasks, repaired.tasks);
    assert_eq!(replayed.messages, repaired.messages);
    assert_eq!(replayed.wait_conditions, repaired.wait_conditions);
    assert_eq!(replayed.audit_events, repaired.audit_events);
    assert_eq!(replayed.queue_entries.len(), 1);
    assert_eq!(replayed.queue_entries[0].message_id, message.id);
    assert_eq!(
        replayed.queue_entries[0].status,
        repaired.queue_entries[0].status
    );
    let observed_work = harness
        .runtime()
        .capture_work_read(&crate::runtime::work_reads::live_work_request())
        .await
        .unwrap();
    let wait_transition = harness
        .runtime()
        .wait_resolution_transition_for_message(&message, &observed_work.work)
        .unwrap()
        .expect("replayed TaskResult should plan exact wait settlement");
    assert_eq!(wait_transition.record.status, WaitConditionStatus::Resolved);
    assert!(
        wait_transition.work_item.is_none(),
        "exact wait settlement must not mutate the WorkItem description"
    );
    let poll =
        super::super::super::scheduler_executor::SchedulerDecisionExecutor::new(harness.runtime())
            .poll()
            .await
            .unwrap();
    let super::super::super::scheduler_executor::RunLoopPoll::Message(scheduled) = poll else {
        panic!("replayed task result should be claimed after restart");
    };
    assert_eq!(scheduled.message.id, message.id);

    let latest = harness
        .runtime()
        .latest_work_item(&work.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.blocked_by, None);
    assert_eq!(
        harness
            .snapshot()
            .wait_conditions
            .iter()
            .find(|condition| condition.id == registration.condition.id)
            .unwrap()
            .status,
        WaitConditionStatus::Resolved
    );
    let changes = harness
        .runtime()
        .inner
        .runtime_db
        .runtime_index_outbox()
        .read_after("default", before, 20)
        .unwrap();
    assert!(changes.iter().all(|change| change.source_kind != "task"));
    assert_eq!(
        harness
            .snapshot()
            .audit_events
            .iter()
            .filter(|event| event.kind == "task_result_received")
            .count(),
        1
    );
}

#[tokio::test]
async fn late_agent_reply_wait_resumes_original_message_with_exact_owner() {
    for different_owner in [false, true] {
        let harness = LifecycleHarness::new();
        let work = harness
            .runtime()
            .create_work_item("late agent reply".into(), None, None, Vec::new())
            .await
            .unwrap();
        let mut reply = MessageEnvelope::new(
            "default",
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "agent_message".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "original peer content".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        reply.turn_id = Some("turn-original-reply".into());
        reply.routing_context = Some(crate::types::AgentMessageRoutingContext {
            message_id: reply.id.clone(),
            sender_agent_id: Some("peer".into()),
            recipient_agent_id: "default".into(),
            reply_to_agent_id: Some("peer".into()),
            correlation_id: None,
            in_reply_to_message_id: None,
            original_sender_agent_id: None,
            original_reply_to_agent_id: None,
        });
        reply.metadata =
            Some(serde_json::json!({"agent_message_delivery": {"delivery_id":"reply-delivery"}}));
        let reply = publish_original_reply(&harness, &reply).await;
        let task_owner = if different_owner {
            harness
                .runtime()
                .create_work_item("reply task producer".into(), None, None, Vec::new())
                .await
                .unwrap()
        } else {
            work.clone()
        };
        let running = TaskRecord {
            kind: TaskKind::AgentMessageWait,
            ..running_task("task-agent-reply", &task_owner.id, harness.now())
        };
        harness
            .runtime()
            .persist_task_transition(&running, "task_created")
            .await
            .unwrap();
        let mut signal = late_task_result_message(&running.id, &task_owner.id);
        signal.metadata = Some(
            serde_json::json!({ "task_id": running.id, "task_kind":"agent_message_wait",
        "task_status":"completed", "task_detail": {"message_id":reply.id,"response_delivery_id":"reply-delivery", "reply_content_source":"original_message"} }),
        );
        let terminal = terminal_task_with_result(&running, &signal, harness.now());
        harness
            .runtime()
            .persist_task_transition_with_message(&terminal, "task_status_updated", &signal)
            .await
            .unwrap();
        let signal = harness
            .snapshot()
            .messages
            .into_iter()
            .find(|message| message.id == signal.id)
            .expect("Task writer committed the canonical result Message");
        assert!(signal.message_seq.is_some());
        harness
            .runtime()
            .apply_task_result_operation((&signal.id, harness.now()), || {
                crate::runtime_db::transitions::TaskResultOperation::EnsurePending {
                    task_id: terminal.id.clone(),
                    message: Box::new(signal.clone()),
                    at: harness.now(),
                }
            })
            .await
            .unwrap()
            .record()
            .unwrap()
            .as_ref()
            .expect("reply settlement exists");
        persist_open_work_execution(&harness, &work, "attempt-before-reply-wait").await;
        let outcome = harness
            .runtime()
            .register_wait_for_outcome(
                "default",
                Some(work.id.clone()),
                WaitForWakeKind::TaskResult,
                Some(running.id),
                "wait on completed reply handle".into(),
                None,
            )
            .await
            .unwrap();
        assert!(
            matches!(outcome, WaitForRegistrationOutcome::TaskResultQueued { result_message_id, .. } if result_message_id == reply.id)
        );
        let poll = super::super::super::scheduler_executor::SchedulerDecisionExecutor::new(
            harness.runtime(),
        )
        .poll()
        .await
        .unwrap();
        let super::super::super::scheduler_executor::RunLoopPoll::Message(scheduled) = poll else {
            panic!("original reply must have exact canonical admission");
        };
        assert_eq!(scheduled.message.id, reply.id);
        assert_eq!(scheduled.message.body, reply.body);
        let execution = harness
            .runtime()
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        let attempt = execution
            .open_attempt()
            .expect("reply has canonical attempt");
        assert_eq!(
            attempt.binding,
            crate::domain::execution_protocol::ExecutionBinding::for_work_item(
                &attempt.agent_id,
                work.id.as_str(),
            )
        );
        assert!(matches!(
            &attempt.source.identity,
            crate::domain::execution_protocol::ExecutionSourceIdentity::TriggeredWait { .. }
        ));

        // P1 claims the result batch immediately before building model input,
        // not while the scheduler selects the exact waiter.
        let _terminal = Box::pin(harness.runtime().process_message_with_plan_deferred(
            scheduled.message,
            scheduled.dispatch_plan,
            &scheduled.scheduler_decision,
        ))
        .await
        .unwrap();

        let settlement = harness
            .runtime()
            .inner
            .runtime_db
            .task_result_settlements()
            .latest_for_message(&signal.id)
            .unwrap()
            .unwrap();
        assert_eq!(
            settlement.state,
            crate::runtime_db::task_result_settlement::TaskResultSettlementState::CallerAdmitted
        );
        assert_eq!(
            settlement.activation_id.as_deref(),
            Some(attempt.attempt_id.as_str())
        );
        assert_eq!(
            settlement.work_item_id.as_deref(),
            Some(task_owner.id.as_str())
        );
    }
}
