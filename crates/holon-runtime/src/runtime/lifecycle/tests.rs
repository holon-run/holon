use super::*;
use chrono::Utc;

#[tokio::test]
async fn sleep_boundaries_prepare_scheduling_after_related_metadata_ack() {
    use crate::runtime::{
        mutation_owner::{IdentityMutationFacts, KnownCommit, MutationReservation},
        tests::support::{context_config, seed_bound_work_item, CountingProvider},
    };
    use tempfile::tempdir;

    async fn metadata_ack(runtime: &RuntimeHandle) {
        let root = runtime.inner.mutation_owner.capture().unwrap().unwrap();
        let identity = runtime
            .inner
            .runtime_db
            .agent_identities()
            .latest_for_mutation(&root.state.id)
            .unwrap()
            .unwrap();
        let mut reservations = vec![runtime.inner.mutation_owner.reserve().await.unwrap()];
        MutationReservation::begin_all(&mut reservations, crate::ids::audit_event_id()).unwrap();
        MutationReservation::committed_all(
            &mut reservations,
            vec![KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
                identity: Some(Arc::new(identity)),
                state: Some(root.state.clone()),
            }))],
        )
        .unwrap();
        let published = MutationReservation::publish_all_known(&mut reservations)
            .unwrap()
            .remove(0)
            .unwrap();
        assert_eq!(published.state, root.state);
        assert!(published.scheduling.is_none());
    }

    for runnable in [false, true] {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let provider = Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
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
        if runnable {
            seed_bound_work_item(&runtime, WorkItemState::Open, None, None).await;
        }
        let state = runtime.agent_state().await.unwrap();
        metadata_ack(&runtime).await;
        assert!(runtime.capture_scheduler_projection().await.is_err());
        let work = runtime.indefinite_sleep_runnable_work().await.unwrap();
        assert_eq!(work.is_some(), runnable);
        drop(work);
        assert_eq!(runtime.agent_state().await.unwrap(), state);

        metadata_ack(&runtime).await;
        assert!(runtime.capture_scheduler_projection().await.is_err());
        let mut stale = state.clone();
        stale.status = AgentStatus::Stopped;
        runtime
            .observe_indefinite_sleep_without_wake_source(&stale)
            .await
            .unwrap();
        assert!(runtime.capture_scheduler_projection().await.is_err());
        runtime
            .observe_indefinite_sleep_without_wake_source(&state)
            .await
            .unwrap();
        assert!(runtime.capture_scheduler_projection().await.is_ok());
        assert_eq!(runtime.agent_state().await.unwrap(), state);
        assert_eq!(*provider.calls.lock().await, 0);
    }
}

#[tokio::test]
async fn orphan_sleep_presence_borrows_current_work_and_preserves_committed_state_gate() {
    use crate::runtime::tests::support::{context_config, seed_bound_work_item, CountingProvider};
    use tempfile::tempdir;

    for runnable in [false, true] {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let provider = Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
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
        let current_work_item_id = if runnable {
            Some(seed_bound_work_item(&runtime, WorkItemState::Open, None, None).await)
        } else {
            None
        };
        {
            let mut mutation = runtime.begin_mutation().await.unwrap();
            mutation.state.status = AgentStatus::Asleep;
            mutation.state.current_run_id = None;
            mutation.state.sleeping_until = None;
            mutation.state.current_work_item_id = current_work_item_id;
            mutation
                .persist_state(&runtime.inner.storage)
                .await
                .unwrap();
        }
        let state = runtime.agent_state().await.unwrap();
        let read = runtime.capture_scheduler_projection().await.unwrap();
        assert_eq!(read.state.as_ref(), &state);
        assert_eq!(
            read.projection
                .current_work_item
                .as_ref()
                .map(|item| item.id.as_str()),
            state.current_work_item_id.as_deref()
        );
        assert_eq!(read.projection.queue_len, 0);
        assert_eq!(read.projection.queued_work_items, 0);
        assert!(read.projection.active_tasks.is_empty());
        assert_eq!(read.projection.active_waiting_intents, 0);
        assert_eq!(read.projection.active_timers, 0);
        assert!(!read.projection.pending_wake_hint);
        assert!(!read.projection.has_interrupted_replay);
        assert_eq!(
            read.projection.work_reactivation_work_item().is_some(),
            runnable
        );
        drop(read);
        let mut stale = state.clone();
        stale.status = AgentStatus::Stopped;
        runtime
            .observe_indefinite_sleep_without_wake_source(&stale)
            .await
            .unwrap();
        assert!(!runtime
            .storage()
            .read_recent_events(usize::MAX)
            .unwrap()
            .iter()
            .any(|event| event.kind == "orphan_sleep_observed"));
        runtime
            .observe_indefinite_sleep_without_wake_source(&state)
            .await
            .unwrap();
        let events = runtime.storage().read_recent_events(usize::MAX).unwrap();
        let warnings = events
            .iter()
            .filter(|event| event.kind == "orphan_sleep_observed")
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), usize::from(!runnable));
        assert_eq!(runtime.agent_state().await.unwrap(), state);
        assert_eq!(*provider.calls.lock().await, 0);
    }
}

fn workspace_test_git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[tokio::test]
async fn workspace_activation_known_publication_failure_preserves_root_and_occupancy() {
    let (_home, host, runtime) = crate::runtime::tests::support::host_backed_test_runtime().await;
    runtime.wait_for_bootstrap().await.unwrap();
    runtime.control(ControlAction::Stop).await.unwrap();
    let roots = tempfile::tempdir().unwrap();
    let repo = roots.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    workspace_test_git(&repo, &["init", "-b", "main"]);
    workspace_test_git(&repo, &["config", "user.name", "Holon Test"]);
    workspace_test_git(&repo, &["config", "user.email", "holon-test@example.com"]);
    workspace_test_git(&repo, &["commit", "--allow-empty", "-m", "initial"]);
    let workspace = host.ensure_workspace_entry(repo.clone()).unwrap();
    runtime.attach_workspace(&workspace).await.unwrap();
    runtime
        .enter_workspace(
            &workspace,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::ExclusiveWrite,
            None,
            None,
        )
        .await
        .unwrap();
    let previous_occupancy = runtime
        .agent_state()
        .await
        .unwrap()
        .active_workspace_entry
        .unwrap()
        .occupancy_id
        .unwrap();
    let mutations_before = runtime
        .storage()
        .read_recent_events(100)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "agent_state_mutated")
        .count();
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    runtime
        .enter_workspace(
            &workspace,
            WorkspaceProjectionKind::GitWorktreeRoot,
            WorkspaceAccessMode::ExclusiveWrite,
            None,
            Some("known-publication".into()),
        )
        .await
        .unwrap();

    let state = runtime.agent_state().await.unwrap();
    assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), state);
    let entry = state.active_workspace_entry.as_ref().unwrap();
    let worktree = state.worktree_session.as_ref().unwrap();
    assert!(worktree.worktree_path.join(".git").is_file());
    assert_eq!(entry.execution_root, worktree.worktree_path);
    assert_eq!(
        workspace_test_git(&repo, &["rev-parse", "known-publication"]),
        workspace_test_git(&worktree.worktree_path, &["rev-parse", "HEAD"])
    );
    let occupancy_id = entry.occupancy_id.as_deref().unwrap();
    let occupancies = host.workspace_occupancies().unwrap();
    assert!(occupancies
        .iter()
        .find(|record| record.occupancy_id == occupancy_id)
        .unwrap()
        .released_at
        .is_none());
    assert!(occupancies
        .iter()
        .find(|record| record.occupancy_id == previous_occupancy)
        .unwrap()
        .released_at
        .is_some());
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(100)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "agent_state_mutated")
            .count(),
        mutations_before + 1
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn existing_worktree_activation_known_publication_failure_preserves_occupancy() {
    let (_home, host, runtime) = crate::runtime::tests::support::host_backed_test_runtime().await;
    runtime.wait_for_bootstrap().await.unwrap();
    runtime.control(ControlAction::Stop).await.unwrap();
    let roots = tempfile::tempdir().unwrap();
    let repo = roots.path().join("repo");
    let worktree = roots.path().join("linked");
    std::fs::create_dir(&repo).unwrap();
    workspace_test_git(&repo, &["init", "-b", "main"]);
    workspace_test_git(&repo, &["config", "user.name", "Holon Test"]);
    workspace_test_git(&repo, &["config", "user.email", "holon-test@example.com"]);
    workspace_test_git(&repo, &["commit", "--allow-empty", "-m", "initial"]);
    workspace_test_git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "linked",
            worktree.to_str().unwrap(),
        ],
    );
    let workspace = host.ensure_workspace_entry(repo).unwrap();
    runtime.attach_workspace(&workspace).await.unwrap();
    let mutations_before = runtime
        .storage()
        .read_recent_events(100)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "agent_state_mutated")
        .count();
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    runtime
        .enter_existing_git_worktree_with_id(
            &workspace,
            worktree.clone(),
            WorkspaceAccessMode::ExclusiveWrite,
            None,
            "existing-known-publication".into(),
        )
        .await
        .unwrap();

    let state = runtime.agent_state().await.unwrap();
    assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), state);
    let entry = state.active_workspace_entry.as_ref().unwrap();
    assert_eq!(entry.execution_root, worktree);
    assert!(worktree.join(".git").is_file());
    let occupancies = host.workspace_occupancies().unwrap();
    assert!(occupancies
        .iter()
        .find(|record| Some(&record.occupancy_id) == entry.occupancy_id.as_ref())
        .unwrap()
        .released_at
        .is_none());
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(100)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "agent_state_mutated")
            .count(),
        mutations_before + 1
    );
    host.shutdown().await.unwrap();
}

async fn runtime_with_owned_run() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    RuntimeHandle,
    CancellationToken,
    Arc<StdMutex<String>>,
) {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        crate::runtime::tests::support::context_config(),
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
                    text: "queued".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::HttpControlPrompt,
                AdmissionContext::ControlAuthenticated,
            ),
        )
        .await
        .unwrap();
    // Consume enqueue's notification so the retirement assertion is exact.
    runtime.inner.notify.notified().await;
    let token = CancellationToken::new();
    let reason = Arc::new(StdMutex::new("operator_aborted".to_string()));
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation.state.status = AgentStatus::AwakeRunning;
    mutation.state.current_run_id = Some("owned-run".into());
    mutation.current_run_abort = Some(CurrentRunAbortHandle {
        run_id: "owned-run".into(),
        token: token.clone(),
        reason: reason.clone(),
    });
    mutation.persist_state(runtime.storage()).await.unwrap();
    drop(mutation);
    (home, workspace, runtime, token, reason)
}

#[tokio::test]
async fn stop_retired_identity_only_closes_local_instance_without_publishing() {
    for reincarnated in [false, true] {
        let (_home, _workspace, runtime, token, reason) = runtime_with_owned_run().await;
        let before = runtime.inner.agent.lock().await.state.clone();
        let observation = runtime.inner.mutation_owner.capture().unwrap().unwrap();
        let mut identity = crate::types::AgentIdentityRecord::new(
            "default",
            crate::types::AgentKind::Default,
            crate::types::AgentVisibility::Public,
            crate::types::AgentOwnership::SelfOwned,
            crate::types::AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        if reincarnated {
            identity.incarnation = runtime.instance_incarnation() + 1;
            runtime
                .runtime_db()
                .transaction(|tx| {
                    crate::runtime_db::projection_fixture::clear_private_projection_fixture_tx(
                        tx, "default",
                    )
                })
                .unwrap();
        } else {
            identity.status = crate::types::AgentRegistryStatus::Deleted;
        }
        runtime
            .runtime_db()
            .agent_identities()
            .upsert(&identity)
            .unwrap();
        let queue = runtime
            .runtime_db()
            .queue_entries()
            .recent(Some("default"), 100)
            .unwrap();
        let events = runtime.storage().read_recent_events(100).unwrap();
        let error = runtime.control(ControlAction::Stop).await.unwrap_err();
        assert!(error
            .downcast_ref::<state_mutation::RuntimeMutationIdentityRetired>()
            .is_some());
        assert!(token.is_cancelled());
        assert_eq!(*reason.lock().unwrap(), "agent_identity_retired");
        assert!(!runtime.accepts_execution_admission());
        assert!(runtime.spawn_owned_mutation(async {}).is_err());
        assert_eq!(runtime.inner.agent.lock().await.state, before);
        assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), before);
        assert_eq!(runtime.inner.agent.lock().await.queue.len(), 1);
        assert_eq!(
            runtime
                .runtime_db()
                .queue_entries()
                .recent(Some("default"), 100)
                .unwrap(),
            queue
        );
        assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
        assert_eq!(
            runtime
                .inner
                .mutation_owner
                .capture()
                .unwrap()
                .unwrap()
                .token,
            observation.token
        );
        tokio::time::timeout(Duration::from_secs(1), runtime.inner.notify.notified())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn service_shutdown_unknown_outcome_still_cancels_local_run_without_opening_gate() {
    for already_cancelled in [false, true] {
        let (_home, _workspace, runtime, token, reason) = runtime_with_owned_run().await;
        if already_cancelled {
            *reason.lock().unwrap() = "agent_stopped".into();
            token.cancel();
        }
        let before = runtime.inner.agent.lock().await.state.clone();
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation
            .commit_transition("unknown-before-shutdown".into(), |_scope| {
                Err(anyhow!("lost SQL acknowledgement"))
            })
            .await
            .unwrap_err();
        drop(mutation);
        let key = match runtime.inner.mutation_owner.capture().unwrap_err() {
            mutation_owner::MutationOwnerError::NeedsReconcile(key) => key,
            error => panic!("unexpected owner error: {error}"),
        };
        let events = runtime.storage().read_recent_events(100).unwrap();
        runtime.request_service_shutdown().await.unwrap_err();
        assert!(token.is_cancelled());
        assert_eq!(
            *reason.lock().unwrap(),
            if already_cancelled {
                "agent_stopped"
            } else {
                "daemon_shutdown"
            }
        );
        assert!(!runtime.accepts_execution_admission());
        assert!(runtime.spawn_owned_mutation(async {}).is_err());
        assert_eq!(runtime.inner.agent.lock().await.state, before);
        assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), before);
        assert_eq!(runtime.inner.agent.lock().await.queue.len(), 1);
        assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
        assert!(
            matches!(runtime.inner.mutation_owner.capture(), Err(mutation_owner::MutationOwnerError::NeedsReconcile(current)) if current == key)
        );
        let reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
        assert!(reservation.recovery().unwrap().unwrap().known.is_none());
        drop(reservation);
        tokio::time::timeout(Duration::from_secs(1), runtime.inner.notify.notified())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn stop_retired_identity_with_unknown_commit_preserves_original_fence() {
    for reincarnated in [false, true] {
        let (_home, _workspace, runtime, token, reason) = runtime_with_owned_run().await;
        let before = runtime.inner.agent.lock().await.state.clone();
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation
            .commit_transition("unknown-before-retirement".into(), |_scope| {
                Err(anyhow!("lost SQL acknowledgement"))
            })
            .await
            .unwrap_err();
        drop(mutation);
        let key = match runtime.inner.mutation_owner.capture().unwrap_err() {
            mutation_owner::MutationOwnerError::NeedsReconcile(key) => key,
            error => panic!("unexpected owner error: {error}"),
        };
        let mut identity = crate::types::AgentIdentityRecord::new(
            "default",
            crate::types::AgentKind::Default,
            crate::types::AgentVisibility::Public,
            crate::types::AgentOwnership::SelfOwned,
            crate::types::AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        if reincarnated {
            identity.incarnation = runtime.instance_incarnation() + 1;
            runtime
                .runtime_db()
                .transaction(|tx| {
                    crate::runtime_db::projection_fixture::clear_private_projection_fixture_tx(
                        tx, "default",
                    )
                })
                .unwrap();
        } else {
            identity.status = crate::types::AgentRegistryStatus::Deleted;
        }
        runtime
            .runtime_db()
            .agent_identities()
            .upsert(&identity)
            .unwrap();
        let events = runtime.storage().read_recent_events(100).unwrap();
        let queue = runtime
            .runtime_db()
            .queue_entries()
            .recent(Some("default"), 100)
            .unwrap();
        let error = runtime.control(ControlAction::Stop).await.unwrap_err();
        assert!(error.to_string().contains("outcome is unknown"));
        assert!(error
            .downcast_ref::<state_mutation::RuntimeMutationIdentityRetired>()
            .is_none());
        assert!(token.is_cancelled());
        assert_eq!(*reason.lock().unwrap(), "agent_identity_retired");
        assert!(!runtime.accepts_execution_admission());
        assert!(runtime.spawn_owned_mutation(async {}).is_err());
        assert_eq!(runtime.inner.agent.lock().await.state, before);
        assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), before);
        assert_eq!(runtime.inner.agent.lock().await.queue.len(), 1);
        assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
        assert_eq!(
            runtime
                .runtime_db()
                .queue_entries()
                .recent(Some("default"), 100)
                .unwrap(),
            queue
        );
        assert!(
            matches!(runtime.inner.mutation_owner.capture(), Err(mutation_owner::MutationOwnerError::NeedsReconcile(current)) if current == key)
        );
        let reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
        assert!(reservation.recovery().unwrap().unwrap().known.is_none());
    }
}

#[tokio::test]
async fn cancelled_shutdown_waiting_for_agent_lock_leaves_instance_open() {
    let (_home, _workspace, runtime, token, reason) = runtime_with_owned_run().await;
    let guard = runtime.inner.agent.lock().await;
    let before = guard.state.clone();
    let events = runtime.storage().read_recent_events(100).unwrap();
    let notified = runtime.inner.notify.notified();
    tokio::pin!(notified);
    assert!(futures_util::poll!(&mut notified).is_pending());
    {
        let shutdown = runtime.request_service_shutdown();
        tokio::pin!(shutdown);
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        assert!(runtime.accepts_execution_admission());
        assert!(!token.is_cancelled());
        assert!(futures_util::poll!(&mut notified).is_pending());
    }
    assert!(runtime.accepts_execution_admission());
    assert!(runtime.spawn_owned_mutation(async {}).is_ok());
    assert!(!token.is_cancelled());
    assert_eq!(*reason.lock().unwrap(), "operator_aborted");
    assert_eq!(guard.state, before);
    assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), before);
    assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert!(futures_util::poll!(&mut notified).is_pending());
}

fn task(id: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        agent_id: "child".into(),
        kind: TaskKind::CommandTask,
        status,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    }
}

fn task_with_wait_policy(
    id: &str,
    status: TaskStatus,
    wait_policy: crate::types::TaskWaitPolicy,
) -> TaskRecord {
    let mut task = task(id, status);
    task.detail = Some(serde_json::json!({
        "wait_policy": wait_policy,
    }));
    task
}

#[test]
fn child_blocked_reason_and_idle_waiting_defaults() {
    let queued = task_with_wait_policy(
        "queued",
        TaskStatus::Queued,
        crate::types::TaskWaitPolicy::Background,
    );
    let running = task_with_wait_policy(
        "running",
        TaskStatus::Running,
        crate::types::TaskWaitPolicy::Background,
    );
    let cancelling = task_with_wait_policy(
        "cancelling",
        TaskStatus::Cancelling,
        crate::types::TaskWaitPolicy::Background,
    );
    let active = vec![&queued, &running, &cancelling];

    assert_eq!(
        child_blocked_reason(&AgentStatus::AwakeRunning, &active),
        None,
        "case=awake_running_background_only"
    );
    assert_eq!(
        child_blocked_reason(&AgentStatus::AwaitingTask, &active),
        Some(ChildAgentBlockedReason::AwaitingManagedTask),
        "case=awaiting_task"
    );

    let mut agent = AgentState::new("child");
    agent.status = AgentStatus::AwakeIdle;
    let idle = build_child_agent_observability(&agent, None, &[], &[]);
    assert_eq!(idle.phase, ChildAgentPhase::Waiting, "case=idle_no_tasks");

    let with_bg = build_child_agent_observability(&agent, None, &[running], &[]);
    assert_ne!(
        with_bg.phase,
        ChildAgentPhase::Blocked,
        "case=idle_background_only"
    );
    assert_eq!(with_bg.blocked_reason, None, "case=idle_background_only");
}

#[test]
fn child_observability_preserves_set_semantics_without_terminal_history() {
    let mut agent = AgentState::new("child");
    agent
        .working_memory
        .current_working_memory
        .current_work_item_id = Some("child-work".into());
    agent.working_memory.current_working_memory.work_summary = Some("child summary".into());
    let mut history = vec![];
    for status in [
        TaskStatus::Completed,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
        TaskStatus::Interrupted,
    ] {
        history.push(task("terminal", status));
    }
    let mut foreign = task("foreign", TaskStatus::Cancelling);
    foreign.agent_id = "other-owner".into();
    foreign.detail = Some(serde_json::json!({"child_agent_id": "child"}));
    history.push(foreign);

    for status in [
        AgentStatus::AwakeIdle,
        AgentStatus::AwaitingTask,
        AgentStatus::AwakeRunning,
    ] {
        agent.status = status;
        for tasks in [
            vec![],
            vec![task("queued", TaskStatus::Queued)],
            vec![
                task("running", TaskStatus::Running),
                task("queued", TaskStatus::Queued),
            ],
            vec![
                task("cancelling", TaskStatus::Cancelling),
                task("running", TaskStatus::Running),
                task("queued", TaskStatus::Queued),
            ],
        ] {
            let expected = build_child_agent_observability(&agent, None, &tasks, &[]);
            assert_eq!(expected.current_work_item_id.as_deref(), Some("child-work"));
            assert_eq!(expected.work_summary.as_deref(), Some("child summary"));
            let mut all = history.clone();
            all.extend(tasks);
            all.reverse();
            assert_eq!(
                build_child_agent_observability(&agent, None, &all, &[]),
                expected
            );
        }
    }

    agent.status = AgentStatus::AwakeIdle;
    agent.last_turn_terminal = Some(crate::types::TurnTerminalRecord {
        turn_id: "completed-turn".into(),
        turn_index: 1,
        kind: crate::types::TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: None,
        no_brief_reason: None,
        checkpoint: None,
        completed_at: Utc::now(),
        duration_ms: 1,
    });
    let terminal = build_child_agent_observability(&agent, None, &history, &[]);
    assert_eq!(terminal.phase, ChildAgentPhase::Terminal);
    agent.pending = 1;
    assert_eq!(
        build_child_agent_observability(&agent, None, &history, &[]).phase,
        ChildAgentPhase::Running
    );
    agent.pending = 0;
    agent.current_run_id = Some("new-run".into());
    assert_eq!(
        build_child_agent_observability(&agent, None, &history, &[]).phase,
        ChildAgentPhase::Running
    );
}

#[test]
fn storage_fallback_ignores_background_only_tasks_for_waiting_reason() {
    let temp = tempfile::tempdir().expect("tempdir");
    let storage =
        AppStorage::new_for_agent_for_test(temp.path().to_path_buf(), "child").expect("storage");

    let mut agent = AgentState::new("child");
    agent.status = AgentStatus::AwakeIdle;
    storage
        .write_agent_for_fixture(&agent)
        .expect("write agent");
    storage
        .append_task(&task_with_wait_policy(
            "background",
            TaskStatus::Running,
            crate::types::TaskWaitPolicy::Background,
        ))
        .expect("append task");

    let snapshot =
        RuntimeHandle::child_agent_observability_from_storage(&storage, &agent).expect("view");

    assert_eq!(snapshot.blocked_reason, None);
    assert_eq!(snapshot.waiting_reason, None);
    assert_ne!(snapshot.phase, ChildAgentPhase::Blocked);
}

// --- resolve_enter_cwd: path escape safety ---

#[test]
fn resolve_enter_cwd_accepts_contained_paths_and_rejects_escapes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    let outside = dir.path().join("outside");
    for subdir in [
        root.join("src").join("lib"),
        root.join("a").join("b"),
        root.join("sub"),
        outside.clone(),
    ] {
        std::fs::create_dir_all(&subdir).unwrap();
    }

    let abs_inside = root.join("src");
    for (case, input, expected) in [
        ("none_returns_root", None, root.clone()),
        (
            "relative_inside",
            Some(Path::new("src/lib")),
            root.join("src/lib"),
        ),
        (
            "absolute_inside",
            Some(abs_inside.as_path()),
            abs_inside.clone(),
        ),
        (
            "dotdot_within_root",
            Some(Path::new("a/b/../c")),
            root.join("a/b/../c"),
        ),
        (
            "exact_root_via_dotdot",
            Some(Path::new("sub/..")),
            root.join("sub/.."),
        ),
    ] {
        let result = resolve_enter_cwd(&root, input)
            .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err}"));
        assert_eq!(result, expected, "case={case}");
    }

    for (case, input) in [
        ("relative_escape", Path::new("../escape")),
        ("absolute_escape", outside.as_path()),
        ("multiple_dotdot_escape", Path::new("../../escape")),
    ] {
        let err = resolve_enter_cwd(&root, Some(input))
            .expect_err(&format!("case={case}: escaping path must be rejected"))
            .to_string();
        assert!(
            err.contains("escapes execution root"),
            "case={case}: unexpected error: {err}"
        );
    }
}

#[tokio::test]
async fn model_override_set_and_clear_coalesce_state_and_audit_into_single_write_turn() {
    use crate::runtime::tests::support::{context_config, CountingProvider};
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(CountingProvider {
        calls: Mutex::new(0),
        reply: "unused",
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        context_config(),
    )
    .unwrap();

    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.current_run_id = Some("run-1".into());
        guard.persist_state(&runtime.inner.storage).unwrap();
    }

    let writer = runtime
        .inner
        .runtime_db
        .reader_pool_writer_weak_for_tests()
        .upgrade()
        .unwrap();
    let model_override = crate::config::ModelRouteRef::parse("unconfigured@default/model").unwrap();
    let before_set = writer.write_channel_admissions_for_tests().unwrap();
    let updated = runtime
        .set_model_override_with_service_tier(model_override.clone(), Some("high".into()), None)
        .await
        .unwrap();
    let after_set = writer.write_channel_admissions_for_tests().unwrap();
    assert_eq!(
        after_set - before_set,
        1,
        "set_model_override should persist state and audit in one write-queue turn"
    );
    assert_eq!(updated.override_model, Some(model_override));
    assert_eq!(updated.override_reasoning_effort.as_deref(), Some("high"));

    let audit_after_set = runtime
        .inner
        .runtime_db
        .audit_events()
        .recent(Some("default"), 10)
        .unwrap();
    assert!(
        audit_after_set
            .iter()
            .any(|event| event.kind == "agent_model_override_requested"),
        "expected agent_model_override_requested audit event"
    );

    let cleared = runtime.clear_model_override().await.unwrap();
    let after_clear = writer.write_channel_admissions_for_tests().unwrap();
    assert_eq!(
        after_clear - after_set,
        1,
        "clear_model_override should persist state and audit in one write-queue turn"
    );
    assert_eq!(cleared.override_model, None);
    assert_eq!(cleared.override_reasoning_effort, None);

    let audit_after_clear = runtime
        .inner
        .runtime_db
        .audit_events()
        .recent(Some("default"), 10)
        .unwrap();
    assert!(
        audit_after_clear
            .iter()
            .any(|event| event.kind == "agent_model_override_clear_requested"),
        "expected agent_model_override_clear_requested audit event"
    );
}
