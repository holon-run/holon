use super::*;
use crate::system::WorkspaceAccessMode;
use crate::types::{
    AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
    ManagedWorktreeProjectionMetadata, TaskKind, TaskStatus, WorktreeArtifactMetadata,
    WorktreeGeneration,
};
use chrono::Utc;
use std::path::PathBuf;

struct HandoffFixture {
    generation: TaskWorktreeGeneration,
    parent_task: TaskRecord,
    parent_attached: Vec<String>,
    child_identity: AgentIdentityRecord,
    child_attached: Vec<String>,
    root: ExecutionRootEntry,
    projection: ActiveWorkspaceEntry,
}

impl HandoffFixture {
    fn new() -> Self {
        let now = Utc::now();
        let workspace_id = "ws_project".to_string();
        let worktree_path = PathBuf::from("/tmp/repo-wt/task-1");
        let worktree_branch = "task/1".to_string();
        let git_common_dir = PathBuf::from("/tmp/repo/.git");
        let git_dir = git_common_dir.join("worktrees/task-1");
        let execution_root_id = "git_worktree_root:ws_project:/tmp/repo-wt/task-1".to_string();
        let generation_token = "0123456789abcdef0123456789abcdef".to_string();

        let generation: TaskWorktreeGeneration = serde_json::from_value(serde_json::json!({
            "parent_task_id": "task_parent_1",
            "child_id": "child_1",
            "child_incarnation": 3,
            "execution_root_id": execution_root_id,
            "registered_at": now,
            "git_dir": git_dir,
            "nonce": uuid::Uuid::new_v4(),
            "registration_token": generation_token,
        }))
        .unwrap();

        let parent_task = TaskRecord {
            id: "task_parent_1".into(),
            agent_id: "parent_1".into(),
            kind: TaskKind::WorktreeSubagentTask,
            status: TaskStatus::Running,
            created_at: now,
            updated_at: now,
            parent_message_id: None,
            work_item_id: None,
            summary: Some("child worktree task".into()),
            detail: Some(serde_json::json!({
                "child_agent_id": "child_1",
                "target": {
                    "kind": "child_agent",
                    "agent_id": "child_1",
                    "incarnation": 3,
                },
                "worktree": {
                    "worktree_path": worktree_path,
                    "worktree_branch": worktree_branch,
                    "registration": {
                        "execution_root_id": execution_root_id,
                        "generation_token": generation_token,
                    }
                }
            })),
            recovery: None,
        };

        let mut child_identity = AgentIdentityRecord::new(
            "child_1",
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some("parent_1".into()),
            Some("task_parent_1".into()),
        );
        child_identity.incarnation = 3;

        let root = ExecutionRootEntry {
            execution_root_id: execution_root_id.clone(),
            workspace_id: workspace_id.clone(),
            filesystem_path: worktree_path.clone(),
            root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            worktree: Some(WorktreeArtifactMetadata {
                provenance: WorktreeProvenance::RuntimeCreated,
                registered_by_agent_id: Some("parent_1".into()),
                registered_by_incarnation: Some(2),
                authorized_agent_ids: vec!["parent_1".into()],
                branch: Some(worktree_branch.clone()),
                branch_ref: Some(format!("refs/heads/{worktree_branch}")),
                head_commit: Some("abc123".into()),
                detached: false,
                requested_base_ref: None,
                resolved_base_commit: None,
                git_common_dir: Some(git_common_dir),
                git_dir: Some(git_dir),
                generation: Some(WorktreeGeneration {
                    token: generation_token,
                    checkout_birth: now,
                    repository_birth: now,
                }),
                removal_intent: None,
                last_cleanup: None,
                availability: None,
            }),
            created_at: now,
            removed_at: None,
        };

        // Notice `occupancy_id: None` — valid handoff must succeed without any
        // legacy occupancy row.
        let projection = ActiveWorkspaceEntry {
            workspace_id: workspace_id.clone(),
            workspace_anchor: PathBuf::from("/tmp/repo"),
            execution_root_id,
            execution_root: worktree_path.clone(),
            projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            cwd: worktree_path.clone(),
            occupancy_id: None,
            projection_metadata: Some(WorkspaceProjectionMetadata::ManagedWorktree(
                ManagedWorktreeProjectionMetadata {
                    original_cwd: PathBuf::from("/tmp/repo"),
                    original_branch: "main".into(),
                    worktree_path,
                    worktree_branch,
                },
            )),
        };

        Self {
            generation,
            parent_task,
            parent_attached: vec![workspace_id.clone()],
            child_identity,
            child_attached: vec![workspace_id],
            root,
            projection,
        }
    }

    fn validate<'a>(
        &'a self,
        child_projection: Option<&'a ActiveWorkspaceEntry>,
    ) -> Result<TaskWorktreeHandoff<'a>> {
        validate_task_worktree_handoff(
            &self.generation,
            TaskWorktreeHandoffSnapshot {
                parent_task: &self.parent_task,
                parent: ("parent_1", 2),
                parent_attached_workspaces: &self.parent_attached,
                child_identity: &self.child_identity,
                child_attached_workspaces: &self.child_attached,
                worktree_path: &self.root.filesystem_path,
                worktree_branch: "task/1",
                root: &self.root,
                child_projection,
            },
        )
    }
}

#[test]
fn valid_handoff_succeeds_without_legacy_occupancy() {
    let fx = HandoffFixture::new();
    let result = fx.validate(Some(&fx.projection)).unwrap();
    assert_eq!(
        result,
        TaskWorktreeHandoff::Detach {
            expected_projection: &fx.projection
        }
    );
    assert_eq!(fx.validate(None).unwrap(), TaskWorktreeHandoff::Unprojected);
}

#[test]
fn handoff_rejects_wrong_task_incarnation_root_generation_and_revoked_access() {
    for case in [
        "wrong_task_id",
        "wrong_task_owner",
        "wrong_child_incarnation",
        "deleted_child_identity",
        "wrong_delegated_task",
        "wrong_root_id",
        "wrong_generation_token",
        "revoked_parent_attachment",
        "revoked_root_authorization",
        "shared_with_third_party",
        "revoked_child_attachment",
        "downgraded_child_read_only",
        "forged_occupancy_with_revoked_access",
    ] {
        let mut fx = HandoffFixture::new();
        match case {
            "wrong_task_id" => fx.parent_task.id = "other_task".into(),
            "wrong_task_owner" => fx.parent_task.agent_id = "other_parent".into(),
            "wrong_child_incarnation" => fx.child_identity.incarnation = 4,
            "deleted_child_identity" => fx.child_identity.status = AgentRegistryStatus::Deleted,
            "wrong_delegated_task" => {
                fx.child_identity.delegated_from_task_id = Some("other_task".into())
            }
            "wrong_root_id" => fx.root.execution_root_id = "other_root".into(),
            "wrong_generation_token" => {
                fx.root
                    .worktree
                    .as_mut()
                    .unwrap()
                    .generation
                    .as_mut()
                    .unwrap()
                    .token = "ffffffffffffffffffffffffffffffff".into();
            }
            "revoked_parent_attachment" => fx.parent_attached.clear(),
            "revoked_root_authorization" => {
                fx.root
                    .worktree
                    .as_mut()
                    .unwrap()
                    .authorized_agent_ids
                    .clear();
            }
            "shared_with_third_party" => {
                fx.root
                    .worktree
                    .as_mut()
                    .unwrap()
                    .authorized_agent_ids
                    .push("third_party".into());
            }
            "revoked_child_attachment" => fx.child_attached.clear(),
            "downgraded_child_read_only" => {
                fx.projection.access_mode = WorkspaceAccessMode::SharedRead;
            }
            "forged_occupancy_with_revoked_access" => {
                fx.projection.occupancy_id = Some("forged-occupancy-id".into());
                fx.child_attached.clear();
            }
            _ => unreachable!(),
        }
        assert!(
            fx.validate(Some(&fx.projection)).is_err(),
            "handoff must fail for case `{case}`"
        );
    }
}

#[test]
fn handoff_has_no_unprotected_gap_between_child_projection_and_cleanup_lease() -> Result<()> {
    use crate::config::AppConfig;
    use crate::host_registry::{CheckoutFenceTarget, RuntimeRegistry};
    use crate::runtime::workspace::{
        check_worktree_real_references_on, WorktreeCleanupAllowance, WorktreeCleanupChildDetach,
    };
    use crate::runtime_db::{task_worktree_settlement::TaskWorktreeSettlementBinding, RuntimeDb};
    use crate::types::AgentState;
    use std::sync::{Arc, Barrier};

    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    let db = RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())?;
    let registry = RuntimeRegistry::new(config, db.clone())?;

    let wt_dir = home.path().canonicalize()?.join("wt-no-gap");
    std::fs::create_dir_all(&wt_dir)?;
    let alias_wt = home.path().canonicalize()?.join("wt-no-gap-alias");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&wt_dir, &alias_wt)?;
    #[cfg(not(unix))]
    let alias_wt = wt_dir.clone();

    let mut fx = HandoffFixture::new();
    fx.root.filesystem_path = wt_dir.clone();
    fx.projection.execution_root = wt_dir.clone();
    fx.projection.cwd = wt_dir.clone();
    if let Some(WorkspaceProjectionMetadata::ManagedWorktree(meta)) =
        fx.projection.projection_metadata.as_mut()
    {
        meta.worktree_path = wt_dir.clone();
    }
    fx.parent_task.detail.as_mut().unwrap()["worktree"]["worktree_path"] =
        serde_json::json!(wt_dir);

    let mut parent_identity = AgentIdentityRecord::new(
        "parent_1",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    parent_identity.incarnation = 2;
    db.agent_identities().upsert(&parent_identity)?;
    db.agent_identities().upsert(&fx.child_identity)?;
    db.execution_root_entries().upsert(&fx.root)?;
    db.tasks().upsert(&fx.parent_task)?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE tasks SET identity_incarnation = ?2, task_publication_revision = 1 WHERE task_id = ?1",
            rusqlite::params![&fx.parent_task.id, 2i64],
        )?;
        Ok(())
    })?;

    let mut child_state = AgentState::new("child_1");
    child_state.attached_workspaces = fx.child_attached.clone();
    child_state.active_workspace_entry = Some(fx.projection.clone());
    db.agent_states().upsert_for_fixture(&child_state)?;

    let binding = TaskWorktreeSettlementBinding {
        parent_id: "parent_1".into(),
        parent_incarnation: 2,
        task_id: "task_parent_1".into(),
        child_id: "child_1".into(),
        child_incarnation: 3,
        execution_root_id: fx.root.execution_root_id.clone(),
        nonce: fx.generation.nonce,
    };
    db.task_worktree_settlements().write_intent(&binding)?;

    // Synchronize so a contender tries to admit via the symlink alias RIGHT IN
    // THE MIDDLE of `detach_child_projection` (after lease install, before
    // commit) AND immediately after handoff returns.
    let inside_handoff = Arc::new(Barrier::new(2));
    let allow_commit = Arc::new(Barrier::new(2));
    let contender_registry = registry.clone();
    let contender_target =
        CheckoutFenceTarget::from_root_id_and_path(&fx.root.execution_root_id, &alias_wt);
    let contender_thread = std::thread::spawn({
        let inside_handoff = inside_handoff.clone();
        let allow_commit = allow_commit.clone();
        move || {
            inside_handoff.wait();
            let mid_handoff = contender_registry.enter_checkout_admission(&contender_target);
            allow_commit.wait();
            mid_handoff
        }
    });

    let fence_target = CheckoutFenceTarget::from_root_entry(&fx.root);
    let lease =
        registry.reserve_real_reference_cleanup_lease(&fence_target, |live_executions| {
            let allowance = WorktreeCleanupAllowance::FinishingTask {
                task_id: &binding.task_id,
                owner_agent_id: &binding.parent_id,
                owner_incarnation: Some(binding.parent_incarnation),
                expected_generation_token: fx.generation.registration_token(),
                allow_child_projection_before_detach: Some(WorktreeCleanupChildDetach {
                    agent_id: &binding.child_id,
                    incarnation: binding.child_incarnation,
                    allow_active_selection: true,
                    allow_legacy_session_path: None,
                }),
                drained_aborted_child: None,
            };
            db.task_worktree_settlements().detach_child_projection(
                &binding,
                Some(&fx.projection),
                None,
                |tx| {
                    inside_handoff.wait();
                    allow_commit.wait();
                    check_worktree_real_references_on(tx, &fx.root, live_executions, allowance)?;
                    Ok(())
                },
            )
        })?;

    assert!(
        contender_thread.join().unwrap().is_err(),
        "contender via symlink alias must be blocked during handoff (zero unprotected window)"
    );
    // Child projection is now detached, yet cleanup lease STILL protects the checkout!
    assert!(db
        .agent_states()
        .latest("child_1")?
        .unwrap()
        .active_workspace_entry
        .is_none());
    assert!(
        registry
            .enter_checkout_admission(&CheckoutFenceTarget::from_root_id_and_path(
                &fx.root.execution_root_id,
                &alias_wt,
            ))
            .is_err(),
        "contender must remain blocked after handoff detach until cleanup lease drops"
    );
    drop(lease);
    assert!(registry
        .enter_checkout_admission(&CheckoutFenceTarget::from_root_id_and_path(
            &fx.root.execution_root_id,
            &alias_wt,
        ))
        .is_ok());
    Ok(())
}

#[test]
fn drained_aborted_child_only_exempts_tombstoned_same_incarnation_durable_loop_state() -> Result<()>
{
    use crate::runtime::workspace::{
        check_worktree_real_references_on, WorkspaceExecutionObservation, WorkspaceExecutionState,
        WorktreeCleanupAllowance,
    };
    use crate::runtime_db::temp_fixture::TempRuntimeDb;
    use crate::types::AgentState;

    let fixture = TempRuntimeDb::new()?;
    let db = &fixture.db;
    let mut fx = HandoffFixture::new();

    let mut parent_identity = AgentIdentityRecord::new(
        "parent_1",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    parent_identity.incarnation = 2;
    db.agent_identities().upsert(&parent_identity)?;

    // Child is Active at incarnation 3 with a residual open run + open turn
    // (simulating an aborted mid-turn Stop before/after tombstone).
    db.agent_identities().upsert(&fx.child_identity)?;
    db.execution_root_entries().upsert(&fx.root)?;
    db.tasks().upsert(&fx.parent_task)?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE tasks SET identity_incarnation = ?2, task_publication_revision = 1 WHERE task_id = ?1",
            rusqlite::params![&fx.parent_task.id, 2i64],
        )?;
        Ok(())
    })?;

    let mut child_state = AgentState::new("child_1");
    child_state.attached_workspaces = fx.child_attached.clone();
    child_state.active_workspace_entry = None;
    child_state.current_run_id = Some("run_aborted_1".into());
    db.agent_states().upsert_for_fixture(&child_state)?;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records (
                turn_id, turn_index, agent_id, identity_incarnation, input_evidence_revision,
                terminal_kind, created_at, payload_json
             ) VALUES (?1, 1, ?2, ?3, 1, NULL, '2026-01-01T00:00:00Z', '{}')",
            rusqlite::params!["turn_aborted_1", "child_1", 3i64],
        )?;
        Ok(())
    })?;

    let with_proof = WorktreeCleanupAllowance::FinishingTask {
        task_id: &fx.parent_task.id,
        owner_agent_id: "parent_1",
        owner_incarnation: Some(2),
        expected_generation_token: fx.generation.registration_token(),
        allow_child_projection_before_detach: None,
        drained_aborted_child: Some(("child_1", 3)),
    };
    let without_proof = WorktreeCleanupAllowance::FinishingTask {
        task_id: &fx.parent_task.id,
        owner_agent_id: "parent_1",
        owner_incarnation: Some(2),
        expected_generation_token: fx.generation.registration_token(),
        allow_child_projection_before_detach: None,
        drained_aborted_child: None,
    };

    // While child identity is still Active, even `drained_aborted_child` MUST fail.
    assert!(db
        .with_read(|conn| check_worktree_real_references_on(conn, &fx.root, &[], with_proof))
        .is_err());

    // Tombstone child at incarnation 3 (matching OriginalStop teardown).
    fx.child_identity.status = AgentRegistryStatus::Deleted;
    db.agent_identities().upsert(&fx.child_identity)?;

    // Without the sealed OriginalStop proof, durable open run/turn MUST still block.
    assert!(db
        .with_read(|conn| check_worktree_real_references_on(conn, &fx.root, &[], without_proof))
        .is_err());

    // Wrong incarnation proof MUST still block.
    let wrong_incarnation = WorktreeCleanupAllowance::FinishingTask {
        task_id: &fx.parent_task.id,
        owner_agent_id: "parent_1",
        owner_incarnation: Some(2),
        expected_generation_token: fx.generation.registration_token(),
        allow_child_projection_before_detach: None,
        drained_aborted_child: Some(("child_1", 4)),
    };
    assert!(db
        .with_read(|conn| {
            check_worktree_real_references_on(conn, &fx.root, &[], wrong_incarnation)
        })
        .is_err());

    // Exact tombstoned incarnation proof allows residual aborted DurableRun/DurableTurn.
    db.with_read(|conn| check_worktree_real_references_on(conn, &fx.root, &[], with_proof))?;

    // Any LiveObservation for that child MUST still block even with the proof!
    let live = vec![WorkspaceExecutionObservation {
        execution_id: "exec_still_live".into(),
        holder_agent_id: "child_1".into(),
        holder_incarnation: Some(3),
        workspace_id: Some(fx.root.workspace_id.clone()),
        execution_root_id: Some(fx.root.execution_root_id.clone()),
        root_generation: fx.generation.registration_token().map(str::to_owned),
        execution_root_path: Some(fx.root.filesystem_path.clone()),
        intent: None,
        state: WorkspaceExecutionState::Running,
    }];
    assert!(db
        .with_read(|conn| check_worktree_real_references_on(conn, &fx.root, &live, with_proof))
        .is_err());

    // Any DurablePendingTool for that child MUST still block even with the proof!
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO tool_executions (
                evidence_id, agent_id, turn_id, created_at, kind, payload_json
             ) VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z', 'tool', ?4)",
            rusqlite::params![
                "tool_pending_1",
                "child_1",
                "turn_aborted_1",
                serde_json::json!({
                    "status": "pending",
                    "call_binding": { "incarnation": 3 },
                    "input": { "workdir": fx.root.filesystem_path },
                })
                .to_string(),
            ],
        )?;
        Ok(())
    })?;
    assert!(db
        .with_read(|conn| check_worktree_real_references_on(conn, &fx.root, &[], with_proof))
        .is_err());

    Ok(())
}
