use super::super::*;
use super::support::*;

use crate::runtime::workspace_control::{ExistingWorktreePolicy, WorkspaceSwitchTarget};
use crate::types::{AgentDeletionStatus, AgentIdentityRecord};

#[tokio::test]
async fn lifecycle_rejections_preserve_agent_receipts_and_state() -> Result<()> {
    use crate::provider::test_support::ScriptedProviderStep;
    use crate::runtime_db::agent_relations::supervised_creation_records;
    use crate::tool::names::{DELETE_AGENT, GET_AGENT};
    use serde_json::json;

    let (_home, host, runtime) = host_backed_test_runtime().await;
    let db = host.runtime_db();
    let parent = runtime.agent_id().await?;
    let retained_child = |id, current_run_id| -> Result<AgentIdentityRecord> {
        let task = format!("task-{id}");
        let child = AgentIdentityRecord::new(
            id,
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some(parent.clone()),
            Some(task.clone()),
        );
        let relations = supervised_creation_records(&child, &parent, &task, None);
        db.agent_identities()
            .create_with_relations(&child, &relations)?;
        host.cache_agent_identity(&child)?;
        let mut state = AgentState::new(child.agent_id.clone());
        state.status = AgentStatus::AwakeIdle;
        state.current_run_id = current_run_id;
        db.agent_states().upsert_for_fixture(&state)?;
        std::fs::create_dir_all(host.agent_data_dir(&child.agent_id))?;
        Ok(child)
    };
    let protected = retained_child("fixture-protected-child", None)?;
    // Persist the first execution blocker without starting an invocation.
    let busy = retained_child("fixture-busy-child", Some("fixture-run".into()))?;
    let private_path = host
        .agent_data_dir(&protected.agent_id)
        .join("fixture-private-file");
    std::fs::write(&private_path, b"fixture business material")?;
    let deleted = "fixture-deleted-agent";
    host.create_named_agent(deleted, None).await?;
    let (_, job, _) = host
        .begin_public_agent_deletion(deleted, false, "test-operator")
        .await?;
    host.execute_deletion_job(job).await?;

    let delete = |call, child: &AgentIdentityRecord| {
        ScriptedProviderStep::tool_use(
            call,
            DELETE_AGENT,
            json!({"agent_id": child.agent_id, "incarnation": child.incarnation}),
        )
    };
    run_lifecycle_tool_calls(
        &runtime,
        vec![
            delete("protected", &protected),
            delete("busy", &busy),
            ScriptedProviderStep::tool_use("deleted", GET_AGENT, json!({"agent_id": deleted})),
            ScriptedProviderStep::tool_use(
                "missing",
                GET_AGENT,
                json!({"agent_id": "fixture-missing"}),
            ),
        ],
    )
    .await?;
    assert_lifecycle_rejection(
        &runtime,
        "protected",
        "agent_cleanup_blocked",
        "unregistered_home_artifact",
        &[
            private_path.to_str().unwrap(),
            "fixture-private-file",
            "fixture business material",
        ],
    )?;
    assert_lifecycle_rejection(
        &runtime,
        "busy",
        "agent_cleanup_blocked",
        "runtime_execution_or_wake",
        &["fixture-run"],
    )?;
    assert_lifecycle_rejection(
        &runtime,
        "deleted",
        "agent_deleted",
        "agent_deleted",
        &[deleted],
    )?;
    let (audit, missing) = lifecycle_tool_record(&runtime, "tool_execution_failed", "missing")?;
    assert_eq!(
        missing.output["tool_error"]["kind"],
        "tool_execution_failed"
    );
    assert_eq!(missing.output["tool_error"]["domain"], "unknown");
    assert_eq!(audit["tool_error"], missing.output["tool_error"]);
    for child in [&protected, &busy] {
        assert!(db
            .agent_deletions()
            .latest_for_agent(&child.agent_id)?
            .is_none());
        assert_eq!(
            db.agent_identities()
                .latest(&child.agent_id)?
                .unwrap()
                .status,
            AgentRegistryStatus::Active,
        );
        assert!(matches!(
            host.public_agent_detail(&child.agent_id),
            Err(crate::host::PublicAgentError::Private { .. })
        ));
    }
    assert_eq!(std::fs::read(private_path)?, b"fixture business material");
    Ok(())
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[tokio::test]
async fn deleting_agent_detaches_only_its_own_worktree_projection() -> Result<()> {
    for foreign_projection in [false, true] {
        let (_home, host, _default) = host_backed_test_runtime().await;
        let files = canonical_tempdir()?;
        let repo = files.path().join("repo");
        let checkout = files.path().join("checkout");
        std::fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=Holon Test",
                "-c",
                "user.email=holon-test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        );
        let target = "workspace-deletion-target";
        host.create_named_agent(target, None).await?;
        let runtime = host.get_or_create_agent(target).await?;
        let workspace = runtime.attach_workspace_path(repo).await?;
        let created = runtime
            .create_worktree_for_workspace(
                &workspace.workspace.workspace_id,
                "deletion-projected",
                "main",
                None,
                true,
                ExistingWorktreePolicy::Error,
                Some(checkout.to_str().expect("UTF-8 fixture path")),
            )
            .await?;
        let root_id = created.execution_root_id.expect("registered worktree");
        let db = host.runtime_db();
        let root = db
            .execution_root_entries()
            .get(&root_id)?
            .expect("live registration");
        let own_projection = db
            .agent_states()
            .latest(target)?
            .expect("target state")
            .active_workspace_entry
            .expect("persisted active projection");
        assert_eq!(own_projection.execution_root_id, root_id);
        assert!(root.filesystem_path.exists());

        let foreign = "workspace-deletion-foreign";
        if foreign_projection {
            host.create_named_agent(foreign, None).await?;
            let mut state = AgentState::new(foreign);
            let mut projection = own_projection;
            // Exercise the guard on a persisted projection alone, not
            // shared ownership or an active foreign occupancy.
            projection.occupancy_id = None;
            state.active_workspace_entry = Some(projection);
            db.agent_states().upsert_for_fixture(&state)?;
        }

        let (_, job, _) = host
            .begin_public_agent_deletion(target, false, "test-operator")
            .await?;
        host.execute_deletion_job(job).await?;
        let checkpoint = db
            .agent_deletions()
            .latest_for_agent(target)?
            .expect("deletion checkpoint");
        assert_eq!(checkpoint.status, AgentDeletionStatus::Completed);
        let counts = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                let counts = db
                    .deletion_resource_counts(&checkpoint.deletion_id)
                    .unwrap()
                    .unwrap();
                if counts.pending + counts.checking == 0 {
                    break counts;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;
        let registration = db
            .execution_root_entries()
            .get(&root_id)?
            .expect("registration is retained for audit");
        if foreign_projection {
            assert_eq!(counts.retained, 1);
            assert!(registration.removed_at.is_none());
            assert!(registration
                .worktree
                .expect("worktree identity")
                .removal_intent
                .is_none());
            assert!(root.filesystem_path.exists());
            assert_eq!(
                db.agent_states()
                    .latest(foreign)?
                    .expect("foreign state survived")
                    .active_workspace_entry
                    .expect("foreign projection survived")
                    .execution_root_id,
                root_id
            );
        } else {
            assert_eq!(counts.removed, 1);
            assert!(registration.removed_at.is_some());
            assert!(!root.filesystem_path.exists());
        }
        host.shutdown().await?;
    }
    Ok(())
}

struct WorktreeFixture {
    _home: TempDir,
    _host: RuntimeHost,
    repo: TempDir,
    runtime: RuntimeHandle,
    root: crate::types::ExecutionRootEntry,
    task: TaskRecord,
}

async fn worktree_fixture() -> WorktreeFixture {
    let (home, host, runtime) = host_backed_test_runtime().await;
    let repo = canonical_tempdir().unwrap();
    let repo_path = repo.path().join("repo");
    std::fs::create_dir(&repo_path).unwrap();
    git(&repo_path, &["init", "-b", "main"]);
    git(&repo_path, &["config", "user.name", "Holon Test"]);
    git(
        &repo_path,
        &["config", "user.email", "holon-test@example.com"],
    );
    git(&repo_path, &["commit", "--allow-empty", "-m", "initial"]);
    let workspace = runtime
        .attach_workspace_path(repo_path)
        .await
        .unwrap()
        .workspace;
    runtime
        .switch_workspace_target(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            None,
        )
        .await
        .unwrap();
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "task-deletion-test",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await
        .unwrap();
    let root = runtime
        .inner
        .runtime_db
        .execution_root_entries()
        .get(&created.execution_root_id.unwrap())
        .unwrap()
        .unwrap();
    let now = Utc::now();
    let task = TaskRecord {
        id: "deletion-worktree-task".into(),
        agent_id: runtime.agent_id().await.unwrap(),
        kind: TaskKind::ChildAgentTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("worktree cleanup safety".into()),
        detail: Some(serde_json::json!({
            "workspace_mode": "worktree",
            "target": {"kind": "child_agent", "agent_id": "worktree-child", "incarnation": 1},
            "worktree": {
                "worktree_path": root.filesystem_path,
                "worktree_branch": "task-deletion-test",
            },
        })),
        recovery: None,
    };
    runtime.inner.runtime_db.tasks().upsert(&task).unwrap();
    WorktreeFixture {
        _home: home,
        _host: host,
        repo,
        runtime,
        root,
        task,
    }
}

async fn cleanup_with_original_owner(
    runtime: &RuntimeHandle,
    task_id: &str,
    detail: &mut serde_json::Value,
) -> worktree::TaskOwnedWorktreeCleanup {
    let mut owner = runtime.begin_mutation().await.unwrap();
    let observed = runtime
        .cleanup_original_control_worktree_in_detail(task_id, detail, "task_stop")
        .await
        .unwrap()
        .unwrap();
    assert!(!observed.audits.is_empty());
    owner
        .append_original_audit_events(observed.audits)
        .await
        .unwrap();
    observed.cleanup
}

#[tokio::test]
async fn deletion_retention_survives_persistence_and_stale_cleanup_detail() {
    let fixture = worktree_fixture().await;
    let mut task = fixture.task.clone();
    let detail = task.detail.as_mut().unwrap();
    let mut owner = fixture.runtime.begin_mutation().await.unwrap();
    let cleanup = owner
        .retain_task_owned_worktree_for_target_deletion_in_detail(&task.id, detail)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        cleanup.status,
        worktree::TaskOwnedWorktreeCleanupStatus::Retained
    );
    drop(owner);
    task.status = TaskStatus::Cancelled;
    task.updated_at = Utc::now();
    fixture
        .runtime
        .inner
        .runtime_db
        .tasks()
        .upsert(&task)
        .unwrap();

    let persisted = fixture
        .runtime
        .task_record(&task.id)
        .await
        .unwrap()
        .unwrap();
    let worktree = &persisted.detail.unwrap()["worktree"];
    assert_eq!(worktree["cleanup_status"], "retained");
    assert_eq!(worktree["cleanup_reason"], "agent_deleted");
    assert_eq!(worktree["retained_for_review"], true);
    assert_eq!(worktree["cleanup_owner_task_id"], task.id);
    assert_eq!(worktree["auto_cleaned_up"], false);
    assert!(fixture
        .runtime
        .inner
        .runtime_db
        .transaction(
            |tx| crate::runtime_db::agent_deletion_cleanup::handoff::task_retained(
                tx,
                &fixture.root
            )
        )
        .unwrap());

    let mut stale_detail = fixture.task.detail.unwrap();
    let cleanup = cleanup_with_original_owner(&fixture.runtime, &task.id, &mut stale_detail).await;
    assert_eq!(
        cleanup.status,
        worktree::TaskOwnedWorktreeCleanupStatus::Retained
    );
    assert_eq!(stale_detail["worktree"]["cleanup_reason"], "agent_deleted");
    assert_eq!(stale_detail["worktree"]["cleanup_owner_task_id"], task.id);
    assert!(fixture.root.filesystem_path.exists());
    git(
        &fixture.repo.path().join("repo"),
        &["show-ref", "--verify", "refs/heads/task-deletion-test"],
    );
    assert!(fixture
        .runtime
        .inner
        .runtime_db
        .execution_root_entries()
        .get(&fixture.root.execution_root_id)
        .unwrap()
        .unwrap()
        .removed_at
        .is_none());
}

#[tokio::test]
async fn persisted_target_deletion_fence_retains_clean_task_worktree() {
    let fixture = worktree_fixture().await;
    let identity = AgentIdentityRecord::new(
        "worktree-child",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    fixture
        .runtime
        .inner
        .runtime_db
        .agent_identities()
        .upsert(&identity)
        .unwrap();
    fixture
        .runtime
        .inner
        .runtime_db
        .agent_deletions()
        .begin(&identity.agent_id, identity.revision, "test", false)
        .unwrap();
    let mut detail = fixture.task.detail.clone().unwrap();
    // The cleanup caller need not carry the target; it is durable task evidence.
    detail.as_object_mut().unwrap().remove("target");
    let cleanup =
        cleanup_with_original_owner(&fixture.runtime, &fixture.task.id, &mut detail).await;
    assert_eq!(
        cleanup.status,
        worktree::TaskOwnedWorktreeCleanupStatus::Retained
    );
    assert_eq!(detail["worktree"]["cleanup_reason"], "agent_deleted");
    assert_eq!(detail["worktree"]["cleanup_owner_task_id"], fixture.task.id);
    assert!(fixture.root.filesystem_path.exists());
}
