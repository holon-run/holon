//! Qualified original association and execution facts for the held FS interval.
use super::*;
use crate::{
    runtime_db::task_snapshot,
    system::{EffectiveExecution, ExecutionScopeKind},
    types::TaskTargetKind,
};
use std::path::PathBuf;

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
