use super::*;
use crate::provider::test_support::{ScriptedAgentProvider, ScriptedProviderStep};
use crate::types::ToolExecutionStatus;

#[tokio::test]
async fn foreground_exit_before_spawn() {
    foreground_exit(false, Race::None).await;
}

#[tokio::test]
async fn foreground_exit_after_effect() {
    foreground_exit(true, Race::None).await;
}

#[tokio::test]
async fn foreground_exit_operator_abort_wins_at_terminal_commit() {
    foreground_exit(true, Race::AbortAtCommit).await;
}

#[tokio::test]
async fn foreground_exit_operator_abort_before_fence_capture() {
    foreground_exit(true, Race::AbortBeforeCapture).await;
}

#[tokio::test]
async fn foreground_exit_stop_wins_at_terminal_commit() {
    foreground_exit(true, Race::StopAtCommit).await;
}

#[derive(Clone, Copy, PartialEq)]
enum Race {
    None,
    AbortBeforeCapture,
    AbortAtCommit,
    StopAtCommit,
}

async fn foreground_exit(spawned: bool, race: Race) {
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
    let checkpoint = Arc::new(TransitionTestCheckpoint::default());
    let at_commit = matches!(race, Race::AbortAtCommit | Race::StopAtCommit);
    if race == Race::AbortBeforeCapture {
        abort_run(&runtime, CurrentRunAbortMode::IdleAfterAbort).await;
        // The producer is still paused: abort ended the run but must not
        // discard the identity needed to capture the settlement fence.
        let pending = runtime.agent_state().await.unwrap();
        assert!(pending.current_run_id.is_none());
        assert_eq!(pending.current_turn_id.as_deref(), Some(turn_id.as_str()));
        assert_eq!(
            pending.current_turn_work_item_id,
            active.current_turn_work_item_id
        );
        assert_eq!(
            pending.current_execution_binding,
            active.current_execution_binding
        );
    } else if at_commit {
        *runtime
            .inner
            .producer_terminal_commit_checkpoint
            .lock()
            .unwrap() = Some(checkpoint.clone());
    }
    gate.wait().await;
    if at_commit {
        tokio::time::timeout(DEADLINE, checkpoint.reached.notified())
            .await
            .unwrap();
        if race == Race::StopAtCommit {
            runtime.control(ControlAction::Stop).await.unwrap();
            let stopped = runtime
                .storage()
                .read_turn_by_id(&turn_id)
                .unwrap()
                .unwrap()
                .terminal
                .unwrap();
            checkpoint.release.notify_one();
            join_stopped_run(running).await;
            assert_eq!(
                runtime
                    .storage()
                    .read_turn_by_id(&turn_id)
                    .unwrap()
                    .unwrap()
                    .terminal,
                Some(stopped)
            );
            assert_eq!(queue_status(&runtime, &source), QueueEntryStatus::Aborted);
            // Unlike an operator abort, Stop discards pending input too.
            assert_eq!(queue_status(&runtime, &next), QueueEntryStatus::Aborted);
            assert_eq!(
                runtime.agent_state().await.unwrap().status,
                AgentStatus::Stopped
            );
            assert_eq!(counter(), expected);
            return;
        }
        abort_run(&runtime, CurrentRunAbortMode::IdleAfterAbort).await;
        checkpoint.release.notify_one();
    }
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
    let abort = matches!(race, Race::AbortAtCommit | Race::AbortBeforeCapture);
    if abort {
        assert_eq!(terminal.kind, TurnTerminalKind::Aborted);
        assert_eq!(terminal.reason.as_deref(), Some("operator_aborted"));
    } else {
        assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
        assert_eq!(terminal.reason.as_deref(), Some("foreground_command_exit"));
    }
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
    let mut idle = runtime.agent_state().await.unwrap();
    assert!(idle.current_turn_id.is_none());
    assert!(idle.current_turn_work_item_id.is_none());
    assert!(idle.current_execution_binding.is_none());
    let settled_id = input_turn_id(&runtime, &next);
    assert_eq!(
        idle.last_turn_terminal.as_ref().unwrap().turn_id,
        settled_id
    );
    // Older idle snapshots may still project their last settled Turn.
    idle.current_turn_id = Some(settled_id);
    assert_eq!(
        scheduler_executor::SchedulerDecisionExecutor::unsettled_turn_id(&idle),
        None
    );
    idle.current_turn_id = Some("new-turn".into());
    assert_eq!(
        scheduler_executor::SchedulerDecisionExecutor::unsettled_turn_id(&idle),
        Some("new-turn")
    );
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
        (
            &source,
            if abort {
                ExecutionAttemptState::Settled
            } else {
                ExecutionAttemptState::Interrupted
            },
        ),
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
