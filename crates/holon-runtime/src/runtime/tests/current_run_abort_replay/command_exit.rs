use super::*;
use crate::provider::test_support::{ScriptedAgentProvider, ScriptedProviderStep};
use crate::types::ToolExecutionStatus;

#[tokio::test]
async fn foreground_exit_before_spawn() {
    foreground_exit(false).await;
}

#[tokio::test]
async fn foreground_exit_after_effect() {
    foreground_exit(true).await;
}

async fn foreground_exit(spawned: bool) {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(ScriptedAgentProvider::new([
        ScriptedProviderStep::tool_use(
            "exit-call",
            "ExecCommand",
            serde_json::json!({
                "cmd": "printf x >> counter", "login": false
            }),
        ),
        ScriptedProviderStep::text("Independent input processed."),
    ]));
    let runtime = open_runtime(home.path(), workspace.path(), provider);
    let source = runtime.enqueue(operator_prompt("count")).await.unwrap();
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let mut running = tokio::spawn(
        command_task::COMMAND_EXIT.scope((spawned, gate.clone()), runtime.clone().run()),
    );
    tokio::time::timeout(DEADLINE, gate.wait()).await.unwrap();
    let turn_id = input_turn_id(&runtime, &source);
    let tools = runtime
        .storage()
        .read_tool_executions_for_turn(&turn_id)
        .unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].status, ToolExecutionStatus::Pending);
    let next = runtime
        .enqueue(operator_prompt("independent"))
        .await
        .unwrap();
    assert_eq!(queue_status(&runtime, &next), QueueEntryStatus::Queued);
    let counter = || std::fs::read_to_string(workspace.path().join("counter")).unwrap_or_default();
    let expected = if spawned { "x" } else { "" };
    assert_eq!(counter(), expected);
    let active = runtime.agent_state().await.unwrap();
    let binding = active.current_execution_binding.clone().unwrap();
    let run_id = active.current_run_id.clone().unwrap();
    let attempt = binding.activation_id.as_deref().unwrap();
    let record = runtime
        .storage()
        .latest_queue_entries()
        .unwrap()
        .into_iter()
        .find(|entry| entry.message_id == source.id)
        .unwrap();
    let capture = |attempt_id: &str, tool: &crate::types::ToolExecutionRecord| {
        crate::runtime_db::transitions::TerminalSettlementFence::for_command_exit(
            &runtime.inner.runtime_db,
            &record,
            &run_id,
            attempt_id,
            tool,
        )
    };
    capture(attempt, &tools[0]).unwrap();
    assert!(capture("another-attempt", &tools[0]).is_err());
    let mut stale = tools[0].clone();
    stale.call_binding.as_mut().unwrap().incarnation += 1;
    assert!(capture(attempt, &stale).is_err());
    // The writer is still live at the barrier. Losing the cancellation handle
    // must not clear its run or release the queue.
    let handle = runtime
        .inner
        .agent
        .lock()
        .await
        .current_run_abort
        .take()
        .unwrap();
    let error = scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
        .reconcile_stale_run_projection(scheduler_executor::StaleRunProjectionBoundary::RunLoopPoll)
        .await
        .unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("foreground_command_ownership_unknown"));
    assert!(error.contains("startup recovery"));
    assert!(error.contains(&tools[0].id));
    assert_eq!(
        runtime.agent_state().await.unwrap().current_run_id,
        Some(run_id.clone())
    );
    assert_eq!(queue_status(&runtime, &next), QueueEntryStatus::Queued);
    runtime.inner.agent.lock().await.current_run_abort = Some(handle);
    gate.wait().await;
    tokio::select! {
        result = &mut running => panic!("loop exited: {result:?}; next={:?}, tool={:?}, turn={:?}",
            queue_status(&runtime, &next),
            runtime.storage().read_tool_execution_by_id(&tools[0].id).unwrap().unwrap().status,
            runtime.storage().read_turn_by_id(&turn_id).unwrap().unwrap().terminal),
        _ = wait_for_queue(&runtime, &next, QueueEntryStatus::Processed) => {}
    }
    let settled = runtime
        .storage()
        .read_tool_executions_for_turn(&turn_id)
        .unwrap();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].id, tools[0].id);
    assert_eq!(settled[0].status, ToolExecutionStatus::Interrupted);
    assert_eq!(settled[0].output["reason"], "external_outcome_unknown");
    let terminal = runtime
        .storage()
        .read_turn_by_id(&turn_id)
        .unwrap()
        .unwrap()
        .terminal
        .unwrap();
    assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
    assert_eq!(terminal.reason.as_deref(), Some("foreground_command_exit"));
    assert_eq!(queue_status(&runtime, &source), QueueEntryStatus::Aborted);
    assert_ne!(input_turn_id(&runtime, &next), turn_id);
    assert!(capture(attempt, &tools[0]).is_err());
    let mut late = tools[0].clone();
    late.status = ToolExecutionStatus::Success;
    late.completed_at = Some(Utc::now());
    assert!(runtime
        .persist_tool_execution_evidence(&late)
        .await
        .is_err());
    assert_eq!(counter(), expected);
    runtime.control(ControlAction::Stop).await.unwrap();
    join_stopped_run(running).await;
    let (runtime, _) =
        recover_quiescent_startup_fixture(runtime, home.path(), workspace.path()).await;
    assert_eq!(
        runtime
            .storage()
            .read_tool_executions_for_turn(&turn_id)
            .unwrap(),
        settled
    );
    assert_eq!(
        runtime
            .storage()
            .read_turn_by_id(&turn_id)
            .unwrap()
            .unwrap()
            .terminal
            .unwrap(),
        terminal
    );
    assert_eq!(queue_status(&runtime, &next), QueueEntryStatus::Processed);
    assert_eq!(queue_status(&runtime, &source), QueueEntryStatus::Aborted);
    let protocol = execution_protocol(&runtime);
    for (message, state) in [
        (&source, ExecutionAttemptState::Interrupted),
        (&next, ExecutionAttemptState::Settled),
    ] {
        let mut attempts = protocol
            .attempts
            .values()
            .filter(|attempt| attempt.source_message_id.as_deref() == Some(message.id.as_str()));
        assert_eq!(attempts.next().unwrap().state, state);
        assert!(attempts.next().is_none(), "input was dispatched twice");
    }
    assert_eq!(counter(), expected);
}
