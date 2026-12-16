//! One transaction owns both candidate discovery and revocation. No Git or
//! filesystem queries here: a registration is evidence, not removal authority.
use super::*;
use crate::runtime_db::repositories::{enum_string, timestamp};
use holon_domain::{
    execution_types::WorkspaceProjectionKind, WorkspaceOccupancyRecord, WorktreeProvenance,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub(crate) fn assert_unused(tx: &Transaction<'_>, root: &ExecutionRootEntry) -> Result<()> {
    crate::runtime_db::ExecutionRootEntryRepository::require_retirable_on(tx, root, None)?;
    ensure!(!task_retained(tx, root)?, "task retains worktree");
    Ok(())
}

pub(crate) fn registration_hash(root: &ExecutionRootEntry) -> Result<String> {
    let mut snapshot = root.clone();
    snapshot.removed_at = None;
    if let Some(tree) = &mut snapshot.worktree {
        tree.authorized_agent_ids.clear();
        tree.removal_intent = None;
        tree.last_cleanup = None;
    }
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&snapshot)?)
    ))
}

pub(crate) fn task_retained(tx: &Transaction<'_>, root: &ExecutionRootEntry) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE
           json_extract(payload_json,'$.detail.worktree.retained_for_review') = 1 AND
           (json_extract(payload_json,'$.detail.worktree.registration.execution_root_id')=?1
            OR json_extract(payload_json,'$.detail.worktree.worktree_path')=?2))",
        params![
            root.execution_root_id,
            root.filesystem_path
                .to_str()
                .context("invalid checkout path")?
        ],
        |r| r.get(0),
    )?)
}

fn policy(tx: &Transaction<'_>, job: &AgentDeletionJob) -> Result<Option<(u64, bool)>> {
    let row = tx
        .query_row(
            "SELECT agent_id,incarnation,policy_version,handed_off_at IS NOT NULL
         FROM deletion_handoffs WHERE deletion_id=?1",
            [&job.deletion_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((agent, incarnation, version, handed_off)) = row else {
        return Ok(None);
    };
    ensure!(
        version == 1 && agent == job.agent_id,
        "invalid deletion resource policy"
    );
    Ok(Some((incarnation, handed_off)))
}

pub(crate) fn complete_tx(
    tx: &Transaction<'_>,
    job: &AgentDeletionJob,
    identity: &AgentIdentityRecord,
) -> Result<()> {
    if let Some((incarnation, handed_off)) = policy(tx, job)? {
        ensure!(
            handed_off
                && incarnation == identity.incarnation
                && identity.status == AgentRegistryStatus::Deleting,
            "deletion requires the original incarnation's workspace handoff"
        );
        assert_revoked(tx, &job.agent_id)?;
        ensure!(tx.execute("UPDATE deletion_handoffs SET completed_at=?2 WHERE deletion_id=?1 AND completed_at IS NULL",
            params![job.deletion_id,timestamp(Utc::now())])? == 1, "invalid handoff completion");
    }
    Ok(())
}

fn assert_revoked(tx: &Transaction<'_>, agent: &str) -> Result<()> {
    ensure!(!exists(tx, "SELECT EXISTS(SELECT 1 FROM execution_root_entries r,
        json_each(r.payload_json,'$.worktree.authorized_agent_ids') a WHERE a.value=?1)
        OR EXISTS(SELECT 1 FROM workspace_occupancies WHERE holder_agent_id=?1 AND released_at IS NULL)
        OR EXISTS(SELECT 1 FROM agent_states WHERE agent_id=?1 AND
          (json_array_length(payload_json,'$.attached_workspaces')>0 OR
           json_extract(payload_json,'$.active_workspace_entry') IS NOT NULL OR
           json_extract(payload_json,'$.worktree_session') IS NOT NULL))",agent)?,
        "workspace authorization still active");
    Ok(())
}

#[cfg(test)]
pub(crate) fn transfer_fixture(db: &RuntimeDb, job: &AgentDeletionJob) -> Result<()> {
    let mut running = job.clone();
    running.status = AgentDeletionStatus::Running;
    running.phase = AgentDeletionPhase::Workspace;
    db.agent_deletions().update(&running)?;
    transfer(db, &running)?;
    db.agent_deletions().update(job)?;
    Ok(())
}

/// `false` means an unversioned checkpoint; only that case uses the legacy worker.
pub(crate) fn transfer(db: &RuntimeDb, job: &AgentDeletionJob) -> Result<bool> {
    db.transaction(|tx| {
        let Some((incarnation, done)) = policy(tx,job)? else {return Ok(false)};
        let agent = &job.agent_id;
        let identity = fenced_identity_tx(tx,agent,incarnation)?;
        let payload: String = tx.query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id=?1 AND deletion_id=?2 AND status=?3 AND phase=?4",
            params![agent,job.deletion_id,enum_string(&AgentDeletionStatus::Running)?,enum_string(&AgentDeletionPhase::Workspace)?],
            |r|r.get(0))?;
        ensure!(identity.status == AgentRegistryStatus::Deleting && serde_json::from_str::<AgentDeletionJob>(&payload)? == *job
            && proof_tx(tx,agent)?.is_some_and(|p| p.incarnation == incarnation && p.settled && !p.purged),
            "workspace handoff requires current settled incarnation");
        assert_execution_settled_tx(tx,agent)?;
        if done {
            assert_revoked(tx,agent)?;
            return Ok(true)
        }
        let now = Utc::now();
        let mut candidates = BTreeSet::new();
        let mut state = payloads::<AgentState>(tx,"agent_states",agent)?.pop();
        if let Some(state) = &state {
            ensure!(state.id == *agent && state.current_run_id.is_none() && state.current_turn_id.is_none()
                && state.current_execution_binding.is_none(), "active workspace during handoff");
            if let Some(entry) = &state.active_workspace_entry {
                if entry.projection_kind == WorkspaceProjectionKind::GitWorktreeRoot {
                    candidates.insert(entry.execution_root_id.clone());
                }
            }
        }
        let mut select = tx.prepare("SELECT occupancy_id, execution_root_id, holder_agent_id, acquired_at, released_at, payload_json
            FROM workspace_occupancies WHERE holder_agent_id=?1 OR json_extract(payload_json,'$.holder_agent_id')=?1")?;
        let mut rows = select.query([agent])?;
        while let Some(row) = rows.next()? {
            let mut occ: WorkspaceOccupancyRecord = serde_json::from_str(&row.get::<_,String>(5)?)?;
            ensure!(occ.occupancy_id == row.get::<_,String>(0)? && occ.execution_root_id == row.get::<_,String>(1)?
                && occ.holder_agent_id == *agent && *agent == row.get::<_,String>(2)?
                && timestamp(occ.acquired_at) == row.get::<_,String>(3)?
                && occ.released_at.map(timestamp) == row.get::<_,Option<String>>(4)?, "inconsistent workspace occupancy");
            if occ.released_at.is_some_and(|t| t < job.created_at) { continue }
            candidates.insert(occ.execution_root_id.clone());
            if occ.released_at.is_none() {
                ensure!(occ.acquired_at >= identity.created_at, "cannot prove workspace occupancy incarnation");
                occ.released_at = Some(now);
                crate::runtime_db::evidence::upsert_workspace_occupancy_tx(tx,&occ)?;
            }
        }
        let mut select = tx.prepare("SELECT execution_root_id, payload_json, removed_at IS NOT NULL FROM execution_root_entries")?;
        let roots = select.query_map([], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?,r.get::<_,bool>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, payload, removed) in roots {
            let mut root = decode_execution_root_entry_payload(&payload)?;
            ensure!(root.execution_root_id == id && removed == root.removed_at.is_some(), "inconsistent root registration");
            let mut associated = candidates.remove(&id) || state.as_ref().and_then(|s|s.worktree_session.as_ref())
                .is_some_and(|s|s.worktree_path == root.filesystem_path);
            let mut reason = Some("ownership_unproven");
            if let Some(tree) = &mut root.worktree {
                let registrar = tree.registered_by_agent_id.as_ref() == Some(agent);
                let owner = registrar && tree.registered_by_incarnation == Some(incarnation);
                let authorized = tree.authorized_agent_ids.contains(agent);
                associated |= authorized || owner || (registrar && tree.registered_by_incarnation.is_none());
                if authorized {
                    tree.authorized_agent_ids.retain(|a| a != agent);
                }
                if owner && tree.provenance == WorktreeProvenance::RuntimeCreated && tree.generation.is_some() {
                    reason = if tree.removal_intent.is_some() {Some("existing_intent")}
                        else if !tree.authorized_agent_ids.is_empty() {Some("shared")}
                        else {None};
                }
                if authorized {
                    holon_storage::evidence::upsert_execution_root_entry_unchecked_tx(tx,&root)?;
                }
            }
            if associated && root.root_kind == WorkspaceProjectionKind::GitWorktreeRoot && !removed {
                if task_retained(tx,&root)? { reason = Some("task_retained"); }
                tx.execute("INSERT INTO deletion_resources(deletion_id,incarnation,execution_root_id,
                    registration_hash,generation_token,status,reason,updated_at) VALUES (?1,?2,?3,?4,?5,'pending',?6,?7)",
                    params![job.deletion_id,incarnation,id,registration_hash(&root)?,
                    root.worktree.as_ref().and_then(|w|w.generation.as_ref()).map(|g|&g.token),reason,timestamp(now)])?;
            }
        }
        for id in candidates {
            tx.execute("INSERT INTO deletion_resources(deletion_id,incarnation,execution_root_id,status,reason,updated_at)
                VALUES (?1,?2,?3,'pending','registration_missing',?4)",params![job.deletion_id,incarnation,id,timestamp(now)])?;
        }
        if let Some(state) = &mut state {
            state.attached_workspaces.clear();
            state.active_workspace_entry = None;
            state.worktree_session = None;
            upsert_agent_state_tx(tx,state)?;
        }
        assert_revoked(tx,agent)?;
        ensure!(tx.execute("UPDATE deletion_handoffs SET handed_off_at=?2 WHERE deletion_id=?1 AND handed_off_at IS NULL",
            params![job.deletion_id,timestamp(now)])? == 1, "workspace handoff not recorded");
        Ok(true)
    })
}
