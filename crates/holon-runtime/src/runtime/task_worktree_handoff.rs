use std::path::Path;

use anyhow::{ensure, Context, Result};

use super::worktree::TaskWorktreeGeneration;
use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
use crate::types::{
    ActiveWorkspaceEntry, ExecutionRootEntry, WorkspaceOccupancyRecord,
    WorkspaceProjectionMetadata, WorktreeProvenance,
};

pub(crate) struct TaskWorktreeHandoffSnapshot<'a> {
    pub(crate) parent_task_id: &'a str,
    pub(crate) child_id: &'a str,
    pub(crate) child_incarnation: u64,
    pub(crate) worktree_path: &'a Path,
    pub(crate) worktree_branch: &'a str,
    pub(crate) root: &'a ExecutionRootEntry,
    pub(crate) child_projection: Option<&'a ActiveWorkspaceEntry>,
    pub(crate) active_occupancies: &'a [WorkspaceOccupancyRecord],
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TaskWorktreeHandoff<'a> {
    Unprojected,
    Detach {
        expected_projection: &'a ActiveWorkspaceEntry,
        expected_occupancy: &'a WorkspaceOccupancyRecord,
    },
}

/// Check the exact registration and determine the only projection/occupancy
/// pair that could be detached. This result grants no cleanup authority.
///
/// The host must independently prove exit and exclusion of competing references
/// (including path aliases and other tasks) and verify the on-disk generation.
/// Apply only against the same snapshot under the host's admission fence, with
/// no gap between releasing the occupancy and reserving the cleanup lease.
pub(crate) fn validate_task_worktree_handoff<'a>(
    generation: &TaskWorktreeGeneration,
    snapshot: TaskWorktreeHandoffSnapshot<'a>,
) -> Result<TaskWorktreeHandoff<'a>> {
    let root = snapshot.root;
    ensure!(
        snapshot.parent_task_id == generation.parent_task_id.as_str()
            && snapshot.child_id == generation.child_id.as_str()
            && snapshot.child_incarnation == generation.child_incarnation,
        "task worktree handoff owner differs from its generation"
    );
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
            && registration.registered_by_agent_id.as_deref() == Some(snapshot.child_id)
            && registration.registered_by_incarnation == Some(snapshot.child_incarnation)
            && registration.git_dir.as_deref() == Some(generation.git_dir.as_path())
            && registration.branch.as_deref() == Some(snapshot.worktree_branch)
            && registration.branch_ref.as_deref() == Some(expected_branch_ref.as_str())
            && !registration.detached,
        "task worktree handoff Git registration differs from its generation"
    );

    let Some(projection) = snapshot.child_projection.filter(|projection| {
        projection.execution_root_id == root.execution_root_id
            || projection.execution_root.starts_with(&root.filesystem_path)
            || projection.cwd.starts_with(&root.filesystem_path)
    }) else {
        ensure!(
            snapshot.active_occupancies.is_empty(),
            "task worktree handoff has occupancy without its child projection"
        );
        return Ok(TaskWorktreeHandoff::Unprojected);
    };

    ensure!(
        projection.execution_root_id == root.execution_root_id
            && projection.workspace_id == root.workspace_id
            && projection.execution_root == root.filesystem_path
            && projection.cwd.starts_with(&root.filesystem_path)
            && projection.projection_kind == WorkspaceProjectionKind::GitWorktreeRoot
            && projection.access_mode == WorkspaceAccessMode::ExclusiveWrite,
        "task worktree handoff child projection differs from its generation"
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
    let [occupancy] = snapshot.active_occupancies else {
        anyhow::bail!("task worktree handoff requires exactly one active occupancy");
    };
    ensure!(
        projection.occupancy_id.as_deref() == Some(occupancy.occupancy_id.as_str())
            && occupancy.holder_agent_id.as_str() == snapshot.child_id
            && occupancy.execution_root_id == root.execution_root_id
            && occupancy.workspace_id == root.workspace_id
            && occupancy.access_mode == WorkspaceAccessMode::ExclusiveWrite
            && occupancy.released_at.is_none(),
        "task worktree handoff occupancy differs from its child projection"
    );
    Ok(TaskWorktreeHandoff::Detach {
        expected_projection: projection,
        expected_occupancy: occupancy,
    })
}
