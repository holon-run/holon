use super::super::*;
use super::support::*;

use crate::tool::ApplyPatchSurface;
use crate::types::{ToolExecutionStatus, WaitConditionKind};
use holon_inbox::{
    BatchProgress, BindingScope, InboxConfig, InboxStore, IncomingEvent, McpSubscriptionOptions,
    NotifyPolicy, ReadQuery, WakeClass,
};

#[tokio::test]
async fn canonical_turn_start_uses_retained_history_high_water() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    runtime
        .inner
        .runtime_db
        .turn_records()
        .upsert(&TurnRecord::new(
            "default",
            "retained-before-recreation",
            22,
        ))
        .unwrap();
    assert_eq!(runtime.agent_state().await.unwrap().turn_index, 0);
    runtime
        .begin_interactive_turn(None, None, None)
        .await
        .unwrap();
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.turn_index, 23);
    let turn = runtime
        .inner
        .storage
        .read_turn_by_id(state.current_turn_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(turn.turn_index, state.turn_index);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest("default")
            .unwrap(),
        Some(state)
    );
}

#[tokio::test]
async fn canonical_turn_start_failure_keeps_memory_and_state_unchanged() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let before = runtime.agent_state().await.unwrap();
    runtime
        .inner
        .runtime_db
        .transaction(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER reject_turn_start BEFORE INSERT ON turn_records
                 BEGIN SELECT RAISE(ABORT, 'injected turn-start failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(runtime
        .begin_interactive_turn(None, Some("uncommitted-binding"), None)
        .await
        .is_err());
    assert_eq!(runtime.agent_state().await.unwrap(), before);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest("default")
            .unwrap(),
        Some(before.clone())
    );
    assert_eq!(
        runtime
            .inner
            .mutation_owner
            .capture()
            .unwrap()
            .unwrap()
            .state
            .as_ref(),
        &before
    );
    let count: i64 = runtime
        .inner
        .runtime_db
        .transaction(|tx| {
            Ok(tx.query_row("SELECT COUNT(*) FROM turn_records", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn canonical_turn_start_rejects_non_open_attempts_including_retry() {
    use crate::domain::execution_protocol::{ExecutionAttempt, ExecutionAttemptState};

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    runtime
        .enqueue(
            MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("control".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "admit canonical turn".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::HttpControlPrompt,
                AdmissionContext::ControlAuthenticated,
            ),
        )
        .await
        .unwrap();
    let scheduler_executor::RunLoopPoll::Message(scheduled) =
        scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
    else {
        panic!("expected a canonical admission");
    };
    runtime
        .begin_interactive_turn(Some(&scheduled.message), None, None)
        .await
        .unwrap();
    let before = runtime.agent_state().await.unwrap();
    let turn = runtime
        .storage()
        .read_turn_by_id(before.current_turn_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    let activation_id = before
        .current_execution_binding
        .as_ref()
        .unwrap()
        .activation_id
        .as_deref()
        .unwrap();
    let mut next = before.clone();
    next.current_turn_id = Some("rejected-non-open".into());
    next.current_execution_binding.as_mut().unwrap().turn_id = "rejected-non-open".into();
    let mut next_turn = turn.clone();
    next_turn.turn_id = "rejected-non-open".into();

    for lifecycle in [
        ExecutionAttemptState::Interrupted,
        ExecutionAttemptState::Settled,
        ExecutionAttemptState::ProtocolViolation,
    ] {
        // Inject the post-admission lifecycle race directly at the writer fence.
        runtime
            .inner
            .runtime_db
            .transaction(|tx| {
                let payload: String = tx.query_row(
                    "SELECT payload_json FROM execution_protocol_attempts
                     WHERE agent_id = 'default' AND attempt_id = ?1",
                    [activation_id],
                    |row| row.get(0),
                )?;
                let mut attempt: ExecutionAttempt = serde_json::from_str(&payload)?;
                attempt.state = lifecycle;
                let lifecycle = serde_json::to_value(lifecycle)?;
                assert_eq!(
                    tx.execute(
                        "UPDATE execution_protocol_attempts
                         SET lifecycle_state = ?1, payload_json = ?2
                         WHERE agent_id = 'default' AND attempt_id = ?3",
                        rusqlite::params![
                            lifecycle.as_str().unwrap(),
                            serde_json::to_string(&attempt)?,
                            activation_id,
                        ],
                    )?,
                    1
                );
                Ok(())
            })
            .unwrap();
        for (state, record) in [(&next, &next_turn), (&before, &turn)] {
            let error = runtime
                .inner
                .runtime_db
                .turn_records()
                .start(
                    Some(&before),
                    state,
                    record,
                    runtime.inner.identity_incarnation,
                )
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("turn start canonical execution admission is stale or conflicting"),
                "{lifecycle:?}: {error:#}"
            );
        }
        assert_eq!(runtime.agent_state().await.unwrap(), before);
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .agent_states()
                .latest("default")
                .unwrap(),
            Some(before.clone())
        );
        assert_eq!(
            runtime.storage().read_turn_by_id(&turn.turn_id).unwrap(),
            Some(turn.clone())
        );
        assert!(runtime
            .storage()
            .read_turn_by_id(&next_turn.turn_id)
            .unwrap()
            .is_none());
    }
}

fn assert_original_turn_audit_notifications(
    runtime: &RuntimeHandle,
    rx: &mut tokio::sync::broadcast::Receiver<crate::storage::PublishedAuditEvent>,
    expected: &[&str],
) {
    let scope = resident_input_evidence::InputEvidenceScope {
        agent_id: "default".into(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    let mut actual = Vec::new();
    let mut last_seq = 0;
    loop {
        let published = match rx.try_recv() {
            Ok(published) => published,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(error) => panic!("turn Audit channel: {error}"),
        };
        if !expected.contains(&published.event.kind.as_str()) {
            continue;
        }
        let original = published.qualified.as_ref().expect("raw turn Audit");
        original
            .validate(&scope, &runtime.inner.input_evidence_budget)
            .unwrap();
        assert!(std::ptr::eq(original.event(), &*published.event));
        assert_eq!(published.agent_id.as_deref(), Some("default"));
        assert!(published.event.event_seq > last_seq);
        last_seq = published.event.event_seq;
        actual.push(published.event.kind.clone());
    }
    assert_eq!(actual, expected);
}

struct PickThenExecProvider {
    calls: Mutex<usize>,
    target_work_item_id: String,
}

struct ImmediateWaitContinuationProvider {
    calls: Mutex<usize>,
    delivery: &'static str,
    disposition: &'static str,
    pending_runtime: Mutex<Option<RuntimeHandle>>,
    round1_tools: Mutex<Option<serde_json::Value>>,
}

#[async_trait]
impl AgentProvider for ImmediateWaitContinuationProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        if *calls == 1 {
            *self.round1_tools.lock().await = Some(serde_json::to_value(&request.tools).unwrap());
        }
        let pending_runtime = self.pending_runtime.lock().await;
        if *calls == 2 {
            if let Some(runtime) = pending_runtime.as_ref() {
                let expected_tools = self
                    .round1_tools
                    .lock()
                    .await
                    .clone()
                    .expect("round 1 tools recorded");
                assert_eq!(
                    serde_json::to_value(&request.tools).unwrap(),
                    expected_tools,
                    "pending wait report continuation must keep ProviderTurnRequest.tools invariant"
                );
                assert!(request
                    .tools
                    .iter()
                    .any(|tool| tool.name == "CreateWorkItem"));
                assert!(request.tools.iter().any(|tool| tool.name == "WaitFor"));
                let dependency_runtime = runtime.clone();
                tokio::spawn(async move {
                    complete_immediate_wait_dependency(&dependency_runtime, false).await;
                })
                .await
                .unwrap();
                return Ok(ProviderTurnResponse {
                    normalized_token_usage: None,
                    blocks: vec![ModelBlock::Text {
                        text: "Obsolete waiting report.".into(),
                    }],
                    stop_reason: None,
                    input_tokens: 10,
                    output_tokens: 10,
                    cache_usage: None,
                    provider_message_id: None,
                    provider_request_id: None,
                    request_diagnostics: None,
                });
            }
        }
        let round = *calls - usize::from(pending_runtime.is_some() && *calls > 2);
        let tool = |id: &str, name: &str, input| ModelBlock::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        };
        let blocks = match round {
            1 => vec![tool(
                "immediate-wait",
                "WaitFor",
                serde_json::json!({
                    "wake": "task_result",
                    "resource": "task-immediate-continuation",
                    "delivery": self.delivery,
                    "reason": "continue if this result cannot be claimed",
                }),
            )],
            2 => {
                if pending_runtime.is_some() {
                    assert!(request.conversation.iter().any(|message| matches!(
                        message,
                        ConversationMessage::UserText(text)
                            if text.contains("\"continuation\":\"continue_turn\"")
                                && text.contains(self.disposition)
                                && text.contains("no waiting report")
                    )));
                } else {
                    let receipt = request
                        .conversation
                        .iter()
                        .filter_map(|message| match message {
                            ConversationMessage::UserToolResults(results) => Some(results),
                            _ => None,
                        })
                        .flatten()
                        .find(|result| result.tool_use_id == "immediate-wait")
                        .expect("WaitFor receipt must reach the next model round");
                    assert!(!receipt.is_error, "{}", receipt.content);
                    let receipt: serde_json::Value =
                        serde_json::from_str(&receipt.content).unwrap();
                    assert_eq!(receipt["result"]["continuation"], "continue_turn");
                    assert_eq!(receipt["result"]["disposition"], self.disposition);
                }
                // Revalidation restores lifecycle tools when no report remains pending.
                assert!(request
                    .tools
                    .iter()
                    .any(|tool| tool.name == "CreateWorkItem"));
                assert!(request.tools.iter().any(|tool| tool.name == "WaitFor"));
                vec![tool(
                    "continue-create",
                    "CreateWorkItem",
                    serde_json::json!({"objective": "progress after immediate wait"}),
                )]
            }
            3 => {
                let result = request
                    .conversation
                    .iter()
                    .filter_map(|message| match message {
                        ConversationMessage::UserToolResults(results) => Some(results),
                        _ => None,
                    })
                    .flatten()
                    .find(|result| result.tool_use_id == "continue-create")
                    .expect("the next mutating tool must execute in the same turn");
                assert!(!result.is_error, "{}", result.content);
                vec![ModelBlock::Text {
                    text: "Continued in the same turn.".into(),
                }]
            }
            _ => panic!(
                "immediate wait must not request an extra final report: {:?}",
                request.conversation
            ),
        };
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

async fn run_immediate_wait_continuation(delivery: &'static str, claimed: bool, pending: bool) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(ImmediateWaitContinuationProvider {
        calls: Mutex::new(0),
        delivery,
        disposition: if claimed {
            "task_result_claimed_by_other_waiter"
        } else {
            "task_result_settled"
        },
        pending_runtime: Mutex::new(None),
        round1_tools: Mutex::new(None),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens: 128_000,
            turn_projection_min_budget: 128_000,
            turn_projection_max_budget: 128_000,
            compaction_trigger_estimated_tokens: 128_000,
            ..context_config()
        },
    )
    .unwrap();
    // Claim the original provider invocation before seeding the dependency's
    // independent queue obligation; the scheduler must not consume that result.
    let source = runtime
        .enqueue(MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "continue after immediate wait".into(),
            },
        ))
        .await
        .unwrap();
    let scheduler_executor::RunLoopPoll::Message(scheduled) =
        scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
    else {
        panic!("immediate wait source must be claimed");
    };
    assert_eq!(scheduled.message.id, source.id);
    runtime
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
    let task_id = "task-immediate-continuation";
    mark_blocking_task(&runtime, task_id).await;
    if pending {
        *provider.pending_runtime.lock().await = Some(runtime.clone());
    } else {
        complete_immediate_wait_dependency(&runtime, claimed).await;
    }
    let waits_before = runtime
        .storage()
        .latest_wait_conditions_for_agent("default")
        .unwrap();
    let dependency_queue = |queue: Vec<QueueEntryRecord>| {
        queue
            .into_iter()
            .filter(|entry| entry.message_id != source.id)
            .collect::<Vec<_>>()
    };
    let queue_before = dependency_queue(runtime.storage().read_recent_queue_entries(100).unwrap());
    let processing_runtime = runtime.clone();
    let outcome = tokio::spawn(async move {
        processing_runtime
            .run_agent_loop_with_fixture_dispatch(
                "default",
                AuthorityClass::OperatorInstruction,
                test_effective_prompt(),
                LoopControlOptions {
                    max_tool_rounds: None,
                },
                Some(scheduled),
            )
            .await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(*provider.calls.lock().await, if pending { 4 } else { 3 });
    assert!(outcome.prepared_wait_for.is_none());
    assert_eq!(outcome.final_text, "Continued in the same turn.");
    assert_eq!(
        runtime
            .storage()
            .latest_wait_conditions_for_agent("default")
            .unwrap(),
        waits_before
    );
    if !pending {
        assert_eq!(
            dependency_queue(runtime.storage().read_recent_queue_entries(100).unwrap()),
            queue_before
        );
    }
    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    assert_eq!(tools.len(), 2);
    // Both tools finish in the original actual dispatch before its terminal ACK.
    assert!(tools
        .iter()
        .all(|tool| tool.status == ToolExecutionStatus::Success));
    // Break the provider/runtime cycle used by the report-race fixture.
    *provider.pending_runtime.lock().await = None;
}

async fn commit_wait_dependency(
    runtime: &RuntimeHandle,
    message: &MessageEnvelope,
    parent_turn_id: &str,
) {
    let task_id = message.task_id.as_deref().unwrap();
    let mut task = runtime.task_record(task_id).await.unwrap().unwrap();
    assert_eq!(task.work_item_id, message.work_item_id);
    task.status = TaskStatus::Completed;
    task.parent_message_id = Some(message.id.clone());
    task.updated_at = runtime.now();
    task.detail = Some(serde_json::json!({
        "wait_policy": "blocking",
        "rejoin_obligation_id": task_id,
        "rejoin_generation": 1,
        "parent_turn_id": parent_turn_id,
    }));
    runtime
        .commit_terminal_task_result(&task, "task_completed", message)
        .await
        .unwrap();
    let settlement = runtime
        .inner
        .runtime_db
        .task_result_settlements()
        .latest_for_message(&message.id)
        .unwrap()
        .expect("terminal dependency must have a durable result obligation");
    assert_eq!(settlement.task_id, task.id);
    assert_eq!(settlement.work_item_id, task.work_item_id);
    assert_eq!(settlement.rejoin_generation, 1);
    assert_eq!(settlement.source.parent_turn_id().unwrap(), parent_turn_id);
}

async fn complete_immediate_wait_dependency(runtime: &RuntimeHandle, claimed: bool) {
    let task_id = "task-immediate-continuation";
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task_id.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "completed dependency".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    message.task_id = Some(task_id.into());
    commit_wait_dependency(runtime, &message, "turn-immediate-wait-parent").await;
    if claimed {
        let claimant = runtime
            .create_work_item("original waiter".into(), None, None, Vec::new())
            .await
            .unwrap();
        let outcome = runtime
            .register_wait_for_outcome(
                "default",
                Some(claimant.id),
                WaitForWakeKind::TaskResult,
                Some(task_id.into()),
                "original dependency".into(),
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            WaitForRegistrationOutcome::TaskResultQueued { .. }
        ));
    } else {
        assert!(runtime
            .inner
            .agent
            .lock()
            .await
            .queue
            .peek_next_matching(|entry| entry.id == message.id)
            .is_some());
        let admitted = runtime
            .apply_task_result_operation(&message.id, || {
                crate::runtime_db::transitions::TaskResultOperation::AdmitMessage {
                    message_id: message.id.clone(),
                    activation_id: "attempt-immediate-delivered".into(),
                    projection: None,
                    at: runtime.now(),
                }
            })
            .await
            .unwrap();
        assert!(admitted.record().unwrap().is_some());
        drop(admitted);
        let commit = {
            use crate::runtime_db::transitions::{
                PreparedInputTransition, PreparedQueueTransition, QueueMutation, QueueOperation,
                QueueTransitionCommand,
            };
            let mut mutation = runtime.begin_mutation().await.unwrap();
            let at = runtime.now();
            let mut queue = PreparedQueueTransition::new(QueueTransitionCommand {
                agent_id: "default".into(),
                operation: QueueOperation::Settle,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: message.id.clone(),
                    agent_id: "default".into(),
                    priority: message.priority.clone(),
                    status: QueueEntryStatus::Processed,
                    created_at: message.created_at,
                    updated_at: at,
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
            });
            queue.task_result_settlement = Some(
                crate::runtime_db::task_result_settlement::TaskResultActivationSettlement {
                    activation_id: "attempt-immediate-delivered".into(),
                    disposition: crate::runtime_db::TaskResultSettlementDisposition::ModelDelivered,
                    settled_at: at,
                },
            );
            let prepared = PreparedInputTransition::queue(
                mutation.input_evidence_scope(),
                crate::ids::audit_event_id(),
                at,
                queue,
            )
            .unwrap();
            mutation
                .commit_prepared_input_transition(prepared)
                .await
                .unwrap()
        };
        runtime.apply_transition_commit(commit).await;
        assert!(!runtime
            .inner
            .agent
            .lock()
            .await
            .queue
            .peek_next_matching(|entry| entry.id == message.id)
            .is_some());
        let settled = runtime
            .inner
            .runtime_db
            .task_result_settlements()
            .latest_for_message(&message.id)
            .unwrap()
            .unwrap();
        assert_eq!(
            settled.disposition,
            Some(crate::runtime_db::TaskResultSettlementDisposition::ModelDelivered)
        );
        assert_eq!(
            settled.activation_id.as_deref(),
            Some("attempt-immediate-delivered")
        );
        assert_eq!(
            settled.state,
            crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
        );
        let count: usize = runtime
            .inner
            .runtime_db
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM task_result_settlements WHERE agent_id = ?1 AND activation_id = ?2 AND state = 'settled'",
                rusqlite::params!["default", "attempt-immediate-delivered"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }
}

#[tokio::test]
async fn wait_for_consumed_silent_continues_same_turn() {
    run_immediate_wait_continuation("silent", false, false).await;
}

#[tokio::test]
async fn wait_for_consumed_final_continues_same_turn() {
    run_immediate_wait_continuation("final", false, false).await;
}

#[tokio::test]
async fn wait_for_claimed_silent_continues_same_turn() {
    run_immediate_wait_continuation("silent", true, false).await;
}

#[tokio::test]
async fn wait_for_claimed_final_continues_same_turn() {
    run_immediate_wait_continuation("final", true, false).await;
}

#[tokio::test]
async fn wait_for_consumed_during_final_report_continues_same_turn() {
    run_immediate_wait_continuation("final", false, true).await;
}

#[tokio::test]
async fn turn_record_uses_exact_turn_evidence_beyond_recent_window() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let turn_id = "turn-exact-evidence";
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
            text: "collect exact turn evidence".into(),
        },
    );
    message.turn_id = Some(turn_id.into());
    let message = runtime.enqueue(message).await.unwrap();
    let scheduler_executor::RunLoopPoll::Message(scheduled) =
        scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
    else {
        panic!("exact evidence source was not claimed");
    };
    assert_eq!(scheduled.message.id, message.id);
    runtime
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
    assert_eq!(
        runtime
            .agent_state()
            .await
            .unwrap()
            .current_turn_id
            .as_deref(),
        Some(turn_id)
    );

    let mut target_brief =
        BriefRecord::new("default", BriefKind::Result, "target brief", None, None);
    target_brief.id = "brief-exact-target".into();
    target_brief.turn_id = Some(turn_id.into());
    runtime.persist_brief(&target_brief).await.unwrap();

    let target_tool = ToolExecutionRecord {
        id: "tool-exact-target".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 1,
        turn_id: Some(turn_id.into()),
        tool_name: "WaitFor".into(),
        created_at: Utc::now(),
        completed_at: Some(Utc::now()),
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({ "wake": "external" }),
        output: serde_json::json!({ "waiting": true }),
        summary: "wait registered".into(),
        call_binding: None,
        invocation_surface: None,
    };
    runtime
        .persist_tool_execution_evidence(&target_tool)
        .await
        .unwrap();

    let now = Utc::now();
    let target_wait = WaitConditionRecord {
        id: "wait-exact-target".into(),
        agent_id: "default".into(),
        work_item_id: None,
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::External,
        source: Some("WaitFor".into()),
        subject_ref: Some("github:holon-run/holon#3055".into()),
        waiting_for: "exact evidence".into(),
        wake_sources: Vec::new(),
        continuation: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: Some(turn_id.into()),
        trigger_message_id: None,
        triggered_at: None,
    };
    {
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation
            .commit_wait_transition(
                crate::ids::audit_event_id(),
                crate::runtime_db::transitions::WaitTransitionCommand {
                    agent_id: "default".into(),
                    work_items: Vec::new(),
                    expected_wait_conditions: Vec::new(),
                    wait_conditions: vec![target_wait.clone()],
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

    runtime
        .inner
        .runtime_db
        .transaction(|tx| {
            for index in 0..=4096 {
                let noise_turn_id = format!("turn-noise-{index}");
                let mut noise = BriefRecord::new(
                    "default",
                    BriefKind::Result,
                    format!("noise {index}"),
                    None,
                    None,
                );
                noise.id = format!("brief-noise-{index}");
                noise.turn_id = Some(noise_turn_id.clone());
                crate::runtime_db::evidence::insert_brief_evidence_tx(tx, &noise)?;

                let noise_tool = ToolExecutionRecord {
                    id: format!("tool-noise-{index}"),
                    agent_id: "default".into(),
                    work_item_id: None,
                    turn_index: index + 2,
                    turn_id: Some(noise_turn_id.clone()),
                    tool_name: "WaitFor".into(),
                    created_at: noise.created_at,
                    completed_at: Some(noise.created_at),
                    duration_ms: 1,
                    authority_class: AuthorityClass::RuntimeInstruction,
                    status: ToolExecutionStatus::Success,
                    input: serde_json::json!({ "wake": "external" }),
                    output: serde_json::json!({ "waiting": true }),
                    summary: "noise wait".into(),
                    call_binding: None,
                    invocation_surface: None,
                };
                crate::runtime_db::evidence::insert_tool_evidence_tx(tx, &noise_tool)?;

                let noise_wait = WaitConditionRecord {
                    id: format!("wait-noise-{index}"),
                    agent_id: "default".into(),
                    work_item_id: None,
                    status: WaitConditionStatus::Cancelled,
                    kind: WaitConditionKind::External,
                    source: Some("WaitFor".into()),
                    subject_ref: None,
                    waiting_for: "noise".into(),
                    wake_sources: Vec::new(),
                    continuation: None,
                    created_at: noise.created_at,
                    updated_at: noise.created_at,
                    expires_at: None,
                    resolved_at: None,
                    cancelled_at: Some(noise.created_at),
                    turn_id: Some(noise_turn_id),
                    trigger_message_id: None,
                    triggered_at: None,
                };
                crate::runtime_db::repositories::upsert_wait_condition_tx(tx, &noise_wait)?;
            }
            Ok(())
        })
        .unwrap();

    // Only the actual Turn relation is explicitly prepared. Unrelated raw
    // historical artifacts remain outside the qualified resident domain.
    let mut request = resident_work::WorkCaptureRequest::current();
    request.include_live = false;
    request.nonopen_limit = 0;
    request.required_turn_ids.insert(turn_id.into());
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation.prepare_owner_work_request(&request).await.unwrap();
    let selected = mutation.capture_work(&request).unwrap();
    assert_eq!(selected.records.len(), 1);
    assert_eq!(
        selected.waits_for_turn(turn_id).unwrap()[0].id,
        target_wait.id
    );
    drop(selected);
    drop(mutation);

    let terminal = TurnTerminalRecord {
        turn_id: turn_id.into(),
        turn_index: 1,
        kind: TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: None,
        no_brief_reason: None,
        checkpoint: None,
        completed_at: Utc::now(),
        duration_ms: 1,
    };
    let record = runtime.build_turn_record(&terminal).await.unwrap();

    assert_eq!(record.input_message_ids, vec![message.id]);
    assert_eq!(record.produced_brief_ids, vec![target_brief.id]);
    assert_eq!(record.tool_execution_ids, vec![target_tool.id]);
    assert_eq!(record.waiting_condition_ids, vec![target_wait.id]);
    drop(scheduled);
}

#[tokio::test]
async fn wait_for_publication_scope_preserves_existing_briefs_and_rejects_extra_publication() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let prepared = runtime
        .prepare_wait_for_outcome(
            "default",
            None,
            WaitForWakeKind::External,
            Some("github:holon-run/holon#3055".into()),
            "verify Brief publication scope".into(),
            None,
        )
        .await
        .unwrap();
    let PrepareWaitForOutcome::Prepared(mut prepared) = prepared else {
        panic!("external wait should prepare a settlement");
    };
    prepared.brief_publication_scope = Some(WaitForBriefPublicationScope {
        existing_brief_ids: vec!["brief-existing".into()],
    });

    let mut silent = terminal_settlement_transition(
        TurnTerminalKind::Completed,
        vec!["brief-existing".into()],
        None,
    );
    silent.prepared_wait_for = Some(prepared.clone());
    runtime
        .validate_wait_for_terminal_publication(&silent, &prepared, &[])
        .unwrap();

    prepared.delivery = crate::tool::tools::wait_for::WaitForDeliveryArg::Final;
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "publish final report".into(),
        },
    );
    let mut brief = brief::make_result("default", &message, "final report");
    brief.turn_id = Some("turn-settlement".into());
    brief.finalizes_assistant_round_id = Some("assistant-round-final".into());
    prepared.brief = Some(brief.clone());
    let brief_created = brief_created_event_for(&brief).unwrap();
    let mut final_transition = terminal_settlement_transition(
        TurnTerminalKind::Completed,
        vec!["brief-existing".into(), brief.id.clone()],
        None,
    );
    final_transition.prepared_wait_for = Some(prepared.clone());
    runtime
        .validate_wait_for_terminal_publication(
            &final_transition,
            &prepared,
            std::slice::from_ref(&brief_created),
        )
        .unwrap();

    final_transition
        .turn_record
        .produced_brief_ids
        .push("brief-unexplained".into());
    let error = runtime
        .validate_wait_for_terminal_publication(
            &final_transition,
            &prepared,
            std::slice::from_ref(&brief_created),
        )
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("must publish exactly its prepared Brief"));
}

struct StablePrefixDiagnosticsProvider;

fn terminal_settlement_transition(
    kind: TurnTerminalKind,
    produced_brief_ids: Vec<String>,
    no_brief_reason: Option<TurnNoBriefReason>,
) -> turn::TurnTerminalTransition {
    let terminal = TurnTerminalRecord {
        turn_id: "turn-settlement".into(),
        turn_index: 7,
        kind,
        reason: None,
        last_assistant_message: None,
        no_brief_reason,
        checkpoint: None,
        completed_at: Utc::now(),
        duration_ms: 1,
    };
    let mut turn_record = TurnRecord::new("default", terminal.turn_id.clone(), terminal.turn_index);
    turn_record.produced_brief_ids = produced_brief_ids;
    turn_record.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(&terminal));
    turn::TurnTerminalTransition {
        terminal,
        turn_record: turn::inputs::BuiltTurnRecord::fixture(turn_record),
        prepared_work_item_completion: None,
        prepared_wait_for: None,
        provider_recovery_message: None,
        terminal_tool_executions: Vec::new(),
    }
}

#[tokio::test]
async fn terminal_settlement_accepts_exactly_one_brief_or_typed_no_brief_reason() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    for transition in [
        terminal_settlement_transition(
            TurnTerminalKind::Completed,
            vec!["brief-result".into()],
            None,
        ),
        terminal_settlement_transition(
            TurnTerminalKind::Completed,
            Vec::new(),
            Some(TurnNoBriefReason::ReducerOnly {
                reason: "task_status".into(),
            }),
        ),
        terminal_settlement_transition(
            TurnTerminalKind::Completed,
            Vec::new(),
            Some(TurnNoBriefReason::ToolOnlyWait),
        ),
        terminal_settlement_transition(
            TurnTerminalKind::Aborted,
            Vec::new(),
            Some(TurnNoBriefReason::Aborted),
        ),
    ] {
        runtime
            .validate_terminal_brief_settlement(&transition)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn terminal_settlement_rejects_missing_or_ambiguous_settlement_with_diagnostic() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    for transition in [
        terminal_settlement_transition(TurnTerminalKind::Completed, Vec::new(), None),
        terminal_settlement_transition(
            TurnTerminalKind::Completed,
            vec!["brief-result".into()],
            Some(TurnNoBriefReason::ToolOnlyWait),
        ),
        terminal_settlement_transition(
            TurnTerminalKind::Completed,
            Vec::new(),
            Some(TurnNoBriefReason::ReducerOnly {
                reason: "  ".into(),
            }),
        ),
    ] {
        let error = runtime
            .validate_terminal_brief_settlement(&transition)
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("expected exactly one of canonical Brief or valid typed NoBrief reason"));
    }

    let diagnostics = runtime
        .all_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "turn_terminal_brief_settlement_failed")
        .collect::<Vec<_>>();
    assert_eq!(diagnostics.len(), 3);
    assert_eq!(
        diagnostics[0].data["failure"],
        "terminal_missing_brief_settlement"
    );
    assert_eq!(
        diagnostics[1].data["failure"],
        "brief_and_no_brief_reason_are_mutually_exclusive"
    );
    assert_eq!(
        diagnostics[2].data["failure"],
        "terminal_missing_brief_settlement"
    );
}

#[tokio::test]
async fn atomic_wait_rolls_back_wait_tool_turn_and_queue_on_transition_failure() {
    run_atomic_wait_settlement_test(AtomicWaitScenario::External).await;
}

#[tokio::test]
async fn atomic_wait_rebases_over_concurrent_enqueue_without_losing_pending_state() {
    run_atomic_wait_settlement_test(AtomicWaitScenario::ConcurrentEnqueue).await;
}

#[tokio::test]
async fn atomic_task_ready_wait_preparation_is_pure_and_commit_rolls_back_all_evidence() {
    run_atomic_wait_settlement_test(AtomicWaitScenario::TaskReady).await;
}

#[tokio::test]
async fn atomic_wait_reprepares_when_task_completes_before_terminal_commit() {
    run_atomic_wait_settlement_test(AtomicWaitScenario::TaskCompletes).await;
}

#[derive(Clone, Copy)]
enum AtomicWaitScenario {
    External,
    ConcurrentEnqueue,
    TaskReady,
    TaskCompletes,
}

async fn run_atomic_wait_settlement_test(scenario: AtomicWaitScenario) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "prepare an atomic silent wait".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    let message = runtime.enqueue(message).await.unwrap();
    let scheduled = match scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    {
        scheduler_executor::RunLoopPoll::Message(scheduled) => scheduled,
        _ => panic!("atomic wait source must be claimed"),
    };
    assert_eq!(scheduled.message.id, message.id);
    runtime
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

    let work_item = if matches!(scenario, AtomicWaitScenario::ConcurrentEnqueue) {
        let work_item = runtime
            .create_work_item("wait owner".into(), None, None, Vec::new())
            .await
            .unwrap();
        runtime.pick_work_item(work_item.id.clone()).await.unwrap();
        Some(work_item)
    } else {
        None
    };
    let mut task_result = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "task-atomic-wait".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "atomic task result".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    task_result.task_id = Some("task-atomic-wait".into());
    let task_ready = matches!(scenario, AtomicWaitScenario::TaskReady);
    let task_wait = matches!(
        scenario,
        AtomicWaitScenario::TaskReady | AtomicWaitScenario::TaskCompletes
    );
    if task_wait {
        mark_blocking_task(&runtime, "task-atomic-wait").await;
    }
    if task_ready {
        commit_wait_dependency(&runtime, &task_result, "turn-atomic-wait-parent").await;
    }
    let task_queue_before_preparation = runtime
        .inner
        .runtime_db
        .queue_entries()
        .latest(&task_result.id)
        .unwrap();
    let task_settlement_before_preparation = runtime
        .inner
        .runtime_db
        .task_result_settlements()
        .latest_for_message(&task_result.id)
        .unwrap();
    let state_before_preparation = runtime.agent_state().await.unwrap();
    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let (mut result, mut tool_execution) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "atomic-wait".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": if task_wait { "task_result" } else { "external" },
                    "delivery": "silent",
                    "resource": if task_wait { "task-atomic-wait" } else { "github:holon-run/holon#atomic-wait" },
                    "reason": "verify atomic rollback"
                }),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        runtime.agent_state().await.unwrap(),
        state_before_preparation
    );
    assert!(runtime
        .storage()
        .latest_wait_conditions_for_agent("default")
        .unwrap()
        .is_empty());
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&task_result.id)
            .unwrap(),
        task_queue_before_preparation
    );
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .task_result_settlements()
            .latest_for_message(&task_result.id)
            .unwrap(),
        task_settlement_before_preparation
    );
    let state = runtime.agent_state().await.unwrap();
    tool_execution.turn_index = state.turn_index;
    tool_execution.turn_id = state.current_turn_id.clone();
    let mut prepared = result
        .runtime_state
        .prepared_wait_for
        .take()
        .expect("silent WaitFor should prepare canonical settlement");
    prepared.brief_publication_scope = Some(WaitForBriefPublicationScope {
        existing_brief_ids: Vec::new(),
    });
    prepared.tool_execution = Some(tool_execution.clone());
    // Roll back final report/outbox evidence together with task-result admission.
    if task_ready {
        prepared.delivery = crate::tool::tools::wait_for::WaitForDeliveryArg::Final;
        let mut brief = brief::make_result("default", &message, "Waiting for task delivery.");
        brief.turn_id = state.current_turn_id.clone();
        brief.finalizes_assistant_round_id = Some("assistant-round-atomic-wait".into());
        prepared.brief = Some(brief);
    }
    let terminal = TurnTerminalRecord {
        turn_id: state.current_turn_id.clone().unwrap(),
        turn_index: state.turn_index,
        kind: TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: None,
        no_brief_reason: (!task_ready).then_some(TurnNoBriefReason::ToolOnlyWait),
        checkpoint: None,
        completed_at: Utc::now(),
        duration_ms: 1,
    };
    let mut turn_record = runtime.build_turn_record(&terminal).await.unwrap();
    if let Some(brief) = prepared.brief.as_ref() {
        turn_record.produced_brief_ids.push(brief.id.clone());
    }
    turn_record
        .waiting_condition_ids
        .push(prepared.registration.condition.id.clone());
    turn_record
        .tool_execution_ids
        .push(tool_execution.id.clone());
    turn_record.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(&terminal));
    let transition = turn::TurnTerminalTransition {
        terminal,
        turn_record,
        prepared_work_item_completion: None,
        prepared_wait_for: Some(prepared),
        provider_recovery_message: None,
        terminal_tool_executions: Vec::new(),
    };

    runtime.inject_next_transition_fault(
        crate::runtime_db::transitions::TransitionFaultPoint::AfterCanonicalWrites,
    );
    let error = runtime
        .commit_queue_terminal_settlement(
            QueueEntryRecord {
                message_id: message.id.clone(),
                agent_id: message.agent_id.clone(),
                priority: message.priority.clone(),
                status: QueueEntryStatus::Processed,
                created_at: message.created_at,
                updated_at: Utc::now(),
            },
            Vec::new(),
            true,
            Some(&transition),
        )
        .await
        .expect_err("injected transition fault should fail atomic WaitFor settlement");
    assert_injected_transition_fault(&error);

    assert!(runtime
        .storage()
        .active_wait_conditions_for_agent("default")
        .unwrap()
        .is_empty());
    assert!(runtime
        .storage()
        .read_recent_tool_executions(10)
        .unwrap()
        .iter()
        .all(|record| record.id != tool_execution.id));
    let persisted_turn = runtime
        .storage()
        .read_recent_turns(10)
        .unwrap()
        .iter()
        .find(|record| record.turn_id == transition.terminal.turn_id)
        .cloned()
        .expect("turn start record should remain after rollback");
    assert!(persisted_turn.terminal.is_none());
    assert!(persisted_turn.waiting_condition_ids.is_empty());
    assert!(!persisted_turn
        .tool_execution_ids
        .contains(&tool_execution.id));
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&message.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Dequeued
    );
    assert!(runtime.storage().read_recent_briefs(10).unwrap().is_empty());
    assert_eq!(
        runtime.agent_state().await.unwrap().last_brief_at,
        state_before_preparation.last_brief_at
    );
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&task_result.id)
            .unwrap(),
        task_queue_before_preparation
    );
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .task_result_settlements()
            .latest_for_message(&task_result.id)
            .unwrap(),
        task_settlement_before_preparation
    );

    let concurrent_message = if matches!(scenario, AtomicWaitScenario::ConcurrentEnqueue) {
        Some(
            runtime
                .enqueue(
                    MessageEnvelope::new(
                        "default",
                        MessageKind::OperatorPrompt,
                        MessageOrigin::Operator {
                            actor_id: Some("control".into()),
                            actor_display_name: None,
                        },
                        AuthorityClass::OperatorInstruction,
                        Priority::Normal,
                        MessageBody::Text {
                            text: "concurrent operator input".into(),
                        },
                    )
                    .with_admission(
                        MessageDeliverySurface::HttpControlPrompt,
                        AdmissionContext::ControlAuthenticated,
                    ),
                )
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let state_before_commit = runtime.agent_state().await.unwrap();
    if matches!(scenario, AtomicWaitScenario::TaskCompletes) {
        commit_wait_dependency(&runtime, &task_result, "turn-atomic-wait-parent").await;
    }
    assert!(runtime
        .commit_queue_terminal_settlement(
            QueueEntryRecord {
                message_id: message.id.clone(),
                agent_id: message.agent_id.clone(),
                priority: message.priority.clone(),
                status: QueueEntryStatus::Processed,
                created_at: message.created_at,
                updated_at: Utc::now(),
            },
            Vec::new(),
            true,
            Some(&transition),
        )
        .await
        .unwrap());
    let committed = runtime.agent_state().await.unwrap();
    if let Some(concurrent_message) = concurrent_message {
        assert_eq!(committed.pending, state_before_commit.pending);
        assert_eq!(
            committed.last_wake_reason,
            state_before_commit.last_wake_reason
        );
        assert!(runtime
            .inner
            .agent
            .lock()
            .await
            .queue
            .peek_next_matching(|entry| entry.id == concurrent_message.id)
            .is_some());
        assert!(runtime
            .inner
            .runtime_db
            .work_items()
            .latest(&work_item.unwrap().id)
            .unwrap()
            .unwrap()
            .blocked_by
            .is_none());
        assert!(committed.current_turn_work_item_id.is_none());
    }
    if task_wait {
        let wait_id = &transition.turn_record.waiting_condition_ids[0];
        let wait = runtime
            .storage()
            .latest_wait_conditions_for_agent("default")
            .unwrap()
            .into_iter()
            .find(|wait| &wait.id == wait_id)
            .unwrap();
        assert_eq!(wait.status, crate::types::WaitConditionStatus::Triggered);
        assert_eq!(
            wait.trigger_message_id.as_deref(),
            Some(task_result.id.as_str())
        );
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&task_result.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Queued
        );
        assert!(runtime
            .inner
            .agent
            .lock()
            .await
            .queue
            .peek_next_matching(|entry| entry.id == task_result.id)
            .is_some());
    }
    let committed_briefs = runtime.storage().read_recent_briefs(10).unwrap();
    assert_eq!(committed_briefs.len(), usize::from(task_ready));
    if task_ready {
        assert_eq!(
            committed.last_brief_at,
            Some(committed_briefs[0].created_at)
        );
    } else {
        assert_eq!(committed.last_brief_at, state_before_commit.last_brief_at);
    }
}

#[async_trait]
impl AgentProvider for StablePrefixDiagnosticsProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: vec![ModelBlock::Text {
                text: "done".into(),
            }],
            stop_reason: None,
            input_tokens: 42,
            output_tokens: 7,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: Some(
                serde_json::from_value(serde_json::json!({
                    "request_lowering_mode": "full_replay",
                    "anthropic_cache": {
                        "explicit_cache_control_enabled": false,
                        "cache_control_source": "route_override",
                        "model_route": "dashscope@token-plan/deepseek-v4.1-flash",
                        "tools_count": 0,
                        "tools_hash": "tools-fingerprint",
                        "system_hash": "system-fingerprint",
                        "system_block_count": 1,
                        "estimated_system_tokens": 100,
                        "context_hash_by_stability": {},
                        "conversation_message_count": 1,
                        "conversation_content_block_count": 1,
                        "cache_breakpoints": [],
                        "tokens_before_last_breakpoint": 0,
                        "tokens_after_last_breakpoint": 110,
                        "automatic_cache_control_requested": false
                    },
                    "stable_prefix": {
                        "schema_version": 1,
                        "algorithm": "sha256",
                        "full_request_fingerprint": "full-fingerprint",
                        "stable_prefix_fingerprint": "stable-fingerprint",
                        "history_prefix_items": 2,
                        "dynamic_tail_items": 1,
                        "components": [{
                            "name": "tools",
                            "fingerprint": "tools-fingerprint",
                            "item_count": 3
                        }]
                    }
                }))
                .unwrap(),
            ),
        })
    }
}

#[tokio::test]
async fn terminal_pick_ends_turn_before_later_tools_or_provider_rounds() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let caller = runtime
        .create_work_item("activation caller".into(), None, None, Vec::new())
        .await
        .unwrap();
    let target = runtime
        .create_work_item("next activation target".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(caller.id.clone()).await.unwrap();
    let mut source = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "pick the next work item".into(),
        },
    );
    source.work_item_id = Some(caller.id.clone());
    source.turn_id = Some("turn-terminal-pick".into());
    let source = runtime.enqueue(source).await.unwrap();
    let scheduler_executor::RunLoopPoll::Message(scheduled) =
        scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
    else {
        panic!("terminal pick source must be claimed");
    };
    assert_eq!(scheduled.message.id, source.id);
    runtime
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
    let provider = Arc::new(PickThenExecProvider {
        calls: Mutex::new(0),
        target_work_item_id: target.id.clone(),
    });
    *runtime.inner.provider.write().await = provider.clone();

    let outcome = runtime
        .run_agent_loop_with_fixture_dispatch(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
            Some(scheduled),
        )
        .await
        .unwrap();

    assert_eq!(*provider.calls.lock().await, 1);
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert!(outcome.should_sleep);
    let tool_executions = runtime.storage().read_recent_tool_executions(10).unwrap();
    assert!(tool_executions
        .iter()
        .any(|record| record.tool_name == "PickWorkItem"));
    assert!(!tool_executions
        .iter()
        .any(|record| record.tool_name == "ExecCommand"));
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(target.id.as_str())
    );
    assert!(state.current_turn_work_item_id.is_none());
    let finished = runtime
        .storage()
        .read_turn_by_id(&state.last_turn_terminal.unwrap().turn_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        finished.current_work_item_id.as_deref(),
        Some(caller.id.as_str())
    );
}

#[async_trait]
impl AgentProvider for PickThenExecProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        if *calls > 1 {
            panic!("terminal PickWorkItem should end the turn");
        }
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: vec![
                ModelBlock::ToolUse {
                    id: "pick-target".into(),
                    name: "PickWorkItem".into(),
                    input: serde_json::json!({
                        "work_item_id": self.target_work_item_id,
                    }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
                ModelBlock::ToolUse {
                    id: "must-not-run".into(),
                    name: "ExecCommand".into(),
                    input: serde_json::json!({
                        "cmd": "printf should-not-run",
                    }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
            ],
            stop_reason: Some("tool_use".into()),
            input_tokens: 0,
            output_tokens: 0,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

#[test]
fn max_output_stop_reason_matches_truncation_variants() {
    for (case, stop_reason, expected) in [
        ("max_tokens", Some("max_tokens"), true),
        ("max_output_tokens", Some("max_output_tokens"), true),
        (
            "model_context_window_exceeded",
            Some("model_context_window_exceeded"),
            true,
        ),
        ("end_turn", Some("end_turn"), false),
        ("none", None, false),
    ] {
        assert_eq!(
            is_max_output_stop_reason(stop_reason),
            expected,
            "case={case}"
        );
    }
}

#[tokio::test]
async fn runtime_recovers_from_max_token_truncation() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(TruncatingProvider {
            calls: Mutex::new(0),
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let bus = crate::storage::EventBus::new(128);
    runtime.storage().enable_event_bus(bus.clone()).unwrap();
    let mut notifications = bus.subscribe();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert!(outcome.final_text.contains("Partial report heading:"));
    assert!(outcome.final_text.contains("final grounded recommendation"));
    assert_eq!(
        outcome.final_citations,
        vec![
            crate::types::Citation {
                url: "https://example.com/first".into(),
                title: Some("First".into()),
            },
            crate::types::Citation {
                url: "https://example.com/second".into(),
                title: Some("Second".into()),
            },
        ]
    );
    assert_original_turn_audit_notifications(
        &runtime,
        &mut notifications,
        &["max_output_tokens_recovery"],
    );
}

#[tokio::test]
async fn runtime_aborts_with_failure_brief_when_empty_output_recovery_is_exhausted() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(EmptyTruncatingProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Aborted);
    assert_eq!(outcome.terminal.kind, TurnTerminalKind::Aborted);
    assert!(outcome.final_text.contains("output recovery was exhausted"));
    assert!(outcome.terminal.no_brief_reason.is_none());

    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    let failure_brief = briefs
        .iter()
        .find(|brief| brief.turn_id.as_deref() == Some(outcome.terminal.turn_id.as_str()))
        .expect("empty recovery must produce a failure brief");
    assert_eq!(failure_brief.kind, BriefKind::Failure);
    assert_eq!(failure_brief.text, outcome.final_text);

    let events = runtime.storage().read_recent_events(200).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "max_output_tokens_recovery_exhausted"));
    assert!(!events.iter().any(|event| {
        event.kind == "terminal_missing_brief_settlement"
            || event.kind == "turn_terminal_brief_settlement_failed"
    }));
}

#[tokio::test]
async fn runtime_recovers_from_reasoning_only_length_truncation_without_admission_guard() {
    struct ReasoningOnlyLengthThenTextProvider {
        calls: Mutex<usize>,
    }

    #[async_trait]
    impl AgentProvider for ReasoningOnlyLengthThenTextProvider {
        async fn complete_turn(
            &self,
            _request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            let mut calls = self.calls.lock().await;
            *calls += 1;
            if *calls == 1 {
                Ok(ProviderTurnResponse {
                    normalized_token_usage: None,
                    blocks: vec![
                        ModelBlock::ReasoningText {
                            text: "Internal reasoning that must not become the report".into(),
                        },
                        ModelBlock::Thinking {
                            text: "More private thinking".into(),
                            signature: String::new(),
                        },
                    ],
                    stop_reason: Some("length".into()),
                    input_tokens: 60_855,
                    output_tokens: 4_681,
                    cache_usage: None,
                    provider_message_id: None,
                    provider_request_id: None,
                    request_diagnostics: None,
                })
            } else {
                Ok(ProviderTurnResponse {
                    normalized_token_usage: None,
                    blocks: vec![ModelBlock::Text {
                        text: "Recovered visible report".into(),
                    }],
                    stop_reason: Some("stop".into()),
                    input_tokens: 500,
                    output_tokens: 20,
                    cache_usage: None,
                    provider_message_id: None,
                    provider_request_id: None,
                    request_diagnostics: None,
                })
            }
        }
    }

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(ReasoningOnlyLengthThenTextProvider {
            calls: Mutex::new(0),
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert_eq!(outcome.final_text, "Recovered visible report");
    let briefs: Vec<_> = runtime
        .storage()
        .read_recent_briefs(10)
        .unwrap()
        .into_iter()
        .filter(|brief| brief.turn_id.as_deref() == Some(outcome.terminal.turn_id.as_str()))
        .collect();
    assert_eq!(briefs.len(), 1);
    assert_eq!(briefs[0].text, "Recovered visible report");
    let events = runtime.storage().read_recent_events(200).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "max_output_tokens_recovery")
            .count(),
        1
    );
    assert!(!events.iter().any(|event| {
        event.kind == "terminal_missing_brief_settlement"
            || event.kind == "turn_terminal_brief_settlement_failed"
    }));
}

#[tokio::test]
async fn runtime_records_single_round_observations_cache_identity_and_request_events() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new(
            "I am still thinking through the runtime split before editing files.",
        )),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let bus = crate::storage::EventBus::new(128);
    runtime.storage().enable_event_bus(bus.clone()).unwrap();
    let mut notifications = bus.subscribe();

    let mut prompt = test_effective_prompt();
    prompt.cache_identity.compression_epoch = 3;
    prompt.cache_identity.prompt_cache_key = "default:ce3".into();
    prompt.cache_identity.context_fingerprint = "fingerprint-ce3".into();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            prompt,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert!(outcome.final_text.contains("runtime split"));
    assert!(outcome.should_sleep);

    let events = runtime.storage().read_recent_events(64).unwrap();
    let provider_event = events
        .iter()
        .find(|event| event.kind == "provider_round_completed")
        .expect("missing provider_round_completed");
    assert_eq!(provider_event.data["round"], 1);
    assert_eq!(provider_event.data["tool_call_count"], 0);
    assert_eq!(provider_event.data["text_block_count"], 1);
    assert!(provider_event.data.get("text_preview").is_none());
    assert_eq!(
        provider_event.data["prompt_cache_key"].as_str(),
        Some("default:ce3")
    );
    assert_eq!(provider_event.data["compression_epoch"].as_u64(), Some(3));
    assert_eq!(
        provider_event.data["context_fingerprint"].as_str(),
        Some("fingerprint-ce3")
    );

    let assistant_event = events
        .iter()
        .find(|event| event.kind == "assistant_round_recorded")
        .expect("missing assistant_round_recorded");
    assert_eq!(assistant_event.data["round"], 1);
    assert_eq!(assistant_event.data["tool_call_count"], 0);
    assert_eq!(assistant_event.data["text_block_count"], 1);
    assert!(assistant_event.data.get("text").is_none());
    assert!(assistant_event.data.get("text_blocks").is_none());
    assert!(assistant_event.data.get("text_preview").is_none());
    assert!(
        assistant_event.data["text_char_count"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    assert!(assistant_event.data["has_text"].as_bool().unwrap_or(false));

    let text_only_event = events
        .iter()
        .find(|event| event.kind == "text_only_round_observed")
        .expect("missing text_only_round_observed");
    assert_eq!(text_only_event.data["has_text"], true);
    assert_eq!(text_only_event.data["triggered_recovery"], false);
    assert!(text_only_event.data["text_preview"]
        .as_str()
        .unwrap()
        .contains("runtime split"));

    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    let assistant_round = transcript
        .iter()
        .find(|entry| entry.kind == TranscriptEntryKind::AssistantRound)
        .expect("missing assistant round transcript");
    assert_eq!(
        assistant_round.data["prompt_cache_key"].as_str(),
        Some("default:ce3")
    );
    assert_eq!(assistant_round.data["compression_epoch"].as_u64(), Some(3));
    assert_eq!(
        assistant_round.data["context_fingerprint"].as_str(),
        Some("fingerprint-ce3")
    );

    assert!(provider_event_of(&events, "provider_switch").is_empty());
    let started = provider_event_of(&events, "provider_request_started");
    let finished = provider_event_of(&events, "provider_request_finished");
    assert_eq!(started.len(), 1);
    assert_eq!(finished.len(), 1);
    assert_eq!(
        finished[0].data["request_id"],
        started[0].data["request_id"]
    );
    assert_eq!(finished[0].data["outcome"], "succeeded");
    assert_eq!(finished[0].data["route_known"], false);
    assert_eq!(finished[0].data["model_ref"], started[0].data["model_ref"]);

    assert_original_turn_audit_notifications(
        &runtime,
        &mut notifications,
        &[
            "lineage_selected",
            "provider_round_completed",
            "assistant_round_recorded",
            "text_only_round_observed",
        ],
    );
}

#[tokio::test]
async fn independent_audit_provider_round_failure_keeps_prior_state_ack() -> Result<()> {
    let dir = tempdir()?;
    let workspace = tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new(
            "The round must not pass the rejected Audit.",
        )),
        "default".into(),
        context_config(),
    )?;
    runtime.await_initial_resources().await;
    let bus = crate::storage::EventBus::new(128);
    runtime.storage().enable_event_bus(bus.clone())?;
    let mut notifications = bus.subscribe();
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER reject_provider_round_audit BEFORE INSERT ON audit_events
             WHEN NEW.kind = 'provider_round_completed'
             BEGIN SELECT RAISE(ABORT,'provider round Audit rejected'); END;",
        )?;
        Ok(())
    })?;
    let error = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .err()
        .expect("provider Audit rejection");
    assert!(format!("{error:#}").contains("provider round Audit rejected"));
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    assert_eq!(root.state.total_model_rounds, 1);
    assert_eq!(runtime.agent_state().await?, *root.state);
    let events = runtime.storage().read_recent_events(128)?;
    assert!(!events.iter().any(|event| matches!(
        event.kind.as_str(),
        "provider_round_completed" | "assistant_round_recorded" | "text_only_round_observed"
    )));
    assert_original_turn_audit_notifications(&runtime, &mut notifications, &["lineage_selected"]);
    Ok(())
}

#[tokio::test]
async fn ordinary_final_response_persists_canonical_brief_settlement() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("Final operator-visible response.")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish the turn".into(),
        },
    );

    runtime
        .process_interactive_message(
            &message,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    let turn = runtime
        .storage()
        .read_recent_turns(1)
        .unwrap()
        .pop()
        .expect("terminal turn");
    assert_eq!(turn.produced_brief_ids.len(), 1);
    assert_eq!(
        turn.terminal
            .as_ref()
            .and_then(|terminal| terminal.no_brief_reason.as_ref()),
        None
    );
    let brief = runtime
        .storage()
        .read_brief_by_id(&turn.produced_brief_ids[0])
        .unwrap()
        .expect("canonical result brief");
    assert_eq!(brief.text, "Final operator-visible response.");
}

#[tokio::test]
async fn provider_round_records_secret_safe_stable_prefix_diagnostics() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StablePrefixDiagnosticsProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    let events = runtime.storage().read_recent_events(10).unwrap();
    let provider_event = events
        .iter()
        .find(|event| event.kind == "provider_round_completed")
        .expect("missing provider_round_completed");
    let stable_prefix = &provider_event.data["provider_request_diagnostics"]["stable_prefix"];
    assert_eq!(
        stable_prefix["stable_prefix_fingerprint"].as_str(),
        Some("stable-fingerprint")
    );
    assert_eq!(stable_prefix["dynamic_tail_items"].as_u64(), Some(1));
    assert_eq!(
        stable_prefix["components"][0]["name"].as_str(),
        Some("tools")
    );
    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    let assistant_round = transcript
        .iter()
        .find(|entry| entry.kind == TranscriptEntryKind::AssistantRound)
        .expect("missing assistant round transcript");
    for data in [&provider_event.data, &assistant_round.data] {
        let cache = &data["provider_request_diagnostics"]["anthropic_cache"];
        assert_eq!(cache["explicit_cache_control_enabled"], false);
        assert_eq!(cache["cache_control_source"], "route_override");
        assert_eq!(
            cache["model_route"],
            "dashscope@token-plan/deepseek-v4.1-flash"
        );
        assert_eq!(cache["system_cache_control_count"], 0);
        assert_eq!(cache["message_cache_control_count"], 0);
        let serialized = serde_json::to_string(data).unwrap();
        assert!(!serialized.contains("system_prompt"));
        // Count-only diagnostics are safe; raw conversation payloads are not.
        assert!(!serialized.contains("\"conversation\""));
        assert!(!serialized.contains("tool_arguments"));
    }
}

#[tokio::test]
async fn sleep_only_tool_round_completes_without_extra_provider_turn() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(SleepOnlyToolProvider {
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(*provider.calls.lock().await, 1);
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert!(outcome.final_text.is_empty());
    assert!(outcome.should_sleep);
    assert_eq!(outcome.sleep_duration_ms, Some(250));

    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    assert_eq!(
        transcript
            .iter()
            .filter(|entry| entry.kind == TranscriptEntryKind::AssistantRound)
            .count(),
        1
    );
    assert!(transcript
        .iter()
        .any(|entry| entry.kind == TranscriptEntryKind::ToolResults));
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state
            .last_turn_terminal
            .as_ref()
            .map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Completed)
    );
    let turn = runtime
        .storage()
        .read_recent_turns(1)
        .unwrap()
        .pop()
        .expect("sleep-only terminal turn");
    assert!(turn.produced_brief_ids.is_empty());
    assert_eq!(
        turn.terminal
            .as_ref()
            .and_then(|terminal| terminal.no_brief_reason.as_ref()),
        Some(&TurnNoBriefReason::ToolOnlyWait)
    );
}

#[tokio::test]
async fn wait_for_only_tool_round_completes_without_extra_provider_turn() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(WaitForOnlyToolProvider {
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "wait for PR checks".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if !runtime
                .storage()
                .active_wait_conditions_for_agent("default")
                .unwrap()
                .is_empty()
            {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before WaitFor settlement: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for canonical WaitFor settlement");
    runtime_task.abort();

    assert_eq!(*provider.calls.lock().await, 1);

    let waiting = runtime
        .storage()
        .active_wait_conditions_for_agent("default")
        .unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].waiting_for, "waiting for PR checks");
    assert_eq!(
        waiting[0].subject_ref.as_deref(),
        Some("github:holon-run/holon#1939")
    );
    let turn = runtime
        .storage()
        .read_recent_turns(1)
        .unwrap()
        .pop()
        .expect("wait-only terminal turn");
    assert!(turn.produced_brief_ids.is_empty());
    assert_eq!(
        turn.terminal
            .as_ref()
            .and_then(|terminal| terminal.no_brief_reason.as_ref()),
        Some(&TurnNoBriefReason::ToolOnlyWait)
    );
}

struct InboxHintDuringWaitProvider {
    final_report: bool,
    hint_round: usize,
    calls: std::sync::atomic::AtomicUsize,
    round1_tools: Mutex<Option<serde_json::Value>>,
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
    woke: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl AgentProvider for InboxHintDuringWaitProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let round = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if round == 0 {
            *self.round1_tools.lock().await = Some(serde_json::to_value(&request.tools).unwrap());
        }
        if round == self.hint_round {
            if round == 1 {
                let expected_tools = self
                    .round1_tools
                    .lock()
                    .await
                    .clone()
                    .expect("round 1 tools recorded");
                assert_eq!(
                    serde_json::to_value(&request.tools).unwrap(),
                    expected_tools,
                    "pending wait report continuation must keep ProviderTurnRequest.tools invariant"
                );
                assert!(request.tools.iter().any(|tool| tool.name == "WaitFor"));
            }
            self.reached.notify_one();
            self.release.notified().await;
        }
        let wake_round = 1 + usize::from(self.final_report);
        let blocks = if round == 0 {
            vec![ModelBlock::ToolUse {
                id: "wait-for-subscription".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "external",
                    "resource": "github:holon-run/holon#4913",
                    "reason": "waiting for subscription test",
                    "delivery": if self.final_report { "final" } else { "silent" },
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }]
        } else if round < wake_round {
            vec![ModelBlock::Text {
                text: "The external wait is ready.".into(),
            }]
        } else {
            assert_eq!(round, wake_round, "unexpected model reentry");
            self.woke.notify_one();
            vec![ModelBlock::Text {
                text: "The inbox wake reached the next turn.".into(),
            }]
        };
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

async fn inbox_hint_during_wait(final_report: bool, hint_round: usize) {
    inbox_wake_during_wait(final_report, hint_round, 1, 0).await;
}

async fn inbox_wake_during_wait(final_report: bool, hint_round: usize, total: u64, ack: u64) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(InboxHintDuringWaitProvider {
        final_report,
        hint_round,
        calls: Default::default(),
        round1_tools: Mutex::new(None),
        reached: Default::default(),
        release: Default::default(),
        woke: Default::default(),
    });
    let home = tempdir().unwrap();
    let config = super::inbox_wake_batches::inbox_host_config(&home);
    let path = config.runtime_db_path().with_file_name("inbox.db");
    let host = crate::host::RuntimeHost::new_with_provider(config, provider.clone()).unwrap();
    host.mount_inbox().await.unwrap();
    let clock = controlled_clock();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    super::register_recovered_agent_fixture(&storage, "default");
    let runtime = RuntimeHandle::new_test_runtime(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens: 65536,
            compaction_trigger_estimated_tokens: 65536,
            turn_projection_budget_ratio: 1.0,
            ..context_config()
        },
        clock.clone(),
        None,
        Some(host.bridge()),
    )
    .unwrap();
    isolate_test_user_home(&runtime);
    let work_item = runtime
        .create_work_item("owned subscription wait".into(), None, None, Vec::new())
        .await
        .unwrap();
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
            text: "wait".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(work_item.id.clone());
    runtime.enqueue(message).await.unwrap();
    let mut task = tokio::spawn(runtime.clone().run());
    let deadline = std::time::Duration::from_secs(10);
    tokio::time::timeout(deadline, provider.reached.notified())
        .await
        .expect("provider did not reach the race window");

    let active_waits = || {
        runtime
            .storage()
            .active_wait_conditions_for_agent("default")
            .unwrap()
    };
    assert!(active_waits().is_empty(), "wait must not be published yet");
    let first_turn = runtime
        .agent_state()
        .await
        .unwrap()
        .current_turn_id
        .unwrap();
    if hint_round == 1 {
        assert!(runtime
            .storage()
            .read_tool_executions_for_turn(&first_turn)
            .unwrap()
            .iter()
            .any(
                |tool| tool.tool_name == "WaitFor" && tool.status == ToolExecutionStatus::Deferred
            ));
    }
    let mut inbox = InboxStore::open(path, InboxConfig::default()).unwrap();
    let now = clock.now();
    let subscription = inbox
        .ensure_mcp_subscription_binding(
            "default",
            "fixture",
            McpSubscriptionOptions {
                notify_policy: NotifyPolicy::Coalesced,
                quiet_window_ms: 0,
                max_hold_ms: 0,
                config: serde_json::json!({}),
            },
            now,
        )
        .unwrap();
    let ids = (1..=total)
        .map(|p| format!("fixture-{p}"))
        .collect::<Vec<_>>();
    let events = ids
        .iter()
        .map(|id| IncomingEvent {
            external_event_id: Some(id),
            business_keys: Default::default(),
            source: "mcp:fixture",
            event_name: "fixture.changed",
            subject: None,
            group_key: Some("fixture"),
            wake_class: WakeClass::Immediate,
            summary: id,
            provenance: &serde_json::Value::Null,
            occurred_at: now,
            payload: None,
        })
        .collect::<Vec<_>>();
    inbox
        .activate_and_ingest_batch(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "fixture",
                generation: subscription.binding.generation,
            },
            &events,
            BatchProgress::default(),
            now,
        )
        .unwrap();
    let [due]: [holon_inbox::DueWake; 1] =
        inbox.list_due_agent_wakes(now).unwrap().try_into().unwrap();
    let batch = crate::types::InboxWakeBatch {
        instance: due.instance.clone(),
        after: due.after_position,
        through: due.through_position,
        accepted_at: now,
        attempts: 0,
        retry_at: None,
    };
    assert_eq!(
        runtime.submit_inbox_wake("default", batch).await.unwrap(),
        WakeDisposition::Coalesced
    );
    inbox
        .mark_wake_discharged("default", due.through_position, now)
        .unwrap();
    assert!(inbox.list_due_agent_wakes(now).unwrap().is_empty());
    assert!(active_waits().is_empty());
    assert!(runtime
        .agent_state()
        .await
        .unwrap()
        .pending_inbox_wake()
        .is_some());
    if ack > 0 {
        assert_eq!(
            inbox.ack_through("default", ack, now).unwrap(),
            ack as usize
        );
        clock.advance(std::time::Duration::from_secs(101));
    }
    let status = inbox.agent_status("default").unwrap();
    assert_eq!(
        (
            status.head_position,
            status.discharged_position,
            status.unread_count
        ),
        (total, total, total - ack)
    );
    provider.release.notify_one();
    if ack == total {
        tokio::time::timeout(deadline, async {
            while !runtime
                .all_events()
                .unwrap()
                .iter()
                .any(|e| e.kind == "wake_hint_dropped_stale")
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("stale wake was not settled");
        assert!(!runtime.maybe_emit_pending_system_tick(None).await.unwrap());
        assert_eq!(
            runtime
                .all_events()
                .unwrap()
                .iter()
                .filter(|e| e.kind == "wake_hint_dropped_stale")
                .count(),
            1
        );
        assert_eq!(runtime.storage().read_recent_turns(10).unwrap().len(), 1);
        assert!(inbox
            .read_entries("default", ReadQuery::default(), now)
            .unwrap()
            .entries
            .is_empty());
        assert!(runtime
            .all_messages()
            .unwrap()
            .iter()
            .all(|m| m.kind != MessageKind::SystemTick));
        assert_eq!(active_waits().len(), 1);
        task.abort();
        return;
    }
    tokio::select! {
        wake = tokio::time::timeout(deadline, provider.woke.notified()) => {
            wake.expect("the retained hint did not wake the next turn");
        }
        result = &mut task => panic!("runtime exited before the wake turn: {result:?}"),
    }

    let waits = active_waits();
    assert_eq!(waits.len(), 1);
    assert_eq!(
        waits[0].work_item_id.as_deref(),
        Some(work_item.id.as_str())
    );
    assert_eq!(waits[0].waiting_for, "waiting for subscription test");
    let turn = runtime
        .storage()
        .read_turn_by_id(&first_turn)
        .unwrap()
        .unwrap();
    assert!(turn.waiting_condition_ids.contains(&waits[0].id));
    assert_eq!(turn.produced_brief_ids.len(), usize::from(final_report));
    if let Some(brief_id) = turn.produced_brief_ids.first() {
        let brief = runtime
            .storage()
            .read_brief_by_id(brief_id)
            .unwrap()
            .unwrap();
        assert_eq!(brief.kind, BriefKind::Result);
        assert_eq!(brief.text, "The external wait is ready.");
    }
    assert!(runtime
        .agent_state()
        .await
        .unwrap()
        .pending_inbox_wake()
        .is_none());
    assert_eq!(
        runtime
            .all_messages()
            .unwrap()
            .iter()
            .filter(|message| message.kind == MessageKind::SystemTick
                && message.metadata.as_ref().is_some_and(|metadata| {
                    metadata["wake_hint"]["source"] == "inbox_wake_bridge"
                }))
            .count(),
        1
    );
    let tick = runtime
        .all_messages()
        .unwrap()
        .into_iter()
        .find(|m| m.kind == MessageKind::SystemTick)
        .unwrap();
    let hint = &tick.metadata.unwrap()["wake_hint"];
    assert!(hint["reason"]
        .as_str()
        .unwrap()
        .contains(&format!("{} unacknowledged", total - ack)));
    assert!(hint["body"]
        .to_string()
        .contains(&format!("fixture-{total}")));
    assert_eq!(runtime.storage().read_recent_turns(10).unwrap().len(), 2);
    let unread = inbox
        .read_entries("default", ReadQuery::default(), now)
        .unwrap();
    assert_eq!(
        unread.entries.iter().map(|e| e.count).sum::<u64>(),
        total - ack
    );
    assert!(unread.entries[0].latest.acked_at.is_none());
    assert_eq!(
        inbox
            .ack_through("default", due.through_position, now)
            .unwrap(),
        (total - ack) as usize
    );
    let events = runtime.all_events().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "system_tick_emitted")
            .count(),
        1
    );
    assert!(!events
        .iter()
        .any(|event| event.kind == "scheduler_stale_run_projection_recovered"));
    task.abort();
}

#[tokio::test]
async fn inbox_wake_all_acked_before_idle_drops_position_213() {
    inbox_wake_during_wait(false, 0, 213, 213).await;
}

#[tokio::test]
async fn inbox_wake_partial_ack_rebuilds_preview() {
    inbox_wake_during_wait(false, 0, 3, 1).await;
}

#[tokio::test]
async fn inbox_hint_before_silent_wait_reaches_next_turn() {
    inbox_hint_during_wait(false, 0).await;
}

#[tokio::test]
async fn inbox_hint_before_final_wait_reaches_next_turn() {
    inbox_hint_during_wait(true, 0).await;
}

#[tokio::test]
async fn inbox_hint_during_final_wait_report_reaches_next_turn() {
    inbox_hint_during_wait(true, 1).await;
}

async fn run_wait_for_final_report_test(
    scenario: WaitForFinalReportScenario,
    silent_progress: Option<bool>,
    work_item_owned: bool,
) {
    run_wait_for_final_report_test_with_compaction(
        scenario,
        silent_progress,
        work_item_owned,
        None,
    )
    .await;
}

async fn run_wait_for_final_report_test_with_compaction(
    scenario: WaitForFinalReportScenario,
    silent_progress: Option<bool>,
    work_item_owned: bool,
    checkpoint_output: Option<ReportCheckpointOutput>,
) {
    let force_compaction = checkpoint_output.is_some();
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(WaitForFinalReportProvider {
        calls: Mutex::new(0),
        scenario,
        silent_progress,
        report_path: workspace.path().join("wait-report-cleanup.txt"),
        report_runtime: Mutex::new(None),
        saw_settlement_error_follow_up: Mutex::new(false),
        settlement_result_count: Mutex::new(0),
        settlement_timer: Mutex::new(None),
        round1_tools: Mutex::new(None),
    });
    let compaction_provider = Arc::new(ReportCompactionProvider {
        inner: provider.clone(),
        checkpoint_output: checkpoint_output.unwrap_or(ReportCheckpointOutput::Text),
        checkpoint_calls: Mutex::new(0),
        response_calls: Mutex::new(0),
    });
    let runtime_provider: Arc<dyn AgentProvider> = if force_compaction {
        compaction_provider.clone()
    } else {
        provider.clone()
    };
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        runtime_provider,
        "default".into(),
        if force_compaction {
            report_compaction_context_config(&workspace)
        } else {
            ContextConfig {
                prompt_budget_estimated_tokens: 65536,
                compaction_trigger_estimated_tokens: 65536,
                turn_projection_budget_ratio: 1.0,
                compaction_keep_recent_estimated_tokens: 2048,
                ..context_config()
            }
        },
    )
    .unwrap();
    runtime
        .update_agent_state(|state| {
            state.active_workspace_entry = None;
            Ok(())
        })
        .await
        .unwrap();
    *provider.report_runtime.lock().await = Some(runtime.clone());
    if scenario == WaitForFinalReportScenario::SettlementErrorRecovery {
        let timer = runtime
            .schedule_timer(60_000, None, Some("final settlement race".into()))
            .await
            .unwrap();
        *provider.settlement_timer.lock().await = Some((runtime.clone(), timer.id));
    }
    let work_item = if work_item_owned {
        Some(
            runtime
                .create_work_item("owned wait".into(), None, None, Vec::new())
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let expected_work_item_id = work_item.as_ref().map(|record| record.id.clone());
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
            // A new reference makes generic message bookkeeping update the WorkItem.
            text: "wait for https://github.com/holon-run/holon/pull/3016".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = work_item.as_ref().map(|record| record.id.clone());
    assert!(!crate::work_item_refs::message_work_refs(&message).is_empty());
    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message.clone()).await.unwrap();
    let settled = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let wait_registered = !runtime
                .storage()
                .active_wait_conditions_for_agent("default")
                .unwrap()
                .is_empty();
            let settlement_error_recovered = scenario
                == WaitForFinalReportScenario::SettlementErrorRecovery
                && provider.call_count().await >= 3;
            if wait_registered || settlement_error_recovered {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before final WaitFor settlement: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    if settled.is_err() {
        panic!(
            "timed out waiting for final WaitFor settlement; calls={}; state={:#?}; events={:#?}",
            provider.call_count().await,
            runtime.agent_state().await.unwrap(),
            runtime.storage().read_recent_events(50).unwrap()
        );
    }
    runtime_task.abort();
    *provider.report_runtime.lock().await = None;
    if force_compaction {
        let _ = checkpoint_output;
        assert_eq!(
            *compaction_provider.checkpoint_calls.lock().await,
            0,
            "synchronous private checkpoint round is retired and must not be requested"
        );
        let events = runtime.storage().read_recent_events(200).unwrap();
        assert!(
            events.iter().any(|event| {
                event.kind == "turn_local_compaction_applied" && event.data["cut_advanced"] == true
            }),
            "forced compaction must advance ActiveCompactionCut without extra checkpoint rounds"
        );
        assert!(!events.iter().any(|event| {
            event.kind == "assistant_round_recorded"
                && event.data["round_purpose"] == "runtime_checkpoint"
        }));
        assert!(!events
            .iter()
            .any(|event| event.kind == "turn_local_checkpoint_resume_requested"));
    }

    if scenario == WaitForFinalReportScenario::SettlementErrorRecovery {
        assert_eq!(provider.call_count().await, 3);
        assert!(*provider.saw_settlement_error_follow_up.lock().await);
        assert_eq!(
            *provider.settlement_result_count.lock().await,
            1,
            "only the original deferred result may remain; final settlement errors must not inject a second tool result"
        );
        let events = runtime.storage().read_recent_events(100).unwrap();
        assert!(events
            .iter()
            .any(|event| event.kind == "wait_report_error_follow_up_injected"));
        let transcript = runtime.storage().read_recent_transcript(50).unwrap();
        assert!(transcript.iter().any(|entry| {
            entry.kind == TranscriptEntryKind::ContinuationPrompt
                && entry.data["reason"] == "wait_report_error_follow_up"
        }));
        return;
    }

    if scenario == WaitForFinalReportScenario::Direct || silent_progress.is_some() {
        let waits = runtime
            .storage()
            .active_wait_conditions_for_agent("default")
            .unwrap();
        assert_eq!(waits.len(), 1);
        assert_eq!(waits[0].kind, WaitConditionKind::External);
        assert_eq!(waits[0].waiting_for, "waiting for external signal");
        let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
        let tool = tools
            .iter()
            .find(|tool| tool.tool_name == "WaitFor")
            .unwrap();
        let result = &tool.output["envelope"]["result"];
        assert_eq!(result["wake_resolution"], "default_external");
        assert_eq!(result["reason_resolution"], "generated");
    }

    if let Some(original) = work_item {
        let updated = runtime
            .storage()
            .latest_work_item(&original.id)
            .unwrap()
            .unwrap();
        let waiting = runtime
            .storage()
            .active_wait_conditions_for_agent("default")
            .unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(
            waiting[0].work_item_id.as_deref(),
            Some(original.id.as_str())
        );
        assert_eq!(updated.revision, original.revision + 1);
        assert!(updated.blocked_by.is_none());
        let events = runtime.storage().read_recent_events(100).unwrap();
        assert!(
            events
                .iter()
                .all(|event| event.kind != "work_item_refs_updated"),
            "prepared wait must not run generic WorkItem writes before its atomic commit"
        );
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&message.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Processed
        );
    }

    assert_eq!(
        provider.call_count().await,
        match silent_progress {
            Some(false) => 1,
            Some(true) => 2,
            None if scenario == WaitForFinalReportScenario::NestedLifecycleCorrective => 3,
            None if scenario == WaitForFinalReportScenario::CleanupTools => 7,
            None if scenario == WaitForFinalReportScenario::SettlementErrorRecovery => 3,
            None => 2,
        }
    );
    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    if silent_progress.is_some() {
        assert!(
            briefs.is_empty(),
            "silent waits must not promote progress to a brief"
        );
        let turn = runtime
            .storage()
            .read_recent_turns(1)
            .unwrap()
            .pop()
            .unwrap();
        assert!(turn.produced_brief_ids.is_empty());
        assert_eq!(
            turn.terminal.unwrap().no_brief_reason,
            Some(TurnNoBriefReason::ToolOnlyWait)
        );
        return;
    }
    let brief = briefs
        .iter()
        .find(|brief| {
            brief.kind == BriefKind::Result
                && brief.text == "Waiting for final verification; I will resume when it changes."
        })
        .expect("final WaitFor should atomically publish its result brief");
    let mut turns = runtime.storage().read_recent_turns(10).unwrap();
    assert_eq!(
        turns.len(),
        1,
        "the wait must have exactly one terminal turn"
    );
    let turn = turns.pop().expect("final WaitFor terminal turn");
    assert_eq!(brief.turn_id.as_deref(), Some(turn.turn_id.as_str()));
    assert_eq!(brief.workspace_id, "agent_home:default");
    assert_eq!(brief.work_item_id, expected_work_item_id);
    assert!(brief.finalizes_assistant_round_id.is_some());
    let brief_created_events = runtime
        .storage()
        .read_recent_events(100)
        .unwrap()
        .into_iter()
        .filter(|event| {
            event.kind == "brief_created"
                && event
                    .data
                    .get("brief_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(brief.id.as_str())
        })
        .collect::<Vec<_>>();
    assert_eq!(brief_created_events.len(), 1);
    assert_eq!(
        brief.created_event_seq,
        Some(brief_created_events[0].event_seq)
    );
    let conversation = runtime
        .inner
        .runtime_db
        .conversation()
        .summary_page("default", 10, None, None)
        .unwrap();
    let conversation_turn = conversation
        .turns
        .iter()
        .find(|candidate| candidate.turn_id == turn.turn_id)
        .expect("conversation should expose final WaitFor turn");
    assert!(conversation_turn.brief_ids.contains(&brief.id));
    assert_eq!(
        conversation_turn.result,
        crate::domain::conversation::ResultState::Available
    );
    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    let wait_tool = tools
        .iter()
        .find(|tool| tool.tool_name == "WaitFor")
        .expect("final WaitFor should atomically persist successful tool evidence");
    assert_eq!(wait_tool.status, crate::types::ToolExecutionStatus::Success);
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool.tool_name == "WaitFor")
            .count(),
        1,
        "the report must commit exactly one wait tool result"
    );
    assert_eq!(
        briefs
            .iter()
            .filter(|brief| brief.kind == BriefKind::Result)
            .count(),
        1,
        "text accompanying cleanup tools must not publish an early result brief"
    );
    match scenario {
        WaitForFinalReportScenario::NestedLifecycleCorrective => {
            assert_eq!(tools.len(), 1, "recursive lifecycle tools must not execute");
            let waits = runtime
                .storage()
                .active_wait_conditions_for_agent("default")
                .unwrap();
            assert_eq!(waits.len(), 1);
            assert_eq!(waits[0].kind, WaitConditionKind::External);
        }
        WaitForFinalReportScenario::CleanupTools => {
            assert_eq!(
                tools
                    .iter()
                    .filter(|tool| tool.tool_name == "ExecCommand")
                    .count(),
                5
            );
            assert_eq!(
                tools
                    .iter()
                    .filter(|tool| tool.tool_name == "ApplyPatch")
                    .count(),
                1
            );
            assert!(tools
                .iter()
                .all(|tool| tool.status == ToolExecutionStatus::Success));
            assert!(!provider.report_path.exists());
            let events = runtime.storage().read_recent_events(200).unwrap();
            assert!(events
                .iter()
                .all(|event| event.kind != "report_fallback_notice_injected"));
        }
        WaitForFinalReportScenario::Direct => assert!(
            tools.iter().all(|tool| tool.tool_name != "GetAgent"),
            "the direct report path should not execute extra tools"
        ),
        WaitForFinalReportScenario::SettlementErrorRecovery => {
            unreachable!("settlement error recovery returns before successful wait assertions")
        }
    }
    assert!(turn.produced_brief_ids.contains(&brief.id));
    assert!(turn.tool_execution_ids.contains(&wait_tool.id));
    assert_eq!(turn.waiting_condition_ids.len(), 1);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&message.id)
            .unwrap()
            .expect("queue entry")
            .status,
        QueueEntryStatus::Processed
    );
}

#[tokio::test]
async fn wait_for_final_report_commits_brief_wait_tool_and_turn_atomically() {
    run_wait_for_final_report_test(WaitForFinalReportScenario::Direct, None, false).await;
}

#[tokio::test]
async fn wait_for_final_report_rejects_nested_lifecycle_tools_without_executing_them() {
    run_wait_for_final_report_test(
        WaitForFinalReportScenario::NestedLifecycleCorrective,
        None,
        false,
    )
    .await;
}

#[tokio::test]
async fn wait_for_final_report_allows_five_cleanup_tool_rounds_before_final_text() {
    run_wait_for_final_report_test(WaitForFinalReportScenario::CleanupTools, None, false).await;
}

#[tokio::test]
async fn wait_for_final_report_survives_private_compaction_before_final_text() {
    run_wait_for_final_report_test_with_compaction(
        WaitForFinalReportScenario::CleanupTools,
        None,
        false,
        Some(ReportCheckpointOutput::Text),
    )
    .await;
}

#[tokio::test]
async fn wait_for_final_report_survives_empty_private_compaction() {
    run_wait_for_final_report_test_with_compaction(
        WaitForFinalReportScenario::CleanupTools,
        None,
        false,
        Some(ReportCheckpointOutput::Empty),
    )
    .await;
}

#[tokio::test]
async fn wait_for_final_report_survives_reasoning_only_private_compaction() {
    run_wait_for_final_report_test_with_compaction(
        WaitForFinalReportScenario::CleanupTools,
        None,
        false,
        Some(ReportCheckpointOutput::ReasoningOnly),
    )
    .await;
}

#[tokio::test]
async fn wait_for_final_settlement_error_uses_text_follow_up_without_duplicate_tool_result() {
    run_wait_for_final_report_test(
        WaitForFinalReportScenario::SettlementErrorRecovery,
        None,
        false,
    )
    .await;
}

#[tokio::test]
async fn wait_for_silent_does_not_publish_same_round_text() {
    run_wait_for_final_report_test(WaitForFinalReportScenario::Direct, Some(false), false).await;
}

#[tokio::test]
async fn wait_for_silent_does_not_publish_prior_round_text() {
    run_wait_for_final_report_test(WaitForFinalReportScenario::Direct, Some(true), false).await;
}

#[tokio::test]
async fn work_item_wait_for_final_skips_precommit_message_bookkeeping() {
    run_wait_for_final_report_test(WaitForFinalReportScenario::Direct, None, true).await;
}

#[tokio::test]
async fn work_item_wait_for_silent_skips_precommit_message_bookkeeping() {
    run_wait_for_final_report_test(WaitForFinalReportScenario::Direct, Some(true), true).await;
}

struct PickThenSilentOperatorWaitProvider {
    calls: Mutex<usize>,
    target_work_item_id: Arc<std::sync::Mutex<Option<String>>>,
}

#[async_trait]
impl AgentProvider for PickThenSilentOperatorWaitProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        assert!(
            *calls <= 2,
            "silent operator wait should settle the turn quickly"
        );
        if *calls == 1 {
            let work_item_id = self
                .target_work_item_id
                .lock()
                .expect("target work item lock")
                .clone()
                .expect("target work item id must be set before the turn");
            return Ok(ProviderTurnResponse {
                normalized_token_usage: None,
                blocks: vec![
                    ModelBlock::Text {
                        text: "Focusing the WorkItem before waiting.".into(),
                    },
                    ModelBlock::ToolUse {
                        id: "pick-before-silent-wait".into(),
                        name: "PickWorkItem".into(),
                        input: serde_json::json!({
                            "work_item_id": work_item_id,
                            "reason": "focus the item before waiting for operator input",
                        }),
                        kind: crate::provider::ModelToolCallKind::Function,
                        provider_data: None,
                    },
                    ModelBlock::ToolUse {
                        id: "silent-operator-wait".into(),
                        name: "WaitFor".into(),
                        input: serde_json::json!({
                            "reason": "await the operator decision on the focused item",
                            "wake": "operator_input",
                            "delivery": "silent",
                        }),
                        kind: crate::provider::ModelToolCallKind::Function,
                        provider_data: None,
                    },
                ],
                stop_reason: Some("tool_use".into()),
                input_tokens: 10,
                output_tokens: 10,
                cache_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            });
        }
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: vec![ModelBlock::Text {
                text: "Waiting for the operator decision.".into(),
            }],
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

#[tokio::test]
async fn work_item_silent_operator_wait_releases_current_focus_at_settlement() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(PickThenSilentOperatorWaitProvider {
        calls: Mutex::new(0),
        target_work_item_id: Arc::new(std::sync::Mutex::new(None)),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work = runtime
        .create_work_item("silent operator wait focus".into(), None, None, Vec::new())
        .await
        .unwrap();
    *provider
        .target_work_item_id
        .lock()
        .expect("target work item lock") = Some(work.id.clone());
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "focus the item and wait silently for operator input".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    let runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message.clone()).await.unwrap();
    let settled = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if !runtime
                .storage()
                .active_wait_conditions_for_agent("default")
                .unwrap()
                .is_empty()
            {
                break;
            }
            if runtime_task.is_finished() {
                panic!("runtime exited before silent operator wait settlement");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        settled.is_ok(),
        "timed out waiting for silent wait settlement"
    );
    runtime_task.abort();

    let state = runtime.agent_state().await.unwrap();
    assert!(
        state.current_work_item_id.is_none(),
        "served agent state must release current focus after the silent operator wait; got {:?}",
        state.current_work_item_id
    );
    assert!(
        state.current_turn_work_item_id.is_none(),
        "served agent state must release the turn work item binding after the wait"
    );
    let latest = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .expect("durable agent state row");
    assert!(
        latest.current_work_item_id.is_none(),
        "durable agent state must record the focus release; got {:?}",
        latest.current_work_item_id
    );
    let projection = runtime.storage().work_queue_prompt_projection().unwrap();
    assert!(
        projection.current.is_none(),
        "prompt projection must not keep the waiting item current"
    );
    let waiting = runtime
        .storage()
        .active_wait_conditions_for_agent("default")
        .unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].work_item_id.as_deref(), Some(work.id.as_str()));
    let events = runtime.storage().read_recent_events(50).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "work_item_focus_released"
            && event.data["work_item_id"].as_str() == Some(work.id.as_str())
    }));
}

#[tokio::test]
async fn wait_for_final_report_abandonment_leaves_no_partial_wait_or_result_brief() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(AbandonWaitForFinalReportProvider {
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig {
            compaction_keep_recent_estimated_tokens: 2048,
            ..continuation_ready_context_config(&workspace, 32768)
        },
    )
    .unwrap();
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "attempt a final wait report".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let state = runtime.agent_state().await.unwrap();
            if *provider.calls.lock().await >= 3 && state.current_run_id.is_none() {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before abandoned WaitFor recovery: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for abandoned WaitFor recovery");
    runtime_task.abort();

    assert_eq!(*provider.calls.lock().await, 3);
    assert!(runtime
        .storage()
        .active_wait_conditions_for_agent("default")
        .unwrap()
        .is_empty());
    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].tool_name, "WaitFor");
    assert_eq!(
        tools[0].status,
        crate::types::ToolExecutionStatus::Interrupted
    );
    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    assert!(briefs.iter().any(|brief| brief.kind == BriefKind::Failure));
    assert!(briefs.iter().all(|brief| brief.kind != BriefKind::Result));
}

#[tokio::test]
async fn disallowed_tool_call_is_auditable_and_continuation_stays_valid() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(DisallowedToolThenTextProvider {
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_ready_context_config(&workspace, 1_000),
    )
    .unwrap();
    let bus = crate::storage::EventBus::new(128);
    runtime.storage().enable_event_bus(bus.clone()).unwrap();
    let mut notifications = bus.subscribe();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.final_text, "Recovered after unavailable tool.");
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert_eq!(*provider.calls.lock().await, 2);
    assert_eq!(
        runtime
            .storage()
            .read_recent_tool_executions(10)
            .unwrap()
            .len(),
        1
    );

    let events = runtime.storage().read_recent_events(20).unwrap();
    let failure_event = events
        .iter()
        .find(|event| event.kind == "tool_execution_failed")
        .expect("missing tool_execution_failed event");
    assert_eq!(failure_event.data["tool_name"].as_str(), Some("CreateTask"));
    assert_eq!(
        failure_event.data["reason"].as_str(),
        Some("tool_not_exposed_for_round")
    );
    assert_eq!(
        failure_event.data["error_kind"].as_str(),
        Some("tool_not_exposed_for_round")
    );
    assert_eq!(failure_event.data["agent_id"].as_str(), Some("default"));
    assert_eq!(failure_event.data["status"].as_str(), Some("error"));
    assert_eq!(failure_event.data["duration_ms"].as_u64(), Some(0));
    assert_eq!(
        failure_event.data["summary"].as_str(),
        Some("Failed: CreateTask not exposed for round")
    );
    assert_eq!(failure_event.data["tool_error"]["domain"].as_str(), None);
    let tool_execution_id = failure_event.data["tool_execution_id"]
        .as_str()
        .expect("tool execution id");
    let canonical = runtime
        .storage()
        .read_tool_execution_by_id(tool_execution_id)
        .unwrap()
        .expect("canonical tool execution");
    assert_eq!(
        canonical.output["tool_error"]["kind"],
        "tool_not_exposed_for_round"
    );

    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    assert_eq!(
        transcript
            .iter()
            .filter(|entry| entry.kind == TranscriptEntryKind::AssistantRound)
            .count(),
        2
    );
    let tool_results = transcript
        .iter()
        .find(|entry| entry.kind == TranscriptEntryKind::ToolResults)
        .expect("missing tool results transcript");
    // New format uses refs with tool_call_id
    let refs = tool_results
        .data
        .get("refs")
        .and_then(|v| v.as_array())
        .expect("missing refs array in new format");
    assert_eq!(refs.len(), 1);
    assert_eq!(
        refs[0].get("tool_call_id").and_then(|v| v.as_str()),
        Some("legacy-task")
    );
    assert_eq!(
        refs[0].get("is_error").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_original_turn_audit_notifications(
        &runtime,
        &mut notifications,
        &["tool_execution_failed"],
    );
}

#[tokio::test]
async fn max_output_mutation_tool_call_is_rejected_without_side_effects() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(MaxOutputMutationToolProvider {
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens: 65_536,
            ..context_config()
        },
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert_eq!(
        outcome.final_text,
        "Recovered after rejected truncated mutation."
    );
    assert_eq!(*provider.calls.lock().await, 2);
    assert!(
        !workspace.path().join("app.txt").exists(),
        "ApplyPatch must not execute when the provider stopped at max_output_tokens"
    );
    assert_eq!(
        runtime
            .storage()
            .read_recent_tool_executions(10)
            .unwrap()
            .len(),
        0
    );

    let events = runtime.storage().read_recent_events(20).unwrap();
    let rejection_event = events
        .iter()
        .find(|event| event.kind == "truncated_mutation_tool_call_rejected")
        .expect("missing truncated_mutation_tool_call_rejected event");
    assert_eq!(
        rejection_event.data["tool_call_id"].as_str(),
        Some("truncated-patch")
    );
    assert_eq!(
        rejection_event.data["tool_name"].as_str(),
        Some("ApplyPatch")
    );
    assert_eq!(
        rejection_event.data["error_kind"].as_str(),
        Some("truncated_mutation_tool_call")
    );

    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    let tool_results = transcript
        .iter()
        .find(|entry| entry.kind == TranscriptEntryKind::ToolResults)
        .expect("missing tool results transcript");
    // New format uses refs with provider_visible_text
    let refs = tool_results
        .data
        .get("refs")
        .and_then(|v| v.as_array())
        .expect("missing refs array in new format");
    assert_eq!(refs.len(), 1);
    let content = refs[0]
        .get("provider_visible_text")
        .and_then(|v| v.as_str())
        .expect("tool result content");
    let receipt: serde_json::Value = serde_json::from_str(content).expect("tool error receipt");
    assert_eq!(receipt["ok"], false);
    assert_eq!(receipt["tool_name"], "ApplyPatch");
    assert_eq!(receipt["kind"], "truncated_mutation_tool_call");
    assert_eq!(receipt["retryable"], true);
    assert!(content.contains("truncated_mutation_tool_call"));
    assert!(content.contains("max_tokens"));
    assert!(content.contains("was not executed"));
    assert!(content.contains("do not resend the same huge patch unchanged"));
    assert!(content.contains("complete smaller patch"));
    assert!(content.contains("bounded ExecCommand/scripted rewrite"));
    assert!(content.contains("Inspect only the necessary context"));
    assert!(!content.contains("inspect the target file before retrying"));
    assert!(content.len() < 800);
}

#[tokio::test]
async fn detached_runtime_provider_request_still_exposes_agent_tools() {
    let dir = tempdir().unwrap();
    let provider = Arc::new(ToolCaptureProvider {
        requests: Mutex::new(Vec::new()),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        InitialWorkspaceBinding::Detached,
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert!(outcome.final_text.contains("captured tool set"));
    let requests = provider.requests.lock().await;
    let tool_names = requests.last().expect("provider request should exist");
    assert!(
        tool_names.iter().any(|name| name == "SendAgentMessage")
            && tool_names.iter().any(|name| name == "InvokeAgent"),
        "detached runtime should still expose model-visible agent tools to provider requests: {tool_names:?}"
    );
    assert!(!tool_names.iter().any(|name| name == "SpawnAgent"));
}

#[tokio::test]
async fn turn_local_compaction_rewrites_older_rounds_into_runtime_recap() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(TurnLocalCompactionProbeProvider {
        calls: Mutex::new(0),
        requests: Mutex::new(Vec::new()),
    });
    let available_tools = crate::tool::dispatch::filter_model_tool_specs_for_policy(
        crate::tool::ToolRegistry::new(workspace.path().to_path_buf())
            .tool_specs_with_families()
            .unwrap(),
        |family| AgentProfilePreset::PublicNamed.allows_tool_capability_family(family),
    )
    .into_iter()
    .filter(|tool| tool.name != crate::tool::names::X_SEARCH)
    .collect::<Vec<_>>();
    let continuation_effective_budget = 1_000;
    let prompt_budget_estimated_tokens = turn::estimate_tool_specs_tokens(&available_tools)
        + turn::CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
        + continuation_effective_budget;
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens,
            compaction_keep_recent_estimated_tokens: 180,
            turn_projection_budget_ratio: 1.0,
            turn_projection_min_budget: 0,
            turn_projection_max_budget: prompt_budget_estimated_tokens,
            callback_base_url: String::new(),
            ..context_config()
        },
    )
    .unwrap();

    let mut prompt = test_effective_prompt();
    prompt.system_sections = vec![PromptSection {
        layout: holon_context::PromptLayout::SharedPrefix,
        name: "stable_system".into(),
        id: "stable_system".into(),
        content: "Keep runtime boundaries explicit.".into(),
        stability: PromptStability::Stable,
    }];
    prompt.context_sections = vec![PromptSection {
        layout: holon_context::PromptLayout::ScopedSuffix,
        name: "active_context".into(),
        id: "active_context".into(),
        content: "Preserve Anthropic prompt cache anchors across continuations.".into(),
        stability: PromptStability::AgentScoped,
    }];
    prompt.rendered_system_prompt = prompt
        .system_sections
        .iter()
        .map(render_section)
        .collect::<Vec<_>>()
        .join("\n\n");
    prompt.rendered_context_attachment = prompt
        .context_sections
        .iter()
        .map(render_section)
        .collect::<Vec<_>>()
        .join("\n\n");

    let before_turn_event_seq = runtime.storage().latest_event_seq().unwrap().unwrap_or(0);
    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            prompt,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert_eq!(outcome.final_text, "Finished after compacted continuation.");
    assert!(outcome.final_text_source_assistant_round_id.is_some());
    assert!(outcome.terminal.checkpoint.is_none());
    assert_eq!(outcome.terminal.no_brief_reason, None);
    assert_eq!(*provider.calls.lock().await, 4);

    let requests = provider.requests.lock().await;
    let continuation_request = requests.get(3).expect("missing round 4 request");
    let first_tool_schema = serde_json::to_value(&requests[0].tools).unwrap();
    assert!(
        requests
            .iter()
            .all(|request| serde_json::to_value(&request.tools).unwrap() == first_tool_schema),
        "resolved route tool order and schema must remain stable across rounds"
    );
    let initial_system_blocks = &requests[0].prompt_frame.system_blocks;
    assert_eq!(initial_system_blocks.len(), 1);
    assert!(initial_system_blocks[0].cache_breakpoint);
    assert!(
        requests
            .iter()
            .all(|request| &request.prompt_frame.system_blocks == initial_system_blocks),
        "shared system bytes and cache markers must survive every continuation"
    );
    let cache = continuation_request
        .prompt_frame
        .cache
        .as_ref()
        .expect("continuation request should retain prompt cache identity");
    assert_eq!(cache.prompt_cache_key, "default");
    assert!(
        continuation_request
            .prompt_frame
            .system_blocks
            .iter()
            .any(|block| block.cache_breakpoint),
        "continuation request should retain cacheable system anchors"
    );
    let context_blocks = continuation_request
        .conversation
        .first()
        .and_then(|message| match message {
            ConversationMessage::UserBlocks(blocks) => Some(blocks),
            _ => None,
        })
        .expect("continuation request should retain structured context blocks");
    assert!(
        context_blocks.iter().any(|block| block.cache_breakpoint),
        "continuation request should retain cacheable context anchors"
    );
    let serialized_conversation = format!("{:?}", continuation_request.conversation);
    // The six-round fixture checks both lineage at turn start and later checkpoint
    // events. Read everything emitted by this run, not a trailing event window.
    let events = runtime
        .storage()
        .read_event_page_matching(
            None,
            Some(before_turn_event_seq),
            usize::MAX,
            crate::storage::EventLogPageOrder::Asc,
            |_| true,
        )
        .unwrap()
        .events;
    let lineage_event = events
        .iter()
        .find(|event| event.kind == "lineage_selected")
        .expect("missing lineage_selected");
    assert_eq!(
        lineage_event.data["tool_capability_projection"]["pruning"].as_str(),
        Some("none")
    );
    assert!(
        lineage_event.data["tool_capability_projection"]["schema_fingerprint"]
            .as_str()
            .is_some_and(|value| value.starts_with("sha256:"))
    );
    let round_four_event = events
        .iter()
        .find(|event| {
            event.kind == "provider_round_completed" && event.data["round"].as_u64() == Some(4)
        })
        .expect("missing round 4 provider completion event");
    assert_eq!(
        round_four_event.data["prompt_cache_key"].as_str(),
        Some("default")
    );
    assert_eq!(round_four_event.data["compression_epoch"].as_u64(), Some(0));
    let transcript = runtime.storage().read_recent_transcript(20).unwrap();
    let round_four_assistant = transcript
        .iter()
        .find(|entry| entry.kind == TranscriptEntryKind::AssistantRound && entry.round == Some(4))
        .expect("missing round 4 assistant transcript");
    assert_eq!(
        round_four_assistant.data["prompt_cache_key"].as_str(),
        Some("default")
    );
    let compaction_event = events
        .iter()
        .find(|event| {
            event.kind == "turn_local_compaction_applied" && event.data["cut_advanced"] == true
        })
        .expect("missing turn_local_compaction_applied event");
    assert!(
        !serialized_conversation.contains("first-round-output-should-not-stay-exact"),
        "older exact tool output should not survive after compaction: {serialized_conversation}"
    );
    let recap = continuation_request
        .conversation
        .iter()
        .find_map(|message| match message {
            ConversationMessage::UserText(text)
                if text.contains("Turn-local recap for older completed rounds") =>
            {
                Some(text.clone())
            }
            _ => None,
        })
        .expect("missing deterministic recap after compaction");
    assert!(recap.contains("Round 1"), "unexpected recap: {recap}");
    assert!(
        recap.contains("ExecCommand completed exit_status=0")
            || recap.contains("ExecCommand promoted_to_task"),
        "unexpected recap: {recap}"
    );
    assert!(!recap.contains("first-round-output-should-not-stay-exact"));
    assert!(serialized_conversation.contains("third-round-output-should-remain-exact"));
    assert!(
        compaction_event.data["compacted_rounds"]
            .as_u64()
            .unwrap_or_default()
            >= 1
    );
    assert_eq!(compaction_event.data["compaction_epoch"].as_u64(), Some(1));
    assert_eq!(
        compaction_event.data["trigger_reason"].as_str(),
        Some("estimated_tokens_exceeded_trigger")
    );
    let compaction_round = compaction_event.data["round"]
        .as_u64()
        .expect("compaction event round");
    let compaction_round_event = events
        .iter()
        .find(|event| {
            event.kind == "provider_round_completed"
                && event.data["round"].as_u64() == Some(compaction_round)
        })
        .expect("missing provider_round_completed for compaction round");
    assert_eq!(
        compaction_round_event.data["turn_local_compaction"]["compaction_epoch"].as_u64(),
        Some(1)
    );
    assert_eq!(
        compaction_round_event.data["turn_local_compaction"]["compacted_rounds"],
        compaction_event.data["compacted_rounds"]
    );
    assert!(!events.iter().any(|event| {
        event.kind == "turn_local_checkpoint_requested"
            || event.kind == "turn_local_checkpoint_recorded"
            || event.kind == "turn_local_checkpoint_resume_requested"
            || event.kind == "checkpoint_operator_delivery_retry"
    }));
    assert!(!events.iter().any(|event| {
        event.kind == "assistant_round_recorded"
            && event.data["round_purpose"].as_str() == Some("runtime_checkpoint")
    }));
    assert!(
        !continuation_request.conversation.iter().any(|message| {
            matches!(
                message,
                ConversationMessage::UserText(text) if text.contains("progress checkpoint request")
            )
        }),
        "retired synchronous progress checkpoint prompt must not be injected"
    );
}

#[tokio::test]
async fn turn_local_compaction_fails_fast_when_baseline_exceeds_budget() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(BaselineOverBudgetProbeProvider {
        calls: Mutex::new(0),
    });
    let available_tools = crate::tool::dispatch::filter_model_tool_specs_for_policy(
        crate::tool::ToolRegistry::new(workspace.path().to_path_buf())
            .tool_specs_with_families()
            .unwrap(),
        |family| AgentProfilePreset::PublicNamed.allows_tool_capability_family(family),
    )
    .into_iter()
    .filter(|tool| tool.name != crate::tool::names::X_SEARCH)
    .collect::<Vec<_>>();
    let continuation_effective_budget = 320;
    let prompt_budget_estimated_tokens = turn::estimate_tool_specs_tokens(&available_tools)
        + turn::CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
        + continuation_effective_budget;
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens,
            compaction_keep_recent_estimated_tokens: 120,
            turn_projection_budget_ratio: 1.0,
            turn_projection_min_budget: 0,
            turn_projection_max_budget: prompt_budget_estimated_tokens,
            callback_base_url: String::new(),
            ..context_config()
        },
    )
    .unwrap();
    let mut prompt = test_effective_prompt();
    prompt.rendered_system_prompt = "system ".repeat(700);

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            prompt,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(*provider.calls.lock().await, 1);
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::BaselineOverBudget);
    assert!(outcome
        .final_text
        .contains("continuation baseline exceeded the prompt budget"));

    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state
            .last_turn_terminal
            .as_ref()
            .map(|terminal| terminal.kind),
        Some(TurnTerminalKind::BaselineOverBudget)
    );

    let events = runtime.storage().read_recent_events(20).unwrap();
    let baseline_event = events
        .iter()
        .find(|event| event.kind == "turn_local_baseline_over_budget")
        .expect("missing turn_local_baseline_over_budget event");
    assert_eq!(
        baseline_event.data["reason"].as_str(),
        Some("minimum_exact_round_unfit")
    );
    assert_eq!(
        baseline_event.data["recent_turns_retry_attempts"].as_u64(),
        Some(0)
    );
    assert!(baseline_event.data["final_recent_turns_budget"].is_null());
    assert!(
        baseline_event.data["estimated_baseline_tokens"]
            .as_u64()
            .unwrap_or_default()
            > baseline_event.data["effective_budget_estimated_tokens"]
                .as_u64()
                .unwrap_or_default()
    );
    assert!(
        events
            .iter()
            .all(|event| event.kind != "turn_local_compaction_applied"),
        "unrecoverable baseline-over-budget should not masquerade as compaction"
    );
}

// History fixtures use the original owner and transaction, including actual
// source sequence, canonical assignment, State projection and input publication.
pub(in crate::runtime) fn publish_committed_history_fixture<'a>(
    runtime: &'a RuntimeHandle,
    turn_id: &'a str,
    index: u64,
    owner: Option<&'a str>,
    text: String,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        use crate::runtime::resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key,
        };
        use crate::runtime_db::{
            evidence::{append_message_tx, upsert_agent_state_tx},
            input_evidence_snapshot::{
                register_committed_input_evidence_tx, validate_existing_input_evidence_tx,
                CanonicalInputEvidence as Fact,
            },
            repositories::{committed_turn_record_tx, upsert_turn_record_tx},
            transitions::{AgentStateMutation, PostCommitEffects, TransitionCommit},
        };
        let mut message = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text },
        );
        message.turn_id = Some(turn_id.into());
        message.work_item_id = owner.map(str::to_string);
        let mut mutation = runtime.begin_mutation().await.unwrap();
        let expected = mutation.state.clone();
        let committed = mutation
            .commit_transition(crate::ids::audit_event_id(), |scope| {
                runtime.inner.runtime_db.transaction(|tx| {
                    validate_existing_input_evidence_tx(
                        tx,
                        scope,
                        &Key::new(Family::Message, &message.id),
                    )?;
                    validate_existing_input_evidence_tx(
                        tx,
                        scope,
                        &Key::new(Family::Turn, turn_id),
                    )?;
                    let actual_message = append_message_tx(tx, &message)?.0;
                    let mut turn = TurnRecord::new("default", turn_id, index);
                    turn.owner = owner.map(|id| crate::types::TurnOwner::WorkItem {
                        work_item_id: id.into(),
                    });
                    turn.current_work_item_id = owner.map(str::to_string);
                    turn.input_message_ids = vec![actual_message.id.clone()];
                    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(
                        &actual_message,
                    ));
                    upsert_turn_record_tx(tx, &turn)?;
                    let actual_turn =
                        committed_turn_record_tx(tx, &turn.agent_id, &turn.turn_id)?.record;
                    let payload: String = tx.query_row(
                        "SELECT payload_json FROM agent_states WHERE agent_id=?1",
                        [&turn.agent_id],
                        |row| row.get(0),
                    )?;
                    let mut state: AgentState = serde_json::from_str(&payload)?;
                    anyhow::ensure!(
                        state == expected,
                        "history fixture State changed outside original owner"
                    );
                    state.turn_index = state.turn_index.max(actual_turn.turn_index);
                    upsert_agent_state_tx(tx, &state)?;
                    let payload: String = tx.query_row(
                        "SELECT payload_json FROM agent_states WHERE agent_id=?1",
                        [&turn.agent_id],
                        |row| row.get(0),
                    )?;
                    let actual_state: AgentState = serde_json::from_str(&payload)?;
                    let input_evidence_delta = register_committed_input_evidence_tx(
                        tx,
                        scope,
                        &[
                            Fact::Message(actual_message.clone()),
                            Fact::Turn(actual_turn.clone()),
                        ],
                    )?;
                    Ok(TransitionCommit {
                        applied: true,
                        effects: Box::new(PostCommitEffects {
                            agent_state: Some(AgentStateMutation {
                                expected: Some(Box::new(expected.clone())),
                                record: Box::new(actual_state),
                            }),
                            input_evidence_delta,
                            messages: vec![actual_message],
                            turns: vec![actual_turn],
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                })
            })
            .await
            .unwrap();
        drop(mutation);
        runtime.apply_transition_commit(committed).await;
    })
}

#[tokio::test]
async fn prepared_scoped_prompt_and_budget_retry_survive_storage_removal() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        ContextConfig {
            recent_messages: 1,
            prompt_budget_estimated_tokens: 128_000,
            turn_projection_budget_ratio: 1.0,
            turn_projection_min_budget: 0,
            turn_projection_max_budget: 64_000,
            ..context_config()
        },
    )
    .unwrap();
    let work_item = runtime
        .create_work_item(
            "keep owner history through retries".into(),
            Some(crate::types::WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    runtime.pick_work_item(work_item.id.clone()).await.unwrap();
    publish_committed_history_fixture(
        &runtime,
        "turn-owner-snapshot",
        1,
        Some(&work_item.id),
        format!("OWNER_SNAPSHOT_INPUT {}", "owner-evidence ".repeat(1000)),
    )
    .await;
    publish_committed_history_fixture(
        &runtime,
        "turn-unrelated-snapshot",
        2,
        Some("work-unrelated"),
        "UNRELATED_RECENT_INPUT".into(),
    )
    .await;
    // Scoped history requires the actual execution owner, not only UI focus.
    // Keep the real current source out of both prepared history windows.
    let mut source = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "continue the owner task".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    source.work_item_id = Some(work_item.id.clone());
    let source = runtime.enqueue(source).await.unwrap();
    let scheduled = match scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    {
        scheduler_executor::RunLoopPoll::Message(scheduled) => scheduled,
        _ => panic!("scoped history source must be claimed"),
    };
    assert_eq!(scheduled.message.id, source.id);
    assert!(scheduled.scheduler_decision.model_reentry);
    runtime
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
    // This direct capture bypasses the operator dispatcher's preparation phase.
    runtime.ensure_context_resources().await.unwrap();
    let original = runtime
        .build_loaded_context_prompt(&scheduled.message, None, None, true)
        .await
        .unwrap();
    assert!(matches!(
        &original.projection_owner,
        crate::projection_eval::ProjectionOwner::WorkItem { work_item_id }
            if work_item_id == &work_item.id
    ));
    assert!(
        original.context_sections.iter().any(|section| {
            section.name == "current_work_item" && section.content.contains(&work_item.id)
        }),
        "prepared prompt must display its actual execution WorkItem"
    );
    let prepared = original.clone();
    assert!(prepared.history_policy().work_item_scoped_window > 0);
    assert_eq!(
        prepared.history_selection().selector,
        crate::projection_eval::HistorySelector::WorkItemScoped
    );
    assert_eq!(prepared.history_selection().turns_loaded, 1);
    let prepared_id = prepared.context_snapshot_id();
    assert_eq!(prepared_id, original.context_snapshot_id());
    publish_committed_history_fixture(
        &runtime,
        "turn-late-snapshot",
        4,
        Some(&work_item.id),
        "LATE_STORAGE_INPUT".into(),
    )
    .await;
    drop(runtime);
    drop(dir);
    drop(workspace);

    let history = |prompt: &crate::prompt::EffectivePrompt| {
        prompt
            .context_sections
            .iter()
            .find(|section| section.name == "recent_turns")
            .unwrap()
            .content
            .clone()
    };
    assert_eq!(prepared.context_snapshot_id(), prepared_id);
    assert!(history(&prepared).contains("OWNER_SNAPSHOT_INPUT"));
    assert!(!history(&prepared).contains("UNRELATED_RECENT_INPUT"));
    assert!(!history(&prepared).contains("LATE_STORAGE_INPUT"));
    let reduced = prepared
        .reproject_recent_turns(1_000, &[])
        .expect("fixture must contain reducible owner history");
    assert_eq!(reduced.context_snapshot_id(), prepared_id);
    assert!(history(&reduced).contains("turn-owner-snapshot"));
    assert!(!history(&reduced).contains("UNRELATED_RECENT_INPUT"));
    assert!(!history(&reduced).contains("LATE_STORAGE_INPUT"));
}

#[tokio::test]
async fn turn_local_continuation_recovers_by_reprojecting_recent_turns() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(RecentTurnsRecoveryProbeProvider {
        calls: Mutex::new(0),
        requests: Mutex::new(Vec::new()),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig {
            // Assemble history independently of the continuation budget calibrated below.
            prompt_budget_estimated_tokens: 128_000,
            turn_projection_budget_ratio: 1.0,
            turn_projection_min_budget: 0,
            // Cap the recent-turns section near its rendered size so the
            // minimum-exact-round retry can shrink it by the observed deficit.
            turn_projection_max_budget: 6_000,
            recent_messages: 40,
            callback_base_url: String::new(),
            ..context_config()
        },
    )
    .unwrap();

    let (_, available_tools, _, _, _) = runtime.provider_tool_selection().await.unwrap();
    // Each historical turn's operator input is capped to a 180-char preview in
    // the Older projection mode. Populate enough turns that removing them frees
    // more than 4,096 tokens of recovery headroom.
    for index in 1..=40 {
        publish_committed_history_fixture(
            &runtime,
            &format!("turn-large-history-{index}"),
            index,
            None,
            format!(
                "historical context {index} {}",
                "large-history-token ".repeat(1_000)
            ),
        )
        .await;
    }

    let prompt = runtime
        .preview_prompt(
            "continue after the large historical turn".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    let reduced_prompt = prompt
        .reproject_recent_turns(0, &available_tools)
        .expect("fixture must contain removable recent turns");
    let baseline_tokens = |prompt: &crate::prompt::EffectivePrompt| {
        let frame = super::super::provider_turn::build_provider_prompt_frame(prompt);
        frame
            .system_blocks
            .iter()
            .chain(&frame.context_blocks)
            // Match turn::projection's character-based estimator, not the
            // byte-based estimator used for initial prompt assembly.
            .map(|block| block.text.chars().count().saturating_add(3) / 4)
            .sum::<usize>()
    };
    let initial_baseline = baseline_tokens(&prompt);
    let reduced_baseline = baseline_tokens(&reduced_prompt);
    // The initial request fits, but the bounded tool output alone exceeds this
    // headroom. Removing history leaves ample room for the entire exact round.
    let continuation_effective_budget = initial_baseline + 128;
    assert!(
        reduced_baseline + 4096 < continuation_effective_budget,
        "fixture must leave recovery headroom after removing history"
    );
    runtime
        .inner
        .context_config
        .write()
        .await
        .prompt_budget_estimated_tokens = turn::estimate_tool_specs_tokens(&available_tools)
        + turn::CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
        + continuation_effective_budget;
    runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            prompt,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state
            .last_turn_terminal
            .as_ref()
            .map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Completed)
    );
    assert_eq!(*provider.calls.lock().await, 2);

    let requests = provider.requests.lock().await;
    assert_eq!(requests.len(), 2);
    let first_context = requests[0]
        .conversation
        .iter()
        .find_map(|message| match message {
            ConversationMessage::UserBlocks(blocks) => Some(
                blocks
                    .iter()
                    .map(|block| block.text.as_str())
                    .collect::<String>(),
            ),
            _ => None,
        })
        .unwrap_or_default();
    let continuation_context = requests[1]
        .conversation
        .iter()
        .find_map(|message| match message {
            ConversationMessage::UserBlocks(blocks) => Some(
                blocks
                    .iter()
                    .map(|block| block.text.as_str())
                    .collect::<String>(),
            ),
            _ => None,
        })
        .unwrap_or_default();
    assert!(first_context.contains("recent_turns"));
    assert!(
        continuation_context.len() < first_context.len(),
        "continuation should carry a smaller recent-turns projection"
    );
    assert!(continuation_context.contains("continue after the large historical turn"));
    assert!(requests[1].conversation.iter().any(|message| {
        matches!(
            message,
            ConversationMessage::AssistantBlocks(blocks)
                if blocks.iter().any(|block| matches!(
                    block,
                    ModelBlock::ToolUse { id, .. } if id == "exec-recent-turns-recovery"
                ))
        )
    }));
    drop(requests);

    let events = runtime.storage().read_recent_events(40).unwrap();
    let retry_event = events
        .iter()
        .find(|event| event.kind == "turn_local_recent_turns_retry")
        .expect("missing recent-turns recovery event");
    assert_eq!(retry_event.data["attempt"].as_u64(), Some(1));
    assert_eq!(
        retry_event.data["reason"].as_str(),
        Some("minimum_exact_round_unfit")
    );
    assert!(
        retry_event.data["deficit_estimated_tokens"]
            .as_u64()
            .unwrap_or_default()
            > 0
    );
    assert!(
        retry_event.data["next_recent_turns_budget"]
            .as_u64()
            .unwrap_or_default()
            < retry_event.data["previous_recent_turns_budget"]
                .as_u64()
                .unwrap_or_default()
    );
    assert!(events
        .iter()
        .all(|event| event.kind != "turn_local_baseline_over_budget"));
}

#[tokio::test]
async fn turn_local_continuation_uses_full_prompt_budget_above_history_ceiling() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(LargeBudgetContinuationProbeProvider {
        calls: Mutex::new(0),
    });
    let available_tools = crate::tool::ToolRegistry::new(workspace.path().to_path_buf())
        .tool_specs_with_families()
        .unwrap()
        .into_iter()
        .filter(|(family, _)| {
            AgentProfilePreset::PublicNamed.allows_tool_capability_family(*family)
        })
        .filter(|(_, tool)| tool.name != crate::tool::names::X_SEARCH)
        .map(|(_, tool)| tool)
        .collect::<Vec<_>>();
    let prompt_budget_estimated_tokens = turn::estimate_tool_specs_tokens(&available_tools)
        + turn::CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS
        + 70_000;
    let context_config = ContextConfig {
        prompt_budget_estimated_tokens,
        turn_projection_budget_ratio: 1.0,
        turn_projection_min_budget: 0,
        turn_projection_max_budget: 64_000,
        callback_base_url: String::new(),
        ..context_config()
    };
    assert_eq!(context_config.turn_projection_budget(), 64_000);
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        context_config,
    )
    .unwrap();
    let mut prompt = test_effective_prompt();
    prompt.rendered_system_prompt = "system ".repeat(36_000);

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            prompt,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(*provider.calls.lock().await, 2);
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert!(outcome
        .final_text
        .contains("Finished within the resolved model prompt budget."));
    assert!(runtime
        .storage()
        .read_recent_events(20)
        .unwrap()
        .iter()
        .all(|event| event.kind != "turn_local_baseline_over_budget"));
}

#[tokio::test]
async fn context_length_exceeded_turn_fails_fast_without_runtime_error() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(ContextLengthExceededProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "trigger provider context length fail-fast".into(),
        },
    );

    runtime
        .process_interactive_message(
            &message,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state
            .last_turn_terminal
            .as_ref()
            .map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Aborted)
    );

    let briefs = runtime.recent_briefs(10).await.unwrap();
    let failure = briefs
        .iter()
        .rev()
        .find(|brief| brief.kind == BriefKind::Failure)
        .expect("failure brief should exist");
    assert!(failure.text.contains("context_length_exceeded"));
    assert_eq!(failure.turn_index, Some(1));
    let turn = runtime
        .storage()
        .read_recent_turns(1)
        .unwrap()
        .pop()
        .expect("aborted terminal turn");
    assert_eq!(turn.produced_brief_ids, vec![failure.id.clone()]);
    assert_eq!(
        turn.terminal
            .as_ref()
            .and_then(|terminal| terminal.no_brief_reason.as_ref()),
        None
    );

    let events = runtime.storage().read_recent_events(20).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "turn_context_length_exceeded"));
    assert!(!events.iter().any(|event| event.kind == "runtime_error"));
}

#[tokio::test]
async fn context_length_exceeded_turn_recovers_once_with_recent_turns() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(RecoveringContextLengthProvider {
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        context_config(),
    )
    .unwrap();

    // Recovery only retries when the initial recent-turns projection includes
    // the historical turn but the reduced retry budget (initial minus
    // max(initial / 4, 1024) tokens) drops it. context_config() derives that
    // budget from live tool descriptions, so scale the fixture to ~7/8 of it:
    // inside the window with ~1/8-budget margins against description drift.
    let historical_repeats =
        public_tools_prompt_budget_estimated_tokens() * 7 / 8 * 4 / "historical context".len();
    publish_committed_history_fixture(
        &runtime,
        "turn-context-recovery-history",
        1,
        None,
        "historical context".repeat(historical_repeats),
    )
    .await;

    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "trigger recoverable provider context overflow".into(),
        },
    );

    runtime
        .process_interactive_message(
            &message,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(*provider.calls.lock().await, 2);
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state
            .last_turn_terminal
            .as_ref()
            .map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Completed)
    );
    let events = runtime.storage().read_recent_events(50).unwrap();
    let recovery = events
        .iter()
        .find(|event| event.kind == "turn_context_length_recovery")
        .expect("context recovery audit event should exist");
    assert_eq!(recovery.data["attempt"].as_u64(), Some(1));
    assert!(
        recovery.data["next_recent_turns_budget"].as_u64()
            < recovery.data["previous_recent_turns_budget"].as_u64()
    );
    assert!(!events
        .iter()
        .any(|event| event.kind == "turn_context_length_exceeded"));
}

#[tokio::test]
async fn runtime_persists_provider_attempt_timeline_on_successful_round() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(TimelineProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let _outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    let assistant_round = transcript
        .iter()
        .find(|entry| entry.kind == TranscriptEntryKind::AssistantRound)
        .expect("missing assistant round transcript");
    let timeline = assistant_round.data["provider_attempt_timeline"]
        .as_object()
        .expect("missing provider attempt timeline");
    assert_eq!(
        timeline["winning_model_ref"].as_str(),
        Some("anthropic/claude-sonnet-4-6")
    );
    assert_eq!(
        timeline["requested_model_ref"].as_str(),
        Some("openai/gpt-5.4")
    );
    assert_eq!(
        timeline["active_model_ref"].as_str(),
        Some("anthropic/claude-sonnet-4-6")
    );
    assert_eq!(
        assistant_round.data["requested_model"].as_str(),
        Some("openai@default/gpt-5.4")
    );
    assert_eq!(
        assistant_round.data["active_model"].as_str(),
        Some("anthropic@default/claude-sonnet-4-6")
    );
    assert_eq!(
        assistant_round.data["fallback_active"].as_bool(),
        Some(true)
    );
    assert_eq!(
        assistant_round.data["token_usage"]["total_tokens"].as_u64(),
        Some(18)
    );
    assert_eq!(timeline["attempts"].as_array().unwrap().len(), 2);
    for attempt in timeline["attempts"].as_array().unwrap() {
        assert!(attempt.get("started_at").is_none());
        assert!(attempt.get("completed_at").is_none());
        assert!(attempt["duration_ms"].as_u64().is_some());
    }
    assert_eq!(
        timeline["aggregated_token_usage"]["total_tokens"].as_u64(),
        Some(18)
    );

    let events = runtime.storage().read_recent_events(10).unwrap();
    let provider_event = events
        .iter()
        .find(|event| event.kind == "provider_round_completed")
        .expect("missing provider_round_completed");
    assert_eq!(
        provider_event.data["token_usage"]["total_tokens"].as_u64(),
        Some(18)
    );
    assert_eq!(
        provider_event.data["provider_attempt_timeline"]["attempts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(provider_event.data["provider_attempt_timeline"]["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|attempt| attempt["duration_ms"].as_u64().is_some()));
    assert!(provider_event.data["context_build_ms"].as_u64().is_some());
    assert!(provider_event.data["provider_round_ms"].as_u64().is_some());
    assert!(provider_event.data["provider_started_at"]
        .as_str()
        .is_some());
    assert!(provider_event.data["provider_completed_at"]
        .as_str()
        .is_some());
    assert_eq!(
        provider_event.data["requested_model"].as_str(),
        Some("openai@default/gpt-5.4")
    );
    assert_eq!(
        provider_event.data["active_model"].as_str(),
        Some("anthropic@default/claude-sonnet-4-6")
    );
    assert_eq!(provider_event.data["fallback_active"].as_bool(), Some(true));
}

#[tokio::test]
async fn provider_failure_before_output_defers_fallback_to_next_turn() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(DeferredFallbackProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.terminal_kind, TurnTerminalKind::DeferredToFallback);
    assert!(!outcome.should_sleep);
    assert_eq!(outcome.sleep_duration_ms, None);
    let state = runtime.agent_state().await.unwrap();
    assert!(state.pending_fallback_model.is_none());
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|record| record.kind),
        Some(TurnTerminalKind::DeferredToFallback)
    );
    let queued = {
        let guard = runtime.inner.agent.lock().await;
        guard.queue.peek().cloned().expect("fallback followup")
    };
    assert_eq!(queued.kind, MessageKind::InternalFollowup);
    assert_eq!(queued.priority, Priority::Next);
    assert!(matches!(
        queued.authority_class,
        AuthorityClass::RuntimeInstruction
    ));
    assert_eq!(
        queued
            .metadata
            .as_ref()
            .and_then(|metadata| { metadata["provider_recovery"]["fallback_model_ref"].as_str() }),
        Some("anthropic@default/claude-sonnet-4-6")
    );
    assert_eq!(
        queued
            .metadata
            .as_ref()
            .and_then(|metadata| metadata["provider_recovery"]["fallback_attempt"].as_u64()),
        Some(1)
    );
    assert_eq!(
        crate::runtime::turn::TurnModelSelection::from_message(&queued)
            .unwrap()
            .fallback_model()
            .map(|model| model.as_string())
            .as_deref(),
        Some("anthropic@default/claude-sonnet-4-6")
    );

    let events = wait_for_audit_events(
        &runtime,
        20,
        |events| {
            events
                .iter()
                .any(|event| event.kind == "lineage_retry_exhausted")
                && events
                    .iter()
                    .any(|event| event.kind == "deferred_to_fallback")
                && events.iter().any(|event| event.kind == "recovery_enqueued")
        },
        "provider failure fallback events",
    )
    .await;
    assert!(events
        .iter()
        .any(|event| event.kind == "lineage_retry_exhausted"));
    let failed_attempts = events
        .iter()
        .filter(|event| event.kind == "provider_attempt_failed")
        .collect::<Vec<_>>();
    assert_eq!(failed_attempts.len(), 1);
    let failed_attempt = failed_attempts[0];
    assert_eq!(
        failed_attempt.data["model_ref"].as_str(),
        Some("openai/gpt-5.4")
    );
    assert_eq!(failed_attempt.data["attempt"].as_u64(), Some(3));
    assert_eq!(
        failed_attempt.data["failure_kind"].as_str(),
        Some("server_error")
    );
    assert_eq!(
        failed_attempt.data["outcome"].as_str(),
        Some("retries_exhausted")
    );
    assert_eq!(
        failed_attempt.data["pending_fallback_model_ref"].as_str(),
        Some("anthropic/claude-sonnet-4-6")
    );
    let failed_attempt_json = failed_attempt.data.to_string();
    assert!(!failed_attempt_json.contains("Authorization"));
    assert!(!failed_attempt_json.contains("token"));
    let deferred = events
        .iter()
        .find(|event| event.kind == "deferred_to_fallback")
        .expect("deferred_to_fallback event");
    assert_eq!(
        deferred.data["fallback_model_ref"].as_str(),
        Some("anthropic/claude-sonnet-4-6")
    );
    assert!(deferred.data["error"]
        .as_str()
        .is_some_and(|error| error.contains("current provider failed")));
    assert!(!deferred.data["error"]
        .as_str()
        .is_some_and(|error| error.contains("all configured providers failed")));
    assert!(deferred.data["operator_message"]
        .as_str()
        .is_some_and(|message| message.contains("Queued fallback turn")));
    assert!(events.iter().any(|event| event.kind == "recovery_enqueued"));
    assert!(!events
        .iter()
        .any(|event| event.kind == "recovery_turn_started"));
}

#[tokio::test]
async fn provider_recovery_completion_repolls_queued_ordinary_input() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(RecoveryRepollProvider {
            calls: Arc::new(Mutex::new(0)),
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::DeferredToFallback);
    finish_claimed_test_run(&runtime).await;

    let queued = runtime
        .enqueue(MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "ordinary input after provider recovery".into(),
            },
        ))
        .await
        .unwrap();

    let recovery = runtime
        .inner
        .agent
        .lock()
        .await
        .queue
        .input_snapshot(16)
        .into_iter()
        .find(|message| message.kind == MessageKind::InternalFollowup)
        .expect("deferred provider recovery");
    let executor = scheduler_executor::SchedulerDecisionExecutor::new(&runtime);
    let first = executor.poll().await.unwrap();
    let scheduler_executor::RunLoopPoll::Message(recovery_claim) = first else {
        panic!("provider recovery must be runnable before ordinary input");
    };
    assert_eq!(recovery_claim.message.id, recovery.id);
    let run_id = recovery_claim
        .running_state
        .current_run_id
        .as_deref()
        .expect("recovery claim run");
    let started = std::time::Instant::now();
    let terminal = runtime
        .process_interactive_dispatch_with_cleanup(
            &recovery_claim.message,
            recovery_claim
                .dispatch_plan
                .continuation_resolution
                .as_ref(),
            recovery_claim
                .dispatch_plan
                .execution_admission_provenance
                .clone(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
            None,
            Some(recovery_claim.dispatch_plan.interactive_context()),
        )
        .await
        .unwrap();
    runtime
        .finish_scheduled_message_processing(&recovery_claim.message, run_id, started, Ok(terminal))
        .await
        .unwrap();
    drop(recovery_claim.run_completion);

    let second = executor.poll().await.unwrap();
    let scheduler_executor::RunLoopPoll::Message(ordinary_claim) = second else {
        panic!("ordinary input must be re-polled after recovery completion");
    };
    assert_eq!(ordinary_claim.message.id, queued.id);
}

#[tokio::test]
async fn network_failure_delays_one_recovery_instead_of_immediate_fallback() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(DeferredNetworkFallbackProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.terminal_kind, TurnTerminalKind::DeferredToFallback);
    assert!(outcome.should_sleep);
    let delay_ms = outcome.sleep_duration_ms.expect("network recovery delay");
    assert!((crate::provider::PROVIDER_RECOVERY_BASE_BACKOFF_MS
        ..crate::provider::PROVIDER_RECOVERY_BASE_BACKOFF_MS * 5 / 4)
        .contains(&delay_ms));

    let queued = {
        let guard = runtime.inner.agent.lock().await;
        assert_eq!(guard.queue.len(), 1);
        guard.queue.peek().cloned().expect("one fallback followup")
    };
    assert_eq!(
        queued
            .metadata
            .as_ref()
            .and_then(|metadata| metadata["provider_recovery"]["fallback_attempt"].as_u64()),
        Some(1)
    );

    let events = runtime.storage().read_recent_events(20).unwrap();
    let recovery = events
        .iter()
        .find(|event| event.kind == "recovery_enqueued")
        .expect("recovery_enqueued event");
    assert_eq!(recovery.data["recovery_delay_ms"].as_u64(), Some(delay_ms));
}

#[tokio::test]
async fn provider_recovery_durable_budget_rejects_successor_from_static_provider() -> Result<()> {
    struct TwoFailingLineages {
        on_fallback: bool,
    }

    #[async_trait]
    impl AgentProvider for TwoFailingLineages {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            if self.on_fallback {
                Err(DeferredFallbackProvider::failure(
                    "anthropic/claude-sonnet-4-6",
                    "openai/gpt-5.4",
                ))
            } else {
                DeferredFallbackProvider.complete_turn(request).await
            }
        }

        fn select_model_lineage(
            &self,
            route: &crate::config::ModelRouteRef,
        ) -> Option<Arc<dyn AgentProvider>> {
            (route.as_string() == "anthropic@default/claude-sonnet-4-6")
                .then(|| Arc::new(Self { on_fallback: true }) as Arc<dyn AgentProvider>)
        }
    }

    async fn dispatch(runtime: &RuntimeHandle, message: &MessageEnvelope) -> Result<()> {
        let scheduler_executor::RunLoopPoll::Message(scheduled) =
            scheduler_executor::SchedulerDecisionExecutor::new(runtime)
                .poll()
                .await?
        else {
            anyhow::bail!("provider budget source was not claimed");
        };
        assert_eq!(scheduled.message.id, message.id);
        assert!(scheduled.dispatch_plan.provider_admission.is_none());
        let run_id = scheduled
            .running_state
            .current_run_id
            .as_deref()
            .context("provider budget source has no run")?;
        let started = std::time::Instant::now();
        let terminal = runtime
            .process_interactive_dispatch_with_cleanup(
                &scheduled.message,
                scheduled.dispatch_plan.continuation_resolution.as_ref(),
                scheduled
                    .dispatch_plan
                    .execution_admission_provenance
                    .clone(),
                LoopControlOptions {
                    max_tool_rounds: None,
                },
                None,
                Some(scheduled.dispatch_plan.interactive_context()),
            )
            .await?;
        runtime
            .finish_scheduled_message_processing(&scheduled.message, run_id, started, Ok(terminal))
            .await?;
        drop(scheduled);
        Ok(())
    }

    let dir = tempdir()?;
    let workspace = tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(TwoFailingLineages { on_fallback: false }),
        "default".into(),
        context_config(),
    )?;
    let prompt = |text: &str| {
        MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: text.into() },
        )
    };
    let original = runtime.enqueue(prompt("bounded recovery")).await?;
    assert!(runtime.active_provider_admission()?.is_none());
    // The writer's restart test populates these charges through canonical
    // settlements. Preload seven charges here to drive the real provider path
    // at the root limit without relaxing its stricter per-branch limit.
    runtime.inner.runtime_db.transaction(|tx| {
        for index in 0..7 {
            tx.execute(
                "INSERT INTO provider_recovery_successors
                 (agent_id, root_message_id, source_turn_id, successor_message_id)
                 VALUES ('default', ?1, ?2, ?3)",
                rusqlite::params![
                    &original.id,
                    format!("charged-turn-{index}"),
                    format!("charged-successor-{index}")
                ],
            )?;
        }
        Ok(())
    })?;
    dispatch(&runtime, &original).await?;
    let recovery = runtime
        .inner
        .agent
        .lock()
        .await
        .queue
        .peek()
        .cloned()
        .context("eighth durable successor was not published")?;
    dispatch(&runtime, &recovery).await?;
    assert_eq!(runtime.inner.agent.lock().await.queue.len(), 0);
    let terminal = runtime
        .storage()
        .read_turn_by_id(
            runtime
                .agent_state()
                .await?
                .last_turn_terminal
                .as_ref()
                .context("missing source terminal")?
                .turn_id
                .as_str(),
        )?
        .and_then(|turn| turn.terminal)
        .context("source terminal must persist even when successor is rejected")?;
    assert_eq!(terminal.kind, TurnTerminalKind::DeferredToFallback);
    let events = runtime.storage().read_recent_events(50)?;
    assert!(events.iter().any(|event| {
        event.kind == "provider_recovery_budget_exhausted"
            && event.data["root_message_id"].as_str() == Some(original.id.as_str())
            && event.data["used"].as_u64() == Some(8)
            && event.data["limit"].as_u64() == Some(8)
    }));
    let independent = runtime.enqueue(prompt("independent input")).await?;
    dispatch(&runtime, &independent).await?;
    assert_eq!(runtime.inner.agent.lock().await.queue.len(), 1);
    Ok(())
}

#[tokio::test]
async fn provider_recovery_budget_exhaustion_stops_the_lineage() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let error = DeferredNetworkFallbackProvider
        .complete_turn(ProviderTurnRequest::plain("base", Vec::new(), Vec::new()))
        .await
        .expect_err("network provider failure");
    let recovery = crate::runtime::turn::ProviderRecoveryDirective {
        fallback_model_ref: crate::config::ModelRouteRef::parse_compatible("openai/gpt-5.4")
            .unwrap(),
        fallback_attempt: crate::provider::PROVIDER_RECOVERY_MAX_FALLBACKS,
        root_message_id: "message-root".into(),
        source_turn_id: "turn-source".into(),
        source_message_id: "message-source".into(),
        source_terminal_kind: TurnTerminalKind::DeferredToFallback,
        source_round: 1,
    };

    let outcome = runtime
        .maybe_defer_provider_lineage_failure(
            "default",
            2,
            &error,
            Some(&recovery),
            None,
            10,
            false,
            false,
        )
        .await
        .unwrap();

    let outcome = outcome.expect("terminal outcome after recovery budget exhaustion");
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Aborted);
    assert!(outcome
        .final_text
        .starts_with("Provider recovery budget exhausted"));
    assert!(!outcome.final_text.contains("current provider failed"));
    assert_eq!(runtime.inner.agent.lock().await.queue.len(), 0);
    let events = runtime.storage().read_recent_events(20).unwrap();
    let exhausted = events
        .iter()
        .find(|event| event.kind == "provider_recovery_budget_exhausted")
        .expect("provider_recovery_budget_exhausted event");
    assert_eq!(
        exhausted.data["fallback_attempt"].as_u64(),
        Some(crate::provider::PROVIDER_RECOVERY_MAX_FALLBACKS as u64)
    );
    assert!(!events.iter().any(|event| event.kind == "recovery_enqueued"));
}

#[tokio::test(start_paused = true)]
async fn single_candidate_quota_failures_park_without_recovery_enqueue() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let clock = controlled_clock();
    let runtime = RuntimeHandle::new_with_clock(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
        clock,
    )
    .unwrap();
    let work = runtime
        .create_work_item(
            "single candidate quota recovery".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
            activation_id: Some("activation-quota-park".into()),
            admission_provenance: None,
            source_message_id: "message-quota-park".into(),
            turn_id: "turn-quota-park".into(),
            owner: None,
            work_item_id: Some(work.id.clone()),
            claimed_work_revision: Some(work.revision),
        });
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    let error = crate::provider::provider_turn_error(
        "all configured providers failed for this turn: test/model: retries_exhausted (rate_limited)",
        crate::provider::ProviderAttemptTimeline {
            attempts: vec![crate::provider::ProviderAttemptRecord {
                provider: "test".into(),
                model_ref: "test/model".into(),
                attempt: 1,
                max_attempts: 1,
                started_at: None,
                completed_at: None,
                duration_ms: None,
                failure_kind: Some("rate_limited".into()),
                disposition: Some("deferred".into()),
                outcome: crate::provider::ProviderAttemptOutcome::RetriesExhausted,
                advanced_to_fallback: false,
                backoff_ms: None,
                backoff_source: None,
                token_usage: None,
                cache_usage: None,
                normalized_token_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                provider_http_trace_id: None,
                transport_diagnostics: None,
                transport_timeline: None,
                transport: None,
                served_service_tier: None,
            }],
            requested_model_ref: "test/model".into(),
            active_model_ref: Some("test/model".into()),
            winning_model_ref: None,
            pending_fallback_model_ref: None,
            pending_fallback_disposition: None,
            aggregated_token_usage: None,
        },
        anyhow::anyhow!("quota exhausted"),
    );

    for round in 1..=2 {
        assert!(runtime
            .maybe_defer_provider_lineage_failure(
                "default", round, &error, None, None, 10, false, false
            )
            .await
            .unwrap()
            .is_none());
    }
    let outcome = runtime
        .maybe_defer_provider_lineage_failure("default", 3, &error, None, None, 10, false, false)
        .await
        .unwrap()
        .expect("third quota failure should park the turn");

    assert_eq!(outcome.terminal_kind, TurnTerminalKind::DeferredToFallback);
    assert!(runtime.inner.agent.lock().await.queue.is_empty());
    let blocked = runtime
        .storage()
        .latest_work_item(&work.id)
        .unwrap()
        .expect("parked WorkItem");
    assert!(blocked.blocked_by.is_none());
    assert!(blocked.recheck_at.is_none());
    let parked_waits = runtime
        .storage()
        .active_wait_conditions_for_agent("default")
        .unwrap();
    let parked_wait = parked_waits
        .iter()
        .find(|wait| wait.work_item_id.as_deref() == Some(work.id.as_str()))
        .expect("parked wait owns the retry reason");
    assert!(parked_wait.waiting_for.contains("provider quota incident"));
    assert!(parked_wait.recheck_at().is_some());
    let events = runtime.storage().read_recent_events(20).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "provider_quota_exhausted" && event.data["parked"].as_bool() == Some(true)
    }));
    assert!(!events.iter().any(|event| event.kind == "recovery_enqueued"));
}

#[tokio::test(start_paused = true)]
async fn parked_quota_work_item_probes_after_deadline_and_resolves_on_success() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let clock = controlled_clock();
    let runtime = RuntimeHandle::new_with_clock(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("probe succeeded")),
        "default".into(),
        context_config(),
        clock.clone(),
    )
    .unwrap();
    let work = runtime
        .create_work_item("quota probe recovery".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
            activation_id: Some("activation-quota-probe".into()),
            admission_provenance: None,
            source_message_id: "message-quota-probe".into(),
            turn_id: "turn-quota-probe".into(),
            owner: None,
            work_item_id: Some(work.id.clone()),
            claimed_work_revision: Some(work.revision),
        });
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    let error = crate::provider::provider_turn_error(
        "all configured providers failed for this turn: default: retries_exhausted (rate_limited)",
        crate::provider::ProviderAttemptTimeline {
            attempts: vec![crate::provider::ProviderAttemptRecord {
                provider: "stub".into(),
                model_ref: "openai@default/gpt-5.4".into(),
                attempt: 1,
                max_attempts: 1,
                started_at: None,
                completed_at: None,
                duration_ms: None,
                failure_kind: Some("rate_limited".into()),
                disposition: Some("deferred".into()),
                outcome: crate::provider::ProviderAttemptOutcome::RetriesExhausted,
                advanced_to_fallback: false,
                backoff_ms: None,
                backoff_source: None,
                token_usage: None,
                cache_usage: None,
                normalized_token_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                provider_http_trace_id: None,
                transport_diagnostics: None,
                transport_timeline: None,
                transport: None,
                served_service_tier: None,
            }],
            requested_model_ref: "default".into(),
            active_model_ref: Some("default".into()),
            winning_model_ref: None,
            pending_fallback_model_ref: None,
            pending_fallback_disposition: None,
            aggregated_token_usage: None,
        },
        anyhow::anyhow!("quota exhausted"),
    );

    for round in 1..=3 {
        let outcome = runtime
            .maybe_defer_provider_lineage_failure(
                "default", round, &error, None, None, 10, false, false,
            )
            .await
            .unwrap();
        if round < 3 {
            assert!(outcome.is_none());
        } else {
            assert_eq!(
                outcome
                    .expect("third failure parks the WorkItem")
                    .terminal_kind,
                TurnTerminalKind::DeferredToFallback
            );
        }
    }
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.current_execution_binding = None;
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }

    let blocked = runtime
        .storage()
        .latest_work_item(&work.id)
        .unwrap()
        .expect("parked WorkItem");
    assert!(blocked.blocked_by.is_none());
    let recheck_at = runtime
        .storage()
        .active_wait_conditions_for_agent("default")
        .unwrap()
        .into_iter()
        .find(|wait| wait.work_item_id.as_deref() == Some(work.id.as_str()))
        .and_then(|wait| wait.recheck_at())
        .expect("parked wait owns the retry deadline");
    let incident_identity = runtime
        .storage()
        .read_recent_events(20)
        .unwrap()
        .into_iter()
        .find(|event| event.kind == "provider_quota_exhausted")
        .and_then(|event| event.data["identity_key"].as_str().map(str::to_owned))
        .expect("quota identity");
    let run_task = tokio::spawn(runtime.clone().run());

    let before_deadline = (recheck_at - clock.now())
        .to_std()
        .expect("recheck deadline is in the future")
        .saturating_sub(std::time::Duration::from_millis(1));
    advance_lifecycle_time(&clock, before_deadline).await;
    assert!(runtime
        .inner
        .runtime_db
        .provider_quota_incident(&incident_identity)
        .unwrap()
        .expect("quota incident")
        .resolved_at
        .is_none());
    assert!(runtime
        .storage()
        .active_wait_conditions_for_work_item("default", &work.id)
        .unwrap()
        .iter()
        .any(|wait| wait.recheck_at() == Some(recheck_at)));
    advance_lifecycle_time(&clock, std::time::Duration::from_millis(2)).await;
    wait_for_audit_events(
        &runtime,
        100,
        |events| {
            events
                .iter()
                .any(|event| event.kind == "provider_quota_resolved")
        },
        "successful provider quota probe",
    )
    .await;
    assert!(runtime
        .inner
        .runtime_db
        .provider_quota_incident(&incident_identity)
        .unwrap()
        .expect("quota incident")
        .resolved_at
        .is_some());
    run_task.abort();
}

#[test]
fn provider_recovery_directive_requires_runtime_owned_recovery_provenance() {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "try to select a model".into(),
        },
    );
    message.metadata = Some(serde_json::json!({
        "provider_recovery": {
            "fallback_model_ref": "anthropic/claude-sonnet-4-6",
            "source_turn_id": "turn-source",
            "source_message_id": "message-source",
            "source_terminal_kind": "deferred_to_fallback",
            "source_round": 1
        }
    }));

    let selection = crate::runtime::turn::TurnModelSelection::from_message(&message).unwrap();
    assert!(selection.fallback_model().is_none());
}

async fn assert_successful_same_owner_turn_supersedes_queued_provider_recovery(
    mut superseding: MessageEnvelope,
) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let mut source_turn = TurnRecord::new("default", "turn-source", 1);
    source_turn.current_work_item_id = Some("work-1".into());
    runtime.storage().append_turn(&source_turn).unwrap();

    let mut recovery = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "continue recovery".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        crate::types::AdmissionContext::RuntimeOwned,
    );
    recovery.work_item_id = Some("work-1".into());
    recovery.metadata = Some(serde_json::json!({
        "provider_recovery": {
            "fallback_model_ref": "anthropic/claude-sonnet-4-6",
            "source_turn_id": "turn-source",
            "source_message_id": "message-source",
            "source_terminal_kind": "deferred_to_fallback",
            "source_round": 1
        }
    }));
    let recovery = runtime.enqueue(recovery).await.unwrap();

    let mut preserved = Vec::new();
    for kind in [MessageKind::OperatorPrompt, MessageKind::InternalFollowup] {
        let mut message = MessageEnvelope::new(
            "default",
            kind,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "not runtime recovery".into(),
            },
        );
        message.work_item_id = recovery.work_item_id.clone();
        message.metadata = recovery.metadata.clone();
        preserved.push(runtime.enqueue(message).await.unwrap().id);
    }

    superseding.turn_id = Some("turn-success".into());
    let mut transition = terminal_transition(&superseding, Some("work-1"));
    transition.terminal.turn_index = 2;
    transition.turn_record.turn_index = 2;
    transition.turn_record.produced_brief_ids = vec!["brief-success".into()];

    assert_eq!(
        runtime
            .maybe_supersede_queued_provider_recovery(&superseding, Some(&transition))
            .await
            .unwrap(),
        1
    );
    let queue_entry = runtime
        .inner
        .runtime_db
        .queue_entries()
        .latest_all()
        .unwrap()
        .into_iter()
        .find(|entry| entry.message_id == recovery.id)
        .expect("recovery queue entry");
    assert_eq!(queue_entry.status, QueueEntryStatus::Dropped);
    for id in preserved {
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Queued
        );
        assert!(runtime
            .inner
            .agent
            .lock()
            .await
            .queue
            .peek_next_matching(|message| message.id == id)
            .is_some());
    }
    assert!(runtime
        .inner
        .agent
        .lock()
        .await
        .queue
        .peek_next_matching(|message| message.id == recovery.id)
        .is_none());
    assert!(runtime
        .storage()
        .read_recent_events(20)
        .unwrap()
        .iter()
        .any(|event| event.kind == "recovery_superseded"));
}

#[tokio::test]
async fn successful_ordinary_turn_supersedes_queued_provider_recovery() {
    assert_successful_same_owner_turn_supersedes_queued_provider_recovery(MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "continue successfully".into(),
        },
    ))
    .await;
}

#[tokio::test]
async fn successful_recovery_turn_supersedes_older_queued_provider_recovery() {
    let mut superseding = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "continue newer recovery".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        crate::types::AdmissionContext::RuntimeOwned,
    );
    superseding.metadata = Some(serde_json::json!({
        "provider_recovery": {
            "fallback_model_ref": "openai/gpt-5.4",
            "source_turn_id": "turn-newer-source",
            "source_message_id": "message-newer-source",
            "source_terminal_kind": "deferred_to_fallback",
            "source_round": 1
        }
    }));
    assert_successful_same_owner_turn_supersedes_queued_provider_recovery(superseding).await;
}

#[tokio::test]
async fn turn_fallback_model_controls_vision_patch_surface_and_model_policy() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    // case=primary_default: without turn-local fallback, patch surface follows the primary chain head
    assert_eq!(
        runtime.current_apply_patch_surface().await,
        ApplyPatchSurface::UnifiedDiffJson,
        "case=primary_default"
    );
    let state = runtime.agent_state().await.unwrap();
    let primary_state = runtime.model_state_for_turn(&state, None);

    // case=deepseek_fallback: fallback model updates model_state_for_turn and apply_patch surface
    let deepseek_fallback =
        crate::config::ModelRouteRef::parse("deepseek@responses/deepseek-v4-pro").unwrap();
    let fallback_state = runtime.model_state_for_turn(&state, Some(&deepseek_fallback));
    assert_eq!(
        fallback_state.active_model.as_ref(),
        Some(&deepseek_fallback),
        "case=deepseek_fallback"
    );
    assert!(fallback_state.fallback_active, "case=deepseek_fallback");
    assert_eq!(
        fallback_state.resolved_policy.model_ref.as_string(),
        "deepseek/deepseek-v4-pro",
        "case=deepseek_fallback"
    );
    assert_ne!(
        fallback_state.resolved_policy.model_ref, primary_state.resolved_policy.model_ref,
        "case=deepseek_fallback"
    );
    *runtime.inner.turn_fallback_model.write().await = Some(deepseek_fallback);
    assert_eq!(
        runtime.current_apply_patch_surface().await,
        ApplyPatchSurface::CodexDslFreeform,
        "case=deepseek_fallback"
    );

    // case=anthropic_fallback: view_image vision selection follows turn-local fallback
    *runtime.inner.turn_fallback_model.write().await = Some(
        crate::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6").unwrap(),
    );
    let selection = runtime.current_view_image_vision_selection().await.unwrap();
    assert_eq!(
        selection.primary_provider.as_deref(),
        Some("anthropic"),
        "case=anthropic_fallback"
    );
    assert_eq!(
        selection.primary_model.as_deref(),
        Some("claude-sonnet-4-6"),
        "case=anthropic_fallback"
    );
}

#[tokio::test]
async fn concurrent_view_image_selection_discovers_ollama_vision_once_from_cold_cache() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let stopped = Arc::new(AtomicBool::new(false));
    let tags_requests = Arc::new(AtomicUsize::new(0));
    let show_requests = Arc::new(AtomicUsize::new(0));
    let server = {
        let stopped = Arc::clone(&stopped);
        let tags_requests = Arc::clone(&tags_requests);
        let show_requests = Arc::clone(&show_requests);
        std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("Ollama test server accept failed: {error}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = [0_u8; 4096];
                let read = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..read]);
                let body = if request.starts_with("GET /api/tags HTTP/1.1") {
                    tags_requests.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    r#"{"models":[{"name":"qwen3-vl:latest"}]}"#
                } else if request.starts_with("POST /api/show HTTP/1.1") {
                    show_requests.fetch_add(1, Ordering::SeqCst);
                    assert!(request.contains(r#""model":"qwen3-vl:latest""#));
                    r#"{"capabilities":["vision"],"model_info":{"qwen3.context_length":131072}}"#
                } else {
                    panic!("unexpected Ollama test request: {request}");
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        })
    };

    let home = tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"ollama/qwen3-vl:latest"}}"#,
    )
    .unwrap();
    let mut config = {
        let _env_lock = crate::test_env::lock_env();
        AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap()
    };
    config
        .providers
        .get_mut(&crate::config::ProviderId::parse("ollama").unwrap())
        .unwrap()
        .base_url = base_url;
    let ollama_id = crate::config::ProviderId::parse("ollama").unwrap();
    config
        .providers
        .retain(|provider_id, _| provider_id == &ollama_id);
    config.vision_candidate_models.clear();
    let discovery_cache = crate::model_discovery::discovery_cache_path(&config.home_dir);
    let host = RuntimeHost::new(config).unwrap();
    let runtime = host.default_runtime().await.unwrap();

    let (first, second) = tokio::join!(
        runtime.current_view_image_vision_selection(),
        runtime.current_view_image_vision_selection()
    );
    let cooled_selection = async {
        let selection = runtime.current_view_image_vision_route_selection().await?;
        runtime
            .record_view_image_candidate_protocol_failure(&selection)
            .await
            .ok_or_else(|| anyhow::anyhow!("expected the selected Ollama model to be tracked"))?;
        let failure = runtime
            .record_view_image_candidate_protocol_failure(&selection)
            .await
            .ok_or_else(|| anyhow::anyhow!("expected the selected Ollama model to be tracked"))?;
        if !failure.circuit_open {
            anyhow::bail!("expected the selected Ollama model cooldown to open");
        }
        std::fs::remove_file(discovery_cache)?;
        runtime.current_view_image_vision_route_selection().await
    }
    .await;
    stopped.store(true, Ordering::SeqCst);
    server.join().unwrap();

    for selection in [first.unwrap(), second.unwrap()] {
        assert_eq!(
            selection.selected_mode,
            crate::types::ViewImageSelectedMode::NativeImageWithObservation
        );
        assert_eq!(selection.primary_provider.as_deref(), Some("ollama"));
        assert_eq!(selection.primary_model.as_deref(), Some("qwen3-vl:latest"));
    }
    let unavailable = cooled_selection.unwrap();
    assert_eq!(
        unavailable.selection.selected_mode,
        crate::types::ViewImageSelectedMode::Unavailable
    );
    assert_eq!(
        unavailable.selection.selection_reason,
        "all_configured_view_image_candidates_cooling_after_protocol_validation_failures"
    );
    assert_eq!(tags_requests.load(Ordering::SeqCst), 1);
    assert_eq!(show_requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn panicking_model_discovery_refresh_releases_waiters_and_in_flight_state() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let provider_id = crate::config::ProviderId::parse("ollama").unwrap();
    runtime
        .inner
        .model_discovery_refreshes
        .lock()
        .await
        .insert(provider_id.clone());

    let notified = runtime.inner.model_discovery_refresh_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    let refresh_guard = crate::runtime::bootstrap::ModelDiscoveryRefreshGuard::new(
        runtime.clone(),
        provider_id.clone(),
    );
    let refresh = tokio::spawn(async move {
        let _refresh_guard = refresh_guard;
        panic!("simulated provider discovery panic");
    });

    assert!(refresh.await.unwrap_err().is_panic());
    tokio::time::timeout(std::time::Duration::from_secs(1), notified)
        .await
        .expect("panic cleanup should notify discovery waiters");
    assert!(!runtime
        .inner
        .model_discovery_refreshes
        .lock()
        .await
        .contains(&provider_id));
}

#[tokio::test]
async fn bootstrap_discards_legacy_fallback_slot_but_preserves_typed_recovery() {
    use crate::runtime_db::queue_source::PendingSourceRead;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let recovery_id = {
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(DeferredFallbackProvider),
            "default".into(),
            context_config(),
        )
        .unwrap();
        let outcome = runtime
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                test_effective_prompt(),
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome.terminal_kind, TurnTerminalKind::DeferredToFallback);
        // The real producer clears the legacy slot. Put that obsolete field
        // back alongside the committed typed followup before the cold start.
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.pending_fallback_model = Some(
            crate::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6").unwrap(),
        );
        guard.persist_state(&runtime.inner.storage).await.unwrap();
        assert_eq!(guard.queue.len(), 1);
        let recovery_id = guard.queue.selections().next().unwrap().id.clone();
        recovery_id
    };

    let reopened = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    assert!(reopened
        .agent_state()
        .await
        .unwrap()
        .pending_fallback_model
        .is_none());
    let guard = reopened.begin_mutation().await.unwrap();
    assert!(guard
        .queue
        .selections()
        .any(|entry| entry.id == recovery_id));
    let PendingSourceRead::Verified(recovery) = reopened
        .runtime_db()
        .selected_pending_source(&guard.input_evidence_scope(), &recovery_id)
        .unwrap()
    else {
        panic!("typed recovery source should qualify after bootstrap");
    };
    assert_eq!(
        crate::runtime::turn::TurnModelSelection::from_message(&recovery.message)
            .unwrap()
            .fallback_model()
            .map(|model| model.as_string())
            .as_deref(),
        Some("anthropic@default/claude-sonnet-4-6")
    );
    assert!(reopened
        .storage()
        .read_recent_events(20)
        .unwrap()
        .iter()
        .any(|event| event.kind == "legacy_pending_fallback_discarded"));
}

#[tokio::test]
async fn provider_failure_after_accepted_output_queues_recovery_turn() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(TextThenFailingFallbackProvider {
            calls: Mutex::new(0),
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(
        outcome.terminal_kind,
        TurnTerminalKind::ProviderFailedNeedsRecovery
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.last_turn_terminal.as_ref().map(|record| record.kind),
        Some(TurnTerminalKind::ProviderFailedNeedsRecovery)
    );
    assert_eq!(
        state
            .last_turn_terminal
            .as_ref()
            .and_then(|record| record.last_assistant_message.as_deref()),
        Some("Partial report heading")
    );

    let events = runtime.storage().read_recent_events(30).unwrap();
    let recovery = events
        .iter()
        .find(|event| event.kind == "provider_failed_needs_recovery")
        .expect("provider_failed_needs_recovery event");
    assert!(recovery.data["operator_message"]
        .as_str()
        .is_some_and(|message| message.contains("Queued recovery turn")));
    let exhausted = events
        .iter()
        .find(|event| event.kind == "lineage_retry_exhausted")
        .expect("lineage retry exhausted event");
    assert_eq!(
        exhausted.data["side_effect_boundary_crossed"].as_bool(),
        Some(true)
    );
}

#[tokio::test]
async fn runtime_records_turn_latency_phase_events_for_provider_and_tool() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(OneToolThenTextProvider {
            calls: Mutex::new(0),
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.final_text, "done");
    let events = wait_for_audit_events(
        &runtime,
        20,
        |events| {
            let provider_count = events
                .iter()
                .filter(|event| event.kind == "provider_round_completed")
                .count();
            provider_count == 2
                && events.iter().any(|event| event.kind == "tool_executed")
                && events.iter().any(|event| event.kind == "turn_terminal")
        },
        "turn latency phase events",
    )
    .await;
    let provider_events = events
        .iter()
        .filter(|event| event.kind == "provider_round_completed")
        .collect::<Vec<_>>();
    assert_eq!(provider_events.len(), 2);
    assert!(provider_events.iter().all(|event| {
        event.data["context_build_ms"].as_u64().is_some()
            && event.data["provider_round_ms"].as_u64().is_some()
            && event.data["provider_started_at"].as_str().is_some()
            && event.data["provider_completed_at"].as_str().is_some()
    }));
    let tool_event = events
        .iter()
        .find(|event| event.kind == "tool_executed")
        .expect("missing tool latency event");
    assert_eq!(tool_event.data["tool_name"].as_str(), Some("ExecCommand"));
    assert!(tool_event.data["duration_ms"].as_u64().is_some());
    let terminal = events
        .iter()
        .find(|event| event.kind == "turn_terminal")
        .expect("missing turn terminal event");
    assert_eq!(terminal.data["kind"].as_str(), Some("completed"));
    assert!(terminal.data["duration_ms"].as_u64().is_some());
}

async fn start_failure_artifact_dispatch(
    runtime: &RuntimeHandle,
    message: &MessageEnvelope,
) -> Result<scheduler_executor::ScheduledMessage> {
    let scheduler_executor::RunLoopPoll::Message(scheduled) =
        scheduler_executor::SchedulerDecisionExecutor::new(runtime)
            .poll()
            .await?
    else {
        anyhow::bail!("failure artifact source was not claimed");
    };
    anyhow::ensure!(
        scheduled.message.id == message.id,
        "wrong failure artifact source"
    );
    runtime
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
        .await?;
    Ok(scheduled)
}

async fn run_failure_artifact_provider_fixture(
    runtime: &RuntimeHandle,
    message: &MessageEnvelope,
) -> Result<turn::AgentLoopOutcome> {
    let scheduled = start_failure_artifact_dispatch(runtime, message).await?;
    runtime
        .run_agent_loop_with_fixture_dispatch(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
            Some(scheduled),
        )
        .await
}

#[tokio::test]
async fn runtime_failure_artifacts_persist_timeline_failure_brief_and_turn_record() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(FailingTimelineProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "trigger provider failure".into(),
        },
    );
    // Failure briefs reference an ingress-accepted message, never a raw value.
    let message = runtime.enqueue(message).await.unwrap();
    let error = match run_failure_artifact_provider_fixture(&runtime, &message).await {
        Ok(_) => panic!("provider must fail"),
        Err(error) => error,
    };
    let terminal = runtime
        .agent_state()
        .await
        .unwrap()
        .last_turn_terminal
        .expect("missing aborted turn terminal");
    assert_eq!(terminal.kind, TurnTerminalKind::Aborted);
    assert_eq!(terminal.no_brief_reason, Some(TurnNoBriefReason::Aborted));

    runtime
        .persist_runtime_failure_artifacts(&message, &error)
        .await
        .unwrap();

    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    let failure = transcript
        .iter()
        .find(|entry| entry.kind == TranscriptEntryKind::RuntimeFailure)
        .expect("missing runtime failure transcript");
    assert_eq!(
        failure.data["provider_attempt_timeline"]["attempts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        failure.data["provider_attempt_timeline"]["attempts"][0]["duration_ms"]
            .as_u64()
            .is_some()
    );
    assert_eq!(
        failure.data["provider_attempt_timeline"]["attempts"][0]["transport_diagnostics"]
            ["provider"],
        "openai"
    );
    assert_eq!(
        failure.data["provider_attempt_timeline"]["attempts"][0]["transport_diagnostics"]["stage"],
        "request_send"
    );
    assert_eq!(
        failure.data["failure_artifact"]["metadata"]["url"],
        "https://example.com/v1/responses"
    );
    assert_eq!(
        failure.data["failure_artifact"]["metadata"]["http_trace_path"],
        ".holon/http-trace/default/trace-1-1.jsonl"
    );
    assert_eq!(failure.data["failure_artifact"]["domain"], "provider");
    assert_eq!(failure.data["failure_artifact"]["retryable"], false);
    assert_eq!(
        failure.data["failure_artifact"]["context"]["message_id"],
        message.id
    );
    assert_eq!(
        failure.data["failure_artifact"]["context"]["provider"],
        "openai"
    );
    assert_eq!(
        failure.data["failure_artifact"]["context"]["model_ref"],
        "openai/gpt-5.4"
    );
    assert!(failure.data["token_usage"].is_null());
    assert!(failure.data["provider_attempt_timeline"]["winning_model_ref"].is_null());
    assert!(!failure.data["error_chain"].as_array().unwrap().is_empty());

    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    let failure_brief = briefs
        .iter()
        .find(|brief| brief.kind == BriefKind::Failure)
        .expect("missing runtime failure brief");
    assert_eq!(
        failure_brief.turn_id.as_deref(),
        Some(terminal.turn_id.as_str())
    );

    let turns = runtime.storage().read_recent_turns(10).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].turn_id, terminal.turn_id);
    assert_eq!(turns[0].turn_index, terminal.turn_index);
    assert_eq!(
        turns[0].terminal.as_ref().map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Aborted)
    );
    assert_eq!(
        turns[0]
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.no_brief_reason.as_ref()),
        None
    );
    assert_eq!(turns[0].produced_brief_ids, vec![failure_brief.id.clone()]);
}

#[tokio::test]
async fn runtime_failure_artifacts_create_terminal_turn_record_when_missing() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(FailingTimelineProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "trigger runtime failure".into(),
        },
    );
    // Failure briefs reference an ingress-accepted message, never a raw value.
    let message = runtime.enqueue(message).await.unwrap();
    // Fail before terminal publication. Deleting the summary after the
    // provider fixture settles would also have lost the active binding.
    start_failure_artifact_dispatch(&runtime, &message)
        .await
        .unwrap();
    let started = runtime.agent_state().await.unwrap();
    assert!(started.last_turn_terminal.is_none());
    let error = anyhow::anyhow!("runtime failed before terminal publication");

    runtime
        .persist_runtime_failure_artifacts(&message, &error)
        .await
        .unwrap();

    let state = runtime.agent_state().await.unwrap();
    let terminal = state
        .last_turn_terminal
        .as_ref()
        .expect("runtime failure should synthesize an aborted terminal");
    assert_eq!(Some(&terminal.turn_id), started.current_turn_id.as_ref());
    assert_eq!(terminal.kind, TurnTerminalKind::Aborted);
    assert_eq!(terminal.reason.as_deref(), Some("runtime_error"));

    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    let failure_brief = briefs
        .iter()
        .find(|brief| brief.kind == BriefKind::Failure)
        .expect("missing runtime failure brief");
    assert_eq!(failure_brief.turn_index, Some(terminal.turn_index));
    assert_eq!(
        failure_brief.turn_id.as_deref(),
        Some(terminal.turn_id.as_str())
    );

    let turns = runtime.storage().read_recent_turns(10).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].turn_id, terminal.turn_id);
    assert_eq!(
        turns[0].terminal.as_ref().map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Aborted)
    );
    assert_eq!(turns[0].produced_brief_ids, vec![failure_brief.id.clone()]);
}

fn provider_event_of<'a>(events: &'a [AuditEvent], kind: &str) -> Vec<&'a AuditEvent> {
    events.iter().filter(|event| event.kind == kind).collect()
}

fn turn_event_attempt(
    provider: &str,
    model_ref: &str,
    outcome: ProviderAttemptOutcome,
    advanced_to_fallback: bool,
    failure_kind: Option<&str>,
) -> ProviderAttemptRecord {
    ProviderAttemptRecord {
        provider: provider.into(),
        model_ref: model_ref.into(),
        attempt: 1,
        max_attempts: 3,
        started_at: None,
        completed_at: None,
        duration_ms: Some(120),
        failure_kind: failure_kind.map(str::to_string),
        disposition: Some("fail_fast".into()),
        outcome,
        advanced_to_fallback,
        backoff_ms: None,
        backoff_source: None,
        token_usage: None,
        cache_usage: None,
        normalized_token_usage: None,
        provider_message_id: None,
        provider_request_id: None,
        provider_http_trace_id: None,
        transport_diagnostics: None,
        transport_timeline: None,
        transport: None,
        served_service_tier: None,
    }
}

fn turn_event_response(text: &str) -> ProviderTurnResponse {
    ProviderTurnResponse {
        normalized_token_usage: None,
        blocks: vec![ModelBlock::Text { text: text.into() }],
        stop_reason: Some("end_turn".into()),
        input_tokens: 1,
        output_tokens: 1,
        cache_usage: None,
        provider_message_id: None,
        provider_request_id: None,
        request_diagnostics: None,
    }
}

struct InTurnFallbackProvider;

#[async_trait]
impl AgentProvider for InTurnFallbackProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        Ok(turn_event_response("Recovered on the fallback route."))
    }

    async fn complete_turn_with_diagnostics(
        &self,
        _request: ProviderTurnRequest,
    ) -> Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)> {
        Ok((
            turn_event_response("Recovered on the fallback route."),
            Some(ProviderAttemptTimeline {
                attempts: vec![
                    turn_event_attempt(
                        "primary",
                        "primary@default/primary-model",
                        ProviderAttemptOutcome::FailFastAborted,
                        true,
                        Some("rate_limited"),
                    ),
                    turn_event_attempt(
                        "fallback",
                        "fallback@default/fallback-model",
                        ProviderAttemptOutcome::Succeeded,
                        false,
                        None,
                    ),
                ],
                requested_model_ref: "primary@default/primary-model".into(),
                active_model_ref: Some("fallback@default/fallback-model".into()),
                winning_model_ref: Some("fallback@default/fallback-model".into()),
                pending_fallback_model_ref: None,
                pending_fallback_disposition: None,
                aggregated_token_usage: None,
            }),
        ))
    }
}

struct FailingDispatchProvider;

#[async_trait]
impl AgentProvider for FailingDispatchProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        Err(provider_turn_error(
            "primary route rejected credentials",
            ProviderAttemptTimeline {
                attempts: vec![turn_event_attempt(
                    "primary",
                    "primary@default/primary-model",
                    ProviderAttemptOutcome::RetriesExhausted,
                    false,
                    Some("auth_error"),
                )],
                requested_model_ref: "primary@default/primary-model".into(),
                active_model_ref: None,
                winning_model_ref: None,
                pending_fallback_model_ref: None,
                pending_fallback_disposition: None,
                aggregated_token_usage: None,
            },
            anyhow::anyhow!("auth failed"),
        ))
    }
}

#[tokio::test]
async fn in_turn_fallback_publishes_one_switch_and_paired_request_events() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(InTurnFallbackProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    let events = runtime.storage().read_recent_events(64).unwrap();
    let switches = provider_event_of(&events, "provider_switch");
    let started = provider_event_of(&events, "provider_request_started");
    let finished = provider_event_of(&events, "provider_request_finished");

    assert_eq!(switches.len(), 1, "one runtime-driven switch expected");
    assert_eq!(started.len(), 1, "one dispatch expected for a text round");
    assert_eq!(finished.len(), 1, "one completed dispatch expected");

    let started = started[0];
    let finished = finished[0];
    let switch = switches[0];

    assert_eq!(started.data["round"], 1);
    assert_eq!(started.data["dispatch_reason"], "initial");
    assert_eq!(finished.data["request_id"], started.data["request_id"]);
    assert_eq!(finished.data["outcome"], "succeeded");
    assert_eq!(finished.data["route_known"], true);
    assert_eq!(
        finished.data["model_ref"],
        "fallback@default/fallback-model"
    );
    assert!(finished.data["duration_ms"].as_u64().unwrap() < 60_000);

    assert_eq!(switch.data["switch_ordinal"], 1);
    assert_eq!(switch.data["from_model_ref"], started.data["model_ref"]);
    assert_eq!(switch.data["to_model_ref"], finished.data["model_ref"]);
    assert_eq!(switch.data["reason_category"], "rate_limited");
    assert_eq!(switch.data["round"], 1);

    for event in [started, finished, switch] {
        assert_eq!(event.payload_schema_version, 1);
        assert_eq!(
            event.contract_version,
            crate::runtime_event::RUNTIME_EVENT_CONTRACT_VERSION
        );
        // The provider request/switch families are projected into the
        // conversation activity stream, so they invalidate canonical
        // display state instead of staying projection neutral.
        assert_eq!(
            crate::runtime_event::projection_effect_of(
                &event.kind,
                event.contract_version,
                &event.payload_schema,
                event.payload_schema_version,
            ),
            crate::runtime_event::ProjectionEffect::DisplayInvalidation
        );
    }
}

#[tokio::test]
async fn failed_dispatch_publishes_failed_finish_without_success() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(FailingDispatchProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let _ = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await;

    let events = runtime.storage().read_recent_events(64).unwrap();
    let started = provider_event_of(&events, "provider_request_started");
    let finished = provider_event_of(&events, "provider_request_finished");
    assert!(!started.is_empty());
    assert_eq!(finished.len(), started.len());

    let started_ids: std::collections::HashSet<_> = started
        .iter()
        .map(|event| event.data["request_id"].as_str().unwrap().to_string())
        .collect();
    for event in &finished {
        let request_id = event.data["request_id"].as_str().unwrap();
        assert!(started_ids.contains(request_id));
        assert_ne!(event.data["outcome"], "succeeded");
    }
    assert!(finished
        .iter()
        .any(|event| event.data["failure_kind"] == "auth_error"));
}

#[tokio::test]
async fn provider_request_streaming_failure_audits_bounded_diagnostics_and_keeps_finished_event_whitelisted(
) {
    struct StreamingBodyFailureFallbackProvider;

    #[async_trait::async_trait]
    impl crate::provider::AgentProvider for StreamingBodyFailureFallbackProvider {
        async fn complete_turn(
            &self,
            _request: crate::provider::ProviderTurnRequest,
        ) -> Result<crate::provider::ProviderTurnResponse> {
            let now = chrono::Utc::now();
            let mut raw_chain = vec![
                "error decoding response body".to_string(),
                "error decoding response body".to_string(),
                "Authorization: Bearer super-secret-token".to_string(),
                "unexpected EOF during chunk size line".to_string(),
            ];
            for idx in 0..10 {
                raw_chain.push(format!("extra-source-{idx}"));
            }
            let timeline = crate::provider::ProviderAttemptTimeline {
                attempts: vec![crate::provider::ProviderAttemptRecord {
                    provider: "openai-codex".into(),
                    model_ref: "openai-codex@default/gpt-5.4".into(),
                    transport: Some("openai_responses".into()),
                    served_service_tier: None,
                    attempt: 3,
                    max_attempts: 3,
                    started_at: Some(now),
                    completed_at: Some(now),
                    duration_ms: Some(902_000),
                    failure_kind: Some("connection".into()),
                    disposition: Some("retryable".into()),
                    outcome: crate::provider::ProviderAttemptOutcome::RetriesExhausted,
                    advanced_to_fallback: true,
                    backoff_ms: None,
                    backoff_source: None,
                    token_usage: None,
                    cache_usage: None,
                    normalized_token_usage: None,
                    provider_message_id: None,
                    provider_request_id: None,
                    provider_http_trace_id: Some("provider-http-0000000000000007".into()),
                    transport_diagnostics: Some(crate::provider::ProviderTransportDiagnostics {
                        stage: "streaming_response_body".into(),
                        streaming: Some(true),
                        response_stream_started: Some(true),
                        provider: Some("openai-codex".into()),
                        model_ref: Some("openai-codex@default/gpt-5.4".into()),
                        url: Some(
                            "https://user:secret@api.example.com/v1/responses?api_key=leak-me#frag"
                                .into(),
                        ),
                        status: Some(200),
                        stream_read_error: Some(
                            crate::provider::ProviderStreamReadError::ChunkRead,
                        ),
                        stream_body_bytes_received: Some(11_560_000),
                        stream_chunk_count: Some(420),
                        sse_event_count: Some(418),
                        reqwest: Some(crate::provider::ReqwestTransportDiagnostics {
                            is_timeout: false,
                            is_connect: false,
                            is_request: false,
                            is_body: true,
                            is_decode: true,
                            is_redirect: false,
                            status: None,
                        }),
                        context_budget: None,
                        http_trace: Some(crate::provider::ProviderHttpTraceDiagnostics {
                            capture_id: "provider-http-0000000000000007".into(),
                            mode: "failure_only".into(),
                            path: "/tmp/.holon/http-trace/default/trace-1-7.jsonl".into(),
                            status: Some(200),
                        }),
                        quota_identity: None,
                        retry_after_not_before: None,
                        throttle: None,
                        source_chain: raw_chain,
                    }),
                    transport_timeline: None,
                }],
                requested_model_ref: "openai-codex@default/gpt-5.4".into(),
                active_model_ref: None,
                winning_model_ref: None,
                pending_fallback_model_ref: Some("anthropic@default/claude-sonnet-4-6".into()),
                pending_fallback_disposition: Some(
                    crate::provider::ProviderFallbackDisposition::Deferred,
                ),
                aggregated_token_usage: None,
            };
            Err(crate::provider::provider_turn_error(
                "current provider failed for this turn: openai-codex@default/gpt-5.4: retries_exhausted after 3 attempts (connection): OpenAI-style streaming response body failed: error decoding response body",
                timeline,
                anyhow::anyhow!("error decoding response body"),
            ))
        }
    }

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StreamingBodyFailureFallbackProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::DeferredToFallback);

    let events = wait_for_audit_events(
        &runtime,
        32,
        |events| {
            events
                .iter()
                .any(|event| event.kind == "provider_attempt_failed")
                && events
                    .iter()
                    .any(|event| event.kind == "lineage_retry_exhausted")
                && events
                    .iter()
                    .any(|event| event.kind == "provider_request_finished")
        },
        "streaming failure diagnostics audit events",
    )
    .await;

    let attempt_failed = events
        .iter()
        .find(|event| event.kind == "provider_attempt_failed")
        .expect("missing provider_attempt_failed");
    let lineage_exhausted = events
        .iter()
        .find(|event| event.kind == "lineage_retry_exhausted")
        .expect("missing lineage_retry_exhausted");

    let attempt_diag = &attempt_failed.data["transport_diagnostics"];
    let timeline_diag = &lineage_exhausted.data["provider_attempt_timeline"]["attempts"][0]
        ["transport_diagnostics"];
    assert_eq!(attempt_diag, timeline_diag);
    assert_eq!(attempt_diag["stage"], "streaming_response_body");
    assert_eq!(attempt_diag["streaming"], true);
    assert_eq!(attempt_diag["status"], 200);
    assert_eq!(attempt_diag["stream_read_error"], "chunk_read");
    assert_eq!(attempt_diag["stream_body_bytes_received"], 11_560_000);
    assert_eq!(attempt_diag["stream_chunk_count"], 420);
    assert_eq!(attempt_diag["sse_event_count"], 418);
    assert_eq!(attempt_diag["reqwest"]["is_body"], true);
    assert_eq!(attempt_diag["reqwest"]["is_decode"], true);
    assert_eq!(
        attempt_diag["http_trace"]["capture_id"],
        "provider-http-0000000000000007"
    );
    assert_eq!(attempt_diag["url"], "https://api.example.com/v1/responses");
    let source_chain = attempt_diag["source_chain"]
        .as_array()
        .expect("source_chain array");
    assert_eq!(source_chain.len(), 8);
    assert_eq!(source_chain[0], "error decoding response body");
    assert_eq!(source_chain[1], "<redacted-sensitive-error-context>");
    assert_eq!(source_chain[2], "unexpected EOF during chunk size line");

    let attempt_json = attempt_failed.data.to_string();
    let lineage_json = lineage_exhausted.data.to_string();
    for secret in ["leak-me", "user:secret", "super-secret-token"] {
        assert!(!attempt_json.contains(secret));
        assert!(!lineage_json.contains(secret));
    }

    let finished = provider_event_of(&events, "provider_request_finished");
    assert_eq!(finished.len(), 1);
    let finished_obj = finished[0]
        .data
        .as_object()
        .expect("provider_request_finished payload must be an object");
    assert_eq!(finished_obj["outcome"], "failed");
    assert_eq!(finished_obj["failure_kind"], "connection");
    for forbidden in [
        "transport_diagnostics",
        "source_chain",
        "stream_read_error",
        "stream_body_bytes_received",
        "stream_chunk_count",
        "sse_event_count",
        "reqwest",
        "http_trace",
    ] {
        assert!(
            !finished_obj.contains_key(forbidden),
            "public provider_request_finished must not expose {forbidden}"
        );
    }
    let finished_json = finished[0].data.to_string();
    assert!(!finished_json.contains("error decoding response body"));
    assert!(!finished_json.contains("unexpected EOF"));
}

#[path = "turns/wait_for_last_brief_at.rs"]
mod wait_for_last_brief_at;
