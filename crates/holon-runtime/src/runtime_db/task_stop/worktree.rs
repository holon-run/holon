//! Qualified original association and execution facts for the held FS interval.
use super::*;
use crate::{
    runtime::workspace::{
        effective_access_for_active_entry, path_matches_checkout, WorktreeCleanupChildDetach,
    },
    runtime_db::{
        evidence::upsert_agent_state_at_tx, repositories::projected_agent_state_on, task_snapshot,
        task_worktree_settlement::release_matching_legacy_occupancy_on,
    },
    system::{
        EffectiveExecution, ExecutionScopeKind, WorkspaceEffectiveAccess, WorkspaceProjectionKind,
    },
    types::{ExecutionRootEntry, TaskTargetKind},
};
use std::path::PathBuf;

/// Stop may clean up only the exact checkout of the child it retired itself.
pub(crate) fn require_original_stop_worktree_cleanup_tx(
    tx: &Transaction<'_>,
    original: &TaskStopRecord,
    exit: &crate::host::TaskStopWorktreeProducerExit,
    root: &ExecutionRootEntry,
) -> Result<()> {
    let stops =
        load_task_stop_by_sequence_tx(tx, &original.intent.task.scope, original.effect_seq)?;
    let current = stops
        .records
        .first()
        .context("original worktree Stop missing")?;
    ensure!(
        current.prepared == original.prepared
            && current.receipt_binding() == original.receipt_binding()
            && current.progress.worktree == TaskStopWorktreeState::Pending,
        "original worktree Stop binding changed"
    );
    let facts = prepare_original_task_stop_worktree_tx(tx, current)?
        .context("original Stop worktree association changed")?;
    let OriginalTaskStopWorktreeDisposition::RequireOriginalChildTeardown { identity_revision } =
        facts.disposition
    else {
        anyhow::bail!("original Stop worktree cleanup authority changed");
    };
    let registration = &facts.metadata["registration"];
    let token = root
        .worktree
        .as_ref()
        .and_then(|artifact| artifact.generation.as_ref());
    ensure!(
        exit.proves_original_child_teardown(current, identity_revision)
            && registration["execution_root_id"].as_str() == Some(root.execution_root_id.as_str())
            && token.is_some_and(
                |token| registration["generation_token"].as_str() == Some(token.token.as_str())
            ),
        "original Stop no longer proves teardown for this worktree"
    );
    Ok(())
}

/// Transfer only the original, fully drained Stop child's checkout references
/// without requiring or relying on legacy `workspace_occupancies`.
///
/// The caller holds the real-checkout cleanup lease and runs `verify_real_references`
/// inside the same SQLite transaction before committing any state change so any
/// failure rolls back atomically with zero partial transfer.
pub(crate) fn detach_original_stop_projection_tx<'a>(
    tx: &Transaction<'_>,
    original: &'a TaskStopRecord,
    exit: &crate::host::TaskStopWorktreeProducerExit,
    root: &'a ExecutionRootEntry,
    verify_real_references: impl FnOnce(
        &Transaction<'_>,
        Option<WorktreeCleanupChildDetach<'a>>,
    ) -> Result<()>,
) -> Result<()> {
    require_original_stop_worktree_cleanup_tx(tx, original, exit, root)?;
    let child = original
        .intent
        .child
        .as_ref()
        .context("missing Stop child")?;
    let owner = &original.intent.task.scope;
    ensure!(
        root.worktree.as_ref().is_some_and(|worktree| {
            worktree.registered_by_agent_id.as_deref() == Some(owner.agent_id.as_str())
                && worktree.registered_by_incarnation == Some(owner.identity_incarnation)
                && worktree
                    .authorized_agent_ids
                    .iter()
                    .any(|id| id == &owner.agent_id)
                && worktree
                    .authorized_agent_ids
                    .iter()
                    .all(|id| id == &owner.agent_id || id == &child.scope.agent_id)
        }),
        "Stop worktree registration authorization does not belong to the original owner"
    );
    let target = original
        .intent
        .worktree
        .as_ref()
        .context("missing Stop worktree")?;
    let state_opt = projected_agent_state_on(tx, &child.scope.agent_id)?;
    let child_projection_matches = state_opt
        .as_ref()
        .and_then(|state| state.active_workspace_entry.as_ref())
        .is_some_and(|entry| {
            entry.execution_root_id == root.execution_root_id
                || path_matches_checkout(&entry.execution_root, &root.filesystem_path)
                || path_matches_checkout(&entry.cwd, &root.filesystem_path)
        });
    let child_session_matches = state_opt
        .as_ref()
        .and_then(|state| state.worktree_session.as_ref())
        .is_some_and(|session| {
            session.worktree_path == root.filesystem_path
                && session.worktree_path == target.path
                && session.worktree_branch == target.branch
        });

    if child_projection_matches {
        let state = state_opt
            .as_ref()
            .expect("child state present when projection matches");
        let entry = state
            .active_workspace_entry
            .as_ref()
            .expect("active projection present");
        ensure!(
            state.id == child.scope.agent_id
                && entry.execution_root_id == root.execution_root_id
                && entry.workspace_id == root.workspace_id
                && entry.execution_root == root.filesystem_path
                && entry.projection_kind == WorkspaceProjectionKind::GitWorktreeRoot,
            "original Stop child projection changed"
        );
        ensure!(
            effective_access_for_active_entry(
                &state.id,
                &state.attached_workspaces,
                Some(entry),
                None,
            ) == WorkspaceEffectiveAccess::ReadWrite,
            "original Stop child write access is missing or revoked"
        );
    }

    let allow_child =
        (child_projection_matches || child_session_matches).then_some(WorktreeCleanupChildDetach {
            agent_id: child.scope.agent_id.as_str(),
            incarnation: child.scope.identity_incarnation,
            allow_active_selection: child_projection_matches,
            allow_legacy_session_path: child_session_matches
                .then_some(root.filesystem_path.as_path()),
        });
    verify_real_references(tx, allow_child)?;

    if child_projection_matches || child_session_matches {
        let mut state = state_opt.expect("child state present when detaching");
        let now = Utc::now();
        let legacy_occupancy_id = if child_projection_matches {
            state
                .active_workspace_entry
                .take()
                .and_then(|entry| entry.occupancy_id)
        } else {
            None
        };
        if child_session_matches {
            state.worktree_session = None;
        }
        upsert_agent_state_at_tx(tx, &state, now)?;
        if let Some(occupancy_id) = legacy_occupancy_id.as_deref() {
            release_matching_legacy_occupancy_on(
                tx,
                occupancy_id,
                &child.scope.agent_id,
                &root.execution_root_id,
                now,
            )?;
        }
        // Verify via a single primary-key readback on `agent_states` that the
        // child no longer retains any active projection or legacy session on
        // `root`, avoiding a second full workspace reference scan in the same
        // `BEGIN IMMEDIATE` write transaction (#5906).
        let detached = projected_agent_state_on(tx, &child.scope.agent_id)?;
        let post_projection_touches = detached
            .as_ref()
            .and_then(|s| s.active_workspace_entry.as_ref())
            .is_some_and(|entry| {
                entry.execution_root_id == root.execution_root_id
                    || path_matches_checkout(&entry.execution_root, &root.filesystem_path)
                    || path_matches_checkout(&entry.cwd, &root.filesystem_path)
            });
        let post_session_touches = detached
            .as_ref()
            .and_then(|s| s.worktree_session.as_ref())
            .is_some_and(|session| {
                path_matches_checkout(&session.worktree_path, &root.filesystem_path)
            });
        ensure!(
            !post_projection_touches && !post_session_touches,
            "original Stop child still references worktree after detach"
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OriginalTaskStopWorktreeDisposition {
    RetainDeletedTarget,
    RetainUnprovenTarget,
    /// Requires the sealed Active -> Deleted cap from this original Stop.
    RequireOriginalChildTeardown {
        identity_revision: u64,
    },
}

pub(crate) struct OriginalTaskStopWorktreeRead {
    pub(crate) execution: EffectiveExecution,
    pub(crate) repo_root: PathBuf,
    pub(crate) metadata: serde_json::Value,
    pub(crate) disposition: OriginalTaskStopWorktreeDisposition,
    _child: PreparedTaskStopChildIdentity,
}
pub(crate) fn prepare_original_task_stop_worktree_tx(
    tx: &Transaction<'_>,
    original: &TaskStopRecord,
) -> Result<Option<OriginalTaskStopWorktreeRead>> {
    let scope = &original.intent.task.scope;
    // No successor State or Task body is read on retired/missing-State paths.
    if phase::observe_original_task_stop_state_tx(tx, scope)?.is_some() {
        return Ok(None);
    }
    let Some(target) = original.intent.worktree.as_ref() else {
        return Ok(None);
    };
    if !task_snapshot::publication(tx, scope, &original.intent.task.key)?
        .is_some_and(super::is_present_task)
    {
        return Ok(None);
    }
    let Some(child_target) = original.intent.child.as_ref() else {
        return Ok(None);
    };
    let same_child:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id=?1 AND status='deleted' AND json_extract(payload_json,'$.agent_id')=?1 AND json_extract(payload_json,'$.status')=status AND COALESCE(json_extract(payload_json,'$.incarnation'),1)=?2 AND parent_agent_id=?3 AND delegated_from_task_id=?4)",params![child_target.scope.agent_id,child_target.scope.identity_incarnation,child_target.parent_agent_id,child_target.creation_task_id],|r|r.get(0))?;
    if !same_child {
        return Ok(None);
    }
    let task =
        task_snapshot::prepare_task_sql_readback_tx(tx, scope, &original.intent.task.key.id)?;
    if original.intent.validate_original(&task.task).is_err() {
        return Ok(None);
    }
    let Some(metadata) = task.task.detail.as_ref().and_then(|v| v.get("worktree")) else {
        return Ok(None);
    };
    let original_metadata = original
        .ack_task
        .detail
        .as_ref()
        .and_then(|v| v.get("worktree"));
    let Some(root) = original_metadata
        .and_then(|v| v.get("original_cwd"))
        .and_then(|v| v.as_str())
    else {
        return Ok(None);
    };
    if metadata.get("worktree_path").and_then(|v| v.as_str()) != Some(target.path.as_str())
        || metadata.get("worktree_branch").and_then(|v| v.as_str()) != Some(target.branch.as_str())
        || metadata.get("original_cwd").and_then(|v| v.as_str()) != Some(root)
        || metadata.get("registration") != original_metadata.and_then(|v| v.get("registration"))
        || !std::path::Path::new(root).is_absolute()
        || !std::path::Path::new(&target.path).is_absolute()
    {
        return Ok(None);
    }
    let raw: String = tx.query_row(
        "SELECT payload_json FROM agent_states WHERE agent_id=?1",
        [&scope.agent_id],
        |r| r.get(0),
    )?;
    let state = crate::runtime_db::repositories::decode_agent_state_payload(&raw)?;
    ensure!(
        state.id == scope.agent_id,
        "TaskStop worktree State owner differs"
    );
    let repo_root = PathBuf::from(root);
    let workspace =
        crate::runtime::workspace::workspace_view_from_state(&state, repo_root.clone())?;
    if workspace.cwd() != repo_root.as_path() {
        return Ok(None);
    }
    // Explicit frozen local execution, no storage/State fallback during FS.
    let execution = EffectiveExecution {
        profile: state.execution_profile.clone(),
        workspace,
        scope: ExecutionScopeKind::AgentTurn,
        attached_workspaces: Vec::new(),
    };
    let child = prepare_task_stop_child_identity_tx(tx, original, true)?;
    let disposition = worktree_disposition_tx(tx, original, &task.task, &child)?;
    Ok(Some(OriginalTaskStopWorktreeRead {
        execution,
        repo_root,
        metadata: metadata.clone(),
        disposition,
        _child: child,
    }))
}

fn worktree_disposition_tx(
    tx: &Transaction<'_>,
    original: &TaskStopRecord,
    task: &TaskRecord,
    child: &PreparedTaskStopChildIdentity,
) -> Result<OriginalTaskStopWorktreeDisposition> {
    use OriginalTaskStopWorktreeDisposition::*;
    if [task, &original.ack_task].iter().any(|task| {
        task.detail.as_ref().is_some_and(|detail| {
            detail["worktree"]["cleanup_reason"].as_str() == Some("agent_deleted")
        })
    }) {
        return Ok(RetainDeletedTarget);
    }
    // Task.target(), including its legacy incarnation rule, is the canonical
    // deletion fence. The frozen child association cannot replace that target.
    let Some(target) = task.target() else {
        return Ok(RetainUnprovenTarget);
    };
    let identity: Option<(u64, String)> = tx.query_row(
        "SELECT COALESCE(json_extract(payload_json,'$.incarnation'),1),status FROM agent_identities WHERE agent_id=?1 AND json_extract(payload_json,'$.agent_id')=agent_id AND json_extract(payload_json,'$.status')=status AND (json_type(payload_json,'$.incarnation') IS NULL OR json_type(payload_json,'$.incarnation')='integer') AND COALESCE(json_extract(payload_json,'$.incarnation'),1)>0 AND status IN ('active','deleting','deleted')",
        [&target.agent_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    let Some((incarnation, status)) = identity else {
        return Ok(RetainUnprovenTarget);
    };
    let expected = match target.incarnation {
        Some(0) => return Ok(RetainUnprovenTarget),
        Some(value) => value,
        None if incarnation == 1 => 1,
        None => return Ok(RetainUnprovenTarget),
    };
    if incarnation > expected || (incarnation == expected && status == "deleting") {
        return Ok(RetainDeletedTarget);
    }
    if incarnation != expected {
        return Ok(RetainUnprovenTarget);
    }
    if status == "deleted" {
        if target.kind == TaskTargetKind::ChildAgent
            && target.agent_id == child.identity.agent_id
            && incarnation == child.identity.incarnation
        {
            return Ok(RequireOriginalChildTeardown {
                identity_revision: child.identity.revision,
            });
        }
        return Ok(RetainDeletedTarget);
    }
    Ok(RetainUnprovenTarget)
}
