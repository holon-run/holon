use super::*;
use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
use crate::types::{ActiveWorkspaceEntry, WorktreeSession};
use std::path::PathBuf;

fn worktree_state(agent_id: &str) -> AgentState {
    let mut state = AgentState::new(agent_id);
    state.status = crate::types::AgentStatus::AwakeIdle;
    state.active_workspace_entry = Some(ActiveWorkspaceEntry {
        workspace_id: "ws-1".into(),
        workspace_anchor: PathBuf::from("/tmp/holon-ws-anchor"),
        execution_root_id: "git_worktree_root:ws-1:/tmp/holon-root".into(),
        execution_root: PathBuf::from("/tmp/holon-root"),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: PathBuf::from("/tmp/holon-root"),
        occupancy_id: Some("occupancy-1".into()),
        projection_metadata: None,
    });
    state.worktree_session = Some(WorktreeSession {
        original_cwd: PathBuf::from("/tmp/holon-root"),
        original_branch: "main".into(),
        worktree_path: PathBuf::from("/tmp/holon-root"),
        worktree_branch: "issue-5080".into(),
    });
    state
}

use chrono::Utc;

fn existing_paused_home(
    state: &AgentState,
    data_dir: &Path,
    paused_at: chrono::DateTime<Utc>,
) -> AgentState {
    let old = state.active_workspace_entry.as_ref().unwrap();
    let mut next = state.clone();
    next.worktree_session = None;
    next.active_workspace_entry = Some(checked_agent_home(data_dir, &state.id).unwrap());
    next.projection_recovery_pause = Some(ProjectionRecoveryPause {
        old_workspace_id: old.workspace_id.clone(),
        old_execution_root_id: old.execution_root_id.clone(),
        reason: PROJECTION_RECOVERY_PAUSE_REASON.into(),
        paused_at,
        agent_home_confirmed_at: None,
    });
    next
}

use crate::provider::{
    AgentProvider, ConversationMessage, ProviderTurnRequest, ProviderTurnResponse, StubProvider,
};
use std::sync::Arc;

#[derive(Default)]
struct RecoveryFixtureProvider {
    prompts: tokio::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl AgentProvider for RecoveryFixtureProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut context: Vec<_> = request
            .prompt_frame
            .context_blocks
            .iter()
            .map(|block| block.text.as_str())
            .collect();
        for message in &request.conversation {
            match message {
                ConversationMessage::UserText(text) => context.push(text),
                ConversationMessage::UserBlocks(blocks) => {
                    context.extend(blocks.iter().map(|block| block.text.as_str()));
                }
                _ => {}
            }
        }
        self.prompts.lock().await.push(context.join("\n"));
        StubProvider::new("fixture response")
            .complete_turn(request)
            .await
    }

    fn configured_model_refs(&self) -> Vec<String> {
        StubProvider::new("").configured_model_refs()
    }
}

fn open_fixture_runtime(
    home: &Path,
    workspace: &WorkspaceEntry,
    provider: Arc<dyn AgentProvider>,
) -> Result<RuntimeHandle> {
    use crate::runtime::tests::support::context_config;

    RuntimeHandle::new(
        "recovery-gate",
        home.join("agent"),
        workspace.clone(),
        String::new(),
        provider,
        "recovery-gate".into(),
        context_config(),
    )
}

fn fixture_git(repo: &Path, args: &[&str]) -> Result<()> {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

async fn fixture_with_worktree(home: &Path) -> Result<(RuntimeHandle, WorkspaceEntry, PathBuf)> {
    use crate::runtime::workspace_control::ExistingWorktreePolicy;

    let repo = home.canonicalize()?.join("repo");
    std::fs::create_dir(&repo)?;
    let git = |args: &[&str]| fixture_git(&repo, args);
    git(&["init", "--quiet"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "--quiet",
        "--allow-empty",
        "-m",
        "fixture",
    ])?;
    let workspace = WorkspaceEntry::new("fixture", repo.clone(), None);
    let runtime = open_fixture_runtime(
        home,
        &workspace,
        Arc::new(StubProvider::new("fixture response")),
    )?;
    let checkout = repo.with_file_name("checkout");
    let path = checkout.to_str().context("fixture checkout path")?;
    runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "gate-fixture",
            "HEAD",
            None,
            true,
            ExistingWorktreePolicy::Error,
            Some(path),
        )
        .await?;
    Ok((runtime, workspace, checkout))
}

fn fixture_prompt(text: &str) -> crate::types::MessageEnvelope {
    use crate::types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    };

    MessageEnvelope::new(
        "recovery-gate",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
}

#[tokio::test]
async fn live_worktree_dispatches_with_background_task_but_missing_root_waits_for_settlement(
) -> Result<()> {
    use super::super::scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor};
    use crate::types::{Priority, QueueEntryStatus, TaskKind, TaskRecord, TaskStatus};

    let home = tempfile::tempdir()?;
    let (runtime, workspace, checkout) = fixture_with_worktree(home.path()).await?;
    let held = runtime.enqueue(fixture_prompt("Old project input")).await?;
    let state = runtime.agent_state().await?;
    assert_eq!(state.pending, 1);
    let active = state.active_workspace_entry.as_ref().unwrap();
    assert_eq!(active.execution_root, checkout);
    let db = &runtime.inner.runtime_db;
    let mut task = TaskRecord {
        id: crate::ids::task_id(),
        agent_id: state.id.clone(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: runtime.now(),
        updated_at: runtime.now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    };
    crate::runtime_db::repositories::upsert_task_for_fixture(db, &task)?;
    assert!(matches!(
        claim_projection_gate(&runtime, &state).await?,
        ProjectionGateDecision::Proceed
    ));

    fixture_git(
        &workspace.workspace_anchor,
        &[
            "worktree",
            "remove",
            checkout.to_str().context("fixture checkout path")?,
        ],
    )?;
    let mut root = db
        .execution_root_entries()
        .get(&active.execution_root_id)?
        .context("fixture worktree registration")?;
    let metadata = root
        .worktree
        .as_mut()
        .context("fixture worktree metadata")?;
    metadata.generation = None;
    metadata.git_common_dir = None;
    db.execution_root_entries().upsert(&root)?;
    assert!(super::super::worktree_evidence::require_double_absent(&workspace, &root).is_err());
    db.queue_entries().upsert(&crate::types::QueueEntryRecord {
        message_id: "historical-interjection".into(),
        agent_id: state.id.clone(),
        priority: Priority::Interject,
        status: QueueEntryStatus::Interjected,
        created_at: runtime.now(),
        updated_at: runtime.now(),
    })?;
    assert!(matches!(
        claim_projection_gate(&runtime, &state).await?,
        ProjectionGateDecision::Blocked {
            reason: "in_flight_business",
            ..
        }
    ));
    let scheduler = SchedulerDecisionExecutor::new(&runtime);
    assert!(matches!(
        scheduler.poll().await?,
        RunLoopPoll::AuthorityBlocked
    ));
    let blocked = runtime.agent_state().await?;
    assert_eq!(blocked.active_workspace_entry, state.active_workspace_entry);
    let blocker = blocked.projection_dispatch_block.unwrap();
    assert_eq!(blocker.reason, "in_flight_business");
    assert!(matches!(
        scheduler.poll().await?,
        RunLoopPoll::AuthorityBlocked
    ));
    assert_eq!(
        runtime.agent_state().await?.projection_dispatch_block,
        Some(blocker)
    );
    assert_eq!(
        db.queue_entries().latest(&held.id)?.unwrap().status,
        QueueEntryStatus::Queued
    );

    task.status = TaskStatus::Completed;
    crate::runtime_db::repositories::upsert_task_for_fixture(db, &task)?;
    assert!(matches!(
        claim_projection_gate(&runtime, &state).await?,
        ProjectionGateDecision::Recover(_)
    ));
    {
        // A loaded runtime can retain a run ID after its handle vanishes.
        let mut guard = runtime.begin_mutation().await?;
        guard.state.current_run_id = Some(crate::ids::run_id());
        guard.persist_state(&runtime.inner.storage).await?;
    }
    let RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
        anyhow::bail!("expected original input to dispatch without confirmation");
    };
    assert_eq!(scheduled.message.id, held.id);
    let recovered = &scheduled.running_state;
    let entry = recovered.active_workspace_entry.as_ref().unwrap();
    assert_eq!(entry.workspace_id, format!("agent_home:{}", state.id));
    assert_eq!(entry.cwd, runtime.inner.storage.data_dir());
    assert!(recovered.worktree_session.is_none());
    assert!(recovered.projection_dispatch_block.is_none());
    assert!(recovered.projection_recovery_pause.is_none());
    assert_eq!(
        recovered
            .projection_recovery_notice
            .as_ref()
            .unwrap()
            .old_execution_root,
        checkout
    );
    assert_eq!(
        db.queue_entries().latest(&held.id)?.unwrap().status,
        QueueEntryStatus::Dequeued
    );
    assert_eq!(
        db.execution_root_entries().get(&active.execution_root_id)?,
        Some(root)
    );
    Ok(())
}

#[test]
fn preflight_blocks_on_durable_pause_marker() {
    let mut state = worktree_state("agent-a");
    state.projection_recovery_pause = Some(ProjectionRecoveryPause {
        old_workspace_id: "ws-1".into(),
        old_execution_root_id: "root-1".into(),
        reason: PROJECTION_RECOVERY_PAUSE_REASON.into(),
        paused_at: Utc::now(),
        agent_home_confirmed_at: None,
    });
    match state_preflight(&state) {
        ProjectionPreflight::Blocked { reason, .. } => {
            assert_eq!(reason, "projection_recovery_pause");
        }
        ProjectionPreflight::Proceed => panic!("expected block, got Proceed"),
        ProjectionPreflight::WorktreeRoot => panic!("expected block, got WorktreeRoot"),
    }
}

#[tokio::test]
async fn missing_root_recovery_preserves_original_queue_across_restarts() -> Result<()> {
    use super::super::scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor};
    use super::super::{workspace_control::WorkspaceSwitchTarget, LoopControlOptions};
    use crate::types::{Priority, QueueEntryRecord, QueueEntryStatus};

    for (count, restart_after_commit) in [(3, false), (1, true)] {
        let home = tempfile::tempdir()?;
        let (runtime, workspace, checkout) = fixture_with_worktree(home.path()).await?;
        let mut messages = Vec::new();
        for text in [
            "Original assignment now obsolete",
            "Second input",
            "Third input",
        ]
        .into_iter()
        .take(count)
        {
            messages.push(runtime.enqueue(fixture_prompt(text)).await?);
        }
        let state = runtime.agent_state().await?;
        let root_id = &state
            .active_workspace_entry
            .as_ref()
            .unwrap()
            .execution_root_id;
        let db = &runtime.inner.runtime_db;
        let mut root = db
            .execution_root_entries()
            .get(root_id)?
            .context("fixture root")?;
        let metadata = root.worktree.as_mut().context("fixture metadata")?;
        metadata.generation = None;
        metadata.git_common_dir = None;
        db.execution_root_entries().upsert(&root)?;
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: "historical-interjection".into(),
            agent_id: state.id.clone(),
            priority: Priority::Interject,
            status: QueueEntryStatus::Interjected,
            created_at: runtime.now(),
            updated_at: runtime.now(),
        })?;
        fixture_git(
            &workspace.workspace_anchor,
            &[
                "worktree",
                "remove",
                checkout.to_str().context("fixture path")?,
            ],
        )?;
        if restart_after_commit {
            let mut guard = runtime.begin_mutation().await?;
            let expected = guard.state.clone();
            let ProjectionGateDecision::Recover(evidence) =
                claim_projection_gate(&runtime, &expected).await?
            else {
                anyhow::bail!("fixture cannot recover before restart");
            };
            recover_to_agent_home(&runtime, &mut guard, &expected, &evidence).await?;
            for message in &messages {
                assert_eq!(
                    db.queue_entries().latest(&message.id)?.unwrap().status,
                    QueueEntryStatus::Queued
                );
            }
        }
        drop(runtime);

        let provider = Arc::new(RecoveryFixtureProvider::default());
        let runtime = open_fixture_runtime(home.path(), &workspace, provider.clone())?;
        runtime.bootstrap_with_startup_observation(None).await?;
        let scheduler = SchedulerDecisionExecutor::new(&runtime);
        // Expect original IDs, never a replay or replacement.
        for (index, expected) in messages.iter().enumerate() {
            let RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
                anyhow::bail!("original input {index} did not dispatch after restart");
            };
            assert_eq!(scheduled.message.id, expected.id);
            let running = &scheduled.running_state;
            let active = running.active_workspace_entry.as_ref().unwrap();
            assert_eq!(
                active.workspace_id,
                crate::types::agent_home_workspace_id(&state.id)
            );
            assert_eq!(active.cwd, runtime.inner.storage.data_dir());
            assert_eq!(
                running
                    .projection_recovery_notice
                    .as_ref()
                    .unwrap()
                    .old_execution_root,
                checkout
            );
            runtime
                .process_scheduled_interactive_message_for_test(
                    scheduled,
                    LoopControlOptions {
                        max_tool_rounds: None,
                    },
                )
                .await?;
            if index == 0 {
                let prompts = provider.prompts.lock().await;
                let prompt = prompts
                    .first()
                    .context("provider did not receive a prompt")?;
                assert!(prompt.contains("Original assignment now obsolete"));
                assert!(prompt.contains("holon workspace switch"));
                assert!(prompt.contains(&checkout.display().to_string()));
                assert!(prompt.contains("now in your AgentHome"));
            }
        }
        assert!(matches!(scheduler.poll().await?, RunLoopPoll::Idle));
        assert_eq!(provider.prompts.lock().await.len(), count);
        let db = &runtime.inner.runtime_db;
        for message in &messages {
            assert_eq!(
                db.queue_entries().latest(&message.id)?.unwrap().status,
                QueueEntryStatus::Processed
            );
        }
        let fresh = runtime
            .enqueue(fixture_prompt("New input after recovery"))
            .await?;
        let RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
            anyhow::bail!("new input did not dispatch after restart");
        };
        assert_eq!(scheduled.message.id, fresh.id);
        runtime
            .process_scheduled_interactive_message_for_test(
                scheduled,
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await?;
        assert_eq!(
            db.queue_entries().latest(&fresh.id)?.unwrap().status,
            QueueEntryStatus::Processed
        );
        runtime
            .switch_workspace_target(
                WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
                None,
            )
            .await?;
        let switched = runtime.agent_state().await?;
        assert_eq!(
            switched.active_workspace_entry.unwrap().workspace_id,
            workspace.workspace_id
        );
        assert!(switched.projection_recovery_notice.is_none());
        assert_eq!(db.execution_root_entries().get(root_id)?, Some(root));
        assert!(!checkout.try_exists()?);
    }
    Ok(())
}

#[test]
fn agent_home_confirmation_only_releases_provably_local_work() {
    use crate::types::{
        AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
        MessageKind, MessageOrigin, Priority, QueueEntryRecord, QueueEntryStatus, WorkItemRecord,
        WorkItemState,
    };
    use RecoveryQueueAdmission::*;

    let old = worktree_state("agent-a");
    let temp = tempfile::tempdir().unwrap();
    let paused_at = Utc::now();
    let confirmed_at = paused_at + chrono::TimeDelta::seconds(1);
    let mut state = existing_paused_home(&old, temp.path(), paused_at);
    let mut prompt = MessageEnvelope::new(
        "agent-a",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Inspect workspace state".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    prompt.created_at = confirmed_at + chrono::TimeDelta::seconds(1);
    let mut entry = QueueEntryRecord {
        message_id: prompt.id.clone(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: prompt.created_at,
        updated_at: prompt.created_at,
    };
    assert_eq!(recovery_queue_admission(&state, &prompt, &entry), Hold);
    state
        .projection_recovery_pause
        .as_mut()
        .unwrap()
        .agent_home_confirmed_at = Some(confirmed_at);
    assert!(matches!(
        state_preflight(&state),
        ProjectionPreflight::Proceed
    ));
    assert_eq!(
        recovery_queue_admission(&state, &prompt, &entry),
        IsolatedOperator
    );
    prompt.work_item_id = Some("old-work".into());
    assert_eq!(recovery_queue_admission(&state, &prompt, &entry), Hold);
    prompt.work_item_id = None;
    prompt.admission_context = Some(AdmissionContext::PublicUnauthenticated);
    assert_eq!(recovery_queue_admission(&state, &prompt, &entry), Hold);
    prompt.admission_context = Some(AdmissionContext::ControlAuthenticated);
    entry.created_at = paused_at;
    assert_eq!(recovery_queue_admission(&state, &prompt, &entry), Hold);

    let mut work = WorkItemRecord::new("agent-a", "agent-local maintenance", WorkItemState::Open);
    work.workspace_id = old
        .active_workspace_entry
        .as_ref()
        .unwrap()
        .workspace_id
        .clone();
    work.created_at = prompt.created_at;
    assert!(!is_new_agent_home_work(&state, &work));
    work.workspace_id = crate::types::agent_home_workspace_id("agent-a");
    work.created_at = paused_at;
    assert!(!is_new_agent_home_work(&state, &work));
    work.created_at = prompt.created_at;
    assert!(is_new_agent_home_work(&state, &work));
    let mut tick = MessageEnvelope::new(
        "agent-a",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_queue".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Continue agent-local work".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    tick.work_item_id = Some(work.id);
    tick.created_at = prompt.created_at;
    entry.message_id = tick.id.clone();
    entry.created_at = tick.created_at;
    assert_eq!(
        recovery_queue_admission(&state, &tick, &entry),
        AgentHomeWork
    );

    state.active_workspace_entry = old.active_workspace_entry;
    assert_eq!(recovery_queue_admission(&state, &tick, &entry), Hold);
    state.projection_recovery_pause = None;
    assert_eq!(recovery_queue_admission(&state, &tick, &entry), Ordinary);
}

#[test]
fn agent_home_task_result_requires_post_confirmation_task_and_work_binding() {
    use crate::types::{
        AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
        MessageKind, MessageOrigin, Priority, QueueEntryRecord, QueueEntryStatus, TaskKind,
        TaskRecord, TaskStatus, WorkItemRecord, WorkItemState,
    };
    use RecoveryQueueAdmission::*;

    let old = worktree_state("agent-a");
    let home = tempfile::tempdir().unwrap();
    let confirmed_at = Utc::now();
    let fresh = confirmed_at + chrono::TimeDelta::seconds(1);
    let mut state = existing_paused_home(&old, home.path(), confirmed_at);
    let mut work = WorkItemRecord::new("agent-a", "AgentHome work", WorkItemState::Open);
    work.workspace_id = crate::types::agent_home_workspace_id("agent-a");
    work.created_at = fresh;
    let task = TaskRecord {
        id: "task-a".into(),
        agent_id: "agent-a".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: fresh,
        updated_at: fresh,
        parent_message_id: None,
        work_item_id: Some(work.id.clone()),
        summary: None,
        detail: None,
        recovery: None,
    };
    let mut message = MessageEnvelope::new(
        "agent-a",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "Task completed".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    message.created_at = fresh;
    message.task_id = Some(task.id.clone());
    message.work_item_id = Some(work.id.clone());
    let entry = QueueEntryRecord {
        message_id: message.id.clone(),
        agent_id: "agent-a".into(),
        priority: Priority::Next,
        status: QueueEntryStatus::Queued,
        created_at: fresh,
        updated_at: fresh,
    };

    assert_eq!(recovery_queue_admission(&state, &message, &entry), Hold);
    state
        .projection_recovery_pause
        .as_mut()
        .unwrap()
        .agent_home_confirmed_at = Some(confirmed_at);
    assert_eq!(
        recovery_queue_admission(&state, &message, &entry),
        AgentHomeTask
    );
    assert!(is_new_agent_home_task(&state, &message, &task, &work));

    for held_task in [
        TaskRecord {
            created_at: confirmed_at - chrono::TimeDelta::seconds(1),
            ..task.clone()
        },
        TaskRecord {
            work_item_id: None,
            ..task.clone()
        },
        TaskRecord {
            work_item_id: Some("other-work".into()),
            ..task.clone()
        },
        TaskRecord {
            agent_id: "agent-b".into(),
            ..task.clone()
        },
    ] {
        assert!(!is_new_agent_home_task(&state, &message, &held_task, &work));
    }
    for held_work in [
        WorkItemRecord {
            created_at: confirmed_at - chrono::TimeDelta::seconds(1),
            ..work.clone()
        },
        WorkItemRecord {
            workspace_id: old.active_workspace_entry.unwrap().workspace_id,
            ..work.clone()
        },
        WorkItemRecord {
            agent_id: "agent-b".into(),
            ..work.clone()
        },
    ] {
        assert!(!is_new_agent_home_task(&state, &message, &task, &held_work));
    }
    let mut unbound = message.clone();
    unbound.work_item_id = None;
    assert_eq!(recovery_queue_admission(&state, &unbound, &entry), Hold);
    unbound.work_item_id = Some(work.id.clone());
    unbound.task_id = Some("different-task".into());
    assert_eq!(recovery_queue_admission(&state, &unbound, &entry), Hold);
}

#[test]
fn preflight_passes_non_worktree_and_distinguishes_in_flight_execution() {
    let mut home = worktree_state("agent-a");
    home.active_workspace_entry = None;
    assert!(matches!(
        state_preflight(&home),
        ProjectionPreflight::Proceed
    ));

    let mut running = worktree_state("agent-b");
    running.current_run_id = Some("run-1".into());
    assert!(has_execution_in_flight(&running));
    assert!(matches!(
        state_preflight(&running),
        ProjectionPreflight::WorktreeRoot
    ));
}

#[test]
fn preflight_reaches_worktree_root_for_idle_holder() {
    assert!(matches!(
        state_preflight(&worktree_state("agent-c")),
        ProjectionPreflight::WorktreeRoot
    ));
}

#[test]
fn recovery_state_swaps_projection_without_pause() {
    let state = worktree_state("agent-d");
    let evidence = RecoveredProjection {
        workspace_id: "ws-1".into(),
        execution_root_id: state
            .active_workspace_entry
            .as_ref()
            .unwrap()
            .execution_root_id
            .clone(),
        execution_root: PathBuf::from("/tmp/holon-root"),
        occupancies: Vec::new(),
        last_known_repo: Some(PathBuf::from("/tmp/holon-ws-anchor")),
        last_known_branch: Some("issue-5080".into()),
        last_known_head_commit: Some("deadbeef".into()),
        unavailable_reason: "directory_missing".into(),
    };
    let data = tempfile::tempdir().unwrap();
    let next = build_agent_home_recovery_state(&state, data.path(), &evidence).unwrap();
    assert!(next.worktree_session.is_none());
    let entry = next.active_workspace_entry.as_ref().unwrap();
    assert_eq!(
        entry.projection_kind,
        WorkspaceProjectionKind::CanonicalRoot
    );
    assert!(next.projection_recovery_pause.is_none());
    let notice = next.projection_recovery_notice.as_ref().unwrap();
    assert_eq!(notice.old_execution_root_id, evidence.execution_root_id);
    assert_eq!(notice.old_execution_root, evidence.execution_root);
    // Old tasks and posture semantics are preserved.
    assert_eq!(next.id, state.id);
    assert_eq!(next.status, state.status);
}

#[tokio::test]
async fn projection_recovery_without_occupancy_distinguishes_moved_blocks_on_live_exec_and_skips_unrelated_history(
) -> Result<()> {
    use crate::runtime::workspace::{WorkspaceExecutionObservation, WorkspaceExecutionState};
    use crate::runtime::worktree_evidence::test_hooks::GitCallRecorder;
    use crate::system::WorkspaceUsageIntent;

    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let repo = base.join("repo-target");
    std::fs::create_dir_all(&repo)?;
    fixture_git(&repo, &["init", "-q", "-b", "main"])?;
    fixture_git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    )?;
    // Unrelated repository with its own historical root that single-root recovery must NOT probe.
    let unrelated_repo = base.join("repo-unrelated");
    std::fs::create_dir_all(&unrelated_repo)?;
    fixture_git(&unrelated_repo, &["init", "-q", "-b", "main"])?;
    fixture_git(
        &unrelated_repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    )?;
    let unrelated_ws = host.ensure_workspace_entry(unrelated_repo.clone())?;
    host.runtime_db()
        .execution_root_entries()
        .upsert(&crate::types::ExecutionRootEntry {
            execution_root_id: "unrelated-historical-root".into(),
            workspace_id: unrelated_ws.workspace_id.clone(),
            filesystem_path: base.join("unrelated-missing-wt"),
            root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            worktree: None,
            created_at: chrono::Utc::now(),
            removed_at: None,
        })?;

    let ws = runtime.attach_workspace_path(repo.clone()).await?.workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &ws.workspace_id,
            "feat-moved-recovery",
            "main",
            None,
            true,
            crate::runtime::workspace_control::ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let wt_id = created.execution_root_id.unwrap();
    let wt_path = created.worktree_path.unwrap();
    let wt_moved = base.join("moved-destination");
    std::fs::write(wt_path.join("sentinel.txt"), "keep-moved")?;

    // Remove all workspace_occupancies rows and clear occupancy_id on active selection
    // to prove projection recovery operates purely on durable selection + target evidence.
    host.runtime_db().transaction(|tx| {
        tx.execute("DELETE FROM workspace_occupancies", [])?;
        Ok(())
    })?;
    {
        let mut guard = runtime.begin_mutation().await?;
        guard
            .state
            .active_workspace_entry
            .as_mut()
            .unwrap()
            .occupancy_id = None;
        guard.persist_state(&runtime.inner.storage).await?;
    }

    // Externally move the worktree.
    fixture_git(
        &repo,
        &[
            "worktree",
            "move",
            wt_path.to_str().unwrap(),
            wt_moved.to_str().unwrap(),
        ],
    )?;

    let agent_id = runtime.agent_id().await?;
    let state = runtime.agent_state().await?;

    // Live execution in host registry must block projection recovery even when current_run_id is None.
    let obs = WorkspaceExecutionObservation {
        execution_id: "exec-recovery-block".into(),
        holder_agent_id: agent_id.clone(),
        holder_incarnation: Some(runtime.instance_incarnation()),
        workspace_id: Some(ws.workspace_id.clone()),
        execution_root_id: Some(wt_id.clone()),
        root_generation: None,
        execution_root_path: Some(wt_path.clone()),
        intent: Some(WorkspaceUsageIntent::Write),
        state: WorkspaceExecutionState::Running,
    };
    host.registry_for_test()
        .register_live_execution_observation(obs);
    match claim_projection_gate(&runtime, &state).await? {
        ProjectionGateDecision::Blocked { reason, .. } => {
            assert_eq!(reason, "in_flight_business");
        }
        other => anyhow::bail!("expected in_flight_business while live exec active, got {other:?}"),
    }
    host.registry_for_test()
        .clear_live_execution_observation("exec-recovery-block");

    // Probe target root only: unrelated_repo must receive ZERO Git calls.
    let recorder = GitCallRecorder::under(&base);
    let decision = claim_projection_gate(&runtime, &state).await?;
    let calls = recorder.snapshot();
    assert!(
        calls.iter().all(|c| !c.path.starts_with(&unrelated_repo)),
        "single-root recovery must not probe unrelated repositories: {calls:?}"
    );
    let ProjectionGateDecision::Recover(evidence) = decision else {
        anyhow::bail!("expected Recover decision after live exec cleared, got {decision:?}");
    };
    assert_eq!(evidence.unavailable_reason, "worktree_moved");
    assert!(evidence.occupancies.is_empty());

    // Commit recovery to AgentHome without reconstructing occupancy or archiving the moved root.
    {
        let mut guard = runtime.begin_mutation().await?;
        recover_to_agent_home(&runtime, &mut guard, &state, &evidence).await?;
    }
    let after = runtime.agent_state().await?;
    assert_eq!(
        after.active_workspace_entry.as_ref().unwrap().workspace_id,
        crate::types::agent_home_workspace_id(&agent_id)
    );
    let notice = after
        .projection_recovery_notice
        .as_ref()
        .expect("recovery notice preserved");
    assert_eq!(notice.unavailable_reason.as_deref(), Some("worktree_moved"));
    assert!(
        host.runtime_db()
            .workspace_occupancies()
            .latest_all()?
            .is_empty(),
        "recovery must not reconstruct occupancy rows"
    );
    assert!(
        host.runtime_db()
            .execution_root_entries()
            .get(&wt_id)?
            .unwrap()
            .removed_at
            .is_none(),
        "AgentHome fallback must not archive the moved root"
    );
    assert_eq!(
        std::fs::read_to_string(wt_moved.join("sentinel.txt"))?,
        "keep-moved"
    );
    Ok(())
}
