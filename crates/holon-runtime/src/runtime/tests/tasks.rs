use super::super::*;
use super::support::*;
use crate::types::{
    AuthorityClass, MessageBody, MessageKind, MessageOrigin, Priority, TaskKind, TaskStatus,
    WorkItemContinuationFrame, WorkItemContinuationState, WorkItemState,
};

// ── task_from_message ───────────────────────────────────────────────

fn task_message_with_metadata(kind: MessageKind, metadata: serde_json::Value) -> MessageEnvelope {
    let mut msg = MessageEnvelope::new(
        "default",
        kind,
        MessageOrigin::Task {
            task_id: "t1".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "task output".into(),
        },
    );
    msg.metadata = Some(metadata);
    msg
}

#[test]
fn task_from_message_rejects_missing_required_fields() {
    for (case, metadata, needle) in [
        (
            "missing_task_id",
            serde_json::json!({ "task_kind": "command_task" }),
            "task_id",
        ),
        (
            "missing_task_kind",
            serde_json::json!({ "task_id": "task-1" }),
            "task_kind",
        ),
    ] {
        let msg = task_message_with_metadata(MessageKind::TaskStatus, metadata);
        let error = tasks::task_from_message(&msg, "default").expect_err(&format!(
            "case={case}: missing required field must be rejected"
        ));
        assert!(
            error.to_string().contains(needle),
            "case={case}: error should mention {needle}, got: {error}"
        );
    }
}

#[test]
fn continuation_path_analysis_rejects_invalid_topology() {
    let frame = |from: &str, to: &str| {
        WorkItemContinuationFrame::new_on_completed("default", from, to, None)
    };
    for (case, frames, current, expected_code) in [
        (
            "cycle",
            vec![frame("work-a", "work-b"), frame("work-b", "work-a")],
            Some("work-current"),
            "continuation_topology_cycle",
        ),
        (
            "duplicate_suspended_edge",
            vec![frame("work-a", "work-b"), frame("work-a", "work-c")],
            None,
            "continuation_topology_ambiguous",
        ),
        (
            "duplicate_active_edge",
            vec![frame("work-a", "work-c"), frame("work-b", "work-c")],
            None,
            "continuation_topology_ambiguous",
        ),
    ] {
        let error = tasks::analyze_continuation_path("work-a", current, &frames).expect_err(
            &format!("case={case}: invalid continuation topology must be rejected"),
        );
        assert_eq!(
            crate::runtime_error::describe_runtime_error(&error).code,
            expected_code,
            "case={case}: unexpected topology error code"
        );
    }
}

#[test]
fn task_from_message_parses_status_defaults_and_work_item_binding() {
    // Rich assertions for the explicit-status row.
    let msg = task_message_with_metadata(
        MessageKind::TaskStatus,
        serde_json::json!({
            "task_id": "cmd-1",
            "task_kind": "command_task",
            "task_status": "running",
            "task_summary": "run tests"
        }),
    );
    let record = tasks::task_from_message(&msg, "agent-1")
        .expect("case=explicit_running_status: task_from_message should parse");
    assert_eq!(record.id, "cmd-1", "case=explicit_running_status");
    assert_eq!(record.agent_id, "agent-1", "case=explicit_running_status");
    assert_eq!(
        record.kind,
        TaskKind::CommandTask,
        "case=explicit_running_status"
    );
    assert_eq!(
        record.status,
        TaskStatus::Running,
        "case=explicit_running_status"
    );
    assert_eq!(
        record.summary.as_deref(),
        Some("run tests"),
        "case=explicit_running_status"
    );
    assert_eq!(
        record.parent_message_id.as_deref(),
        Some(msg.id.as_str()),
        "case=explicit_running_status"
    );

    // Status parsing and kind-driven defaults.
    let mut cases: Vec<(String, MessageKind, serde_json::Value, TaskStatus)> = vec![
        (
            "task_status_kind_default_running".into(),
            MessageKind::TaskStatus,
            serde_json::json!({"task_id": "t-2", "task_kind": "command_task"}),
            TaskStatus::Running,
        ),
        (
            "task_result_kind_default_completed".into(),
            MessageKind::TaskResult,
            serde_json::json!({"task_id": "t-3", "task_kind": "command_task"}),
            TaskStatus::Completed,
        ),
        (
            "unknown_status_defaults_queued".into(),
            MessageKind::TaskStatus,
            serde_json::json!({
                "task_id": "t-unknown",
                "task_kind": "command_task",
                "task_status": "bogus_status"
            }),
            TaskStatus::Queued,
        ),
    ];
    for (status_str, expected) in [
        ("cancelling", TaskStatus::Cancelling),
        ("completed", TaskStatus::Completed),
        ("failed", TaskStatus::Failed),
        ("cancelled", TaskStatus::Cancelled),
        ("interrupted", TaskStatus::Interrupted),
    ] {
        cases.push((
            format!("terminal_status_{status_str}"),
            MessageKind::TaskStatus,
            serde_json::json!({
                "task_id": format!("t-{status_str}"),
                "task_kind": "command_task",
                "task_status": status_str
            }),
            expected,
        ));
    }
    for (case, kind, metadata, expected_status) in &cases {
        let msg = task_message_with_metadata(kind.clone(), metadata.clone());
        let record = tasks::task_from_message(&msg, "default")
            .unwrap_or_else(|err| panic!("case={case}: task_from_message should parse: {err}"));
        assert_eq!(
            record.status, *expected_status,
            "case={case}: status mismatch"
        );
    }

    // work_item_id resolution: metadata wins, then the message binding fallback.
    let msg = task_message_with_metadata(
        MessageKind::TaskStatus,
        serde_json::json!({
            "task_id": "t-wi",
            "task_kind": "command_task",
            "work_item_id": "wi-from-meta"
        }),
    );
    let record = tasks::task_from_message(&msg, "default").unwrap();
    assert_eq!(
        record.work_item_id.as_deref(),
        Some("wi-from-meta"),
        "case=work_item_id_from_metadata"
    );

    let mut msg = task_message_with_metadata(
        MessageKind::TaskStatus,
        serde_json::json!({"task_id": "t-wi2", "task_kind": "command_task"}),
    );
    msg.work_item_id = Some("wi-from-msg".into());
    let record = tasks::task_from_message(&msg, "default").unwrap();
    assert_eq!(
        record.work_item_id.as_deref(),
        Some("wi-from-msg"),
        "case=work_item_id_message_fallback"
    );
}

#[test]
fn task_from_message_preserves_task_detail_and_recovery() {
    let mut msg = task_message_with_metadata(
        MessageKind::TaskStatus,
        serde_json::json!({
            "task_id": "t-detail",
            "task_kind": "command_task",
            "task_detail": {
                "cancel_requested": true,
                "parent_turn_id": "turn-parent",
                "rejoin_obligation_id": "t-detail",
                "rejoin_generation": 1
            },
            "task_recovery": { "kind": "command_task", "summary": "test cmd", "spec": { "cmd": "true", "workdir": null, "shell": null, "login": false, "tty": false, "yield_time_ms": 0, "max_output_tokens": null, "accepts_input": false, "terminal_reentry": false }, "authority_class": "operator_instruction", "promoted_from_exec_command": false }
        }),
    );
    msg.origin = MessageOrigin::Task {
        task_id: "t-detail".into(),
    };
    msg.task_id = Some("t-detail".into());
    msg.turn_id = Some("turn-result".into());
    let record = tasks::task_from_message(&msg, "default").unwrap();
    assert!(record.detail.is_some());
    assert_eq!(
        record.detail.as_ref().unwrap()["cancel_requested"],
        serde_json::json!(true)
    );
    assert_eq!(
        record.detail.as_ref().unwrap()["parent_turn_id"],
        serde_json::json!("turn-parent")
    );
    assert_eq!(
        record.detail.as_ref().unwrap()["result_execution_turn_id"],
        serde_json::json!("turn-result")
    );
    assert_eq!(
        serde_json::to_value(record.rejoin_fence().unwrap()).unwrap(),
        serde_json::json!({
            "obligation_id": "t-detail",
            "generation": 1,
            "parent_turn_id": "turn-parent"
        })
    );
    assert!(record.recovery.is_some(), "case=valid_task_recovery");

    let null_recovery_msg = task_message_with_metadata(
        MessageKind::TaskStatus,
        serde_json::json!({
            "task_id": "t-null-recovery",
            "task_kind": "command_task",
            "task_recovery": null
        }),
    );
    let null_recovery = tasks::task_from_message(&null_recovery_msg, "default")
        .expect("case=null_task_recovery: null task_recovery should be accepted as None");
    assert!(
        null_recovery.recovery.is_none(),
        "case=null_task_recovery: null task_recovery must decode to None"
    );

    let malformed_recovery_msg = task_message_with_metadata(
        MessageKind::TaskStatus,
        serde_json::json!({
            "task_id": "t-bad-recovery",
            "task_kind": "command_task",
            "task_recovery": { "kind": "unknown" }
        }),
    );
    tasks::task_from_message(&malformed_recovery_msg, "default")
        .expect_err("case=malformed_task_recovery: malformed task_recovery must be rejected");
}

// ── stop_task ───────────────────────────────────────────────────────

#[tokio::test]
async fn stop_and_input_on_nonexistent_task_return_errors() {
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

    let stop_err = runtime
        .stop_task("nonexistent-task", &AuthorityClass::OperatorInstruction)
        .await
        .expect_err("case=stop_nonexistent: stop must fail for an unknown task");
    let _ = stop_err;
    let input_err = runtime
        .task_input("no-such-task", "hello")
        .await
        .expect_err("case=input_nonexistent: task_input must fail for an unknown task");
    assert!(
        input_err.to_string().contains("not found"),
        "case=input_nonexistent: error should mention 'not found', got: {input_err}"
    );
}

#[tokio::test]
async fn work_item_completion_pick_and_blocker_guards_share_one_runtime() {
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

    // complete_work_item is idempotent for an existing completion intent.
    let item = runtime
        .create_work_item("idempotent test".into(), None, None, Vec::new())
        .await
        .unwrap();
    let first = runtime
        .complete_work_item(item.id.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(
        first.state,
        WorkItemState::Completing,
        "case=complete_idempotent_first"
    );
    let second = runtime
        .complete_work_item(item.id.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(
        second.state,
        WorkItemState::Completing,
        "case=complete_idempotent_second"
    );
    assert_eq!(first.id, second.id, "case=complete_idempotent_same_id");

    // Picking a completed work item is rejected.
    runtime
        .promote_work_item_completion_report(
            item.id.clone(),
            "completed".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let pick_err = runtime
        .pick_work_item(item.id.clone())
        .await
        .expect_err("case=pick_completed: picking a completed work item must fail");
    assert!(
        pick_err.to_string().contains("cannot pick non-open"),
        "case=pick_completed: error should mention 'cannot pick non-open', got: {pick_err}"
    );

    // clear_blocker=true requires a non-empty reason.
    let blocked = runtime
        .create_work_item("blocker test".into(), None, None, Vec::new())
        .await
        .unwrap();
    let blocker_err = runtime
        .pick_work_item_with_reason_and_clear_blocker(
            blocked.id.clone(),
            Some("  ".into()), // whitespace-only
            true,
        )
        .await
        .expect_err("case=clear_blocker_empty_reason: empty reason must be rejected");
    assert!(
        blocker_err.to_string().contains("non-empty reason"),
        "case=clear_blocker_empty_reason: error should require a non-empty reason, got: {blocker_err}"
    );
}

// ── pick_work_item yield_current continuation ───────────────────────

#[tokio::test]
async fn pick_second_runnable_work_item_yields_current() {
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
    let first = runtime
        .create_work_item("first runnable".into(), None, None, Vec::new())
        .await
        .unwrap();
    let second = runtime
        .create_work_item("second runnable".into(), None, None, Vec::new())
        .await
        .unwrap();
    // Pick first (becomes current, runnable)
    runtime.pick_work_item(first.id.clone()).await.unwrap();
    // Switch to second — should yield the first via continuation
    let picked = runtime
        .pick_work_item_with_reason(second.id.clone(), None)
        .await
        .unwrap();
    assert_eq!(picked.transition.switch_kind, "yield_current");
    assert!(!picked.transition.terminal_transition);
    assert!(
        picked.continuation_created.is_some(),
        "continuation frame should be created when yielding current runnable work item"
    );
    let continuation = picked.continuation_created.unwrap();
    assert_eq!(continuation.suspended_work_item_id, first.id);
    assert_eq!(continuation.active_work_item_id, second.id);
}

// Pick's execution-bound branch needs the actual admitted source, claim and
// StartedTurn. Keep physical processing owned across the original assertions.
fn start_execution_bound_pick_fixture<'a>(
    runtime: &'a RuntimeHandle,
    source_id: &'a str,
    turn_id: &'a str,
    work_item_id: &'a str,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = scheduler_executor::ScheduledMessage> + Send + 'a>,
> {
    Box::pin(async move {
        let mut message = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("test".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "execute before explicit focus pick".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        );
        message.id = source_id.into();
        message.turn_id = Some(turn_id.into());
        message.work_item_id = Some(work_item_id.into());
        let admitted = runtime.enqueue(message).await.unwrap();
        let scheduler_executor::RunLoopPoll::Message(scheduled) =
            scheduler_executor::SchedulerDecisionExecutor::new(runtime)
                .poll()
                .await
                .unwrap()
        else {
            panic!("execution-bound pick source must be claimed");
        };
        assert_eq!(scheduled.message.id, admitted.id);
        assert!(scheduled.message.message_seq.is_some_and(|seq| seq > 0));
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
        let state = runtime.agent_state().await.unwrap();
        let binding = state.current_execution_binding.as_ref().unwrap();
        assert_eq!(binding.source_message_id, source_id);
        assert_eq!(binding.turn_id, turn_id);
        assert_eq!(binding.work_item_id.as_deref(), Some(work_item_id));
        assert!(binding.activation_id.is_some());
        scheduled
    })
}

#[tokio::test]
async fn execution_bound_pick_keeps_ownership_without_recording_a_return_path() {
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
    let first = runtime
        .create_work_item("first execution owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let second = runtime
        .create_work_item("next activation target".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(first.id.clone()).await.unwrap();
    let scheduled =
        start_execution_bound_pick_fixture(&runtime, "message-yield", "turn-yield", &first.id)
            .await;

    let picked = runtime
        .pick_work_item_with_reason(second.id.clone(), None)
        .await
        .unwrap();

    assert_eq!(picked.transition.switch_kind, "yield_current");
    assert!(picked.transition.terminal_transition);
    assert!(
        picked.continuation_created.is_none(),
        "a terminal focus transition records no return path"
    );
    assert!(
        runtime
            .storage()
            .latest_work_item_continuations()
            .unwrap()
            .is_empty(),
        "a terminal focus transition creates no continuation frame"
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(second.id.as_str())
    );
    assert_eq!(
        state.current_turn_work_item_id.as_deref(),
        Some(first.id.as_str())
    );
    assert_eq!(
        state
            .current_execution_binding
            .as_ref()
            .and_then(|binding| binding.work_item_id.as_deref()),
        Some(first.id.as_str())
    );
    drop(scheduled);
}

/// Regression for the control-plane flake tracked by #3020. An execution-bound
/// pick used to record a continuation frame without suspending the current
/// WorkItem, so completing the new focus failed to resume a WorkItem that was
/// never paused-yielded with `continuation resume requires the exact yielded
/// WorkItem state`.
#[tokio::test]
async fn execution_bound_pick_then_control_completion_succeeds() {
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
    let first = runtime
        .create_work_item("first execution owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let second = runtime
        .create_work_item("control completion target".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(first.id.clone()).await.unwrap();
    let scheduled = start_execution_bound_pick_fixture(
        &runtime,
        "message-terminal-pick",
        "turn-terminal-pick",
        &first.id,
    )
    .await;

    let picked = runtime
        .pick_work_item_with_reason(second.id.clone(), None)
        .await
        .unwrap();
    assert!(picked.transition.terminal_transition);

    let complete = || {
        runtime.complete_work_item_with_report(
            second.id.clone(),
            crate::runtime::WorkItemCompletionAuthority::Control,
            "Completed through the control plane.".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
        )
    };
    let conflict = complete().await.err().expect("the attempt is still open");
    assert!(conflict.to_string().contains("agent lane is busy"));

    finish_claimed_test_run(&runtime).await;
    let terminal = terminal_transition_from_started_turn(&runtime, &scheduled.message);
    runtime
        .commit_queue_terminal_settlement(
            QueueEntryRecord {
                message_id: scheduled.message.id.clone(),
                agent_id: scheduled.message.agent_id.clone(),
                priority: scheduled.message.priority.clone(),
                status: QueueEntryStatus::Processed,
                created_at: scheduled.message.created_at,
                updated_at: runtime.now(),
            },
            Vec::new(),
            true,
            Some(&terminal),
        )
        .await
        .unwrap();
    let completed = complete().await.unwrap();
    assert_eq!(completed.into_record().state, WorkItemState::Completed);
    drop(scheduled);
}

#[tokio::test]
async fn pick_yielded_work_item_without_current_focus_repairs_dangling_chain() {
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
    let first = runtime
        .create_work_item("first caller".into(), None, None, Vec::new())
        .await
        .unwrap();
    let second = runtime
        .create_work_item("second caller".into(), None, None, Vec::new())
        .await
        .unwrap();
    let third = runtime
        .create_work_item("dangling active target".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(first.id.clone()).await.unwrap();
    runtime.pick_work_item(second.id.clone()).await.unwrap();
    runtime.pick_work_item(third.id.clone()).await.unwrap();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.current_work_item_id = None;
        guard.state.current_turn_work_item_id = None;
        guard.persist_state(runtime.storage()).await.unwrap();
    }

    let picked = runtime
        .pick_work_item_with_reason(first.id.clone(), Some("repair dangling chain".into()))
        .await
        .unwrap();

    assert_eq!(picked.current_work_item.id, first.id);
    assert!(picked.continuation_resolved.is_some());
    let frames = runtime.storage().latest_work_item_continuations().unwrap();
    let first_frame = frames
        .iter()
        .find(|frame| frame.suspended_work_item_id == first.id)
        .unwrap();
    assert_eq!(first_frame.state, WorkItemContinuationState::Resumed);
    assert_eq!(
        first_frame.resolution_reason.as_deref(),
        Some("explicit_pick")
    );
    let descendant = frames
        .iter()
        .find(|frame| frame.suspended_work_item_id == second.id)
        .unwrap();
    assert_eq!(descendant.state, WorkItemContinuationState::Cancelled);
    assert_eq!(
        descendant.resolution_reason.as_deref(),
        Some("orphaned_descendant_without_current_focus")
    );
    assert_eq!(
        runtime
            .agent_state()
            .await
            .unwrap()
            .current_work_item_id
            .as_deref(),
        Some(first.id.as_str())
    );
}

#[tokio::test]
async fn pick_disconnected_yielded_work_item_reports_locatable_conflict_without_writes() {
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
    let first = runtime
        .create_work_item("first caller".into(), None, None, Vec::new())
        .await
        .unwrap();
    let second = runtime
        .create_work_item("second caller".into(), None, None, Vec::new())
        .await
        .unwrap();
    let missing = runtime
        .create_work_item("missing continuation owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let unrelated = runtime
        .create_work_item("unrelated current focus".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(first.id.clone()).await.unwrap();
    runtime.pick_work_item(second.id.clone()).await.unwrap();
    runtime.pick_work_item(missing.id.clone()).await.unwrap();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.current_work_item_id = Some(unrelated.id.clone());
        guard.state.current_turn_work_item_id = Some(unrelated.id.clone());
        guard.persist_state(runtime.storage()).await.unwrap();
    }
    let before = runtime.storage().latest_work_item_continuations().unwrap();
    let originating = before
        .iter()
        .find(|frame| frame.suspended_work_item_id == second.id)
        .unwrap()
        .id
        .clone();

    let error = runtime
        .pick_work_item_with_reason(first.id.clone(), Some("repair dangling chain".into()))
        .await
        .unwrap_err();
    let descriptor = crate::runtime_error::describe_runtime_error(&error);
    assert_eq!(descriptor.code, "continuation_unwind_incomplete");
    assert_eq!(
        descriptor.safe_context.get("work_item_id"),
        Some(&missing.id)
    );
    assert_eq!(descriptor.safe_context.get("record_id"), Some(&originating));
    assert_eq!(
        runtime.storage().latest_work_item_continuations().unwrap(),
        before
    );
}

// ── bootstrap: fresh-start workspace initialization ─────────────────

#[tokio::test]
async fn fresh_start_seeds_workspace_and_default_agent_state() {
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
    let state = runtime.inner.agent.lock().await.state.clone();

    // Fresh start seeds the active workspace entry from the initial anchor.
    let entry = state
        .active_workspace_entry
        .as_ref()
        .expect("case=fresh_workspace: active_workspace_entry should be seeded on fresh start");
    assert_eq!(
        entry.workspace_anchor,
        workspace.path().to_path_buf(),
        "case=fresh_workspace: workspace anchor should match the initial workspace path"
    );
    assert_eq!(
        entry.projection_kind,
        crate::system::WorkspaceProjectionKind::CanonicalRoot,
        "case=fresh_workspace"
    );
    assert_eq!(
        entry.access_mode,
        crate::system::WorkspaceAccessMode::ExclusiveWrite,
        "case=fresh_workspace"
    );
    assert!(
        !state.attached_workspaces.is_empty(),
        "case=fresh_workspace: attached_workspaces should be non-empty"
    );

    // Fresh start initializes agent state with default status.
    assert_eq!(
        state.status,
        crate::types::AgentStatus::AwakeIdle,
        "case=default_status: fresh agent should start in Idle status"
    );
    assert!(state.current_work_item_id.is_none(), "case=default_status");
    assert!(state.pending_wake_hint.is_none(), "case=default_status");
    assert!(state.worktree_session.is_none(), "case=default_status");
}

// ── bootstrap: agent state persistence across restart ───────────────

#[tokio::test]
async fn restart_preserves_persisted_agent_state() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let picked_work_item_id;

    // First start: create a work item and pick it
    {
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
        let item = runtime
            .create_work_item("persistent work".into(), None, None, Vec::new())
            .await
            .unwrap();
        picked_work_item_id = item.id.clone();
        runtime.pick_work_item(item.id.clone()).await.unwrap();
    }

    // Second start: should recover the picked work item
    {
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
        let state = runtime.inner.agent.lock().await.state.clone();
        assert_eq!(
            state.current_work_item_id.as_deref(),
            Some(picked_work_item_id.as_str()),
            "current_work_item_id should recover exactly from the canonical agent-state fact"
        );
        assert_eq!(
            runtime
                .storage()
                .read_agent()
                .unwrap()
                .and_then(|agent| agent.current_work_item_id),
            Some(picked_work_item_id.clone())
        );
    }
}
