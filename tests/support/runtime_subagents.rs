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
    policy::validate_message_kind_for_origin,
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
        WorkItemState,
    },
};
use serde_json::json;
use tokio::sync::Mutex;

use tokio::time::{sleep, Duration};

use crate::support::runtime_helpers::{
    aggressive_compaction_config, git, init_git_repo, operator_transport_binding,
    parse_tool_result_payload, parse_tool_result_value, test_config, wait_for_worktree_presence,
    wait_until, wait_until_async_for,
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
use crate::support::{
    attach_default_workspace, eventually, eventually_async, eventually_for, TestConfigBuilder,
};

// ============================================================================
// Runtime subagents domain test support
pub async fn task_output_returns_subagent_result_text() -> Result<()> {
    let provider = Arc::new(TaskResultReentryProvider::new(Arc::new(StubProvider::new(
        "subagent final result",
    ))));
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    let runtime = host.default_runtime().await?;
    let registry = ToolRegistry::new(runtime.workspace_root());

    let task = runtime
        .schedule_child_agent_task(
            "delegate bounded work".into(),
            "return a bounded result".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;

    provider
        .observe_result(&runtime, &task.id, "subagent final result")
        .await?;
    let (result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &ToolCall {
                id: "tool-task-output-subagent".into(),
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
    assert!(value["task"]
        .get("exit_status")
        .is_none_or(serde_json::Value::is_null));
    assert!(value["task"].get("output_artifact").is_none());
    assert!(value["task"].get("failure_artifact").is_none());
    assert!(value["task"]
        .get("artifacts")
        .and_then(|value| value.as_array())
        .is_none_or(|artifacts| artifacts.is_empty()));
    let supervision = &value["task"]["child_supervision"];
    assert_eq!(supervision["parent_agent_id"], "default");
    assert!(supervision["child_agent_id"].as_str().is_some());
    assert_eq!(supervision["supervision_task_id"], task.id);
    assert_eq!(supervision["workspace_mode"], "inherit");
    assert_eq!(supervision["cleanup_owner"], "supervision_task");
    assert_eq!(supervision["followup_target"], "parent_supervisor");
    Ok(())
}

/// #5044 acceptance: a committed child running update interleaved between
/// the parent provider's exact-handle WaitFor and the parent settlement must
/// not abort the valid parent wait. The parent input is processed, exactly
/// one wait is observed with one success receipt, and the exact result is
/// consumed exactly once.
pub async fn parent_waitfor_survives_child_running_update_interleave() -> Result<()> {
    let provider = Arc::new(TaskResultReentryProvider::new(Arc::new(StubProvider::new(
        "subagent final result",
    ))));
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate bounded work".into(),
            "return a bounded result".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;

    provider
        .observe_result_with_interleaved_running_update(&runtime, &task.id, "subagent final result")
        .await?;

    // Exactly one original result for the exact task.
    let results = runtime
        .storage()
        .read_recent_messages(50)?
        .into_iter()
        .filter(|message| {
            message.kind == MessageKind::TaskResult
                && message.task_id.as_deref() == Some(task.id.as_str())
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1, "the exact task must have one result");

    // Exactly one WaitFor settlement, and it must be a success receipt.
    let wait_records = runtime
        .storage()
        .read_recent_tool_executions(50)?
        .into_iter()
        .filter(|record| record.tool_name == "WaitFor" && record.input["resource"] == task.id)
        .collect::<Vec<_>>();
    assert_eq!(
        wait_records.len(),
        1,
        "the exact-handle WaitFor must settle exactly once"
    );
    assert_eq!(
        wait_records[0].status,
        holon::types::ToolExecutionStatus::Success,
        "the WaitFor must succeed, not abort: {:?}",
        wait_records[0].status
    );

    // The parent settlement input was processed with the exact result.
    let requests = provider.captured_requests().await;
    assert!(
        requests[1].contains(task.id.as_str()) && requests[1].contains("subagent final result"),
        "the parent reentry must carry the exact result: {}",
        requests[1]
    );
    Ok(())
}

pub async fn invoke_agent_receipt_projects_child_supervision_boundary() -> Result<()> {
    let host = RuntimeHost::new_with_provider(
        test_config(),
        Arc::new(StubProvider::new("child completed")),
    )?;
    let runtime = host.default_runtime().await?;
    let registry = ToolRegistry::new(runtime.workspace_root());

    let (result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &ToolCall {
                id: "tool-invoke-agent-supervision".into(),
                name: "InvokeAgent".into(),
                input: json!({
                    "target": {
                        "kind": "new_subagent",
                        "workspace_mode": "inherit"
                    },
                    "initial_message": "finish delegated work"
                }),
            },
        )
        .await?;

    let value = parse_tool_result_payload(&result)?;
    assert_eq!(value["created"], true);
    assert_eq!(value["task_handle"]["task_kind"], "actor_invocation");
    let task_id = value["task_handle"]["task_id"]
        .as_str()
        .expect("invocation receipt should include task id");
    let task = runtime
        .task_record(task_id)
        .await?
        .expect("invocation task should exist");
    let detail = task.detail.expect("invocation task should have detail");
    assert_eq!(detail["child_agent_id"], value["agent_id"]);
    assert_eq!(detail["workspace_mode"], "inherit");
    assert_eq!(detail["created_new_subagent"], true);
    assert!(result
        .summary_text()
        .is_some_and(|text| text.contains("task_id=")));
    Ok(())
}

struct HeldChildProvider {
    recording: RecordingPromptProvider,
    first: std::sync::atomic::AtomicBool,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl HeldChildProvider {
    fn new(replies: &[&str]) -> Self {
        Self {
            recording: RecordingPromptProvider::new(replies),
            first: std::sync::atomic::AtomicBool::new(true),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }

    async fn wait_for_first_turn_started(&self, timeout: Duration) -> Result<()> {
        tokio::time::timeout(timeout, self.started.notified())
            .await
            .map_err(|_| anyhow::anyhow!("timed out waiting for held child turn to start"))
    }

    fn release_first_turn(&self) {
        self.release.notify_one();
    }
}

#[async_trait]
impl AgentProvider for HeldChildProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let first = self.first.swap(false, std::sync::atomic::Ordering::AcqRel);
        let response = self.recording.complete_turn(request).await?;
        if first {
            self.started.notify_one();
            self.release.notified().await;
        }
        Ok(response)
    }
}

struct ReleaseFirstTurnGuard(Arc<HeldChildProvider>);

impl Drop for ReleaseFirstTurnGuard {
    fn drop(&mut self) {
        self.0.release_first_turn();
    }
}

pub async fn subagent_task_updates_parent_state_and_child_summary_during_lifecycle() -> Result<()> {
    let provider = Arc::new(HeldChildProvider::new(&[
        "slow child result",
        "parent handled child result",
    ]));
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate slow child".into(),
            "slow-child".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    let release_guard = ReleaseFirstTurnGuard(provider.clone());

    let state = runtime.agent_state().await?;
    assert_ne!(state.status, AgentStatus::AwaitingTask);
    assert!(runtime
        .active_tasks(10)
        .await?
        .iter()
        .any(|record| record.id == task.id
            && record.wait_policy() == holon::types::TaskWaitPolicy::Background));

    if let Err(error) = provider
        .wait_for_first_turn_started(Duration::from_secs(10))
        .await
    {
        return Err(error.context(format!(
            "child did not reach provider; data_dir={:?}; task={:?}; parent={:?}",
            runtime.storage().data_dir(),
            runtime.task_status_snapshot(&task.id).await,
            runtime.agent_summary().await,
        )));
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let running_child = loop {
        let summary = ready_agent_summary(&runtime).await?;
        if let Some(child) = summary
            .active_children
            .iter()
            .find(|child| {
                child.identity.delegated_from_task_id.as_deref() == Some(task.id.as_str())
                    && matches!(child.observability.phase, ChildAgentPhase::Running)
            })
            .cloned()
        {
            break Some(child);
        }
        if tokio::time::Instant::now() >= deadline {
            break None;
        }
        sleep(Duration::from_millis(20)).await;
    };
    let child = running_child.expect("expected child agent summary while delegated task runs");
    assert_eq!(child.identity.kind, AgentKind::Child);
    assert_eq!(child.identity.parent_agent_id.as_deref(), Some("default"));
    assert_eq!(
        child.identity.delegated_from_task_id.as_deref(),
        Some(task.id.as_str())
    );
    assert!(child.observability.last_result_brief.is_none());

    drop(release_guard);

    eventually_for(Duration::from_secs(30), || {
        let tasks = runtime.storage().latest_task_records()?;
        Ok(tasks.iter().any(|record| {
            record.id == task.id && record.status == holon::types::TaskStatus::Completed
        }))
    })
    .await?;

    let output = runtime.task_output(&task.id, false, 0).await?;
    assert_eq!(output.task.status, holon::types::TaskStatus::Completed);
    assert!(output.task.output_preview.contains("slow child result"));

    let final_summary = ready_agent_summary(&runtime).await?;
    assert!(matches!(
        final_summary.agent.status,
        AgentStatus::AwakeIdle | AgentStatus::Asleep
    ));
    assert_eq!(final_summary.active_task_count, 0);
    assert!(final_summary.active_children.is_empty());
    Ok(())
}

pub async fn parent_continues_processing_while_private_child_runs() -> Result<()> {
    let provider = Arc::new(HeldChildProvider::new(&["child result", "parent handled"]));
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate slow child".into(),
            "slow-child".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;

    let started = wait_until_async_for(Duration::from_secs(2), || {
        let provider = provider.clone();
        async move { Ok(!provider.recording.captured_requests().await.is_empty()) }
    })
    .await;
    if let Err(error) = started {
        return Err(error.context(format!(
            "child did not reach provider; data_dir={:?}; task={:?}; parent={:?}",
            runtime.storage().data_dir(),
            runtime.task_status_snapshot(&task.id).await,
            runtime.agent_summary().await,
        )));
    }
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
                text: "parent should continue while child runs".into(),
            },
        ))
        .await?;

    let overlap = wait_until_async_for(Duration::from_secs(2), || {
        let provider = provider.clone();
        let runtime = runtime.clone();
        let task_id = task.id.clone();
        async move {
            let requests = provider.recording.captured_requests().await;
            let saw_parent_turn = requests.iter().any(|request| {
                request
                    .prompt_text
                    .contains("parent should continue while child runs")
            });
            let child_still_active = runtime
                .storage()
                .latest_active_task_records(usize::MAX)?
                .iter()
                .any(|record| {
                    record.id == task_id
                        && record.wait_policy() == holon::types::TaskWaitPolicy::Background
                });
            Ok(saw_parent_turn && child_still_active)
        }
    })
    .await;
    provider.release.notify_one();
    overlap?;

    Ok(())
}

pub async fn subagent_task_status_exposes_live_and_terminal_child_observability() -> Result<()> {
    let provider = Arc::new(HeldChildProvider::new(&[
        "slow child result",
        "parent handled child result",
    ]));
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate slow child".into(),
            "slow-child".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    let release_guard = ReleaseFirstTurnGuard(provider.clone());

    if let Err(error) = provider
        .wait_for_first_turn_started(Duration::from_secs(10))
        .await
    {
        return Err(error.context(format!(
            "child did not reach provider; data_dir={:?}; task={:?}; parent={:?}",
            runtime.storage().data_dir(),
            runtime.task_status_snapshot(&task.id).await,
            runtime.agent_summary().await,
        )));
    }

    wait_until_async_for(Duration::from_secs(30), || {
        let runtime = runtime.clone();
        let task_id = task.id.clone();
        async move {
            let snapshot = runtime.task_status_snapshot(&task_id).await?;
            let Some(child) = snapshot.child_observability.as_ref() else {
                return Ok(false);
            };
            Ok(matches!(
                child.phase,
                ChildAgentPhase::Running | ChildAgentPhase::Waiting
            ) && snapshot.child_agent_id.is_some())
        }
    })
    .await?;

    let running_snapshot = runtime.task_status_snapshot(&task.id).await?;

    assert_eq!(running_snapshot.status, TaskStatus::Running);
    let supervision = running_snapshot
        .child_supervision
        .as_ref()
        .expect("running child task should project supervision boundary");
    assert_eq!(supervision.parent_agent_id, "default");
    assert_eq!(
        supervision.child_agent_id,
        running_snapshot.child_agent_id.clone().unwrap()
    );
    assert_eq!(supervision.supervision_task_id, task.id);
    assert_eq!(
        supervision.workspace_mode,
        Some(holon::types::ChildAgentWorkspaceMode::Inherit)
    );
    assert_eq!(supervision.cleanup_owner, "supervision_task");
    assert_eq!(supervision.followup_target, "parent_supervisor");
    let live_child = running_snapshot
        .child_observability
        .as_ref()
        .expect("live child observability should be present");
    assert!(matches!(
        live_child.phase,
        ChildAgentPhase::Running | ChildAgentPhase::Waiting
    ));

    drop(release_guard);

    wait_until_async_for(Duration::from_secs(30), || {
        let runtime = runtime.clone();
        let task_id = task.id.clone();
        async move { Ok(runtime.task_status_snapshot(&task_id).await?.status == TaskStatus::Completed) }
    })
    .await?;

    let terminal_snapshot = runtime.task_status_snapshot(&task.id).await?;
    assert_eq!(terminal_snapshot.status, TaskStatus::Completed);
    assert_eq!(
        terminal_snapshot
            .child_observability
            .as_ref()
            .map(|child| &child.phase),
        Some(&ChildAgentPhase::Terminal)
    );
    assert!(terminal_snapshot
        .child_observability
        .as_ref()
        .and_then(|child| child.last_result_brief.as_deref())
        .is_some_and(|brief| brief.contains("slow child result")));
    Ok(())
}

pub async fn blocking_subagent_result_does_not_regress_to_running_task_status() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(DelegatedBoundaryProvider))?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate slow child".into(),
            "slow-child".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;

    eventually_for(Duration::from_secs(30), || {
        let tasks = runtime.storage().latest_task_records()?;
        Ok(tasks
            .iter()
            .any(|record| record.id == task.id && record.status == TaskStatus::Completed))
    })
    .await?;

    let stale_running = MessageEnvelope {
        metadata: Some(json!({
            "task_id": task.id,
            "task_kind": "child_agent_task",
            "task_status": "running",
            "task_summary": "stale task status"
        })),
        ..MessageEnvelope::new(
            "default",
            MessageKind::TaskStatus,
            MessageOrigin::Task {
                task_id: task.id.clone(),
            },
            AuthorityClass::OperatorInstruction,
            Priority::Background,
            MessageBody::Text {
                text: "stale running update".into(),
            },
        )
    };
    runtime.enqueue(stale_running).await?;

    eventually_for(Duration::from_secs(30), || {
        let state = runtime.storage().read_agent()?;
        let tasks = runtime.storage().latest_task_records()?;
        let latest = tasks
            .into_iter()
            .find(|task_record| task_record.id == task.id);
        let is_terminal = latest.is_some_and(|record| {
            matches!(
                record.status,
                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
            )
        });
        if let Some(state) = state {
            let active_tasks = runtime.storage().latest_active_task_records(usize::MAX)?;
            Ok(!active_tasks.iter().any(|record| record.id == task.id)
                && state.status != AgentStatus::AwakeRunning
                && state.status != AgentStatus::AwaitingTask
                && state.current_run_id.is_none()
                && is_terminal)
        } else {
            Ok(false)
        }
    })
    .await?;

    Ok(())
}

pub async fn subagent_task_failure_propagates_failed_output_to_parent() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(DelegatedBoundaryProvider))?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate failing child".into(),
            "fail-child".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;

    eventually_for(Duration::from_secs(30), || {
        let tasks = runtime.storage().latest_task_records()?;
        Ok(tasks.iter().any(|record| {
            record.id == task.id && record.status == holon::types::TaskStatus::Failed
        }))
    })
    .await?;

    let output = runtime.task_output(&task.id, false, 0).await?;
    assert_eq!(output.task.status, holon::types::TaskStatus::Failed);
    assert!(
        output
            .task
            .output_preview
            .contains("child execution exploded")
            || output.task.output_preview.contains("child agent failed"),
        "unexpected delegated failure output: {}",
        output.task.output_preview
    );

    let events = runtime.recent_events(20).await?;
    assert!(events.iter().any(|event| {
        event.kind == "task_result_received"
            && event.data.get("task_id").and_then(|value| value.as_str()) == Some(task.id.as_str())
            && event.data.get("status").and_then(|value| value.as_str()) == Some("failed")
    }));
    Ok(())
}

pub async fn multiple_subagent_tasks_do_not_cross_contaminate_outputs() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(DelegatedBoundaryProvider))?;
    let runtime = host.default_runtime().await?;
    // Stabilize the parent's initial catalogue before the two concurrent children.
    // Inventory conflict/failure behavior is covered separately.
    runtime
        .preview_prompt(
            "Prepare the parent before concurrent child output isolation.".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;

    let alpha = runtime
        .schedule_child_agent_task(
            "delegate alpha".into(),
            "alpha-child".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    let beta = runtime
        .schedule_child_agent_task(
            "delegate beta".into(),
            "beta-child".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;

    eventually_for(Duration::from_secs(30), || {
        let tasks = runtime.storage().latest_task_records()?;
        let alpha_done = tasks.iter().any(|record| {
            record.id == alpha.id && record.status == holon::types::TaskStatus::Completed
        });
        let beta_done = tasks.iter().any(|record| {
            record.id == beta.id && record.status == holon::types::TaskStatus::Completed
        });
        Ok(alpha_done && beta_done)
    })
    .await?;

    let alpha_output = runtime.task_output(&alpha.id, false, 0).await?;
    let beta_output = runtime.task_output(&beta.id, false, 0).await?;

    assert!(alpha_output
        .task
        .output_preview
        .contains("alpha child result"));
    assert!(!alpha_output
        .task
        .output_preview
        .contains("beta child result"));
    assert!(beta_output
        .task
        .output_preview
        .contains("beta child result"));
    assert!(!beta_output
        .task
        .output_preview
        .contains("alpha child result"));
    Ok(())
}

pub async fn subagent_task_returns_result_to_parent_session() -> Result<()> {
    let host = RuntimeHost::new_with_provider(
        test_config(),
        Arc::new(StubProvider::new("subagent result payload")),
    )?;
    let runtime = host.default_runtime().await?;

    let task = runtime
        .schedule_child_agent_task(
            "delegate work".into(),
            "return a concise subagent result".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    eventually_for(Duration::from_secs(30), || {
        let briefs = runtime.storage().read_recent_briefs(20)?;
        Ok(briefs
            .iter()
            .any(|brief| brief.text.contains("subagent result payload")))
    })
    .await?;

    let tasks = runtime.recent_tasks(10).await?;
    assert!(tasks
        .iter()
        .any(|record| record.id == task.id && record.kind.as_str() == "child_agent_task"));
    let briefs = runtime.recent_briefs(10).await?;
    assert!(briefs
        .iter()
        .any(|brief| brief.text.contains("subagent result payload")));
    Ok(())
}
