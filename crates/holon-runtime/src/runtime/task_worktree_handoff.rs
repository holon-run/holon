use std::path::Path;

use anyhow::{ensure, Context, Result};

use super::workspace::{effective_access_for_active_entry, path_matches_checkout};
use super::worktree::TaskWorktreeGeneration;
use crate::system::{WorkspaceEffectiveAccess, WorkspaceProjectionKind};
use crate::types::{
    ActiveWorkspaceEntry, AgentIdentityRecord, AgentRegistryStatus, ExecutionRootEntry, TaskRecord,
    TaskTargetKind, WorkspaceProjectionMetadata, WorktreeProvenance,
};

pub(crate) struct TaskWorktreeHandoffSnapshot<'a> {
    pub(crate) parent_task: &'a TaskRecord,
    pub(crate) parent: (&'a str, u64),
    pub(crate) parent_attached_workspaces: &'a [String],
    pub(crate) child_identity: &'a AgentIdentityRecord,
    pub(crate) child_attached_workspaces: &'a [String],
    pub(crate) worktree_path: &'a Path,
    pub(crate) worktree_branch: &'a str,
    pub(crate) root: &'a ExecutionRootEntry,
    pub(crate) child_projection: Option<&'a ActiveWorkspaceEntry>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TaskWorktreeHandoff<'a> {
    Unprojected,
    Detach {
        expected_projection: &'a ActiveWorkspaceEntry,
    },
}

/// Verify task ownership, current child incarnation, exact root and generation,
/// and required effective access without consulting legacy `workspace_occupancies`.
///
/// This validation grants no cleanup authority on its own. The host must
/// independently prove child exit, serialize against selection/admission/recovery
/// for the real checkout (including aliases), re-verify real references via
/// `#5840`'s `WorkspaceUsageView`, and verify the on-disk generation before
/// mutating Git.
pub(crate) fn validate_task_worktree_handoff<'a>(
    generation: &TaskWorktreeGeneration,
    snapshot: TaskWorktreeHandoffSnapshot<'a>,
) -> Result<TaskWorktreeHandoff<'a>> {
    let root = snapshot.root;
    let task = snapshot.parent_task;
    let child = snapshot.child_identity;

    // 1. Verify task ownership and task -> child/worktree binding.
    ensure!(
        task.id == generation.parent_task_id && task.agent_id == snapshot.parent.0,
        "task worktree handoff task ownership differs from its generation"
    );
    if let Some(target) = task.target() {
        ensure!(
            target.kind == TaskTargetKind::ChildAgent
                && target.agent_id == generation.child_id
                && target
                    .incarnation
                    .is_none_or(|inc| inc == generation.child_incarnation),
            "task worktree handoff task target differs from its generation"
        );
    }
    if let Some(detail) = task.detail.as_ref() {
        if let Some(child_id) = detail.get("child_agent_id").and_then(|v| v.as_str()) {
            ensure!(
                child_id == generation.child_id,
                "task worktree handoff task child_agent_id differs from its generation"
            );
        }
        if let Some(worktree) = detail.get("worktree").filter(|v| v.is_object()) {
            ensure!(
                worktree.get("worktree_path").and_then(|v| v.as_str())
                    == snapshot.worktree_path.to_str()
                    && worktree.get("worktree_branch").and_then(|v| v.as_str())
                        == Some(snapshot.worktree_branch)
                    && generation.matches_task_registration(worktree),
                "task worktree handoff task metadata differs from its generation"
            );
        }
    }

    // 2. Verify current child identity and incarnation.
    ensure!(
        child.agent_id == generation.child_id
            && child.incarnation == generation.child_incarnation
            && child.status == AgentRegistryStatus::Active
            && child.parent_agent_id.as_deref() == Some(snapshot.parent.0)
            && child.delegated_from_task_id.as_deref() == Some(generation.parent_task_id.as_str()),
        "task worktree handoff child identity or incarnation differs from its generation"
    );

    // 3. Verify exact execution root and Git generation.
    ensure!(
        root.execution_root_id == generation.execution_root_id
            && root.created_at == generation.registered_at
            && root.removed_at.is_none()
            && root.root_kind == WorkspaceProjectionKind::GitWorktreeRoot
            && root.filesystem_path.as_path() == snapshot.worktree_path,
        "task worktree handoff execution root differs from its generation"
    );
    let registration = root
        .worktree
        .as_ref()
        .context("task worktree handoff has no Git registration")?;
    let expected_branch_ref = format!("refs/heads/{}", snapshot.worktree_branch);
    ensure!(
        registration.provenance == WorktreeProvenance::RuntimeCreated
            && generation.matches_registrar(registration, snapshot.parent)
            && registration.git_dir.as_deref() == Some(generation.git_dir.as_path())
            && registration.branch.as_deref() == Some(snapshot.worktree_branch)
            && registration.branch_ref.as_deref() == Some(expected_branch_ref.as_str())
            && !registration.detached,
        "task worktree handoff Git registration differs from its generation"
    );

    // 4. Verify required access has not been revoked.
    let parent_is_registrar = generation.matches_parent_registrar(registration, snapshot.parent);
    let required_registrar = if parent_is_registrar {
        snapshot.parent.0
    } else {
        generation.child_id.as_str()
    };
    ensure!(
        registration
            .authorized_agent_ids
            .iter()
            .any(|id| id == required_registrar)
            && registration.authorized_agent_ids.iter().all(|id| {
                id == generation.child_id.as_str()
                    || (parent_is_registrar && id == snapshot.parent.0)
            }),
        "task worktree handoff authorization is revoked or shared with another agent"
    );
    ensure!(
        snapshot
            .parent_attached_workspaces
            .iter()
            .any(|ws| ws == &root.workspace_id),
        "task worktree handoff parent workspace access was revoked"
    );

    // 5. Determine child projection to detach without consulting legacy
    //    `workspace_occupancies`.
    let Some(projection) = snapshot.child_projection.filter(|projection| {
        projection.execution_root_id == root.execution_root_id
            || path_matches_checkout(&projection.execution_root, &root.filesystem_path)
            || path_matches_checkout(&projection.cwd, &root.filesystem_path)
    }) else {
        return Ok(TaskWorktreeHandoff::Unprojected);
    };

    ensure!(
        projection.execution_root_id == root.execution_root_id
            && projection.workspace_id == root.workspace_id
            && projection.execution_root == root.filesystem_path
            && projection.cwd.starts_with(&root.filesystem_path)
            && projection.projection_kind == WorkspaceProjectionKind::GitWorktreeRoot,
        "task worktree handoff child projection differs from its generation"
    );
    ensure!(
        effective_access_for_active_entry(
            &child.agent_id,
            snapshot.child_attached_workspaces,
            Some(projection),
            None,
        ) == WorkspaceEffectiveAccess::ReadWrite,
        "task worktree handoff child write access is missing or revoked"
    );
    ensure!(
        matches!(
            projection.projection_metadata.as_ref(),
            Some(WorkspaceProjectionMetadata::ManagedWorktree(metadata))
                if metadata.worktree_path == root.filesystem_path
                    && metadata.worktree_branch.as_str() == snapshot.worktree_branch
        ),
        "task worktree handoff child projection has no matching managed worktree metadata"
    );
    Ok(TaskWorktreeHandoff::Detach {
        expected_projection: projection,
    })
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
#[path = "task_worktree_handoff/tests.rs"]
mod tests;
