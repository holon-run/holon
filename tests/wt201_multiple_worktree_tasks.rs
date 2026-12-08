//! Test for WT-201: One session coordinating multiple worktree tasks

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use holon::{
    config::{AppConfig, ControlAuthMode},
    host::RuntimeHost,
    provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse},
    system::{WorkspaceAccessMode, WorkspaceProjectionKind},
    types::{AuthorityClass, MessageKind, TaskStatus},
};
use tempfile::tempdir;
use tokio::time::{sleep, Duration};

#[path = "support/worktree_owner_diagnostics.rs"]
mod owner_diagnostics;

fn test_config() -> AppConfig {
    let home_dir = tempdir().unwrap().keep();
    AppConfig {
        default_agent_id: "default".into(),
        default_agent_explicitly_configured: false,
        http_addr: "127.0.0.1:0".into(),
        callback_base_url: "http://127.0.0.1:0".into(),
        user_home_dir: None,
        home_dir: home_dir.clone(),
        data_dir: home_dir.clone(),
        socket_path: home_dir.join("run").join("holon.sock"),
        workspace_dir: tempdir().unwrap().keep(),
        context_window_messages: 8,
        context_window_briefs: 8,
        compaction_trigger_messages: 10,
        compaction_keep_recent_messages: 4,
        prompt_budget_estimated_tokens: 4096,
        compaction_trigger_estimated_tokens: 2048,
        compaction_keep_recent_estimated_tokens: 768,
        recent_episode_candidates: 12,
        max_relevant_episodes: 3,
        control_token: Some("secret".into()),
        control_auth_mode: ControlAuthMode::Auto,
        auth: Default::default(),
        api_cors: Default::default(),
        api_projection: Default::default(),
        local_apps: Default::default(),
        config_file_path: home_dir.join("config.json"),
        stored_config: Default::default(),
        default_model: holon::config::ModelRouteRef::parse_compatible(
            "anthropic/claude-sonnet-4-6",
        )
        .unwrap(),
        fallback_models: Vec::new(),
        vision_model: None,
        image_generation_model: None,
        vision_candidate_models: Vec::new(),
        runtime_max_output_tokens: 8192,
        default_tool_output_tokens: 8_000,
        max_tool_output_tokens: 64_000,
        command_task_output_retention_bytes: 8 * 1024 * 1024,
        command_task_output_quota_bytes: 64 * 1024 * 1024,
        daemon_disk_monitor: Default::default(),
        disable_provider_fallback: false,
        tui_alternate_screen: holon::config::AltScreenMode::Auto,
        validated_model_overrides: std::collections::HashMap::new(),
        validated_unknown_model_fallback: None,
        model_discovery_cache: Default::default(),
        providers: holon::config::provider_registry_for_tests(
            None,
            Some("dummy"),
            home_dir.join(".codex"),
        ),
        web_config: holon::web::WebConfig::default(),
    }
}

fn git(path: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").args(args).current_dir(path).output()?;
    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn init_git_repo(path: &Path) -> Result<String> {
    // `git init` is idempotent, so a mistaken call on a real checkout would
    // rewrite its user identity, overwrite README.md, and add a stray commit.
    if path.join(".git").exists() {
        anyhow::bail!(
            "init_git_repo refuses to reuse an existing git repository at {}",
            path.display()
        );
    }
    git(path, &["init"])?;
    std::fs::write(path.join("README.md"), "holon\n")?;
    git(path, &["add", "README.md"])?;
    git(
        path,
        &[
            "-c",
            "user.name=Holon Test",
            "-c",
            "user.email=holon@example.com",
            "commit",
            "-m",
            "init",
        ],
    )?;
    git(path, &["rev-parse", "--abbrev-ref", "HEAD"])
}

/// Provider that simulates different work in each worktree task
struct ParallelWorktreeProvider {
    task_id: std::sync::atomic::AtomicUsize,
}

impl ParallelWorktreeProvider {
    fn new() -> Self {
        Self {
            task_id: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl AgentProvider for ParallelWorktreeProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        // Simulate some async work with different delays based on task
        let id = self
            .task_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let delay = 100 + (id * 50); // Different delays for each task
        sleep(Duration::from_millis(delay as u64)).await;

        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            material: Default::default(),
            blocks: vec![holon::provider::ModelBlock::Text {
                text: format!("Completed worktree task {}", id),
            }],
            stop_reason: None,
            input_tokens: 100,
            output_tokens: 50,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

async fn wait_until_async<F, Fut>(predicate: F) -> Result<()>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    for _ in 0..50 {
        if predicate().await? {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(anyhow::anyhow!("timed out waiting for condition"))
}

fn is_terminal_task_status(status: &TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Completed
            | TaskStatus::Failed
            | TaskStatus::Cancelled
            | TaskStatus::Interrupted
    )
}

async fn attach_default_workspace(host: &RuntimeHost) -> Result<()> {
    let runtime = host.default_runtime().await?;
    let workspace = host.ensure_workspace_entry(host.config().workspace_dir.clone())?;
    runtime.attach_workspace(&workspace).await?;
    runtime
        .enter_workspace(
            &workspace,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::SharedRead,
            Some(host.config().workspace_dir.clone()),
            None,
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn wt201_one_session_can_coordinate_multiple_worktree_tasks() -> Result<()> {
    let mut trace = owner_diagnostics::FailureTrace::install("wt201");
    let config = test_config();
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace)?;
    init_git_repo(&workspace)?;

    let host = RuntimeHost::new_with_provider(config, Arc::new(ParallelWorktreeProvider::new()))?;
    trace.stage("setup_attach_workspace");
    attach_default_workspace(&host).await?;
    trace.stage("setup_open_runtime");
    let runtime = host.default_runtime().await?;

    // Create multiple worktree tasks concurrently
    trace.stage("schedule_1");
    let task1 = runtime
        .schedule_child_agent_task(
            "Implement approach A in worktree".into(),
            "Implement the first approach".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;
    trace.task(1, &task1.id);

    trace.stage("schedule_2");
    let task2 = runtime
        .schedule_child_agent_task(
            "Implement approach B in worktree".into(),
            "Implement the second approach".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;
    trace.task(2, &task2.id);

    trace.stage("schedule_3");
    let task3 = runtime
        .schedule_child_agent_task(
            "Implement approach C in worktree".into(),
            "Implement the third approach".into(),
            AuthorityClass::OperatorInstruction,
            holon::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await?;
    trace.task(3, &task3.id);

    // Verify all tasks were created and are tracked
    trace.stage("initial_active_read");
    let active_tasks = runtime.active_tasks(10).await?;
    assert_eq!(active_tasks.len(), 3);
    assert!(active_tasks.iter().any(|task| task.id == task1.id));
    assert!(active_tasks.iter().any(|task| task.id == task2.id));
    assert!(active_tasks.iter().any(|task| task.id == task3.id));

    // Wait for all tasks to complete
    trace.stage("active_poll");
    wait_until_async(|| async { Ok(runtime.active_tasks(10).await?.is_empty()) }).await?;

    // A task's terminal record can land after the active list drains (#4077),
    // so poll the records until every scheduled task reached a terminal state.
    // A timeout falls through to the per-task diagnostic assert below instead
    // of failing with a generic condition error.
    trace.stage("terminal_poll");
    let scheduled_ids = [&task1.id, &task2.id, &task3.id];
    let _ = wait_until_async(|| async {
        let tasks = runtime.latest_task_records().await?;
        Ok(scheduled_ids.iter().all(|id| {
            tasks
                .iter()
                .any(|record| record.id == **id && is_terminal_task_status(&record.status))
        }))
    })
    .await;

    // Verify all tasks completed successfully
    trace.stage("terminal_records_and_assertions");
    let tasks = runtime.latest_task_records().await?;
    let completed_tasks: Vec<_> = tasks
        .iter()
        .filter(|t| matches!(t.status, TaskStatus::Completed))
        .filter(|task| task.is_worktree_child_agent_task())
        .collect();

    // Distinguish "terminal record not visible" from "task failed": report
    // each scheduled task's latest status when this count assertion fails.
    let scheduled_states = scheduled_ids
        .iter()
        .map(|id| {
            let status = tasks
                .iter()
                .find(|record| record.id == **id)
                .map(|record| format!("{:?}", record.status))
                .unwrap_or_else(|| "no terminal record".to_string());
            format!("{id}={status}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    assert!(
        completed_tasks.len() >= 3,
        "expected at least 3 completed worktree tasks, got {} (scheduled: {scheduled_states})",
        completed_tasks.len()
    );

    // Verify each task has its own unique worktree path
    for task in &completed_tasks {
        let messages = runtime.storage().read_recent_messages(100)?;
        let task_result = messages.iter().find(|message| {
            matches!(message.kind, MessageKind::TaskResult)
                && message
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("task_id"))
                    .and_then(|id| id.as_str())
                    == Some(&task.id[..])
        });

        assert!(
            task_result.is_some(),
            "task {} should have a result message",
            task.id
        );

        let worktree_metadata = task_result
            .and_then(|msg| msg.metadata.as_ref())
            .and_then(|m| m.get("worktree"));

        assert!(
            worktree_metadata.is_some(),
            "task {} should have worktree metadata",
            task.id
        );

        let worktree_path = worktree_metadata
            .and_then(|w| w.get("worktree_path"))
            .and_then(|p| p.as_str());

        assert!(
            worktree_path.is_some(),
            "task {} should have a worktree path",
            task.id
        );

        // Verify the worktree path contains the task_id (ensures uniqueness)
        assert!(
            worktree_path.unwrap().contains(&task.id),
            "worktree path for task {} should contain its task_id",
            task.id
        );
    }

    // Verify all worktrees were cleaned up (no changes made)
    let repo_name = workspace
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repo");
    let managed_root = workspace
        .parent()
        .unwrap_or(workspace.as_path())
        .join(format!(".holon-worktrees-{repo_name}"));

    let worktree_dirs = std::fs::read_dir(managed_root)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .collect::<Vec<_>>();

    assert!(
        worktree_dirs.is_empty(),
        "all worktrees should be auto-cleaned up when no changes were made, found {} worktrees",
        worktree_dirs.len()
    );

    // Verify the parent session workspace is unchanged
    assert_eq!(runtime.workspace_root(), workspace);

    trace.pass();
    Ok(())
}
