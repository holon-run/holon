use super::*;
use crate::runtime_db::{
    evidence::upsert_agent_state_tx,
    repositories::{upsert_task_for_fixture, WorktreeCleanupTask},
};
use crate::system::WorkspaceProjectionKind;
use crate::types::{
    AgentState, TaskKind, TaskRecord, TaskStatus, WorktreeArtifactMetadata, WorktreeGeneration,
    WorktreeProvenance, WorktreeSession,
};
use chrono::Utc;
use serde_json::{json, Value};
use std::path::PathBuf;

const ROOT_PATH: &str = "/fixture/checkout_%";

fn fixture() -> Result<(
    tempfile::TempDir,
    RuntimeDb,
    WorkspaceEntry,
    ExecutionRootEntry,
)> {
    let temp = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(&temp.path().join("db"), &temp.path().join("db.lock"))?;
    let workspace = WorkspaceEntry::new("workspace", PathBuf::from("/fixture/repo"), None);
    db.workspace_entries().upsert(&workspace)?;
    let now = Utc::now();
    let root = ExecutionRootEntry {
        execution_root_id: "root".into(),
        workspace_id: workspace.workspace_id.clone(),
        filesystem_path: ROOT_PATH.into(),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: Some(WorktreeArtifactMetadata {
            provenance: WorktreeProvenance::RuntimeCreated,
            registered_by_agent_id: None,
            registered_by_incarnation: None,
            authorized_agent_ids: Vec::new(),
            branch: None,
            branch_ref: None,
            head_commit: None,
            detached: true,
            requested_base_ref: None,
            resolved_base_commit: None,
            git_common_dir: None,
            git_dir: None,
            generation: Some(WorktreeGeneration {
                token: "current-generation".into(),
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
    db.execution_root_entries().upsert(&root)?;
    Ok((temp, db, workspace, root))
}

fn assert_blocked(
    db: &RuntimeDb,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
) -> Result<()> {
    let repo = db.execution_root_entries();
    for result in [
        repo.check_worktree_retirable(root),
        repo.begin_worktree_removal_with_task(root, false, None)
            .map(|_| ()),
        repo.archive_worktree_if_current_with_task(root, None),
    ] {
        assert!(result.unwrap_err().to_string().contains("still has a live"));
    }
    assert!(matches!(
        db.preview_reconciliation_references(workspace, root)?,
        ReconciliationReferences::Blocked(_)
    ));
    assert!(matches!(
        db.apply_reconciliation_references(workspace, root, "apply")?,
        ReconciliationReferences::Blocked(_)
    ));
    assert_eq!(repo.get(&root.execution_root_id)?.as_ref(), Some(root));
    Ok(())
}

#[test]
fn legacy_session_blocks_retirement_without_registered_projection() -> Result<()> {
    let (_temp, db, workspace, root) = fixture()?;
    assert!(matches!(
        db.preview_reconciliation_references(&workspace, &root)?,
        ReconciliationReferences::Quiet { .. }
    ));
    let mut state = AgentState::new("legacy-agent");
    for path in [ROOT_PATH.to_string(), format!("{ROOT_PATH}/nested")] {
        state.worktree_session = Some(WorktreeSession {
            original_cwd: workspace.workspace_anchor.clone(),
            original_branch: "main".into(),
            worktree_path: path.into(),
            worktree_branch: "legacy".into(),
        });
        db.transaction(|tx| upsert_agent_state_tx(tx, &state))?;
        assert_blocked(&db, &workspace, &root)?;
    }
    Ok(())
}

fn put_task(db: &RuntimeDb, id: &str, detail: Value) -> Result<TaskRecord> {
    let now = Utc::now();
    let task = TaskRecord {
        id: id.into(),
        agent_id: "owner".into(),
        kind: TaskKind::WorktreeSubagentTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: Some(detail),
        recovery: None,
    };
    upsert_task_for_fixture(db, &task)?;
    Ok(task)
}

fn complete_task(db: &RuntimeDb, mut task: TaskRecord) -> Result<()> {
    task.status = TaskStatus::Completed;
    task.updated_at = Utc::now();
    upsert_task_for_fixture(db, &task)
}

#[test]
fn live_task_checkout_paths_block_retirement_and_apply_rechecks_preview() -> Result<()> {
    let (_temp, db, workspace, root) = fixture()?;
    put_task(
        &db,
        "neighbor",
        json!({"worktree":{"worktree_path":format!("{ROOT_PATH}-neighbor/nested")}}),
    )?;
    assert!(matches!(
        db.preview_reconciliation_references(&workspace, &root)?,
        ReconciliationReferences::Quiet { .. }
    ));

    for (id, path) in [
        ("exact", ROOT_PATH.to_string()),
        ("nested", format!("{ROOT_PATH}/nested")),
    ] {
        let task = put_task(&db, id, json!({"worktree":{"worktree_path":path}}))?;
        assert_blocked(&db, &workspace, &root)?;
        complete_task(&db, task)?;
    }
    db.execution_root_entries()
        .check_worktree_retirable(&root)?;
    assert!(matches!(
        db.apply_reconciliation_references(&workspace, &root, "apply")?,
        ReconciliationReferences::Quiet { .. }
    ));
    Ok(())
}

#[test]
fn finishing_task_exception_requires_exact_owner_root_and_generation() -> Result<()> {
    let (_temp, db, _, root) = fixture()?;
    let repo = db.execution_root_entries();
    let finishing = |task_id, owner| Some(WorktreeCleanupTask::Completion { task_id, owner });
    for (id, registration) in [
        ("legacy", json!(null)),
        (
            "other-root",
            json!({"execution_root_id":"other","generation_token":"current-generation"}),
        ),
        (
            "stale",
            json!({"execution_root_id":"root","generation_token":"old-generation"}),
        ),
    ] {
        let task = put_task(
            &db,
            id,
            json!({"worktree":{"worktree_path":ROOT_PATH,"registration":registration}}),
        )?;
        assert!(repo
            .begin_worktree_removal_with_task(&root, false, finishing(id, "owner"))
            .is_err());
        complete_task(&db, task)?;
    }
    put_task(
        &db,
        "finishing",
        json!({"worktree":{"worktree_path":ROOT_PATH,"registration":{
            "execution_root_id":"root","generation_token":"current-generation"
        }}}),
    )?;
    for (id, owner) in [("other", "owner"), ("finishing", "other")] {
        assert!(repo
            .begin_worktree_removal_with_task(&root, false, finishing(id, owner))
            .is_err());
    }
    let intent =
        repo.begin_worktree_removal_with_task(&root, false, finishing("finishing", "owner"))?;
    repo.archive_worktree_if_current_with_task(&intent, finishing("finishing", "owner"))?;
    assert!(repo
        .get(&root.execution_root_id)?
        .unwrap()
        .removed_at
        .is_some());
    Ok(())
}

#[test]
fn reconciliation_references_distinguish_competing_registration_pending_disposal_and_live_execution(
) -> Result<()> {
    use crate::runtime::workspace::{WorkspaceExecutionObservation, WorkspaceExecutionState};
    use crate::system::WorkspaceUsageIntent;

    let (_temp, db, workspace, root) = fixture()?;

    // 1. Live execution (Running or ExitUnknown) blocks even with zero occupancy and zero projection.
    let live = [WorkspaceExecutionObservation {
        execution_id: "exec-1".into(),
        holder_agent_id: "holder-a".into(),
        holder_incarnation: Some(1),
        workspace_id: Some(workspace.workspace_id.clone()),
        execution_root_id: Some(root.execution_root_id.clone()),
        root_generation: Some("current-generation".into()),
        execution_root_path: Some(root.filesystem_path.clone()),
        intent: Some(WorkspaceUsageIntent::Write),
        state: WorkspaceExecutionState::ExitUnknown,
    }];
    assert!(matches!(
        db.preview_reconciliation_references_with_live_executions(&workspace, &root, &live, |_| false)?,
        ReconciliationReferences::Blocked(reason) if reason.contains("live reference")
    ));

    // 2. Pending/checking deletion_resources row reports PendingOperation.
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO deletion_handoffs
                 (deletion_id, incarnation, agent_id, policy_version, handed_off_at, completed_at)
             VALUES ('del-1', 1, 'deleted-agent', 2, '2026-12-25T00:00:00Z', '2026-12-25T00:00:01Z')",
            [],
        )?;
        tx.execute(
            "INSERT INTO deletion_resources
                 (deletion_id, incarnation, execution_root_id, status, version, updated_at)
             VALUES ('del-1', 1, ?1, 'checking', 1, '2026-12-25T00:00:02Z')",
            [&root.execution_root_id],
        )?;
        Ok(())
    })?;
    assert!(matches!(
        db.preview_reconciliation_references(&workspace, &root)?,
        ReconciliationReferences::PendingOperation(reason) if reason.starts_with("pending_operation:")
    ));
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM deletion_resources WHERE execution_root_id = ?1",
            [&root.execution_root_id],
        )?;
        Ok(())
    })?;

    // 3. Competing active registration at the same checkout path reports Ambiguous.
    let mut sibling = root.clone();
    sibling.execution_root_id = "root-sibling".into();
    db.execution_root_entries().upsert(&sibling)?;
    assert!(matches!(
        db.preview_reconciliation_references(&workspace, &root)?,
        ReconciliationReferences::Ambiguous(reason) if reason.starts_with("ambiguous_registration:")
    ));
    Ok(())
}
