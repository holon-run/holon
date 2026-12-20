//! A pre-registration occupancy explains selection, never ownership. Retain the
//! registration and checkpoint exactly one Workspace pass, without detaching it.
use super::*;
use crate::host::RuntimeHost;
use crate::runtime::worktree_evidence;
use crate::runtime_db::{
    evidence::append_audit_event_tx,
    repositories::{
        count_retained_lineage_children_tx, enum_string, timestamp, workspace_entries_on,
    },
    ExecutionRootEntryRepository,
};
use holon_domain::{
    AgentDeletionAbandonCleanup, AgentDeletionFailureKind, AgentDeletionMode,
    AgentDeletionRequiredInput, AuditEvent, WorkspaceEntry, WorkspaceOccupancyRecord,
    WorkspaceResumeDecision,
};
use serde_json::json;
use sha2::{Digest, Sha256};

struct Evidence {
    workspace: WorkspaceEntry,
    root: ExecutionRootEntry,
    released: Vec<WorkspaceOccupancyRecord>,
    digest: String,
}

fn exact_job(tx: &Transaction<'_>, agent: &str, deletion: &str) -> Result<AgentDeletionJob> {
    let (payload, status, phase): (String, String, String) = tx
        .query_row(
            "SELECT payload_json, status, phase FROM agent_deletion_jobs
         WHERE agent_id=?1 AND deletion_id=?2",
            params![agent, deletion],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .context("unknown deletion for this identity")?;
    let job: AgentDeletionJob = serde_json::from_str(&payload)?;
    ensure!(
        job.agent_id == agent
            && job.deletion_id == deletion
            && status == enum_string(&job.status)?
            && phase == enum_string(&job.phase)?,
        "inconsistent deletion checkpoint"
    );
    Ok(job)
}

fn evidence_tx(
    tx: &Transaction<'_>,
    job: &AgentDeletionJob,
    incarnation: u64,
    id: &str,
    stop: DateTime<Utc>,
) -> Result<Evidence> {
    let agent = &job.agent_id;
    let identity = fenced_identity_tx(tx, agent, incarnation)?;
    ensure!(
        identity.status == AgentRegistryStatus::Deleting
            && job.mode != AgentDeletionMode::CleanupRepair
            && job.completed_at.is_none()
            && job.phase == AgentDeletionPhase::Workspace
            && identity.created_at <= job.created_at
            && job.created_at <= stop
            && stop <= Utc::now(),
        "requires original deleting incarnation and Workspace stop"
    );
    ensure!(
        proof_tx(tx, agent)?
            .is_some_and(|p| p.incarnation == incarnation && p.settled && !p.purged),
        "missing current settlement proof"
    );
    assert_execution_settled_tx(tx, agent)?;

    let root = ExecutionRootEntryRepository::get_on(tx, id)?.context("unknown registration")?;
    ensure!(
        root.execution_root_id == id
            && root.removed_at.is_none()
            && root.created_at <= job.created_at,
        "stale or replaced registration"
    );
    if let Some(tree) = &root.worktree {
        ensure!(
            tree.registered_by_agent_id.is_none()
                && tree.registered_by_incarnation.is_none()
                && tree.authorized_agent_ids.is_empty(),
            "registration has owner or authorization"
        );
        ensure!(
            tree.removal_intent.is_none() && !worktree_evidence::has_legacy_removal_intent(tree),
            "pending removal intent"
        );
    }
    let workspace = workspace_entries_on(tx)?
        .into_iter()
        .find(|ws| {
            ws.workspace_id == root.workspace_id
                && ws.workspace_kind.as_deref() != Some("agent_home")
        })
        .context("missing registered repository")?;
    let mut roots = Vec::new();
    let mut select = tx.prepare("SELECT payload_json FROM execution_root_entries")?;
    for row in select.query_map([], |r| r.get::<_, String>(0))? {
        let other = decode_execution_root_entry_payload(&row?)?;
        ensure!(
            other.execution_root_id == id
                || other.removed_at.is_some()
                || other.filesystem_path != root.filesystem_path,
            "worktree path reused"
        );
        roots.push(other);
    }
    ensure!(
        !ExecutionRootEntryRepository::has_live_worktree_references_on(
            tx, &root, None, true, None
        )?,
        "live projection, task or occupancy"
    );
    let mut select = tx.prepare(
        "SELECT payload_json, occupancy_id, holder_agent_id,
        execution_root_id, workspace_id, acquired_at, released_at FROM workspace_occupancies
        ORDER BY occupancy_id",
    )?;
    let mut rows = select.query([])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let occ: WorkspaceOccupancyRecord = serde_json::from_str(&row.get::<_, String>(0)?)?;
        let holder = row.get::<_, String>(2)?;
        let root_id = row.get::<_, String>(3)?;
        if occ.holder_agent_id != *agent
            && holder != *agent
            && occ.execution_root_id != id
            && root_id != id
        {
            continue;
        }
        let col_released: Option<String> = row.get(6)?;
        ensure!(
            occ.occupancy_id == row.get::<_, String>(1)?
                && occ.holder_agent_id == holder
                && occ.execution_root_id == root_id
                && occ.workspace_id == row.get::<_, String>(4)?
                && timestamp(occ.acquired_at) == row.get::<_, String>(5)?
                && super::handoff::classify_occupancy_released_at(
                    occ.released_at,
                    col_released.as_deref(),
                )
                .is_consistent(),
            "inconsistent occupancy record"
        );
        ensure!(occ.released_at.is_some(), "active occupancy");
        records.push(occ);
    }
    let for_root = |occ: &WorkspaceOccupancyRecord| occ.execution_root_id == id;
    let released_since_admission = |occ: &WorkspaceOccupancyRecord| {
        for_root(occ) && occ.released_at.is_some_and(|at| at >= job.created_at)
    };
    ensure!(
        !records.iter().any(for_root) || records.iter().any(released_since_admission),
        "pre-registration occupancy released before deletion admission"
    );
    let candidates = RuntimeHost::relatable_worktree_roots(agent, Some(job), roots, &records);
    ensure!(
        candidates.as_slice() == std::slice::from_ref(&root),
        "expected the specified root as the sole remaining linked worktree candidate"
    );
    records.retain(released_since_admission);
    ensure!(
        !records.is_empty()
            && records.iter().all(|occ| occ.holder_agent_id == *agent
                && occ.workspace_id == root.workspace_id
                && identity.created_at <= occ.acquired_at
                && occ.acquired_at < root.created_at
                && occ.released_at.is_some_and(|at| at <= stop)),
        "missing or conflicting released pre-registration occupancy"
    );
    let snapshot = serde_json::to_vec(&(
        &identity,
        &job.deletion_id,
        job.mode,
        job.created_at,
        stop,
        &workspace,
        &root,
        &records,
    ))?;
    Ok(Evidence {
        workspace,
        root,
        released: records,
        digest: format!("{:x}", Sha256::digest(snapshot)),
    })
}

impl Evidence {
    fn inspect(&self) -> Result<()> {
        if worktree_evidence::has_registered_repository_identity(&self.root) {
            worktree_evidence::require_double_absent(&self.workspace, &self.root)
        } else {
            worktree_evidence::require_legacy_absence(
                std::slice::from_ref(&self.workspace),
                &self.root,
            )
        }
        .context("cannot confirm absence on disk and in fresh Git inventory")
    }

    fn recheck(
        &self,
        tx: &Transaction<'_>,
        job: &AgentDeletionJob,
        incarnation: u64,
        stop: DateTime<Utc>,
    ) -> Result<()> {
        ensure!(
            exact_job(tx, &job.agent_id, &job.deletion_id)? == *job,
            "deletion checkpoint changed"
        );
        let current = evidence_tx(tx, job, incarnation, &self.root.execution_root_id, stop)?;
        ensure!(
            current.digest == self.digest && worktree_evidence::path_is_absent(&self.root)?,
            "workspace evidence changed during inspection"
        );
        Ok(())
    }
}

fn checkpoint(tx: &Transaction<'_>, job: &AgentDeletionJob) -> Result<()> {
    ensure!(
        tx.execute(
            "UPDATE agent_deletion_jobs SET status=?1, phase=?2, updated_at=?3,
        next_attempt_at=NULL, payload_json=?4 WHERE agent_id=?5 AND deletion_id=?6",
            params![
                enum_string(&job.status)?,
                enum_string(&job.phase)?,
                timestamp(job.updated_at),
                serde_json::to_string(job)?,
                job.agent_id,
                job.deletion_id
            ]
        )? == 1,
        "lost deletion checkpoint"
    );
    super::handoff::sync_handoff_identity_state_tx(tx, job)?;
    Ok(())
}

fn cleanup(tx: &Transaction<'_>, job: &AgentDeletionJob) -> Result<AgentDeletionAbandonCleanup> {
    Ok(AgentDeletionAbandonCleanup {
        completed_phases: AgentDeletionPhase::ALL
            .into_iter()
            .filter(|p| job.status == AgentDeletionStatus::Completed || *p < job.phase)
            .collect(),
        private_history_cleared: assert_private_history_cleared_tx(tx, &job.agent_id).is_ok(),
        retained_lineage_children: count_retained_lineage_children_tx(tx, &job.agent_id)?,
        residual_artifacts: true,
    })
}

impl RuntimeHost {
    pub(crate) fn resume_workspace(
        &self,
        identity: &AgentIdentityRecord,
        incarnation: u64,
        deletion: &str,
        id: &str,
        operator: &str,
    ) -> Result<(AgentDeletionJob, AgentDeletionAbandonCleanup)> {
        ensure!(
            identity.incarnation == incarnation
                && !operator.trim().is_empty()
                && !id.is_empty()
                && !deletion.is_empty(),
            "missing or mismatched decision scope"
        );
        let db = self.runtime_db();
        let agent = &identity.agent_id;
        let job = db.transaction(|tx| exact_job(tx, agent, deletion))?;
        if let Some(previous) = &job.workspace_resume {
            ensure!(
                previous.incarnation == incarnation && previous.execution_root_id == id,
                "conflicting previous decision"
            );
            let report = db.transaction(|tx| cleanup(tx, &job))?;
            return Ok((job, report));
        }
        ensure!(
            matches!(
                job.status,
                AgentDeletionStatus::NeedsAttention | AgentDeletionStatus::Quarantined
            ) && job.failure_kind == Some(AgentDeletionFailureKind::TerminalInvariant)
                && job.required_input == Some(AgentDeletionRequiredInput::OwnershipResolution),
            "requires a Workspace ownership stop"
        );
        let _lease = self.acquire_workspace_cleanup_lease(id)?;
        let stop = job.updated_at;
        let evidence = db.transaction(|tx| evidence_tx(tx, &job, incarnation, id, stop))?;
        evidence.inspect()?;
        db.transaction(|tx| {
            evidence.recheck(tx, &job, incarnation, stop)?;
            ensure!(identity_tx(tx, agent)? == *identity, "identity changed");
            let now = Utc::now();
            let mut next = job.clone();
            next.workspace_resume = Some(WorkspaceResumeDecision {
                incarnation, execution_root_id: id.into(), stopped_at: stop, decided_at: now,
                evidence_sha256: evidence.digest.clone(), consumed_at: None, invalidated_at: None,
            });
            next.updated_at = now;
            next.status = AgentDeletionStatus::Pending;
            next.failure_kind = None;
            next.required_input = None;
            next.last_error = None;
            next.next_attempt_at = None;
            next.attempts = 0;
            checkpoint(tx, &next)?;
            append_audit_event_tx(tx, None, &AuditEvent::legacy("agent_deletion_workspace_resumed", json!({
                "operator":operator, "agent_id":agent, "deletion_id":deletion,
                "decision":next.workspace_resume, "workspace_id":evidence.workspace.workspace_id,
                "registration_created_at":evidence.root.created_at, "occupancies":evidence.released,
                "path_absent":true, "git_absent":true, "disposition":"retain_registration"
            })))?;
            super::conflict_resolution::record_force_delete_recovery_decision_tx(
                tx,
                deletion,
                &next,
                holon_domain::ForceDeleteRecoveryDecisionSummary {
                    decision: "resume_workspace".into(),
                    operator: operator.to_owned(),
                    decided_at: now,
                    execution_root_id: Some(id.to_owned()),
                },
            )?;
            Ok((next, cleanup(tx, &job)?))
        })
    }

    pub(crate) async fn consume_workspace_resume(
        &self,
        job: &AgentDeletionJob,
    ) -> Result<AgentDeletionJob> {
        let _reservations = self
            .reserve_agent_mutations(std::slice::from_ref(&job.agent_id))
            .await?;
        ensure!(
            self.deletion_runtime_absent(&job.agent_id).await,
            "runtime not stopped"
        );
        let host = self.clone();
        let job = job.clone();
        tokio::task::spawn_blocking(move || {
            let db = host.runtime_db();
            let receipt = job
                .workspace_resume
                .clone()
                .context("missing workspace decision")?;
            let id = &receipt.execution_root_id;
            let _lease = host.acquire_workspace_cleanup_lease(id)?;
            let evidence = db.transaction(|tx| {
                evidence_tx(tx, &job, receipt.incarnation, id, receipt.stopped_at)
            })?;
            ensure!(
                evidence.digest == receipt.evidence_sha256,
                "workspace resume evidence changed"
            );
            evidence.inspect()?;
            db.transaction(|tx| {
                evidence.recheck(tx, &job, receipt.incarnation, receipt.stopped_at)?;
                let mut job = job.clone();
                let now = Utc::now();
                job.phase = job.phase.next().context("missing phase after Workspace")?;
                job.updated_at = now;
                job.workspace_resume
                    .as_mut()
                    .context("missing workspace decision")?
                    .consumed_at = Some(now);
                checkpoint(tx, &job)?;
                Ok(job)
            })
        })
        .await?
    }
}
