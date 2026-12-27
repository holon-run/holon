use super::super::*;
use super::support::*;

use std::process::Command;

use crate::runtime::workspace_control::{
    ExistingWorktreePolicy, WorkspaceSwitchTarget, WorktreeBranchPolicy,
};
use crate::types::{WorkspaceOccupancyRecord, WorktreeProvenance};

mod decoupled_lifecycle_5184;
mod explicit_removal;
mod state_cache_and_tombstones_5981;

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap_or_else(|error| panic!("failed to run git {}: {error}", args.join(" ")));
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_git_repo() -> TempDir {
    let repo = canonical_tempdir().unwrap();
    git(repo.path(), &["init", "-b", "main"]);
    git(repo.path(), &["config", "user.name", "Holon Test"]);
    git(
        repo.path(),
        &["config", "user.email", "holon-test@example.com"],
    );
    std::fs::create_dir_all(repo.path().join("src/nested")).unwrap();
    std::fs::write(repo.path().join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "-m", "initial"]);
    repo
}

#[tokio::test]
async fn loaded_context_observes_shared_worktree_registration_and_removal() -> Result<()> {
    let home = tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = None;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let writer = host.default_runtime_bootstrapped_observed(None).await?;
    host.create_named_agent("workspace-observer", None).await?;
    let reader = host.get_public_agent("workspace-observer").await?;
    reader.wait_for_bootstrap().await?;
    let repo = init_git_repo();
    let workspace = writer
        .attach_workspace_path(repo.path().canonicalize()?)
        .await?
        .workspace;
    reader.attach_workspace(&workspace).await?;

    let capture = || {
        reader.preview_prompt(
            "inspect workspace".into(),
            AuthorityClass::OperatorInstruction,
        )
    };
    let before = capture().await?;
    assert!(before
        .execution
        .attached_workspaces
        .iter()
        .any(|(id, anchor)| {
            id == &workspace.workspace_id && anchor == &workspace.workspace_anchor
        }));

    let worktree = writer
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "context-shared-root",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    assert!(worktree.created);
    let root_id = worktree.execution_root_id.unwrap();
    let root_path = worktree.worktree_path.unwrap();
    let captured = capture().await?;
    assert!(captured.execution.execution_roots.iter().any(|root| {
        root.execution_root_id == root_id
            && root.workspace_id == workspace.workspace_id
            && root.filesystem_path == root_path
    }));
    assert!(!before
        .execution
        .execution_roots
        .iter()
        .any(|root| root.execution_root_id == root_id));

    reader.detach_workspace(&workspace.workspace_id).await?;
    let detached = capture().await?;
    assert!(!detached
        .execution
        .attached_workspaces
        .iter()
        .any(|(id, _)| id == &workspace.workspace_id));
    assert!(!detached
        .execution
        .execution_roots
        .iter()
        .any(|root| root.execution_root_id == root_id));
    reader.attach_workspace(&workspace).await?;

    let removal = writer
        .remove_registered_worktree(&root_id, None, WorktreeBranchPolicy::Keep, None)
        .await?;
    assert!(removal.removed);
    assert!(!capture()
        .await?
        .execution
        .execution_roots
        .iter()
        .any(|root| root.execution_root_id == root_id));
    assert!(captured
        .execution
        .execution_roots
        .iter()
        .any(|root| root.execution_root_id == root_id));

    host.shutdown().await?;
    Ok(())
}

struct WorktreeLifecycleProvider {
    steps: Mutex<std::collections::VecDeque<ModelBlock>>,
}

#[async_trait]
impl AgentProvider for WorktreeLifecycleProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        assert!(request.tools.iter().any(|tool| tool.name == "ExecCommand"));
        assert!(!request
            .tools
            .iter()
            .any(|tool| tool.name == "RemoveWorktree"));
        let block = self
            .steps
            .lock()
            .await
            .pop_front()
            .unwrap_or(ModelBlock::Text {
                text: "diagnostic task completed".into(),
            });
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: vec![block],
            stop_reason: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }

    fn configured_model_refs(&self) -> Vec<String> {
        vec!["stub".into()]
    }
}

#[tokio::test]
async fn supervised_child_worktree_cleanup_survives_task_completion_and_reload() {
    let home = tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let provider = Arc::new(WorktreeLifecycleProvider {
        steps: Mutex::new(Default::default()),
    });
    let host = RuntimeHost::new_with_provider(config, provider.clone()).unwrap();
    let parent = host.default_runtime().await.unwrap();
    let repo = init_git_repo();
    let workspace = parent
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    parent
        .switch_workspace_target(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            None,
        )
        .await
        .unwrap();
    for (name, input) in [
        (
            "CreateWorktree",
            serde_json::json!({
                "workspace_id": workspace.workspace_id,
                "branch": "feature/child-cleanup",
                "base_ref": "main"
            }),
        ),
        (
            "SwitchWorkspace",
            serde_json::json!({"workspace_id": "agent_home"}),
        ),
    ] {
        provider.steps.lock().await.push_back(ModelBlock::ToolUse {
            id: name.into(),
            name: name.into(),
            input,
            kind: crate::provider::ModelToolCallKind::Function,
            provider_data: None,
        });
    }
    let model_resolution = parent
        .resolve_agent_model_request("InvokeAgent", None)
        .await
        .unwrap();
    let invoked = parent
        .agent_invocation_service()
        .invoke(crate::types::InvokeAgentRequest {
            target: crate::types::InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: crate::types::ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(model_resolution),
            },
            message: "create a diagnostic worktree, switch home, and finish".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if parent
                .task_record(&invoked.task_handle.task_id)
                .await
                .unwrap()
                .is_some_and(|task| task.status == TaskStatus::Completed)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("child task must complete");
    let root = host
        .runtime_db()
        .execution_root_entries()
        .active_for_workspace(&workspace.workspace_id)
        .unwrap()
        .into_iter()
        .find(|entry| entry.root_kind == WorkspaceProjectionKind::GitWorktreeRoot)
        .expect("child created a registered worktree");
    assert_eq!(
        root.worktree
            .as_ref()
            .unwrap()
            .registered_by_agent_id
            .as_deref(),
        Some(invoked.agent_id.as_str())
    );
    assert!(!host.workspace_occupancies().unwrap().iter().any(|holder| {
        holder.execution_root_id == root.execution_root_id && holder.released_at.is_none()
    }));
    host.unload_runtime(&invoked.agent_id).await;
    let child = host.get_operator_agent(&invoked.agent_id).await.unwrap();
    let identity = child.agent_identity_view().await.unwrap();
    assert_eq!(identity.profile_preset, AgentProfilePreset::PrivateChild);
    let child_tools = child.filtered_tool_specs().await.unwrap();
    assert!(child_tools.iter().any(|tool| tool.name == "ExecCommand"));
    assert!(!child_tools.iter().any(|tool| tool.name == "RemoveWorktree"));
    // The reloaded creator and its parent use exactly the same cleanup service.
    git(
        repo.path(),
        &["worktree", "lock", root.filesystem_path.to_str().unwrap()],
    );
    let error = child
        .remove_registered_worktree(
            &root.execution_root_id,
            None,
            WorktreeBranchPolicy::Keep,
            None,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("locked"), "{error}");
    git(
        repo.path(),
        &["worktree", "unlock", root.filesystem_path.to_str().unwrap()],
    );
    let removed = parent
        .remove_registered_worktree(
            &root.execution_root_id,
            None,
            WorktreeBranchPolicy::DeleteIfMerged,
            Some("main"),
        )
        .await
        .unwrap();
    assert!(removed.removed);
    assert!(removed.branch_deleted);
    assert!(!root.filesystem_path.exists());
}

#[tokio::test]
async fn attach_and_switch_normalize_git_subdirectory() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let subdir = repo.path().join("src/nested");
    let initial_root = runtime.workspace_root();

    let attached = runtime.attach_workspace_path(subdir.clone()).await.unwrap();

    assert_eq!(attached.workspace.workspace_anchor, repo.path());
    assert_eq!(
        attached.discovered_projection_kind,
        WorkspaceProjectionKind::CanonicalRoot
    );
    assert_eq!(runtime.workspace_root(), initial_root);

    let switched = runtime
        .switch_workspace_target(WorkspaceSwitchTarget::Path(subdir.clone()), None)
        .await
        .unwrap();
    assert_eq!(switched.workspace_anchor, repo.path());
    assert_eq!(switched.execution_root, repo.path());
    assert_eq!(switched.cwd, subdir);
}

#[tokio::test]
async fn switch_linked_worktree_uses_origin_workspace_and_registers_discovery() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let linked = repo
        .path()
        .parent()
        .unwrap()
        .join(format!("holon-linked-{}", uuid::Uuid::new_v4().simple()));
    git(
        repo.path(),
        &[
            "worktree",
            "add",
            "-b",
            "linked",
            linked.to_str().unwrap(),
            "main",
        ],
    );
    let attached = runtime
        .attach_workspace_path(linked.join("src"))
        .await
        .unwrap();
    assert_eq!(attached.workspace.workspace_anchor, repo.path());
    assert_eq!(
        attached.discovered_projection_kind,
        WorkspaceProjectionKind::GitWorktreeRoot
    );

    let switched = runtime
        .switch_workspace_target(WorkspaceSwitchTarget::Path(linked.join("src")), None)
        .await
        .unwrap();
    assert_eq!(switched.workspace_id, attached.workspace.workspace_id);
    assert_eq!(switched.workspace_anchor, repo.path());
    assert_eq!(switched.execution_root, linked);
    assert_eq!(switched.cwd, linked.join("src"));

    let state = runtime.workspace_state_result().await.unwrap();
    let artifact = state
        .execution_roots
        .iter()
        .find(|entry| entry.execution_root_id == switched.execution_root_id)
        .unwrap();
    assert_eq!(
        artifact.worktree.as_ref().unwrap().provenance,
        WorktreeProvenance::Discovered
    );
}

#[tokio::test]
async fn create_worktree_reuses_unique_live_branch_without_applying_new_base() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;

    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/reuse",
            "main",
            Some("feature-reuse"),
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    assert!(created.created);
    assert!(created.base_ref_applied);
    let original_tip = created.branch_tip.clone().unwrap();

    std::fs::write(repo.path().join("main-only.txt"), "new main\n").unwrap();
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "-m", "advance main"]);
    let advanced_main = git(repo.path(), &["rev-parse", "main"]);
    assert_ne!(advanced_main, original_tip);

    let reused = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/reuse",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reused.disposition, "reused");
    assert!(reused.reused);
    assert!(!reused.created);
    assert!(!reused.base_ref_applied);
    assert_eq!(reused.resolved_base_commit, advanced_main);
    assert_eq!(reused.branch_tip.as_deref(), Some(original_tip.as_str()));
}

#[tokio::test]
async fn create_worktree_reports_branch_only_and_strict_existing_conflicts_without_switching() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let initial_root = runtime.workspace_root();
    git(repo.path(), &["branch", "branch-only", "main"]);

    let branch_only = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "branch-only",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    assert_eq!(branch_only.disposition, "conflict");
    assert_eq!(
        branch_only.conflict.as_deref(),
        Some("branch exists without a live linked worktree")
    );
    assert_eq!(runtime.workspace_root(), initial_root);

    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "strict-existing",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let strict = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "strict-existing",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await
        .unwrap();
    assert_eq!(strict.disposition, "already_exists");
    assert!(!strict.activated);
    assert_eq!(strict.worktree_path, created.worktree_path);
    assert_eq!(runtime.workspace_root(), initial_root);
}

#[tokio::test]
async fn active_detach_falls_back_to_agent_home_and_retains_artifact() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    runtime.wait_for_bootstrap().await.unwrap();
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/detach",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();

    let detached = runtime
        .detach_workspace_with_fallback(&workspace.workspace_id)
        .await
        .unwrap();

    assert!(detached.switched_to_agent_home);
    assert!(detached
        .retained_execution_roots
        .iter()
        .any(|entry| Some(&entry.execution_root_id) == created.execution_root_id.as_ref()));
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.active_workspace_entry.unwrap().workspace_id,
        crate::types::agent_home_workspace_id(&state.id)
    );
    assert!(!state
        .attached_workspaces
        .iter()
        .any(|workspace_id| workspace_id == &workspace.workspace_id));
    let workspace_state = runtime.workspace_state_result().await.unwrap();
    assert!(workspace_state
        .execution_roots
        .iter()
        .any(|entry| Some(&entry.execution_root_id) == created.execution_root_id.as_ref()));
    assert!(workspace_state
        .workspaces
        .iter()
        .any(|entry| entry.workspace_id == workspace.workspace_id));

    use std::collections::BTreeSet;
    let (bindings, active_id) = host.agent_workspace_bindings(&state.id).await.unwrap();
    assert!(!bindings
        .iter()
        .any(|entry| entry.workspace_id == workspace.workspace_id));
    let list_ids = bindings
        .iter()
        .map(|entry| &entry.workspace_id)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        list_ids,
        workspace_state
            .attached_workspace_ids
            .iter()
            .chain(
                workspace_state
                    .active
                    .iter()
                    .map(|entry| &entry.workspace_id)
            )
            .collect::<BTreeSet<_>>()
    );
    assert_eq!(
        active_id,
        workspace_state.active.map(|entry| entry.workspace_id)
    );
}

#[tokio::test]
async fn remove_worktree_retains_dirty_then_removes_clean_without_deleting_branch() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/remove",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let execution_root_id = created.execution_root_id.unwrap();
    let worktree_path = created.worktree_path.unwrap();
    let dirty_file = worktree_path.join("dirty.txt");
    std::fs::write(&dirty_file, "dirty\n").unwrap();

    let retained = runtime
        .remove_registered_worktree(&execution_root_id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap();
    assert_eq!(retained.disposition, "retained_dirty");
    assert!(!retained.removed);
    assert!(retained
        .changed_files
        .iter()
        .any(|path| path == "dirty.txt"));
    assert!(worktree_path.exists());

    std::fs::remove_file(dirty_file).unwrap();
    let removed = runtime
        .remove_registered_worktree(&execution_root_id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap();
    assert!(removed.removed);
    assert!(!removed.branch_deleted);
    assert!(!worktree_path.exists());
    assert!(!git(repo.path(), &["branch", "--list", "feature/remove"]).is_empty());
    // Default (`include_removed = false`) omits inactive removed tombstones.
    assert!(!runtime
        .workspace_state_result()
        .await
        .unwrap()
        .execution_roots
        .iter()
        .any(|entry| entry.execution_root_id == execution_root_id));
    // Explicit `include_removed = true` surfaces the historical tombstone.
    assert!(runtime
        .workspace_state_result_with_options(crate::types::WorkspaceStateOptions {
            include_removed: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .execution_roots
        .iter()
        .find(|entry| entry.execution_root_id == execution_root_id)
        .unwrap()
        .removed_at
        .is_some());
}

#[tokio::test]
async fn remove_worktree_resolves_registered_path_selector() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/remove-by-path",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let execution_root_id = created.execution_root_id.unwrap();
    let worktree_path = created.worktree_path.unwrap();

    let removed = runtime
        .remove_registered_worktree_selector(
            None,
            Some(&worktree_path),
            None,
            WorktreeBranchPolicy::Keep,
            None,
        )
        .await
        .unwrap();

    assert_eq!(removed.execution_root_id, execution_root_id);
    assert!(removed.removed);
    assert!(!worktree_path.exists());
}

#[tokio::test]
async fn remove_worktree_keeps_branch_when_merge_reachability_check_fails() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/not-merged",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let execution_root_id = created.execution_root_id.unwrap();
    let worktree_path = created.worktree_path.unwrap();

    git(repo.path(), &["branch", "unrelated", "main"]);
    std::fs::write(worktree_path.join("feature.txt"), "feature\n").unwrap();
    git(&worktree_path, &["add", "."]);
    git(&worktree_path, &["commit", "-m", "feature commit"]);

    let removed = runtime
        .remove_registered_worktree(
            &execution_root_id,
            None,
            WorktreeBranchPolicy::DeleteIfMerged,
            Some("unrelated"),
        )
        .await
        .unwrap();

    assert_eq!(removed.disposition, "removed_branch_retained");
    assert!(removed.removed);
    assert!(!removed.branch_deleted);
    assert_eq!(
        removed.branch_retained_reason.as_deref(),
        Some("not_ancestor_of_merged_into")
    );
    assert!(!worktree_path.exists());
    assert!(!git(repo.path(), &["branch", "--list", "feature/not-merged"]).is_empty());
}

#[tokio::test]
async fn active_dirty_remove_preflight_does_not_switch_workspace() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/active-dirty",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let execution_root_id = created.execution_root_id.unwrap();
    let worktree_path = created.worktree_path.unwrap();
    std::fs::write(worktree_path.join("dirty.txt"), "dirty\n").unwrap();

    let retained = runtime
        .remove_registered_worktree(
            &execution_root_id,
            Some("canonical"),
            WorktreeBranchPolicy::Keep,
            None,
        )
        .await
        .unwrap();

    assert_eq!(retained.disposition, "retained_dirty");
    assert!(!retained.switched);
    assert_eq!(
        runtime
            .agent_state()
            .await
            .unwrap()
            .active_workspace_entry
            .unwrap()
            .execution_root_id,
        execution_root_id
    );
}

#[tokio::test]
async fn active_remove_accepts_canonical_path_as_return_to() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/return-to-path",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let execution_root_id = created.execution_root_id.unwrap();
    let worktree_path = created.worktree_path.unwrap();

    let removed = runtime
        .remove_registered_worktree_selector(
            Some(&execution_root_id),
            None,
            Some(repo.path().to_str().unwrap()),
            WorktreeBranchPolicy::Keep,
            None,
        )
        .await
        .unwrap();

    assert!(removed.removed);
    assert!(removed.switched);
    assert!(!worktree_path.exists());
    assert_eq!(
        runtime
            .agent_state()
            .await
            .unwrap()
            .active_workspace_entry
            .unwrap()
            .workspace_id,
        workspace.workspace_id
    );
}

#[tokio::test]
async fn remove_worktree_accepts_historical_other_agent_registration() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/historical-registration",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let execution_root_id = created.execution_root_id.unwrap();
    let repository = runtime.inner.runtime_db.execution_root_entries();
    let mut entry = repository.get(&execution_root_id).unwrap().unwrap();
    let worktree = entry.worktree.as_mut().unwrap();
    worktree.registered_by_agent_id = Some("another-agent".into());
    worktree.authorized_agent_ids = vec!["another-agent".into()];
    repository.upsert(&entry).unwrap();

    // Both populated historical lists and empty legacy lists are provenance only.
    for legacy_empty_list in [false, true] {
        if legacy_empty_list {
            let worktree = entry.worktree.as_mut().unwrap();
            worktree.authorized_agent_ids.clear();
            repository.upsert(&entry).unwrap();
        }
        let path = created.worktree_path.as_ref().unwrap();
        std::fs::write(path.join("dirty.txt"), "retain until final check\n").unwrap();
        let retained = runtime
            .remove_registered_worktree(&execution_root_id, None, WorktreeBranchPolicy::Keep, None)
            .await
            .unwrap();
        assert_eq!(retained.disposition, "retained_dirty");
        assert!(path.exists());
        std::fs::remove_file(path.join("dirty.txt")).unwrap();
    }
    let removed = runtime
        .remove_registered_worktree(&execution_root_id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap();
    assert!(removed.removed);
    assert!(!created.worktree_path.unwrap().exists());
}

#[tokio::test]
async fn remove_worktree_requires_caller_binding_for_ids_paths_and_tombstones() {
    let (_home, host, creator) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = creator
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let created = creator
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/binding-scope",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let id = created.execution_root_id.unwrap();
    let path = created.worktree_path.unwrap();
    host.create_named_agent("cleaner", None).await.unwrap();
    let cleaner = host.get_public_agent("cleaner").await.unwrap();
    for by_path in [false, true] {
        let error = cleaner
            .remove_registered_worktree_selector(
                (!by_path).then_some(id.as_str()),
                by_path.then_some(path.as_path()),
                None,
                WorktreeBranchPolicy::Keep,
                None,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not attached"), "{error}");
        assert!(path.exists());
    }
    assert!(!cleaner
        .agent_state()
        .await
        .unwrap()
        .attached_workspaces
        .contains(&workspace.workspace_id));
    cleaner
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap();
    let canonical = creator
        .switch_workspace_target(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            None,
        )
        .await
        .unwrap();
    let error = cleaner
        .remove_registered_worktree(
            &canonical.execution_root_id,
            None,
            WorktreeBranchPolicy::Keep,
            None,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("canonical"), "{error}");
    creator
        .switch_workspace_target(WorkspaceSwitchTarget::ExecutionRootId(id.clone()), None)
        .await
        .unwrap();
    let occupied = creator.agent_state().await.unwrap().active_workspace_entry;
    let error = cleaner
        .remove_registered_worktree(&id, Some("agent_home"), WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("occupancy"), "{error}");
    assert_eq!(
        creator.agent_state().await.unwrap().active_workspace_entry,
        occupied
    );
    assert!(path.exists());
    creator
        .switch_workspace_target(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            None,
        )
        .await
        .unwrap();
    let before = creator.agent_state().await.unwrap().active_workspace_entry;
    let removed = cleaner
        .remove_registered_worktree_selector(
            None,
            Some(&path),
            None,
            WorktreeBranchPolicy::Keep,
            None,
        )
        .await
        .unwrap();
    assert!(removed.removed);
    assert!(!path.exists());
    assert_eq!(
        creator.agent_state().await.unwrap().active_workspace_entry,
        before
    );
    cleaner
        .detach_workspace_with_fallback(&workspace.workspace_id)
        .await
        .unwrap();
    let error = cleaner
        .remove_registered_worktree(&id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not attached"), "{error}");
    let repeated = creator
        .remove_registered_worktree(&id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap();
    assert_eq!(repeated.disposition, "already_removed");
}

#[tokio::test]
async fn lifecycle_rejections_preserve_worktree_receipts_and_state() -> Result<()> {
    use crate::provider::test_support::ScriptedProviderStep;
    use crate::tool::names::REMOVE_WORKTREE;
    use serde_json::json;

    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let rows = runtime.inner.runtime_db.execution_root_entries();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await?
        .workspace;
    let cases = [
        ("checkout_identity_mismatch", "worktree_removal_blocked"),
        ("wrong_git_dir", "worktree_removal_blocked"),
        ("worktree_occupied", "worktree_removal_blocked"),
        ("worktree_locked", "worktree_removal_blocked"),
        (
            "merged_into_required",
            "worktree_removal_precondition_required",
        ),
        (
            "return_to_required",
            "worktree_removal_precondition_required",
        ),
        ("retained_dirty", ""),
        ("already_removed", ""),
    ];
    let lock_reason = "fixture private lock message";
    let mut fixtures = Vec::new();
    let mut calls = Vec::new();
    let mut active_root = None;
    for (reason, kind) in cases {
        let created = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                reason,
                "main",
                None,
                reason == "return_to_required",
                ExistingWorktreePolicy::Error,
                None,
            )
            .await?;
        let root = created.execution_root_id.unwrap();
        let path = created.worktree_path.unwrap();
        let mut args = json!({"execution_root_id": root, "return_to": "canonical"});
        let mut entry = rows.get(&root)?.unwrap();
        entry.worktree.as_mut().unwrap().generation = None;
        rows.upsert(&entry)?;
        match reason {
            "checkout_identity_mismatch" => {
                git(&path, &["switch", "--detach"]);
            }
            "wrong_git_dir" => {
                entry.worktree.as_mut().unwrap().git_dir = Some(path.join("wrong-generation"));
                rows.upsert(&entry)?;
            }
            "worktree_occupied" => {
                // Protect the worktree with a real nonterminal task reference
                // (no legacy occupancy row) so `#5841` real-reference checks
                // reject removal cleanly.
                let now = chrono::Utc::now();
                let task = TaskRecord {
                    id: "task-occupying-worktree".into(),
                    agent_id: runtime.agent_id().await?,
                    kind: TaskKind::CommandTask,
                    status: TaskStatus::Running,
                    created_at: now,
                    updated_at: now,
                    parent_message_id: None,
                    work_item_id: None,
                    summary: Some("live command referencing worktree".into()),
                    detail: Some(json!({
                        "execution_root_id": root,
                        "workdir": path,
                    })),
                    recovery: None,
                };
                runtime.inner.runtime_db.tasks().upsert(&task)?;
            }
            "worktree_locked" => {
                git(
                    repo.path(),
                    &[
                        "worktree",
                        "lock",
                        "--reason",
                        lock_reason,
                        path.to_str().unwrap(),
                    ],
                );
            }
            "merged_into_required" => args["branch_policy"] = json!("delete_if_merged"),
            "return_to_required" => {
                args.as_object_mut().unwrap().remove("return_to");
                active_root = Some(root.clone());
            }
            "retained_dirty" => std::fs::write(path.join("dirty"), b"keep me")?,
            "already_removed" => {
                let removed = runtime
                    .remove_registered_worktree(&root, None, WorktreeBranchPolicy::Keep, None)
                    .await?;
                assert!(removed.removed);
            }
            _ => unreachable!(),
        }
        fixtures.push((reason, kind, path, root));
        calls.push(ScriptedProviderStep::tool_use(
            reason,
            REMOVE_WORKTREE,
            args,
        ));
    }

    run_lifecycle_tool_calls(&runtime, calls).await?;

    let active = runtime.workspace_state_result().await?.active.unwrap();
    assert_eq!(Some(active.execution_root_id), active_root);
    for (reason, kind, path, root) in fixtures {
        if kind.is_empty() {
            let (_, record) = lifecycle_tool_record(&runtime, "tool_executed", reason)?;
            assert_eq!(record.status, ToolExecutionStatus::Success);
            let result = &record.output["envelope"]["result"];
            assert_eq!(result["disposition"], reason);
            assert_eq!(result["removed"], false);
        } else {
            assert_lifecycle_rejection(
                &runtime,
                reason,
                kind,
                if reason == "wrong_git_dir" {
                    "checkout_identity_mismatch"
                } else {
                    reason
                },
                &[path.to_str().unwrap(), lock_reason],
            )?;
        }
        assert_eq!(path.exists(), reason != "already_removed", "{reason}");
        if path.exists() {
            let entry = rows.get(&root)?.unwrap();
            assert!(entry.removed_at.is_none(), "{reason}");
            assert!(entry.worktree.unwrap().removal_intent.is_none(), "{reason}");
        }
        git(
            repo.path(),
            &["show-ref", "--verify", &format!("refs/heads/{reason}")],
        );
    }
    Ok(())
}

#[tokio::test]
async fn remove_worktree_ignores_stale_occupancy_and_rejects_real_references() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;

    // 1. A bare/stale `workspace_occupancies` row with no real selection, task,
    //    or execution must NOT block explicit removal (#5841).
    let stale_created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/stale-occupancy",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let stale_root_id = stale_created.execution_root_id.unwrap();
    runtime
        .inner
        .runtime_db
        .workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: crate::ids::workspace_occupancy_id(),
            execution_root_id: stale_root_id.clone(),
            workspace_id: workspace.workspace_id.clone(),
            holder_agent_id: runtime.agent_id().await.unwrap(),
            access_mode: WorkspaceAccessMode::SharedRead,
            acquired_at: chrono::Utc::now(),
            released_at: None,
        })
        .unwrap();
    let removed = runtime
        .remove_registered_worktree(&stale_root_id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap();
    assert!(removed.removed);
    assert!(!stale_created.worktree_path.unwrap().exists());

    // 2. A real active selection by another agent blocks removal even when
    //    `workspace_occupancies` has NO rows for the root.
    let active_created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/peer-selected",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let active_root_id = active_created.execution_root_id.unwrap();
    let active_path = active_created.worktree_path.unwrap();
    host.create_named_agent("peer-holder", None).await.unwrap();
    let peer = host.get_public_agent("peer-holder").await.unwrap();
    peer.attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap();
    peer.switch_workspace_target(
        WorkspaceSwitchTarget::ExecutionRootId(active_root_id.clone()),
        None,
    )
    .await
    .unwrap();
    runtime
        .inner
        .runtime_db
        .transaction(|tx| {
            tx.execute("DELETE FROM workspace_occupancies", [])?;
            Ok(())
        })
        .unwrap();

    let error = runtime
        .remove_registered_worktree(&active_root_id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("active occupancy"));
    assert!(active_path.exists());
}

#[tokio::test]
async fn removed_path_reuse_gets_new_generation_and_old_id_cannot_remove_it() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/generation-one",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .unwrap();
    let old_id = created.execution_root_id.unwrap();
    let path = created.worktree_path.unwrap();
    let removed = runtime
        .remove_registered_worktree(&old_id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap();
    assert!(removed.removed);

    git(
        repo.path(),
        &[
            "worktree",
            "add",
            "-b",
            "feature/generation-two",
            path.to_str().unwrap(),
            "main",
        ],
    );
    let switched = runtime
        .switch_workspace_target(WorkspaceSwitchTarget::Path(path.clone()), None)
        .await
        .unwrap();
    assert_ne!(switched.execution_root_id, old_id);

    let old_result = runtime
        .remove_registered_worktree(&old_id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap();
    assert_eq!(old_result.disposition, "already_removed");
    assert!(path.exists());
}

#[tokio::test]
async fn workspace_state_refresh_preserves_retained_roots_and_removed_evidence() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let roots_dir = canonical_tempdir().unwrap();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let mut roots = std::collections::HashMap::new();
    for label in [
        "removed",
        "missing",
        "status-failed",
        "clean",
        "dirty",
        "detached",
        "other-agent",
    ] {
        let path = roots_dir.path().join(label);
        if label == "detached" {
            git(
                repo.path(),
                &[
                    "worktree",
                    "add",
                    "--detach",
                    path.to_str().unwrap(),
                    "main",
                ],
            );
        } else {
            git(
                repo.path(),
                &[
                    "worktree",
                    "add",
                    "-b",
                    label,
                    path.to_str().unwrap(),
                    "main",
                ],
            );
        }
        let switched = runtime
            .switch_workspace_target(WorkspaceSwitchTarget::Path(path.clone()), None)
            .await
            .unwrap();
        roots.insert(label, (switched.execution_root_id, path));
    }
    let removed = runtime
        .remove_registered_worktree(&roots["removed"].0, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap();
    assert!(removed.removed);
    git(
        repo.path(),
        &["worktree", "remove", roots["missing"].1.to_str().unwrap()],
    );
    git(
        repo.path(),
        &[
            "worktree",
            "lock",
            "--reason",
            "inventory-test",
            roots["clean"].1.to_str().unwrap(),
        ],
    );
    std::fs::write(roots["dirty"].1.join("dirty.txt"), "dirty\n").unwrap();
    // The inventory still lists this root, but its own status command fails.
    std::fs::remove_file(roots["status-failed"].1.join(".git")).unwrap();
    let repository = runtime.inner.runtime_db.execution_root_entries();
    let mut other = repository.get(&roots["other-agent"].0).unwrap().unwrap();
    other.worktree.as_mut().unwrap().registered_by_agent_id = Some("another-agent".into());
    repository.upsert(&other).unwrap();
    // Inventory results must not manufacture unregistered or unrelated roots.
    let unregistered = roots_dir.path().join("unregistered");
    git(
        repo.path(),
        &[
            "worktree",
            "add",
            "--detach",
            unregistered.to_str().unwrap(),
            "main",
        ],
    );
    runtime
        .detach_workspace_with_fallback(&workspace.workspace_id)
        .await
        .unwrap();

    // Default read omits inactive `removed` tombstone and skips `git status`.
    let default_state = runtime.workspace_state_result().await.unwrap();
    assert!(!default_state
        .execution_roots
        .iter()
        .any(|entry| entry.execution_root_id == roots["removed"].0));
    assert!(
        default_state
            .execution_roots
            .iter()
            .find(|entry| entry.execution_root_id == roots["clean"].0)
            .unwrap()
            .worktree
            .as_ref()
            .unwrap()
            .last_cleanup
            .is_none(),
        "default read (include_git_status=false) must not fabricate clean status"
    );

    let full_opts = crate::types::WorkspaceStateOptions {
        include_removed: true,
        include_git_status: true,
        refresh: true,
    };
    let state = runtime
        .workspace_state_result_with_options(full_opts)
        .await
        .unwrap();
    assert!(!state
        .attached_workspace_ids
        .contains(&workspace.workspace_id));
    assert!(state
        .workspaces
        .iter()
        .any(|entry| entry.workspace_id == workspace.workspace_id));
    assert!(!state.execution_roots.iter().any(|entry| {
        entry.execution_root_id == roots["other-agent"].0 || entry.filesystem_path == unregistered
    }));
    let root = |label: &str| {
        state
            .execution_roots
            .iter()
            .find(|entry| entry.execution_root_id == roots[label].0)
            .unwrap()
    };
    let clean = root("clean").worktree.as_ref().unwrap();
    assert_eq!(clean.branch.as_deref(), Some("clean"));
    assert_eq!(
        clean.head_commit.as_deref(),
        Some(git(repo.path(), &["rev-parse", "main"]).as_str())
    );
    assert_eq!(clean.last_cleanup.as_ref().unwrap().status, "clean");
    assert_eq!(
        clean.last_cleanup.as_ref().unwrap().error.as_deref(),
        Some("worktree is locked: inventory-test")
    );
    let dirty = root("dirty").worktree.as_ref().unwrap();
    assert_eq!(dirty.last_cleanup.as_ref().unwrap().status, "dirty");
    assert_eq!(
        dirty.last_cleanup.as_ref().unwrap().changed_files,
        ["dirty.txt"]
    );
    let detached = root("detached").worktree.as_ref().unwrap();
    assert!(detached.detached);
    assert!(detached.branch_ref.is_none());
    assert_eq!(detached.last_cleanup.as_ref().unwrap().status, "clean");
    let missing = root("missing").worktree.as_ref().unwrap();
    assert_eq!(
        missing.last_cleanup.as_ref().unwrap().status,
        "inspection_failed"
    );
    assert_eq!(
        missing.last_cleanup.as_ref().unwrap().error.as_deref(),
        Some("worktree is missing from live git state")
    );
    let status_failed = root("status-failed").worktree.as_ref().unwrap();
    let evidence = status_failed.last_cleanup.as_ref().unwrap();
    assert_eq!(evidence.status, "inspection_failed");
    assert!(evidence
        .error
        .as_deref()
        .unwrap()
        .contains("not a git repository"));
    assert_eq!(status_failed.branch.as_deref(), Some("status-failed"));
    let tombstone = serde_json::to_value(root("removed")).unwrap();
    assert!(root("removed").removed_at.is_some());

    // Only the disposable fixture loses Git metadata; a later read with refresh must retry
    // and never fall back to the earlier cached inventory/status.
    std::fs::rename(repo.path().join(".git"), repo.path().join("hidden-git")).unwrap();
    let failed = runtime.workspace_state_result_with_options(full_opts).await;
    std::fs::rename(repo.path().join("hidden-git"), repo.path().join(".git")).unwrap();
    let failed = failed.unwrap();
    for label in ["missing", "status-failed", "clean", "dirty", "detached"] {
        let entry = failed
            .execution_roots
            .iter()
            .find(|entry| entry.execution_root_id == roots[label].0)
            .unwrap();
        let worktree = entry.worktree.as_ref().unwrap();
        assert_eq!(
            worktree.last_cleanup.as_ref().unwrap().status,
            "inspection_failed"
        );
        let previous = root(label).worktree.as_ref().unwrap();
        assert_eq!(worktree.branch, previous.branch);
        assert_eq!(worktree.branch_ref, previous.branch_ref);
        assert_eq!(worktree.head_commit, previous.head_commit);
        assert_eq!(worktree.detached, previous.detached);
    }
    let removed_after_failure = failed
        .execution_roots
        .iter()
        .find(|entry| entry.execution_root_id == roots["removed"].0)
        .unwrap();
    assert_eq!(
        serde_json::to_value(removed_after_failure).unwrap(),
        tombstone
    );

    std::fs::remove_file(roots["dirty"].1.join("dirty.txt")).unwrap();
    git(&roots["dirty"].1, &["checkout", "--detach"]);
    let refreshed = runtime
        .workspace_state_result_with_options(full_opts)
        .await
        .unwrap();
    let dirty = refreshed
        .execution_roots
        .iter()
        .find(|entry| entry.execution_root_id == roots["dirty"].0)
        .unwrap()
        .worktree
        .as_ref()
        .unwrap();
    assert!(dirty.detached);
    assert!(dirty.branch_ref.is_none());
    assert_eq!(dirty.last_cleanup.as_ref().unwrap().status, "clean");
    let removed_after_refresh = refreshed
        .execution_roots
        .iter()
        .find(|entry| entry.execution_root_id == roots["removed"].0)
        .unwrap();
    assert_eq!(
        serde_json::to_value(removed_after_refresh).unwrap(),
        tombstone
    );
}

#[tokio::test]
async fn create_worktree_honors_explicit_absolute_path() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let parent = canonical_tempdir().unwrap();
    let target = parent.path().join("explicit-target");
    let target_text = target.to_str().unwrap().to_string();

    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/explicit",
            "main",
            Some("ignored-label"),
            false,
            ExistingWorktreePolicy::Error,
            Some(&target_text),
        )
        .await
        .unwrap();
    assert!(created.created);
    assert_eq!(created.worktree_path.as_deref(), Some(target.as_path()));
    assert!(target.is_dir());
    assert!(git(repo.path(), &["worktree", "list", "--porcelain"]).contains(&target_text));

    let root_id = created.execution_root_id.unwrap();
    let entry = runtime
        .inner
        .runtime_db
        .execution_root_entries()
        .get(&root_id)
        .unwrap()
        .unwrap();
    assert_eq!(entry.filesystem_path, target);

    let switched = runtime
        .switch_workspace_target(
            WorkspaceSwitchTarget::ExecutionRootId(root_id.clone()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(switched.execution_root_id, root_id);
    assert_eq!(switched.execution_root, target);
}

#[tokio::test]
async fn create_worktree_blank_or_missing_path_keeps_default_root() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;

    for (branch, explicit) in [
        ("feature/default-none", None),
        ("feature/default-blank", Some("   ")),
    ] {
        let created = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                branch,
                "main",
                None,
                false,
                ExistingWorktreePolicy::Error,
                explicit,
            )
            .await
            .unwrap();
        assert!(created.created, "{branch}");
        let path = created.worktree_path.unwrap();
        let parent_name = path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
            .unwrap();
        assert!(parent_name.starts_with(".holon-worktrees-"), "{branch}");
        let dir_name = path.file_name().unwrap().to_str().unwrap();
        assert!(dir_name.contains(&branch.replace('/', "-")), "{branch}");
        assert!(dir_name.contains("wt_"), "{branch}");
    }
}

#[tokio::test]
async fn create_worktree_rejects_non_absolute_explicit_path() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;

    for bad in ["relative/path", "~/worktrees/x", "feature/../other"] {
        let error = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                "feature/bad-path",
                "main",
                None,
                false,
                ExistingWorktreePolicy::Error,
                Some(bad),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("absolute"), "{bad}: {error}");
    }

    let listing = git(repo.path(), &["worktree", "list", "--porcelain"]);
    assert_eq!(
        listing
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        1
    );
}

#[tokio::test]
async fn create_worktree_rejects_existing_target_and_identity_conflicts() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let before = runtime.agent_state().await.unwrap().active_workspace_entry;

    let existing = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/existing",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await
        .unwrap();
    let existing_path = existing.worktree_path.unwrap();

    let occupied_parent = canonical_tempdir().unwrap();
    let occupied = occupied_parent.path().join("taken");
    std::fs::create_dir_all(&occupied).unwrap();
    let canonical_text = repo
        .path()
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cases: [(String, &str); 3] = [
        (
            occupied.to_str().unwrap().to_string(),
            "explicit target path already exists",
        ),
        (
            format!("{canonical_text}/."),
            "explicit target path conflicts with the canonical workspace root",
        ),
        (
            existing_path.to_str().unwrap().to_string(),
            "explicit target path conflicts with an existing worktree",
        ),
    ];
    for (index, (target, expected)) in cases.iter().enumerate() {
        let conflict = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                &format!("feature/rejected-{index}"),
                "main",
                None,
                false,
                ExistingWorktreePolicy::Error,
                Some(target),
            )
            .await
            .unwrap();
        assert_eq!(conflict.disposition, "conflict", "{target}");
        assert!(!conflict.created, "{target}");
        assert_eq!(conflict.conflict.as_deref(), Some(*expected), "{target}");
        assert!(conflict.worktree_path.is_some(), "{target}");
    }

    let listing = git(repo.path(), &["worktree", "list", "--porcelain"]);
    assert!(listing.contains(existing_path.to_str().unwrap()));
    assert_eq!(
        listing
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        2
    );
    assert_eq!(
        runtime.agent_state().await.unwrap().active_workspace_entry,
        before
    );
    assert!(occupied.is_dir());
}

#[tokio::test]
async fn create_worktree_reuse_policy_requires_matching_explicit_path() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let existing = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/reuse-path",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await
        .unwrap();
    let existing_path = existing.worktree_path.unwrap();
    std::fs::write(existing_path.join("work.txt"), "work\n").unwrap();
    git(&existing_path, &["add", "."]);
    git(&existing_path, &["commit", "-m", "advance branch"]);
    let advanced_tip = git(&existing_path, &["rev-parse", "HEAD"]);

    let mismatch_parent = canonical_tempdir().unwrap();
    let mismatch = mismatch_parent.path().join("elsewhere");
    let conflict = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/reuse-path",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            Some(mismatch.to_str().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(conflict.disposition, "conflict");
    assert!(!conflict.reused);
    assert_eq!(
        conflict.conflict.as_deref(),
        Some("requested path does not match the live worktree for the branch")
    );
    assert_eq!(
        conflict.worktree_path.as_deref(),
        Some(existing_path.as_path())
    );
    assert!(!mismatch.exists());
    assert_eq!(
        conflict
            .candidates
            .iter()
            .map(|entry| entry.filesystem_path.clone())
            .collect::<Vec<_>>(),
        vec![existing_path.clone()]
    );

    let reused = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/reuse-path",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Reuse,
            Some(existing_path.to_str().unwrap()),
        )
        .await
        .unwrap();
    assert!(reused.reused);
    assert!(!reused.created);
    assert!(!reused.base_ref_applied);
    assert_eq!(reused.branch_tip.as_deref(), Some(advanced_tip.as_str()));
    assert_eq!(
        reused.worktree_path.as_deref(),
        Some(existing_path.as_path())
    );
}

#[tokio::test]
async fn remove_worktree_at_explicit_path_keeps_parent_and_neighbors() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await
        .unwrap()
        .workspace;
    let parent = canonical_tempdir().unwrap();
    std::fs::write(parent.path().join("neighbor.txt"), "neighbor\n").unwrap();
    let target = parent.path().join("explicit-wt");

    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/explicit-remove",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Error,
            Some(target.to_str().unwrap()),
        )
        .await
        .unwrap();
    assert!(created.created);
    assert!(created.activated);
    let execution_root_id = created.execution_root_id.unwrap();

    let removed = runtime
        .remove_registered_worktree(
            &execution_root_id,
            Some("canonical"),
            WorktreeBranchPolicy::Keep,
            None,
        )
        .await
        .unwrap();
    assert!(removed.removed);
    assert!(!target.exists());
    assert!(parent.path().exists());
    assert!(parent.path().join("neighbor.txt").exists());
}
