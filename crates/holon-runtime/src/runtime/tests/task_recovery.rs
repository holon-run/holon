use super::super::*;
use super::support::*;
use crate::types::{WaitConditionKind, WakeSource};
use chrono::Utc;

fn task_wait(work_item_id: &str, status: WaitConditionStatus) -> WaitConditionRecord {
    let now = Utc::now();
    WaitConditionRecord {
        id: "wait-1".into(),
        agent_id: "default".into(),
        work_item_id: Some(work_item_id.into()),
        status,
        kind: WaitConditionKind::Task,
        source: None,
        subject_ref: None,
        waiting_for: "task-1".into(),
        wake_sources: vec![WakeSource::TaskResult {
            task_id: "task-1".into(),
        }],
        continuation: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: Some("message-1".into()),
        triggered_at: None,
    }
}

#[test]
fn task_result_reentry_requires_exact_resolved_wait_not_blocker_clearance() {
    let mut work_item = WorkItemRecord::new("default", "rejoin", WorkItemState::Open);
    work_item.id = "work-1".into();
    let wait = task_wait(&work_item.id, WaitConditionStatus::Resolved);

    assert!(task_result_reentry_is_allowed(
        &work_item,
        &work_item.id,
        &wait
    ));

    work_item.blocked_by = Some("Waiting on operator input.".into());
    assert!(task_result_reentry_is_allowed(
        &work_item,
        &work_item.id,
        &wait
    ));

    work_item.blocked_by = Some("Waiting on a task result.".into());
    work_item.blocked_by_wait_id = Some(wait.id.clone());
    assert!(task_result_reentry_is_allowed(
        &work_item,
        &work_item.id,
        &wait
    ));

    let operator_wait = WaitConditionRecord {
        kind: WaitConditionKind::Operator,
        ..wait.clone()
    };
    assert!(!task_result_reentry_is_allowed(
        &work_item,
        &work_item.id,
        &operator_wait
    ));

    let pending_wait = task_wait(&work_item.id, WaitConditionStatus::Active);
    assert!(!task_result_reentry_is_allowed(
        &work_item,
        &work_item.id,
        &pending_wait
    ));

    let cancelled_wait = task_wait(&work_item.id, WaitConditionStatus::Cancelled);
    assert!(!task_result_reentry_is_allowed(
        &work_item,
        &work_item.id,
        &cancelled_wait
    ));

    let other_work_item_wait = task_wait("other-work-item", WaitConditionStatus::Resolved);
    assert!(!task_result_reentry_is_allowed(
        &work_item,
        &work_item.id,
        &other_work_item_wait
    ));

    work_item.state = WorkItemState::Completed;
    assert!(!task_result_reentry_is_allowed(
        &work_item,
        &work_item.id,
        &wait
    ));
}

#[tokio::test]
async fn runtime_tracks_background_task() {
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
    let runtime_task = tokio::spawn(runtime.clone().run());
    let task = runtime
        .schedule_command_task(
            "demo task".into(),
            crate::types::CommandTaskSpec {
                cmd: "true".into(),
                workdir: None,
                shell: None,
                login: false,
                tty: false,
                yield_time_ms: 0,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: false,
            },
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let latest = runtime.task_record(&task.id).await.unwrap().unwrap();
        if matches!(
            latest.status,
            TaskStatus::Completed
                | TaskStatus::Failed
                | TaskStatus::Cancelled
                | TaskStatus::Interrupted
        ) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "background task did not reach a terminal status before the deadline; latest status: {:?}",
            latest.status
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let active_tasks = runtime.active_tasks(10).await.unwrap();
        if !active_tasks.iter().any(|record| record.id == task.id) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "terminal background task remained in active task projection"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    runtime_task.abort();
}

#[tokio::test]
async fn runtime_records_scheduler_decision_before_dequeueing_message() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("scheduled")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let message = runtime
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
                text: "schedule me".into(),
            },
        ))
        .await
        .unwrap();

    let runtime_task = tokio::spawn(runtime.clone().run());
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let events = runtime.storage().read_recent_events(200).unwrap();
        if events.iter().any(|event| {
            event.kind == "message_processing_started"
                && event.data["message_id"] == message.id.as_str()
        }) {
            let decision_index = events
                .iter()
                .position(|event| {
                    event.kind == "scheduler_decision"
                        && event.data["message_id"] == message.id.as_str()
                        && event.data["boundary"] == "run_loop"
                })
                .expect("run loop scheduler decision should be recorded");
            let processing_index = events
                .iter()
                .position(|event| {
                    event.kind == "message_processing_started"
                        && event.data["message_id"] == message.id.as_str()
                })
                .expect("message processing should start");
            assert!(
                decision_index < processing_index,
                "scheduler decision should be recorded before message processing starts"
            );
            let decision = &events[decision_index];
            assert_eq!(decision.data["decision"], "StartModelTurn");
            assert_eq!(decision.data["model_reentry"], true);
            assert!(!events.iter().any(|event| {
                event.kind == "scheduler_decision"
                    && event.data["message_id"] == message.id.as_str()
                    && event.data["boundary"] == "message_processing"
            }));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "message was not processed before deadline"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    runtime_task.abort();
}

#[tokio::test]
async fn malformed_task_message_does_not_exit_runtime_loop() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("still running")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let mut malformed = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "bad-task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "malformed task result".into(),
        },
    );
    malformed.metadata = Some(serde_json::json!({
        "task_kind": "child_agent_task",
        "task_status": "completed"
    }));
    let malformed = runtime.enqueue(malformed).await.unwrap();
    runtime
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
                text: "continue after malformed task".into(),
            },
        ))
        .await
        .unwrap();

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if runtime_task.is_finished() {
            panic!(
                "runtime exited while processing malformed task result: {:?}",
                (&mut runtime_task).await
            );
        }
        let briefs = runtime.storage().read_recent_briefs(10).unwrap();
        if briefs
            .iter()
            .any(|brief| brief.text.contains("still running"))
        {
            let events = runtime.storage().read_recent_events(200).unwrap();
            let page = runtime
                .runtime_db()
                .queue_dispositions("default", &Default::default())
                .unwrap()
                .unwrap();
            assert_eq!(page.entries.len(), 1);
            let decision = &page.entries[0].decision;
            assert_eq!(decision.message_id, malformed.id);
            assert_eq!(decision.original_kind, Some(MessageKind::TaskResult));
            assert_eq!(
                decision.disposition,
                holon_domain::QueueDisposition::DeadLettered
            );
            assert_eq!(
                decision.reason_code,
                holon_domain::QueueDispositionReason::RequiredProtocolUnproven
            );
            assert!(events.iter().any(|event| {
                event.kind == "queue.message_dead_lettered"
                    && event.data["message_id"] == malformed.id.as_str()
            }));
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            let events = runtime.storage().read_recent_events(200).unwrap();
            let queue = runtime
                .inner
                .runtime_db
                .queue_entries()
                .recent(Some("default"), 20)
                .unwrap();
            panic!(
                "runtime did not process the message after malformed task result\nqueue={queue:#?}\nevents={events:#?}"
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    runtime_task.abort();
}

#[tokio::test]
async fn recovered_agent_with_none_workspace_initializes_active_entry() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    super::register_recovered_agent_fixture(&storage, "default");

    // Create a recovered agent state without active_workspace_entry
    let mut agent = AgentState::new("default");
    agent.active_workspace_entry = None;
    agent.attached_workspaces = vec![];
    storage.write_agent_for_fixture(&agent).unwrap();

    // Recover the runtime - should initialize active_workspace_entry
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

    // Verify that active_workspace_entry was initialized
    let state = runtime.inner.agent.lock().await.state.clone();
    assert!(
        state.active_workspace_entry.is_some(),
        "active_workspace_entry should be initialized for new agents"
    );
    let entry = state.active_workspace_entry.as_ref().unwrap();
    assert!(
        entry.workspace_id.starts_with("ws_"),
        "workspace_id should be generated for initial workspace"
    );
    assert_eq!(
        entry.execution_root,
        workspace.path(),
        "execution_root should match initial workspace path"
    );
}

#[tokio::test]
async fn cold_bootstrap_does_not_invent_missing_worktree_registration() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    super::register_recovered_agent_fixture(&storage, "default");

    // Create a recovered agent with missing worktree session
    let mut agent = AgentState::new("default");
    let worktree_path = workspace.path().join("nonexistent");
    agent.worktree_session = Some(crate::types::WorktreeSession {
        original_cwd: worktree_path.clone(),
        original_branch: "main".into(),
        worktree_path: worktree_path.clone(),
        worktree_branch: "test-branch".into(),
    });
    agent.active_workspace_entry = Some(crate::types::ActiveWorkspaceEntry {
        workspace_id: "test-workspace".into(),
        workspace_anchor: worktree_path.clone(),
        execution_root_id: "test-root".into(),
        execution_root: worktree_path.clone(),
        projection_kind: crate::system::WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: crate::system::WorkspaceAccessMode::ExclusiveWrite,
        cwd: worktree_path.clone(),
        occupancy_id: None,
        projection_metadata: None,
    });
    storage.write_agent_for_fixture(&agent).unwrap();

    // A missing path without a matching root registration cannot authorize fallback.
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

    use super::super::scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor};
    let input = runtime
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
                text: "pending input on unregistered root".into(),
            },
        ))
        .await
        .unwrap();
    assert!(matches!(
        SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap(),
        RunLoopPoll::AuthorityBlocked
    ));
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.worktree_session, agent.worktree_session);
    assert_eq!(state.active_workspace_entry, agent.active_workspace_entry);
    assert!(state.projection_recovery_pause.is_none());
    assert_eq!(
        state.projection_dispatch_block.unwrap().reason,
        "root_registry_missing"
    );
    assert!(runtime
        .inner
        .runtime_db
        .execution_root_entries()
        .get("test-root")
        .unwrap()
        .is_none());
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&input.id)
            .unwrap()
            .unwrap()
            .status,
        crate::types::QueueEntryStatus::Queued
    );
}
