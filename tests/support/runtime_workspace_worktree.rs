#![allow(dead_code, unused_imports)]

// Shared runtime integration fixtures and test implementations.
// Domain-focused suites in sibling files call into these functions so coverage
// stays grouped by runtime contract without duplicating the heavy setup layer.
//
// This file now focuses on domain-specific test logic, while reusable
// provider implementations and shared harness helpers have been moved to
// runtime_providers.rs and runtime_helpers.rs respectively.

use crate::support::runtime_helpers::ready_agent_summary;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use holon::{
    config::{AppConfig, ControlAuthMode},
    host::RuntimeHost,
    ingress::{WakeDisposition, WakeHint},
    provider::{
        AgentProvider, ConversationMessage, ModelBlock, ProviderTurnRequest, ProviderTurnResponse,
        StubProvider,
    },
    system::{WorkspaceAccessMode, WorkspaceProjectionKind},
    tool::{ToolCall, ToolError, ToolRegistry, ToolResult},
    types::{
        AgentKind, AgentProfilePreset, AgentStatus, AuthorityClass, BriefKind,
        CallbackDeliveryMode, ChildAgentPhase, ClosureOutcome, CommandTaskSpec, ControlAction,
        ExternalTriggerStatus, FailureArtifactCategory, MessageBody, MessageEnvelope, MessageKind,
        MessageOrigin, OperatorNotificationBoundary, OperatorTransportBinding,
        OperatorTransportBindingStatus, OperatorTransportCapabilities,
        OperatorTransportDeliveryAuth, OperatorTransportDeliveryAuthKind, Priority, TaskStatus,
        TodoItem, TodoItemState, TokenUsage, TranscriptEntry, TranscriptEntryKind, WaitingReason,
        WorkItemState, WorkspaceProjectionMetadata,
    },
};
use serde_json::json;
use tokio::sync::Mutex;

use tokio::time::{sleep, Duration};

use crate::support::runtime_helpers::{
    aggressive_compaction_config, git, init_git_repo, operator_transport_binding,
    parse_tool_result_payload, parse_tool_result_value, test_config, wait_for_worktree_presence,
    wait_until, wait_until_async, wait_until_async_for,
};
use crate::support::runtime_providers::{
    DelayedTextProvider, DelegatedBoundaryProvider, FileEditingProvider, LongShellProvider,
    RecordingPromptProvider, RuntimeFailureProvider, ShellProvider,
    SleepOnlyCompletionAfterTextProvider, TerminalResultBriefProvider, ToolErrorProvider,
    ToolUsingProvider, TruncatedShellReinjectionProvider, UseWorkspaceProvider,
    VerboseRuntimeFailureProvider, WakeHintProvider, WorktreeCapturingProvider,
    WorktreeLifecycleProvider,
};
use crate::support::runtime_tasks::TaskResultReentryProvider;
use crate::support::{attach_default_workspace, TestConfigBuilder};

// ============================================================================
// Runtime workspace and worktree domain test support
pub async fn task_output_returns_worktree_subagent_result_text() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;

    let provider = Arc::new(TaskResultReentryProvider::new(Arc::new(
        WorktreeCapturingProvider::new("worktree subagent result"),
    )));
    let host = RuntimeHost::new_with_provider(config, provider.clone())?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;
    let registry = ToolRegistry::new(runtime.workspace_root());

    let task = runtime
        .schedule_child_agent_task(
            "delegate worktree task".into(),
            "return a worktree result".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;

    provider
        .observe_result(&runtime, &task.id, "worktree subagent result")
        .await?;
    let (result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &ToolCall {
                id: "tool-task-output-worktree".into(),
                name: "TaskStatus".into(),
                input: json!({ "task_id": task.id }),
            },
        )
        .await?;
    let value: serde_json::Value = parse_tool_result_payload(&result)?;
    assert_eq!(value["task"]["task_id"], task.id);
    assert_eq!(value["task"]["kind"], "child_agent_task");
    assert_eq!(value["task"]["status"], "completed");
    assert!(value["task"].get("output_preview").is_none());
    Ok(())
}

pub async fn enter_worktree_tool_switches_workspace_and_restores_on_reload() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    let base_ref = init_git_repo(&workspace)?;
    let branch_name = "feature-enter-worktree";

    let host = RuntimeHost::new_with_provider(
        config.clone(),
        Arc::new(UseWorkspaceProvider::new(
            workspace.clone(),
            branch_name,
            base_ref,
        )),
    )?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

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
                text: "enter a managed worktree".into(),
            },
        ))
        .await?;

    wait_for_worktree_presence(&runtime, true).await?;
    let session = runtime.agent_state().await?;
    let worktree_path = session
        .active_workspace_entry
        .as_ref()
        .expect("missing active worktree")
        .execution_root
        .clone();
    assert!(worktree_path.exists());
    assert_eq!(runtime.workspace_root(), worktree_path);
    assert_eq!(
        git(
            &runtime.workspace_root(),
            &["rev-parse", "--abbrev-ref", "HEAD"]
        )?,
        branch_name
    );

    let events = runtime.recent_events(40).await?;
    assert!(events.iter().any(|event| event.kind == "workspace_entered"));

    let restarted_host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let restarted_runtime = restarted_host.default_runtime().await?;
    assert_eq!(restarted_runtime.workspace_root(), worktree_path);
    Ok(())
}

pub async fn use_workspace_path_adopts_attached_parent_for_existing_git_worktree() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;
    let external_worktree = workspace
        .parent()
        .expect("workspace should have parent")
        .join(format!("manual-worktree-{}", uuid::Uuid::new_v4().simple()));
    git(
        &workspace,
        &[
            "worktree",
            "add",
            external_worktree.to_str().expect("utf8 worktree path"),
            "-b",
            "manual-worktree",
        ],
    )?;

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;
    let registry = ToolRegistry::new(runtime.workspace_root());
    let original_workspace_id = runtime
        .agent_state()
        .await?
        .active_workspace_entry
        .as_ref()
        .map(|entry| entry.workspace_id.clone())
        .expect("default workspace should be active");

    let (result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &ToolCall {
                id: "tool-use-existing-worktree".into(),
                name: "UseWorkspace".into(),
                input: json!({ "path": external_worktree }),
            },
        )
        .await?;
    let value = parse_tool_result_payload(&result)?;

    assert_eq!(value["workspace_id"], original_workspace_id);
    assert_eq!(
        PathBuf::from(value["workspace_anchor"].as_str().unwrap()),
        workspace
    );
    assert_eq!(
        PathBuf::from(value["execution_root"].as_str().unwrap()),
        external_worktree
    );
    assert_eq!(value["projection_kind"], "git_worktree_root");
    let summary = result.summary_text().unwrap_or_default();
    assert!(summary.contains("detected an existing git worktree"));
    assert!(summary.contains("migrate to SwitchWorkspace"));

    let state = runtime.agent_state().await?;
    let active = state
        .active_workspace_entry
        .expect("external worktree should be active");
    assert_eq!(active.workspace_id, original_workspace_id);
    assert_eq!(active.workspace_anchor, workspace);
    assert_eq!(active.execution_root, external_worktree);
    assert_eq!(
        active.projection_kind,
        WorkspaceProjectionKind::GitWorktreeRoot
    );
    assert!(state.worktree_session.is_none());
    assert!(matches!(
        active.projection_metadata.as_ref(),
        Some(WorkspaceProjectionMetadata::ExistingGitWorktree(_))
    ));
    Ok(())
}

pub async fn enter_workspace_conflict_preserves_existing_occupancy() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let workspace_entry = host.ensure_workspace_entry(workspace.clone())?;

    let default_runtime = host.default_runtime().await?;
    default_runtime.attach_workspace(&workspace_entry).await?;
    default_runtime
        .enter_workspace(
            &workspace_entry,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::SharedRead,
            Some(workspace.clone()),
            None,
        )
        .await?;

    host.create_named_agent("alpha", None).await?;
    let alpha = host.get_or_create_agent("alpha").await?;
    alpha.attach_workspace(&workspace_entry).await?;
    alpha
        .enter_workspace(
            &workspace_entry,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::ExclusiveWrite,
            Some(workspace.clone()),
            None,
        )
        .await?;

    let error = default_runtime
        .enter_workspace(
            &workspace_entry,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::ExclusiveWrite,
            Some(workspace.clone()),
            None,
        )
        .await
        .expect_err("exclusive_write conflict should fail");
    assert!(error
        .to_string()
        .contains("already has an exclusive_write holder"));

    let state = default_runtime.agent_state().await?;
    let active_entry = state
        .active_workspace_entry
        .expect("shared_read entry should still be active");
    assert_eq!(active_entry.access_mode, WorkspaceAccessMode::SharedRead);

    let summary = ready_agent_summary(&default_runtime).await?;
    let occupancy = summary
        .active_workspace_occupancy
        .as_ref()
        .expect("shared_read occupancy should still be held");
    assert_eq!(occupancy.access_mode, WorkspaceAccessMode::SharedRead);
    Ok(())
}

pub async fn detach_workspace_persists_empty_binding_across_restart() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    let agent_home_id = holon::types::agent_home_workspace_id(config.default_agent_id.as_str());
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;

    let host =
        RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("unused")))?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;
    let workspace_id = runtime
        .agent_state()
        .await?
        .active_workspace_entry
        .as_ref()
        .map(|e| e.workspace_id.clone())
        .expect("default workspace should be active");

    runtime.exit_workspace().await?;
    runtime.detach_workspace(&workspace_id).await?;
    let state = runtime.agent_state().await?;
    assert_eq!(
        state
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.as_str()),
        Some(agent_home_id.as_str())
    );
    assert!(state.active_workspace_entry.is_some());
    assert_eq!(state.attached_workspaces, vec![agent_home_id.clone()]);

    let restarted_host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let restarted_runtime = restarted_host.default_runtime().await?;
    let restarted_state = restarted_runtime.agent_state().await?;
    assert_eq!(
        restarted_state
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.clone())
            .as_deref(),
        Some(agent_home_id.as_str())
    );
    assert!(restarted_state.active_workspace_entry.is_some());
    Ok(())
}

pub async fn enter_worktree_projection_honors_requested_cwd() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;
    let workspace_entry = host.ensure_workspace_entry(workspace.clone())?;

    runtime
        .enter_workspace(
            &workspace_entry,
            WorkspaceProjectionKind::GitWorktreeRoot,
            WorkspaceAccessMode::ExclusiveWrite,
            Some(Path::new("nested/src").to_path_buf()),
            Some("feature-worktree-cwd".into()),
        )
        .await?;

    let state = runtime.agent_state().await?;
    let worktree = state
        .worktree_session
        .clone()
        .expect("missing worktree session");
    let active_entry = state
        .active_workspace_entry
        .expect("missing active workspace entry");
    assert_eq!(active_entry.cwd, worktree.worktree_path.join("nested/src"));

    runtime.exit_workspace().await?;
    assert!(worktree.worktree_path.exists());
    Ok(())
}

pub async fn exit_worktree_keep_restores_workspace_and_persists_state() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    let agent_home_id = holon::types::agent_home_workspace_id(config.default_agent_id.as_str());
    std::fs::create_dir_all(&workspace)?;
    let base_ref = init_git_repo(&workspace)?;
    let branch_name = "feature-exit-keep";

    let host = RuntimeHost::new_with_provider(
        config.clone(),
        Arc::new(WorktreeLifecycleProvider::new(
            workspace.clone(),
            branch_name,
            base_ref,
            format!("\"workspace_id\":\"{agent_home_id}\""),
        )),
    )?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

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
                text: "enter a managed worktree".into(),
            },
        ))
        .await?;
    wait_for_worktree_presence(&runtime, true).await?;

    let worktree_path = runtime
        .agent_state()
        .await?
        .active_workspace_entry
        .expect("missing active worktree")
        .execution_root;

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
                text: "exit the worktree but keep it".into(),
            },
        ))
        .await?;
    wait_for_worktree_presence(&runtime, false).await?;

    assert_eq!(
        runtime
            .agent_state()
            .await?
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.clone())
            .as_deref(),
        Some(agent_home_id.as_str())
    );
    assert!(worktree_path.exists());

    let restarted_host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let restarted_runtime = restarted_host.default_runtime().await?;
    let restarted_state = restarted_runtime.agent_state().await?;
    assert_eq!(
        restarted_state
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.clone())
            .as_deref(),
        Some(agent_home_id.as_str())
    );
    assert!(restarted_state.worktree_session.is_none());
    Ok(())
}

pub async fn exit_worktree_does_not_remove_clean_worktree() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    let agent_home_id = holon::types::agent_home_workspace_id(config.default_agent_id.as_str());
    std::fs::create_dir_all(&workspace)?;
    let base_ref = init_git_repo(&workspace)?;
    let branch_name = "feature-exit-remove";

    let host = RuntimeHost::new_with_provider(
        config.clone(),
        Arc::new(WorktreeLifecycleProvider::new(
            workspace.clone(),
            branch_name,
            base_ref,
            format!("\"workspace_id\":\"{agent_home_id}\""),
        )),
    )?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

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
                text: "enter a managed worktree".into(),
            },
        ))
        .await?;
    wait_for_worktree_presence(&runtime, true).await?;

    let worktree_path = runtime
        .agent_state()
        .await?
        .active_workspace_entry
        .expect("missing active worktree")
        .execution_root;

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
                text: "exit the worktree".into(),
            },
        ))
        .await?;
    wait_for_worktree_presence(&runtime, false).await?;

    assert_eq!(
        runtime
            .agent_state()
            .await?
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.clone())
            .as_deref(),
        Some(agent_home_id.as_str())
    );
    assert!(worktree_path.exists());

    let restarted_host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let restarted_runtime = restarted_host.default_runtime().await?;
    let restarted_state = restarted_runtime.agent_state().await?;
    assert_eq!(
        restarted_state
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.clone())
            .as_deref(),
        Some(agent_home_id.as_str())
    );
    assert!(restarted_state.worktree_session.is_none());
    Ok(())
}

pub async fn exit_worktree_does_not_remove_dirty_worktree() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    let agent_home_id = holon::types::agent_home_workspace_id(config.default_agent_id.as_str());
    std::fs::create_dir_all(&workspace)?;
    let base_ref = init_git_repo(&workspace)?;
    let branch_name = "feature-exit-refuse";

    let host = RuntimeHost::new_with_provider(
        config.clone(),
        Arc::new(WorktreeLifecycleProvider::new(
            workspace.clone(),
            branch_name,
            base_ref,
            format!("\"workspace_id\":\"{agent_home_id}\""),
        )),
    )?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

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
                text: "enter a managed worktree".into(),
            },
        ))
        .await?;
    wait_for_worktree_presence(&runtime, true).await?;

    let worktree_path = runtime
        .agent_state()
        .await?
        .active_workspace_entry
        .expect("missing active worktree")
        .execution_root;
    std::fs::write(worktree_path.join("README.md"), "changed\n")?;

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
                text: "exit the dirty worktree".into(),
            },
        ))
        .await?;
    wait_for_worktree_presence(&runtime, false).await?;

    let session = runtime.agent_state().await?;
    assert!(session.worktree_session.is_none());
    assert_eq!(
        session
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.clone())
            .as_deref(),
        Some(agent_home_id.as_str())
    );
    assert!(session.active_workspace_entry.is_some());
    assert!(worktree_path.exists());

    let events = runtime.recent_events(20).await?;
    assert!(events.iter().any(|event| event.kind == "workspace_used"));

    let restarted_host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let restarted_runtime = restarted_host.default_runtime().await?;
    let restarted_state = restarted_runtime.agent_state().await?;
    assert_eq!(
        restarted_state
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.clone())
            .as_deref(),
        Some(agent_home_id.as_str())
    );
    assert!(restarted_state.worktree_session.is_none());
    Ok(())
}

pub async fn worktree_subagent_task_creates_dedicated_per_task_worktree() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;

    let provider = Arc::new(WorktreeCapturingProvider::new("worktree subagent result"));
    let host = RuntimeHost::new_with_provider(config.clone(), provider.clone())?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate work in worktree".into(),
            "return a worktree-isolated result".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;
    wait_until_async_for(Duration::from_secs(10), || async {
        let briefs = runtime.storage().read_recent_briefs(20)?;
        Ok(briefs
            .iter()
            .any(|brief| brief.text.contains("worktree subagent result")))
    })
    .await?;

    let expected_worktree = workspace
        .parent()
        .unwrap_or(workspace.as_path())
        .join(format!(
            ".holon-worktrees-{}/task-{}",
            workspace
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("repo"),
            task.id
        ));

    // WT-104: Worktree is auto-removed when no changes are made, but we can verify it was created
    let events = runtime.storage().read_recent_events(usize::MAX)?;
    assert!(
        events
            .iter()
            .any(|event| event.kind == "worktree_created_for_task"
                && event.data["task_id"] == task.id
                && event.data["worktree_path"].as_str()
                    == Some(expected_worktree.to_str().unwrap())),
        "worktree should have been created during task execution"
    );

    assert_eq!(runtime.workspace_root(), workspace);

    // Verify the subagent ran in the worktree by checking transcript
    let transcript = runtime.storage().read_all_transcript()?;
    assert!(transcript.iter().any(|entry| {
        entry.kind == holon::types::TranscriptEntryKind::SubagentPrompt
            && entry.data["task_id"] == task.id
            && entry.data["workspace_root"]
                .as_str()
                .map(|path| path.contains(&task.id))
                .unwrap_or(false)
    }));

    let prompts = provider.prompts().await;
    let expected_worktree_text = expected_worktree.to_string_lossy().to_string();
    assert!(
        prompts
            .iter()
            .any(|prompt| prompt.contains(expected_worktree_text.as_str())),
        "subagent prompt should be rooted in the dedicated worktree"
    );

    // Verify auto-cleanup occurred (WT-104)
    assert!(
        !expected_worktree.exists(),
        "worktree should be auto-removed when no changes were made (WT-104)"
    );
    assert!(
        events
            .iter()
            .any(|event| event.kind == "worktree_auto_cleaned_up"
                && event.data["task_id"] == task.id
                && event.data["reason"].as_str() == Some("terminal_task_result")),
        "worktree should have been auto-cleaned up after task completion (WT-104)"
    );

    Ok(())
}

pub async fn worktree_child_agent_task_records_workspace_mode() -> Result<()> {
    struct GatedWorktreeProvider {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    #[async_trait]
    impl AgentProvider for GatedWorktreeProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            self.started.notify_one();
            self.release.notified().await;
            StubProvider::new("worktree subagent result")
                .complete_turn(request)
                .await
        }
    }

    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;

    let provider = Arc::new(GatedWorktreeProvider {
        started: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let host = RuntimeHost::new_with_provider(config, provider.clone())?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate work in worktree".into(),
            "return a worktree-isolated result".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(10), provider.started.notified()).await?;

    let tasks = runtime.recent_tasks(10).await?;
    let record = tasks
        .iter()
        .find(|record| record.id == task.id)
        .expect("worktree child task record");
    assert_eq!(record.status, TaskStatus::Running);
    assert_eq!(record.kind.as_str(), "child_agent_task");
    assert_eq!(
        record
            .detail
            .as_ref()
            .and_then(|detail| detail.get("workspace_mode"))
            .and_then(|value| value.as_str()),
        Some("worktree")
    );
    let running_detail = record
        .detail
        .as_ref()
        .expect("running task record should carry task detail");
    assert_eq!(
        running_detail
            .get("workspace_mode")
            .and_then(|value| value.as_str()),
        Some("worktree")
    );
    assert!(
        running_detail.get("worktree").is_some(),
        "running task status should preserve task-owned worktree metadata"
    );
    provider.release.notify_one();
    wait_until_async_for(Duration::from_secs(10), || async {
        let briefs = runtime.storage().read_recent_briefs(20)?;
        Ok(briefs
            .iter()
            .any(|brief| brief.text.contains("worktree subagent result")))
    })
    .await?;
    let briefs = runtime.recent_briefs(10).await?;
    assert!(briefs
        .iter()
        .any(|brief| brief.text.contains("worktree subagent result")));
    Ok(())
}

pub async fn worktree_subagent_task_returns_metadata_to_parent_session() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;

    let host = RuntimeHost::new_with_provider(
        config,
        Arc::new(StubProvider::new("worktree metadata result")),
    )?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate work in worktree".into(),
            "return worktree metadata".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;

    wait_until_async_for(Duration::from_secs(10), || async {
        let briefs = runtime.storage().read_recent_briefs(20)?;
        Ok(briefs.iter().any(|brief| {
            brief.text.contains("Worktree path:")
                && brief.text.contains("Worktree branch:")
                && brief.text.contains("Changed files:")
        }))
    })
    .await?;

    let messages = runtime.storage().read_recent_messages(20)?;
    let task_result = messages
        .iter()
        .find(|message| matches!(message.kind, MessageKind::TaskResult))
        .expect("missing task result message");
    let worktree = task_result
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("worktree"))
        .expect("missing worktree metadata");

    let expected_branch = format!("task-{}", task.id);
    assert_eq!(
        worktree["worktree_branch"].as_str(),
        Some(expected_branch.as_str())
    );
    assert!(worktree["worktree_path"]
        .as_str()
        .map(|path| path.contains(&task.id))
        .unwrap_or(false));
    assert_eq!(
        worktree["changed_files"]
            .as_array()
            .expect("changed_files should be an array")
            .len(),
        0
    );

    let briefs = runtime.recent_briefs(10).await?;
    assert!(briefs.iter().any(|brief| {
        brief.text.contains("Task")
            && brief.text.contains("Worktree path:")
            && brief.text.contains("Worktree branch:")
            && brief.text.contains("Changed files: none")
    }));

    Ok(())
}
pub async fn worktree_subagent_task_persists_cleanup_before_publishing_completed() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    let db_path = config.runtime_db_path();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("no changes made")))?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

    // Sample the outcome at the first terminal write, not after a polling loop
    // has given a misplaced cleanup step time to catch up.
    rusqlite::Connection::open(&db_path)?.execute_batch(
        "CREATE TABLE test_completion_observations (
            task_id TEXT PRIMARY KEY, cleanup_status TEXT
         );
         CREATE TRIGGER test_observe_first_completion AFTER UPDATE OF status ON tasks
         WHEN OLD.status <> 'completed' AND NEW.status = 'completed'
         BEGIN
            INSERT INTO test_completion_observations (task_id, cleanup_status)
            VALUES (NEW.task_id, (
                SELECT json_extract(outcome_json, '$.metadata.cleanup_status')
                FROM task_worktree_settlements
                WHERE task_id = NEW.task_id AND parent_id = NEW.owner_agent_id
            ));
         END;",
    )?;

    let task = runtime
        .schedule_child_agent_task(
            "do nothing in worktree".into(),
            "return a result without making changes".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;
    wait_until_async_for(Duration::from_secs(10), || async {
        Ok(runtime
            .storage()
            .latest_task_records()?
            .iter()
            .any(|record| record.id == task.id && record.status == TaskStatus::Completed))
    })
    .await?;

    let observed: Option<String> = rusqlite::Connection::open(&db_path)?.query_row(
        "SELECT cleanup_status FROM test_completion_observations WHERE task_id = ?1",
        [&task.id],
        |row| row.get(0),
    )?;
    assert_eq!(observed.as_deref(), Some("cleaned"));
    Ok(())
}

pub async fn worktree_subagent_task_auto_removes_worktree_when_no_changes_wt104() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;

    // Provider that does nothing (no changes)
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("no changes made")))?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "do nothing in worktree".into(),
            "just return a result without making changes".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;

    // Wait for task to complete
    wait_until_async_for(Duration::from_secs(10), || async {
        let tasks = runtime.storage().latest_task_records()?;
        Ok(tasks.iter().any(|record| {
            record.id == task.id && record.status == holon::types::TaskStatus::Completed
        }))
    })
    .await?;

    let expected_worktree = workspace
        .parent()
        .unwrap_or(workspace.as_path())
        .join(format!(
            ".holon-worktrees-{}/task-{}",
            workspace
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("repo"),
            task.id
        ));

    // Verify the worktree was automatically removed (WT-104)
    assert!(
        !expected_worktree.exists(),
        "worktree should be auto-removed when no changes were made"
    );

    // Verify the cleanup event was logged
    let events = runtime.storage().read_recent_events(usize::MAX)?;
    assert!(
        events
            .iter()
            .any(|event| event.kind == "worktree_auto_cleaned_up"),
        "should have logged worktree_auto_cleaned_up event"
    );

    let cleanup_event = events
        .iter()
        .find(|event| event.kind == "worktree_auto_cleaned_up")
        .expect("cleanup event should exist");

    assert_eq!(cleanup_event.data["task_id"], task.id);
    assert_eq!(
        cleanup_event.data["reason"].as_str(),
        Some("terminal_task_result")
    );

    // Verify task result still contains worktree metadata
    let messages = runtime.storage().read_recent_messages(20)?;
    let task_result = messages
        .iter()
        .find(|message| {
            matches!(message.kind, MessageKind::TaskResult)
                && message
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("task_id"))
                    .and_then(|id| id.as_str())
                    == Some(&task.id[..])
        })
        .expect("missing task result message");

    let worktree_metadata = task_result
        .metadata
        .as_ref()
        .and_then(|m| m.get("worktree"))
        .expect("should still have worktree metadata even after cleanup");

    assert_eq!(
        worktree_metadata["changed_files"]
            .as_array()
            .expect("changed_files should be an array")
            .len(),
        0
    );
    assert_eq!(worktree_metadata["auto_cleaned_up"].as_bool(), Some(true));
    let task_result_text = match &task_result.body {
        MessageBody::Text { text } => text,
        other => panic!("expected text task result, got {other:?}"),
    };
    assert!(
        task_result_text.contains("Worktree cleanup: auto-removed clean task-owned artifact."),
        "task result should report cleanup state: {task_result_text}"
    );

    Ok(())
}

pub async fn worktree_subagent_task_retains_worktree_when_changes_detected_wt105() -> Result<()> {
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;

    let host = RuntimeHost::new_with_provider(config, Arc::new(DelayedTextProvider))?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "make changes in worktree".into(),
            "modify files in the worktree".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;

    let expected_worktree = workspace
        .parent()
        .unwrap_or(workspace.as_path())
        .join(format!(
            ".holon-worktrees-{}/task-{}",
            workspace
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("repo"),
            task.id
        ));

    wait_until(|| {
        let events = runtime.storage().read_recent_events(usize::MAX)?;
        Ok(events.iter().any(|event| {
            event.kind == "worktree_created_for_task"
                && event.data["task_id"] == task.id
                && event.data["worktree_path"].as_str() == Some(expected_worktree.to_str().unwrap())
        }))
    })
    .await?;

    std::fs::write(
        expected_worktree.join("changed_file.txt"),
        "This file was changed in the worktree",
    )?;

    wait_until(|| {
        let tasks = runtime.storage().latest_task_records()?;
        Ok(tasks.iter().any(|record| {
            record.id == task.id && record.status == holon::types::TaskStatus::Completed
        }))
    })
    .await?;

    // WT-105: Verify the worktree was retained (not auto-removed) when changes were made
    assert!(
        expected_worktree.exists(),
        "worktree should be retained when changes were made (WT-105)"
    );

    // Verify the retained event was logged
    let events = runtime.storage().read_recent_events(usize::MAX)?;
    let retained_events: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "worktree_retained_for_review")
        .collect();

    assert!(
        !retained_events.is_empty(),
        "should have logged worktree_retained_for_review event when changes were detected"
    );

    let retained_event = retained_events
        .iter()
        .find(|event| event.data["task_id"] == task.id)
        .expect("retained event should exist for this task");

    assert_eq!(retained_event.data["task_id"], task.id);
    assert_eq!(
        retained_event.data["reason"].as_str(),
        Some("changes detected in worktree")
    );

    // Verify changed_files is in the event
    let changed_files = retained_event.data["changed_files"]
        .as_array()
        .expect("changed_files should be an array in retained event");
    assert!(
        !changed_files.is_empty(),
        "retained event should list changed files"
    );

    // Verify task result contains worktree metadata with retained_for_review flag
    let messages = runtime.storage().read_recent_messages(20)?;
    let task_result = messages
        .iter()
        .find(|message| {
            matches!(message.kind, MessageKind::TaskResult)
                && message
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("task_id"))
                    .and_then(|id| id.as_str())
                    == Some(&task.id[..])
        })
        .expect("missing task result message");

    let worktree_metadata = task_result
        .metadata
        .as_ref()
        .and_then(|m| m.get("worktree"))
        .expect("should have worktree metadata");

    assert_eq!(
        worktree_metadata["retained_for_review"].as_bool(),
        Some(true)
    );

    let changed_files_in_metadata = worktree_metadata["changed_files"]
        .as_array()
        .expect("changed_files should be in metadata");
    assert!(
        !changed_files_in_metadata.is_empty(),
        "metadata should list changed files"
    );

    let task_result_text = match &task_result.body {
        MessageBody::Text { text } => text,
        other => panic!("expected text task result, got {other:?}"),
    };

    assert!(
        task_result_text.contains("Worktree retained for review"),
        "task result should indicate worktree is retained: {task_result_text}"
    );
    assert!(
        task_result_text.contains("changes detected"),
        "task result should mention changes were detected: {task_result_text}"
    );

    // Verify the actual changed file exists in the worktree
    let changed_file_path = expected_worktree.join("changed_file.txt");
    assert!(
        changed_file_path.exists(),
        "changed file should exist in retained worktree"
    );

    let content = std::fs::read_to_string(&changed_file_path)?;
    assert!(
        content.contains("This file was changed in the worktree"),
        "changed file should have the expected content"
    );

    Ok(())
}

struct MidTurnCliWorkspaceProvider {
    switch_cmd: Mutex<Option<String>>,
    patch_text: String,
    probe_cmd: String,
    observed_tool_names: Mutex<Vec<String>>,
    observed_results: Mutex<Vec<String>>,
}

impl MidTurnCliWorkspaceProvider {
    fn new(patch_text: String, probe_cmd: String) -> Self {
        Self {
            switch_cmd: Mutex::new(None),
            patch_text,
            probe_cmd,
            observed_tool_names: Mutex::new(Vec::new()),
            observed_results: Mutex::new(Vec::new()),
        }
    }

    async fn set_switch_cmd(&self, cmd: String) {
        *self.switch_cmd.lock().await = Some(cmd);
    }

    async fn observed_results(&self) -> Vec<String> {
        self.observed_results.lock().await.clone()
    }

    async fn observed_tool_names(&self) -> Vec<String> {
        self.observed_tool_names.lock().await.clone()
    }
}

struct AbortServerOnDrop(tokio::task::JoinHandle<Result<()>>);

impl Drop for AbortServerOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[async_trait]
impl AgentProvider for MidTurnCliWorkspaceProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let tool_results = request
            .conversation
            .iter()
            .filter_map(|message| match message {
                ConversationMessage::UserToolResults(blocks) => Some(blocks),
                _ => None,
            })
            .flatten()
            .collect::<Vec<_>>();

        let (blocks, stop_reason) = match tool_results.len() {
            0 => {
                *self.observed_tool_names.lock().await =
                    request.tools.iter().map(|tool| tool.name.clone()).collect();
                let cmd = self
                    .switch_cmd
                    .lock()
                    .await
                    .clone()
                    .expect("switch_cmd must be configured before enqueuing turn");
                (
                    vec![ModelBlock::ToolUse {
                        id: "cli-switch-1".into(),
                        name: "ExecCommand".into(),
                        input: json!({
                            "cmd": cmd,
                            "yield_time_ms": 15_000,
                        }),
                        kind: holon::provider::ModelToolCallKind::Function,
                        provider_data: None,
                    }],
                    Some("tool_use".into()),
                )
            }
            1 => {
                self.observed_results
                    .lock()
                    .await
                    .push(tool_results[0].content.clone());
                (
                    vec![ModelBlock::ToolUse {
                        id: "relative-patch-2".into(),
                        name: "ApplyPatch".into(),
                        input: json!({
                            "patch": self.patch_text,
                        }),
                        kind: holon::provider::ModelToolCallKind::Function,
                        provider_data: None,
                    }],
                    Some("tool_use".into()),
                )
            }
            2 => {
                self.observed_results
                    .lock()
                    .await
                    .push(tool_results[1].content.clone());
                (
                    vec![ModelBlock::ToolUse {
                        id: "default-cwd-probe-3".into(),
                        name: "ExecCommand".into(),
                        input: json!({
                            "cmd": self.probe_cmd,
                            "yield_time_ms": 10_000,
                        }),
                        kind: holon::provider::ModelToolCallKind::Function,
                        provider_data: None,
                    }],
                    Some("tool_use".into()),
                )
            }
            _ => {
                if let Some(last) = tool_results.last() {
                    self.observed_results
                        .lock()
                        .await
                        .push(last.content.clone());
                }
                (
                    vec![ModelBlock::Text {
                        text: "mid-turn workspace switch verified".into(),
                    }],
                    Some("end_turn".into()),
                )
            }
        };

        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason,
            input_tokens: 100,
            output_tokens: 50,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

async fn spawn_unix_host_with_provider(
    provider: Arc<dyn AgentProvider>,
) -> Result<(RuntimeHost, AbortServerOnDrop, PathBuf, PathBuf)> {
    let config = test_config();
    let workspace_a = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace_a)?;
    std::fs::write(workspace_a.join("target.txt"), "alpha-initial\n")?;
    init_git_repo(&workspace_a)?;
    git(&workspace_a, &["add", "target.txt"])?;
    git(
        &workspace_a,
        &[
            "-c",
            "user.name=Holon Test",
            "-c",
            "user.email=holon@example.com",
            "commit",
            "-m",
            "add target.txt",
        ],
    )?;
    if let Some(parent) = config.socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let socket_path = config.socket_path.clone();
    let host = RuntimeHost::new_with_provider(config, provider)?;
    attach_default_workspace(&host).await?;
    let router = holon::http::router(holon::http::AppState::for_unix(host.clone()));
    let listener = tokio::net::UnixListener::bind(&socket_path)?;
    let server = tokio::spawn(async move {
        let (_tx, rx) = tokio::sync::watch::channel(false);
        holon::http::serve_unix(listener, router, rx).await?;
        Ok(())
    });
    Ok((host, AbortServerOnDrop(server), workspace_a, socket_path))
}

pub async fn mid_turn_cli_workspace_switch_updates_apply_patch_and_exec_command_root() -> Result<()>
{
    let patch = "\
--- a/target.txt
+++ b/target.txt
@@ -1,1 +1,1 @@
-beta-initial
+beta-patched-mid-turn
";
    let provider = Arc::new(MidTurnCliWorkspaceProvider::new(
        patch.into(),
        "pwd && cat target.txt".into(),
    ));
    let (host, _server, workspace_a, socket_path) =
        spawn_unix_host_with_provider(provider.clone()).await?;
    let runtime = host.default_runtime().await?;

    let workspace_b_dir = tempfile::tempdir()?;
    let workspace_b = std::fs::canonicalize(workspace_b_dir.path())?;
    std::fs::write(workspace_b.join("target.txt"), "beta-initial\n")?;
    init_git_repo(&workspace_b)?;
    let workspace_b_entry = host.ensure_workspace_entry(workspace_b.clone())?;
    runtime.attach_workspace(&workspace_b_entry).await?;
    let ws_b_id = workspace_b_entry.workspace_id.clone();

    let holon_bin = env!("CARGO_BIN_EXE_holon");
    provider
        .set_switch_cmd(format!(
            "HOLON_SOCKET_PATH='{}' HOLON_MODEL='openai/gpt-5.4' '{holon_bin}' workspace switch --workspace-id '{ws_b_id}'",
            socket_path.display()
        ))
        .await;

    let initial_turn_index = runtime.agent_state().await?.turn_index;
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
                text: "switch workspace via holon cli then patch and probe in same turn".into(),
            },
        ))
        .await?;

    wait_until_async_for(Duration::from_secs(20), || {
        let runtime = runtime.clone();
        async move {
            let state = runtime.agent_state().await?;
            Ok(state.turn_index > initial_turn_index && state.status == AgentStatus::Asleep)
        }
    })
    .await?;

    let observed_tools = provider.observed_tool_names().await;
    assert!(observed_tools.iter().any(|name| name == "ExecCommand"));
    assert!(observed_tools.iter().any(|name| name == "ApplyPatch"));
    for &hidden in holon::tool::names::SHELL_HIDDEN_MODEL_TOOLS {
        assert!(
            !observed_tools.iter().any(|name| name == hidden),
            "active shell turn must not expose {hidden}"
        );
    }

    let results = provider.observed_results().await;
    assert_eq!(
        results.len(),
        3,
        "expected 3 tool rounds in the same turn: {results:?}"
    );
    assert!(
        results[0].contains("Process exited with code 0")
            && results[0].contains("\"disposition\": \"switched\""),
        "CLI workspace switch must succeed: {}",
        results[0]
    );
    assert!(
        results[1].contains("target.txt"),
        "relative ApplyPatch must succeed: {}",
        results[1]
    );
    assert!(
        results[2].contains("Process exited with code 0")
            && results[2].contains(&workspace_b.display().to_string())
            && results[2].contains("beta-patched-mid-turn"),
        "subsequent ExecCommand without workdir must run in workspace_b: {}",
        results[2]
    );

    assert_eq!(
        std::fs::read_to_string(workspace_a.join("target.txt"))?,
        "alpha-initial\n",
        "original workspace_a must remain untouched"
    );
    assert_eq!(
        std::fs::read_to_string(workspace_b.join("target.txt"))?,
        "beta-patched-mid-turn\n",
        "relative ApplyPatch must modify the newly switched workspace_b"
    );
    assert_eq!(
        runtime.agent_state().await?.turn_index,
        initial_turn_index + 1,
        "all three rounds must complete within a single turn"
    );

    Ok(())
}

pub async fn mid_turn_cli_worktree_create_updates_apply_patch_and_exec_command_root() -> Result<()>
{
    let patch = "\
--- a/target.txt
+++ b/target.txt
@@ -1,1 +1,1 @@
-alpha-initial
+worktree-patched-mid-turn
";
    let provider = Arc::new(MidTurnCliWorkspaceProvider::new(
        patch.into(),
        "pwd && git rev-parse --abbrev-ref HEAD && cat target.txt".into(),
    ));
    let (host, _server, workspace_a, socket_path) =
        spawn_unix_host_with_provider(provider.clone()).await?;
    let runtime = host.default_runtime().await?;
    let active_ws_id = runtime
        .agent_state()
        .await?
        .active_workspace_entry
        .expect("default workspace must be active")
        .workspace_id;

    let holon_bin = env!("CARGO_BIN_EXE_holon");
    let branch = "feat/mid-turn-cli-worktree";
    provider
        .set_switch_cmd(format!(
            "HOLON_SOCKET_PATH='{}' HOLON_MODEL='openai/gpt-5.4' '{holon_bin}' workspace worktree create --workspace-id '{active_ws_id}' --branch '{branch}' --base-ref HEAD",
            socket_path.display()
        ))
        .await;

    let initial_turn_index = runtime.agent_state().await?.turn_index;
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
                text: "create worktree via holon cli then patch and probe in same turn".into(),
            },
        ))
        .await?;

    wait_until_async_for(Duration::from_secs(20), || {
        let runtime = runtime.clone();
        async move {
            let state = runtime.agent_state().await?;
            Ok(state.turn_index > initial_turn_index && state.status == AgentStatus::Asleep)
        }
    })
    .await?;

    let active = runtime
        .agent_state()
        .await?
        .active_workspace_entry
        .expect("active workspace entry after worktree create");
    assert_eq!(
        active.projection_kind,
        WorkspaceProjectionKind::GitWorktreeRoot
    );
    let worktree_root = std::fs::canonicalize(&active.execution_root)?;
    let canonical_a = std::fs::canonicalize(&workspace_a)?;
    assert_ne!(
        worktree_root, canonical_a,
        "worktree root must differ from canonical workspace_a"
    );

    let results = provider.observed_results().await;
    assert_eq!(
        results.len(),
        3,
        "expected 3 tool rounds in the same turn: {results:?}"
    );
    assert!(
        results[0].contains("Process exited with code 0")
            && results[0].contains("\"disposition\": \"created\""),
        "CLI worktree create must succeed: {}",
        results[0]
    );
    assert!(
        results[1].contains("target.txt"),
        "relative ApplyPatch must succeed: {}",
        results[1]
    );
    assert!(
        results[2].contains("Process exited with code 0")
            && results[2].contains(&worktree_root.display().to_string())
            && results[2].contains(branch)
            && results[2].contains("worktree-patched-mid-turn"),
        "subsequent ExecCommand without workdir must run in newly created worktree: {}",
        results[2]
    );

    assert_eq!(
        std::fs::read_to_string(workspace_a.join("target.txt"))?,
        "alpha-initial\n",
        "canonical workspace_a must remain untouched"
    );
    assert_eq!(
        std::fs::read_to_string(worktree_root.join("target.txt"))?,
        "worktree-patched-mid-turn\n",
        "relative ApplyPatch must modify the newly created worktree"
    );
    assert_eq!(
        runtime.agent_state().await?.turn_index,
        initial_turn_index + 1,
        "all three rounds must complete within a single turn"
    );

    Ok(())
}
