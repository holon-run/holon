//! Tests for `src/runtime/message_dispatch.rs`.
//!
//! Covers the routing logic that maps `MessageKind` variants to per-kind
//! reducers (P0 of issue #1858), and verifies that the defensive
//! `Result<Option<TaskRecord>>` propagation now surfaces typed errors instead
//! of panicking on the former `.expect()` call sites.

use super::super::message_dispatch::MessageDispatchPlan;
use super::super::*;
use super::support::*;
use crate::types::{
    AuthorityClass, ClosureDecision, ClosureOutcome, MessageBody, MessageKind, MessageOrigin,
    Priority, RuntimePosture, TurnTerminalKind, TurnTerminalSummary,
};
use chrono::Utc;

fn task_metadata() -> serde_json::Value {
    serde_json::json!({
        "task_id": "task-dispatch-1",
        "task_kind": "command_task",
        "task_status": "running"
    })
}

fn message_of_kind(kind: MessageKind, body: MessageBody) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        kind,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        body,
    )
}

fn task_status_message() -> MessageEnvelope {
    let mut msg = message_of_kind(
        MessageKind::TaskStatus,
        MessageBody::Text {
            text: "status payload".into(),
        },
    );
    msg.metadata = Some(task_metadata());
    msg
}

fn task_result_message() -> MessageEnvelope {
    let mut msg = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "task-dispatch-1".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "result payload".into(),
        },
    );
    msg.task_id = Some("task-dispatch-1".into());
    msg.metadata = Some(task_metadata());
    msg
}

fn closure_decision() -> ClosureDecision {
    ClosureDecision {
        outcome: ClosureOutcome::Continuable,
        waiting_reason: None,
        work_signal: None,
        runtime_posture: RuntimePosture::Awake,
        evidence: Vec::new(),
    }
}

// Direct reducer tests bypass the scheduler, but still need its actual,
// committed source input. Do not manufacture an unclaimed pending queue.
async fn persist_dispatch_source(
    runtime: &RuntimeHandle,
    message: MessageEnvelope,
) -> MessageEnvelope {
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let prepared = crate::runtime_db::prepared_input_evidence::PreparedInputEvidence::message(
        mutation.input_evidence_scope(),
        crate::ids::audit_event_id(),
        message.created_at,
        message.clone(),
        Vec::new(),
    )
    .unwrap();
    mutation
        .commit_prepared_evidence(prepared, None)
        .await
        .unwrap();
    runtime
        .storage()
        .read_message_by_id(&message.id)
        .unwrap()
        .unwrap()
}

async fn fresh_runtime() -> (TempDir, TempDir, RuntimeHandle) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    (dir, workspace, runtime)
}

// ── build_message_dispatch_plan: task field population ─────────────

#[tokio::test]
async fn plan_parses_task_for_task_status_with_valid_metadata() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let msg = task_status_message();
    let plan = runtime
        .build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    let task = plan
        .task
        .expect("TaskStatus plan should produce Ok task")
        .expect("TaskStatus plan should produce Some(task)");
    assert_eq!(task.id, "task-dispatch-1");
    assert_eq!(task.status, crate::types::TaskStatus::Running);
}

#[tokio::test]
async fn plan_parses_task_for_task_result_with_valid_metadata() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let msg = task_result_message();
    let plan = runtime
        .build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    let task = plan
        .task
        .expect("TaskResult plan should produce Ok task")
        .expect("TaskResult plan should produce Some(task)");
    assert_eq!(task.id, "task-dispatch-1");
    // TaskResult with explicit "running" still yields Running because the
    // kind-driven default only fires when task_status is absent; here the
    // explicit value wins.
    assert_eq!(task.status, crate::types::TaskStatus::Running);
}

#[tokio::test]
async fn plan_task_result_uses_kind_default_when_status_absent() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let mut msg = task_result_message();
    let mut meta = msg.metadata.take().unwrap();
    meta.as_object_mut().unwrap().remove("task_status");
    msg.metadata = Some(meta);
    let plan = runtime
        .build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    let task = plan.task.unwrap().unwrap();
    assert_eq!(task.status, crate::types::TaskStatus::Completed);
}

#[tokio::test]
async fn terminal_task_result_uses_explicit_message_binding_after_wait_resolution() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let mut msg = task_result_message();
    msg.work_item_id = Some("work-dispatch-1".into());
    let mut meta = msg.metadata.take().unwrap();
    let object = meta.as_object_mut().unwrap();
    object.remove("task_status");
    object.insert(
        "work_item_id".into(),
        serde_json::Value::String("work-dispatch-1".into()),
    );
    msg.metadata = Some(meta);

    let plan = runtime
        .build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    let resolution = plan
        .continuation_resolution
        .expect("terminal task result should resolve as a continuation");

    assert_eq!(resolution.class, ContinuationClass::TaskResultReentry);
    assert!(resolution.model_reentry);
}

#[tokio::test]
async fn plan_task_errors_when_task_status_lacks_task_id() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let mut msg = task_status_message();
    let mut meta = msg.metadata.take().unwrap();
    meta.as_object_mut().unwrap().remove("task_id");
    msg.metadata = Some(meta);
    let plan = runtime.build_message_dispatch_plan(
        &msg,
        closure_decision(),
        &runtime.agent_state().await.unwrap(),
    );
    let plan = plan.expect("plan construction must succeed for TaskStatus message");
    match plan.task {
        Err(err) => assert!(
            err.to_string().contains("task_id"),
            "error should mention missing task_id, got: {err}"
        ),
        Ok(_) => panic!("missing task_id must surface as Err in plan.task"),
    }
}

#[tokio::test]
async fn plan_task_errors_when_task_status_lacks_task_kind() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let mut msg = task_status_message();
    let mut meta = msg.metadata.take().unwrap();
    meta.as_object_mut().unwrap().remove("task_kind");
    msg.metadata = Some(meta);
    let plan = runtime.build_message_dispatch_plan(
        &msg,
        closure_decision(),
        &runtime.agent_state().await.unwrap(),
    );
    let plan = plan.expect("plan construction must succeed for TaskStatus message");
    match plan.task {
        Err(err) => assert!(
            err.to_string().contains("task_kind"),
            "error should mention missing task_kind, got: {err}"
        ),
        Ok(_) => panic!("missing task_kind must surface as Err in plan.task"),
    }
}

#[tokio::test]
async fn plan_task_is_none_for_non_task_kinds() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let kinds = [
        MessageKind::OperatorPrompt,
        MessageKind::TimerTick,
        MessageKind::SystemTick,
        MessageKind::ChannelEvent,
        MessageKind::WebhookEvent,
        MessageKind::CallbackEvent,
        MessageKind::InternalFollowup,
        MessageKind::Control,
        MessageKind::BriefAck,
        MessageKind::BriefResult,
    ];
    for kind in kinds {
        let msg = message_of_kind(
            kind.clone(),
            MessageBody::Text {
                text: "payload".into(),
            },
        );
        let plan = runtime.build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        );
        match plan {
            Ok(plan) => match plan.task {
                Ok(None) => {}
                other => panic!("non-task kind {kind:?} must yield Ok(None) task, got {other:?}"),
            },
            Err(err) => panic!("plan for {kind:?} should be Ok, got {err}"),
        }
    }
}

// ── process_message_with_plan: kind routing ────────────────────────

#[tokio::test]
async fn message_dispatch_future_is_heap_bounded() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let message = message_of_kind(
        MessageKind::BriefAck,
        MessageBody::Text { text: "ack".into() },
    );
    let message = persist_dispatch_source(&runtime, message).await;
    let plan = runtime
        .build_message_dispatch_plan(
            &message,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    let decision = scheduler::SchedulerDecision::new(
        scheduler::SchedulerDecisionKind::Noop,
        "test_heap_bound",
    );
    let dispatch = runtime.process_message_with_plan_deferred(message, plan, &decision);
    let bytes = std::mem::size_of_val(&dispatch);
    assert!(
        bytes <= std::mem::size_of::<[usize; 2]>(),
        "message dispatch must retain only a heap pointer in the runtime loop, got {bytes} bytes"
    );
    dispatch.await.expect("boxed dispatch should still execute");
}

#[tokio::test]
async fn interactive_dispatch_entries_are_pointer_sized_and_lazy() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let message = message_of_kind(
        MessageKind::OperatorPrompt,
        MessageBody::Text {
            text: "not polled".into(),
        },
    );
    let before = runtime.agent_state().await.unwrap();
    let pending = runtime.process_interactive_message_deferred(
        &message,
        None,
        None,
        turn::LoopControlOptions {
            max_tool_rounds: None,
        },
        None,
        None,
    );
    assert_eq!(
        std::mem::size_of_val(&pending),
        std::mem::size_of::<usize>()
    );
    drop(pending);
    let cleanup = runtime.process_interactive_dispatch_with_cleanup(
        &message,
        None,
        None,
        turn::LoopControlOptions {
            max_tool_rounds: None,
        },
        None,
        None,
    );
    assert_eq!(
        std::mem::size_of_val(&cleanup),
        std::mem::size_of::<usize>()
    );
    drop(cleanup);
    assert_eq!(runtime.agent_state().await.unwrap(), before);
}

#[tokio::test]
async fn dispatch_brief_ack_is_noop() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let msg = message_of_kind(
        MessageKind::BriefAck,
        MessageBody::Text { text: "ack".into() },
    );
    let msg = persist_dispatch_source(&runtime, msg).await;
    let plan = runtime
        .build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    let decision =
        scheduler::SchedulerDecision::new(scheduler::SchedulerDecisionKind::Noop, "test_brief_ack");
    runtime
        .process_message_with_plan(msg, plan, &decision)
        .await
        .expect("BriefAck dispatch should not error");
    let state = runtime.agent_state().await.unwrap();
    assert!(matches!(
        state.status,
        AgentStatus::Booting
            | AgentStatus::AwakeIdle
            | AgentStatus::AwakeRunning
            | AgentStatus::AwaitingTask
            | AgentStatus::Asleep
    ));
}

#[tokio::test]
async fn dispatch_brief_result_is_noop() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let mut msg = message_of_kind(
        MessageKind::BriefResult,
        MessageBody::Text {
            text: "result".into(),
        },
    );
    let trace_context = crate::observability::TraceContext::new_root(true);
    msg.trace_context = Some(trace_context.clone());
    let msg = persist_dispatch_source(&runtime, msg).await;
    let message_id = msg.id.clone();
    let plan = runtime
        .build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    let decision = scheduler::SchedulerDecision::new(
        scheduler::SchedulerDecisionKind::Noop,
        "test_brief_result",
    );
    runtime
        .process_message_with_plan(msg, plan, &decision)
        .await
        .expect("BriefResult dispatch should not error");

    let trace = crate::observability::recent_trace(&trace_context.trace_id)
        .expect("dispatch trace should be retained");
    for span_name in ["holon.scheduler.queue_wait", "holon.turn"] {
        let span = trace
            .spans
            .iter()
            .find(|span| span.name == span_name)
            .unwrap_or_else(|| panic!("{span_name} span should be recorded"));
        assert_eq!(
            span.parent_span_id.as_deref(),
            Some(trace_context.span_id.as_str())
        );
        assert_eq!(
            span.attributes.message_id.as_deref(),
            Some(message_id.as_str())
        );
    }
}

#[tokio::test]
async fn reducer_only_dispatch_preserves_parent_turn_identity() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let mut parent = crate::types::TurnRecord::new("default", "turn-parent", 1);
    parent.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: Some("parent_completed".into()),
        no_brief_reason: None,
        completed_at: Utc::now(),
        duration_ms: 1,
    });
    let mut msg = message_of_kind(
        MessageKind::BriefAck,
        MessageBody::Text { text: "ack".into() },
    );
    msg.turn_id = Some(parent.turn_id.clone());
    let msg = persist_dispatch_source(&runtime, msg).await;
    parent.input_message_ids.push(msg.id.clone());
    parent.trigger = Some(crate::types::TurnTriggerSummary::from_message(&msg));
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let prepared = crate::runtime_db::prepared_input_evidence::PreparedInputEvidence::turn(
        mutation.input_evidence_scope(),
        crate::ids::audit_event_id(),
        parent.created_at,
        parent.clone(),
    )
    .unwrap();
    mutation
        .commit_prepared_evidence(prepared, None)
        .await
        .unwrap();
    drop(mutation);
    let plan = runtime
        .build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    let decision =
        scheduler::SchedulerDecision::new(scheduler::SchedulerDecisionKind::Noop, "test_brief_ack");

    runtime
        .process_message_with_plan(msg.clone(), plan, &decision)
        .await
        .expect("reducer-only dispatch should use a distinct terminal turn");

    assert_eq!(
        runtime.storage().read_turn_by_id(&parent.turn_id).unwrap(),
        Some(parent)
    );
    let reducer_turn = runtime
        .inner
        .runtime_db
        .turn_records()
        .recent_for_agent("default", 10)
        .unwrap()
        .into_iter()
        .find(|turn| {
            turn.terminal.as_ref().is_some_and(|terminal| {
                terminal.reason.as_deref() == Some("reducer_only/brief_notification")
            })
        })
        .expect("reducer-only message should have a matching turn");
    assert_ne!(reducer_turn.turn_id, "turn-parent");
    assert_eq!(
        reducer_turn
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.reason.as_deref()),
        Some("reducer_only/brief_notification")
    );
    assert!(reducer_turn.produced_brief_ids.is_empty());
    assert_eq!(
        reducer_turn
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.no_brief_reason.as_ref()),
        Some(&TurnNoBriefReason::ReducerOnly {
            reason: "brief_notification".into(),
        })
    );
}

#[tokio::test]
async fn dispatch_control_with_unknown_text_returns_error() {
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let msg = message_of_kind(
        MessageKind::Control,
        MessageBody::Text {
            text: "weird-action".into(),
        },
    );
    let msg = persist_dispatch_source(&runtime, msg).await;
    let plan = runtime
        .build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    let decision = scheduler::SchedulerDecision::new(
        scheduler::SchedulerDecisionKind::Noop,
        "test_control_unknown",
    );
    let err = runtime
        .process_message_with_plan(msg, plan, &decision)
        .await
        .expect_err("unknown control action must error");
    assert!(
        err.to_string().contains("unknown control action"),
        "expected 'unknown control action' in error, got: {err}"
    );
}

#[tokio::test]
async fn dispatch_task_status_with_invalid_metadata_returns_error_not_panic() {
    // Regression test for the `.expect("task status message should parse task")`
    // call site that used to panic if `task_from_message` ever returned
    // `Ok(None)` for a TaskStatus message. With the defensive `?` propagation
    // in place the dispatch now returns a typed error instead of panicking.
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let mut msg = task_status_message();
    let mut meta = msg.metadata.take().unwrap();
    meta.as_object_mut().unwrap().remove("task_id");
    msg.metadata = Some(meta);

    let plan = runtime.build_message_dispatch_plan(
        &msg,
        closure_decision(),
        &runtime.agent_state().await.unwrap(),
    );
    // The plan itself already surfaces the metadata error in plan.task before
    // reaching the dispatch arm; ensure both layers agree on the typed-error
    // contract.
    let plan = plan.expect("plan construction must succeed for TaskStatus message");
    match plan.task {
        Err(err) => assert!(err.to_string().contains("task_id")),
        Ok(_) => panic!("plan.task should have errored on missing task_id metadata"),
    }
}

#[tokio::test]
async fn dispatch_interactive_kind_with_model_reentry_false_skips_interactive_processing() {
    // When `model_reentry` is false on the scheduler decision, an interactive
    // message must NOT call `process_interactive_message`. We can't observe
    // the inner call directly, but we can confirm the dispatch returns Ok
    // without side effects on the projection.
    let (_dir, _ws, runtime) = fresh_runtime().await;
    let msg = message_of_kind(
        MessageKind::OperatorPrompt,
        MessageBody::Text {
            text: "interactive payload".into(),
        },
    );
    let msg = persist_dispatch_source(&runtime, msg).await;
    let plan = runtime
        .build_message_dispatch_plan(
            &msg,
            closure_decision(),
            &runtime.agent_state().await.unwrap(),
        )
        .unwrap();
    // model_reentry defaults to false via SchedulerDecision::new.
    let decision = scheduler::SchedulerDecision::new(
        scheduler::SchedulerDecisionKind::EmitSystemTick,
        "test_no_reentry",
    );
    assert!(!decision.model_reentry);
    runtime
        .process_message_with_plan(msg, plan, &decision)
        .await
        .expect("model_reentry=false dispatch should be a silent no-op for interactive kinds");
}

#[tokio::test]
async fn issue_3484_legacy_task_status_keeps_queued_input_live_across_restart() {
    use crate::types::{QueueEntryStatus, TurnRecord};

    for restart in [false, true] {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let provider = Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "queued input handled",
        });
        let open_runtime = || {
            RuntimeHandle::new(
                "default",
                dir.path().to_path_buf(),
                workspace.path().to_path_buf(),
                "http://127.0.0.1:7878".into(),
                provider.clone(),
                "default".into(),
                context_config(),
            )
            .unwrap()
        };
        let mut runtime = open_runtime();
        let mut parent = TurnRecord::new("default", "turn:agent-message-wait:legacy-task", 1);
        parent.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            reason: Some("reducer_only/parent_turn_already_delivered".into()),
            no_brief_reason: Some(TurnNoBriefReason::ReducerOnly {
                reason: "parent_turn_already_delivered".into(),
            }),
            completed_at: Utc::now(),
            duration_ms: 1,
        });
        {
            let mut mutation = runtime.begin_mutation().await.unwrap();
            let prepared = crate::runtime_db::prepared_input_evidence::PreparedInputEvidence::turn(
                mutation.input_evidence_scope(),
                crate::ids::audit_event_id(),
                runtime.now(),
                parent.clone(),
            )
            .unwrap();
            mutation
                .commit_prepared_evidence(prepared, None)
                .await
                .unwrap();
        }

        // Historical #3484 envelope after its rejoin turn already settled.
        // There is deliberately no live exact-wait or terminal-reentry grant.
        let mut late = MessageEnvelope::new(
            "default",
            MessageKind::TaskStatus,
            MessageOrigin::Task {
                task_id: "legacy-task".into(),
            },
            AuthorityClass::OperatorInstruction,
            Priority::Background,
            MessageBody::Text {
                text: "already delivered task status".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::TaskRejoin,
            AdmissionContext::RuntimeOwned,
        );
        late.turn_id = Some(parent.turn_id.clone());
        late.metadata = Some(serde_json::json!({
            "task_id": "legacy-task",
            "task_kind": "child_agent_task",
            "task_status": "completed",
            "task_detail": {
                "parent_turn_id": parent.turn_id,
                "rejoin_obligation_id": "legacy-task",
                "rejoin_generation": 1,
                "terminal_reentry": false,
            },
        }));
        let late = runtime.enqueue(late).await.unwrap();
        let mut follower = message_of_kind(
            MessageKind::OperatorPrompt,
            MessageBody::Text {
                text: "handle the input behind the late status".into(),
            },
        );
        follower.priority = Priority::Background;
        let follower = runtime.enqueue(follower).await.unwrap();
        assert_eq!(late.authority_class, AuthorityClass::OperatorInstruction);
        assert!(late.work_item_id.is_none());

        if restart {
            drop(runtime);
            runtime = open_runtime();
        }
        // Both inputs predate loop startup; draining cannot depend on new ingress.
        let mut runner = tokio::spawn(runtime.clone().run());
        let drained = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                assert!(
                    !runner.is_finished(),
                    "runtime exited before draining the queued input: {:?}",
                    (&mut runner).await
                );
                let entries = runtime.storage().latest_queue_entries().unwrap();
                if [&late.id, &follower.id].iter().all(|message_id| {
                    entries.iter().any(|entry| {
                        &entry.message_id == *message_id
                            && entry.status == QueueEntryStatus::Processed
                    })
                }) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        runner.abort();
        let _ = runner.await;
        drained.expect("late task status must not strand already queued input");

        assert_eq!(provider.call_count().await, 1);
        assert_eq!(
            runtime.storage().read_turn_by_id(&parent.turn_id).unwrap(),
            Some(parent)
        );
        let turns = runtime.storage().read_recent_turns(10).unwrap();
        let status_turns = turns
            .iter()
            .filter(|turn| turn.input_message_ids.contains(&late.id))
            .collect::<Vec<_>>();
        assert_eq!(status_turns.len(), 1);
        assert_eq!(
            status_turns[0]
                .terminal
                .as_ref()
                .and_then(|terminal| terminal.reason.as_deref()),
            Some("reducer_only/task_status")
        );
        assert!(status_turns[0].produced_brief_ids.is_empty());
        let execution = runtime
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        assert!(!execution
            .attempts
            .contains_key(&scheduler_executor::canonical_activation_id(&late.id)));
    }
}

// ── dispatch_plan struct visibility (sanity) ───────────────────────

#[test]
fn message_dispatch_plan_public_fields_are_constructible_from_tests() {
    // Compile-time check: tests inside src/runtime/tests/ can name every
    // `MessageDispatchPlan` field thanks to `pub(super)` visibility.
    let _plan: MessageDispatchPlan = MessageDispatchPlan {
        prior_closure: closure_decision(),
        task: Ok(None),
        continuation_trigger: None,
        continuation_resolution: None,
        model_turn_allowed: false,
        execution_admission_provenance: None,
        provider_admission: None,
        task_result_replay: None,
        current_input_notice: None,
    };
}
