//! Explicit registry-only disposition. No Git mutation or physical removal.
use super::*;
use crate::host::RuntimeHost;
use crate::runtime::worktree_evidence::{checkout_mismatch, path_is_absent};
use crate::runtime_db::{
    evidence::{append_audit_event_tx, upsert_execution_root_entry_tx},
    repositories::{count_retained_lineage_children_tx, timestamp},
    workspace_context::WorkspaceContextChange,
    ExecutionRootEntryRepository,
};
use crate::system::WorkspaceProjectionKind;
use holon_domain::{
    AgentDeletionAbandonCleanup, AgentDeletionFailureKind, AgentDeletionRequiredInput, AuditEvent,
    WorkspaceOccupancyRecord, WorktreeProvenance,
};
use serde_json::json;

impl RuntimeHost {
    pub(crate) fn resolve_deletion_worktree(
        &self,
        identity: &AgentIdentityRecord,
        id: &str,
        operator: &str,
    ) -> Result<(AgentDeletionJob, AgentDeletionAbandonCleanup)> {
        let db = self.runtime_db();
        let agent = &identity.agent_id;
        let _lease = self.acquire_workspace_reconciliation_lease(id)?;
        let root = db
            .execution_root_entries()
            .get(id)?
            .context("unknown registration")?;
        ensure!(
            root.execution_root_id == id
                && root.removed_at.is_none()
                && root.root_kind == WorkspaceProjectionKind::GitWorktreeRoot,
            "expected a current Git worktree registration"
        );
        let job = db
            .agent_deletions()
            .latest_for_agent(agent)?
            .context("missing deletion job")?;
        let completed = job.status == AgentDeletionStatus::Completed
            && job.phase == AgentDeletionPhase::Finalize
            && identity.status == AgentRegistryStatus::Deleted
            && job.completed_at.is_some();
        ensure!(
            completed
                || (matches!(
                    job.status,
                    AgentDeletionStatus::NeedsAttention | AgentDeletionStatus::Quarantined
                ) && job.phase == AgentDeletionPhase::Workspace
                    && job.failure_kind == Some(AgentDeletionFailureKind::TerminalInvariant)
                    && job.required_input == Some(AgentDeletionRequiredInput::OwnershipResolution)),
            "requires a workspace ownership stop or a completed deletion"
        );
        ensure!(
            identity.created_at <= job.created_at
                && root.created_at <= job.created_at
                && job.agent_id == *agent
                && !operator.trim().is_empty(),
            "registration, deletion and operator evidence do not match"
        );
        let tree = root.worktree.as_ref();
        let registered =
            tree.is_some_and(|tree| tree.registered_by_agent_id.as_ref() == Some(agent));
        if let Some(tree) = tree {
            ensure!(
                !registered
                    || tree
                        .registered_by_incarnation
                        .is_none_or(|i| i == identity.incarnation),
                "stale registration incarnation"
            );
        }
        let workspace = db
            .workspace_entries()
            .latest_all()?
            .into_iter()
            .find(|ws| ws.workspace_id == root.workspace_id)
            .context("unknown workspace")?;
        let absent = path_is_absent(&root)?;
        let registry_reason = if tree.is_none_or(|t| t.generation.is_none()) {
            Some("worktree_identity_missing")
        } else if !completed
            && (!registered
                || tree.is_some_and(|t| t.provenance != WorktreeProvenance::RuntimeCreated))
        {
            Some("foreign_or_unowned_worktree")
        } else {
            None
        };
        // Only independently proven legacy/unowned registrations can be
        // quarantined without checkout evidence. Never infer a replacement.
        let (mismatch, unavailable) = if absent {
            (None, None)
        } else {
            match checkout_mismatch(&workspace, &root) {
                Ok(evidence) => (evidence, None),
                Err(error) if registry_reason.is_some() => (None, Some(format!("{error:#}"))),
                Err(error) => return Err(error),
            }
        };
        let reason = if mismatch.is_some() {
            "checkout_identity_mismatch"
        } else if let Some(reason) = registry_reason {
            reason
        } else {
            if !completed {
                if absent {
                    bail!(
                        "use normal verified worktree cleanup or workspace reconcile: \
                         owned managed worktree {id} in workspace {} is missing without a verified removal intent \
                         and is not a quarantine-worktree mismatch; verify read-only with `holon workspace reconcile {}` \
                         and recover the original job with `holon agent delete {agent} --resolve reverify-workspace --expected-incarnation {} --deletion-id {}`",
                        workspace.workspace_id,
                        workspace.workspace_id,
                        identity.incarnation,
                        job.deletion_id
                    );
                }
                bail!("use normal verified worktree cleanup or workspace reconcile");
            }
            "orphan_occupancy"
        };
        db.write_workspace_context(|tx, ready| {
            let current = fenced_identity_tx(tx, agent, identity.incarnation)?;
            ensure!(current == *identity, "identity changed during worktree resolution");
            assert_execution_settled_tx(tx, agent)?;
            let payload: String = tx.query_row(
                "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id=?1 AND deletion_id=?2
                    AND status=?3 AND phase=?4",
                params![agent, job.deletion_id, super::super::repositories::enum_string(&job.status)?,
                    super::super::repositories::enum_string(&job.phase)?], |row| row.get(0))?;
            ensure!(serde_json::from_str::<AgentDeletionJob>(&payload)? == job
                && ExecutionRootEntryRepository::get_on(tx, id)?.as_ref() == Some(&root),
                "registration or job changed before resolution");
            let now = Utc::now();
            let mut released = Vec::new();
            let mut related = registered || tree.is_some_and(|t| t.authorized_agent_ids.contains(agent));
            let mut select = tx.prepare("SELECT payload_json FROM workspace_occupancies
                WHERE execution_root_id=?1 AND holder_agent_id=?2 AND workspace_id=?3")?;
            let records = select.query_map(params![id, agent, root.workspace_id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for record in records {
                let mut occ: WorkspaceOccupancyRecord = serde_json::from_str(&record)?;
                ensure!(occ.execution_root_id == id && occ.holder_agent_id == *agent
                    && occ.workspace_id == root.workspace_id, "inconsistent occupancy");
                if occ.acquired_at < identity.created_at || occ.acquired_at < root.created_at
                    || occ.acquired_at > job.created_at { continue; }
                // Legacy jobs may already have released the only association
                // before discovering that ownership could not be established.
                related |= occ.released_at.is_none_or(|released| released >= job.created_at)
                    || (completed && mismatch.is_some());
                if occ.released_at.is_some() { continue; }
                occ.released_at = Some(now);
                ensure!(tx.execute("UPDATE workspace_occupancies SET released_at=?1, payload_json=?2
                    WHERE occupancy_id=?3 AND released_at IS NULL AND payload_json=?4",
                    params![timestamp(now), serde_json::to_string(&occ)?, occ.occupancy_id, record])? == 1,
                    "occupancy changed before release");
                released.push(occ.occupancy_id);
            }
            ensure!(related, "no durable relation between this job and registration");
            detach_workspace_projection_tx(tx, &job, &root, true)?;
            let quarantine = reason != "orphan_occupancy";
            let holder = (!quarantine).then_some(agent.as_str());
            ensure!(!ExecutionRootEntryRepository::has_live_worktree_references_on(tx, &root, None, true, holder)?,
                "registration still has a live projection, task or occupancy");
            let change = if quarantine {
                let mut archived = root.clone();
                archived.removed_at = Some(now);
                let previous = upsert_execution_root_entry_tx(tx, &archived)?;
                ready.then(|| WorkspaceContextChange::roots(tx, &root.workspace_id, previous.as_deref())).transpose()?
            } else {
                ensure!(!released.is_empty(), "no orphan occupancy to release");
                None
            };
            let mut next = job.clone();
            if !completed {
                next.status = AgentDeletionStatus::Pending;
                next.failure_kind = None;
                next.required_input = None;
                next.last_error = None;
                next.attempts = 0;
                next.updated_at = now;
                ensure!(tx.execute("UPDATE agent_deletion_jobs SET status='pending', updated_at=?1, payload_json=?2 WHERE deletion_id=?3",
                    params![timestamp(now), serde_json::to_string(&next)?, job.deletion_id])? == 1,
                    "could not requeue workspace phase");
                super::handoff::sync_handoff_identity_state_tx(tx, &next)?;
            }
            append_audit_event_tx(tx, None, &AuditEvent::legacy("agent_deletion_worktree_resolved", json!({
                "operator":operator, "resolved_at":now, "agent_id":agent, "incarnation":identity.incarnation,
                "deletion_id":job.deletion_id, "last_error":job.last_error, "reason":reason,
                "execution_root_id":id, "workspace_id":root.workspace_id, "path":root.filesystem_path,
                "checkout":mismatch, "checkout_unavailable":unavailable, "path_absent":absent, "released_occupancy_ids":released,
                "disposition":if quarantine {"quarantined"} else {"occupancy_released"}
            })))?;
            super::conflict_resolution::record_force_delete_recovery_decision_tx(
                tx,
                &job.deletion_id,
                &next,
                holon_domain::ForceDeleteRecoveryDecisionSummary {
                    decision: "quarantine_worktree".into(),
                    operator: operator.to_owned(),
                    decided_at: now,
                    execution_root_id: Some(id.to_owned()),
                },
            )?;
            let cleanup = AgentDeletionAbandonCleanup {
                completed_phases: AgentDeletionPhase::ALL.into_iter().filter(|p| completed || *p < job.phase).collect(),
                private_history_cleared: assert_private_history_cleared_tx(tx, agent).is_ok(),
                retained_lineage_children: count_retained_lineage_children_tx(tx, agent)?,
                residual_artifacts: true,
            };
            Ok(((next, cleanup), change))
        })
    }
}
