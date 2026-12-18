//! Audited retained-resource recovery for Workspace registration conflicts
//! (#5574) and Archive phase retry (#5575).
//!
//! Never rewrites ambiguous `execution_root_entries` rows and never mutates Git
//! or disk. Only proven references belonging to the stopped target are released
//! during handoff, and only when all remaining resources can be safely handed off.
use super::handoff::{conflict_evidence_digest, plan_handoff_tx};
use super::*;
use crate::host::RuntimeHost;
use crate::runtime_db::{
    evidence::append_audit_event_tx,
    repositories::{count_retained_lineage_children_tx, enum_string, timestamp},
};
use holon_domain::{
    AgentDeletionAbandonCleanup, AgentDeletionFailureKind, AgentDeletionMode,
    AgentDeletionRequiredInput, AuditEvent, ForceDeleteRecoveryDecisionSummary,
    RetainedConflictRootDecision,
};
use serde_json::json;

fn exact_job(tx: &Transaction<'_>, agent: &str, deletion: &str) -> Result<AgentDeletionJob> {
    let (payload, status, phase): (String, String, String) = tx
        .query_row(
            "SELECT payload_json, status, phase FROM agent_deletion_jobs
             WHERE agent_id = ?1 AND deletion_id = ?2",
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

fn cleanup_summary(
    tx: &Transaction<'_>,
    job: &AgentDeletionJob,
) -> Result<AgentDeletionAbandonCleanup> {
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

fn checkpoint_job_tx(tx: &Transaction<'_>, job: &AgentDeletionJob) -> Result<()> {
    ensure!(
        tx.execute(
            "UPDATE agent_deletion_jobs
             SET status = ?1, phase = ?2, updated_at = ?3, next_attempt_at = NULL, payload_json = ?4
             WHERE agent_id = ?5 AND deletion_id = ?6",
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
    Ok(())
}

pub(crate) fn record_force_delete_recovery_decision_tx(
    tx: &Transaction<'_>,
    deletion_id: &str,
    job: &AgentDeletionJob,
    decision: ForceDeleteRecoveryDecisionSummary,
) -> Result<()> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT recovery_decisions_json FROM agent_force_delete_audits WHERE deletion_id = ?1",
            [deletion_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = existing else {
        return Ok(());
    };
    let mut decisions: Vec<ForceDeleteRecoveryDecisionSummary> =
        serde_json::from_str(&raw).context("decoding force-delete recovery decisions")?;
    decisions.push(decision);
    tx.execute(
        "UPDATE agent_force_delete_audits
         SET job_status = ?1, job_phase = ?2, completed_at = ?3, recovery_decisions_json = ?4
         WHERE deletion_id = ?5",
        params![
            enum_string(&job.status)?,
            enum_string(&job.phase)?,
            job.completed_at.map(timestamp),
            serde_json::to_string(&decisions)?,
            deletion_id
        ],
    )?;
    Ok(())
}

impl RuntimeHost {
    /// Explicitly isolate one conflicting root registration row as a retained
    /// resource so the original deletion job can safely hand off remaining
    /// resources and continue (#5574).
    ///
    /// Rejects with actionable missing-evidence diagnostics and read-only
    /// verification steps whenever the conflict cannot be safely separated
    /// (for example undecodable payloads, unproven occupancy incarnations, or
    /// additional unresolved conflicts).
    pub(crate) fn retain_conflicting_root(
        &self,
        identity: &AgentIdentityRecord,
        incarnation: u64,
        deletion_id: &str,
        execution_root_id: &str,
        operator: &str,
    ) -> Result<(AgentDeletionJob, AgentDeletionAbandonCleanup)> {
        ensure!(
            identity.incarnation == incarnation
                && !operator.trim().is_empty()
                && !deletion_id.is_empty()
                && !execution_root_id.is_empty(),
            "missing or mismatched decision scope"
        );
        let db = self.runtime_db();
        let agent = &identity.agent_id;
        let job = db.transaction(|tx| exact_job(tx, agent, deletion_id))?;

        // Idempotent replay for the exact same (incarnation, deletion_id, root),
        // only while the decision is still active (already consumed or job is
        // actively Pending/Running/Completed, never silently re-returning a
        // re-parked NeedsAttention job with an unconsumed receipt).
        if let Some(previous) = &job.workspace_conflict_resolution {
            let receipt_active = previous.invalidated_at.is_none()
                && (previous.consumed_at.is_some()
                    || job.status != AgentDeletionStatus::NeedsAttention);
            if receipt_active {
                if previous.incarnation == incarnation
                    && previous.execution_root_id == execution_root_id
                {
                    let report = db.transaction(|tx| cleanup_summary(tx, &job))?;
                    return Ok((job, report));
                }
                bail!(
                    "conflicting previous retained-conflict decision recorded for root {}; inspect job {} before retrying",
                    previous.execution_root_id,
                    job.deletion_id
                );
            }
        }

        ensure!(
            job.status == AgentDeletionStatus::NeedsAttention
                && job.phase == AgentDeletionPhase::Workspace
                && job.failure_kind == Some(AgentDeletionFailureKind::TerminalInvariant)
                && job.required_input == Some(AgentDeletionRequiredInput::OwnershipResolution),
            "requires a Workspace ownership stop in needs_attention/terminal_invariant/ownership_resolution"
        );
        let Some(active_conflict) = &job.workspace_conflict else {
            bail!(
                "job {} is not parked on a root registration conflict (workspace_conflict diagnostic is absent); \
                 use the matching workspace recovery action (such as quarantine-worktree or resume-workspace) instead of retain-conflicting-root",
                job.deletion_id
            );
        };
        ensure!(
            active_conflict.execution_root_id.as_deref() == Some(execution_root_id),
            "requested execution_root_id {execution_root_id} does not match the active workspace conflict root ({:?}) for job {}",
            active_conflict.execution_root_id,
            job.deletion_id
        );
        ensure!(
            identity.status == AgentRegistryStatus::Deleting
                && job.mode != AgentDeletionMode::CleanupRepair
                && job.completed_at.is_none(),
            "requires an active Deleting incarnation on a non-repair job"
        );

        let stop = job.updated_at;

        db.transaction(|tx| {
            let current_identity = fenced_identity_tx(tx, agent, incarnation)?;
            ensure!(current_identity == *identity, "identity changed during conflict resolution");
            let current_job = exact_job(tx, agent, deletion_id)?;
            ensure!(current_job == job, "deletion checkpoint changed during conflict resolution");
            ensure!(
                proof_tx(tx, agent)?
                    .is_some_and(|p| p.incarnation == incarnation && p.settled && !p.purged),
                "missing current settlement proof"
            );
            assert_execution_settled_tx(tx, agent)?;

            // Confirm the named execution_root_id actually exists in execution_root_entries.
            let raw_payload: Option<String> = tx
                .query_row(
                    "SELECT payload_json FROM execution_root_entries WHERE execution_root_id = ?1",
                    [execution_root_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(raw_payload) = raw_payload else {
                bail!(
                    "unknown registration {execution_root_id}; inspect deletion status (`holon agent status {agent}`) \
                     and workspace roots read-only before re-verifying job {deletion_id}"
                );
            };
            if decode_execution_root_entry_payload(&raw_payload).is_err() {
                bail!(
                    "cannot safely separate root {execution_root_id}: missing_evidence=[root_registration_undecodable]; \
                     read-only checks: run `holon agent status {agent}` and inspect workspace registrations without mutating Git or disk; \
                     once registration evidence is restored/verified, re-verify the original job {deletion_id} with \
                     `holon agent delete {agent} --resolve retain-conflicting-root --expected-incarnation {incarnation} --deletion-id {deletion_id} --execution-root-id {execution_root_id}`"
                );
            }

            // Validate full handoff assuming ONLY this conflicting row is isolated.
            // If any occupancy is inconsistent/unproven or any other conflicting/undecodable
            // row remains, this fails cleanly with structured missing-evidence details
            // and keeps the job parked.
            let plan = plan_handoff_tx(tx, &current_identity, &current_job, None, Some(execution_root_id))
                .map_err(|error| {
                    anyhow::anyhow!(
                        "cannot safely separate root {execution_root_id} while remaining evidence is unresolved ({error:#}); \
                         read-only checks: run `holon agent status {agent}` and `holon workspace reconcile`; \
                         supply/verify missing evidence and re-verify original job {deletion_id}"
                    )
                })?;

            let Some(isolated) = plan.isolated_conflict_row.as_ref() else {
                bail!(
                    "root {execution_root_id} is not an active registration conflict for job {deletion_id}; \
                     existing healthy registrations must use normal handoff, quarantine-worktree, or resume-workspace"
                );
            };

            let conflict_type = if isolated.associated {
                isolated.conflict_type().to_owned()
            } else {
                format!("ambiguous_{}", isolated.conflict_type())
            };
            let digest = conflict_evidence_digest(
                &current_identity,
                &current_job,
                stop,
                &isolated.raw,
                &plan.occupancy_evidence,
            )?;

            let now = Utc::now();
            let mut next = current_job.clone();
            let decision = RetainedConflictRootDecision {
                incarnation,
                execution_root_id: execution_root_id.to_owned(),
                conflict_type: conflict_type.clone(),
                stopped_at: stop,
                decided_at: now,
                evidence_sha256: digest,
                consumed_at: None,
                invalidated_at: None,
            };
            next.workspace_conflict_resolution = Some(decision.clone());
            next.workspace_conflict = None;
            next.status = AgentDeletionStatus::Pending;
            next.failure_kind = None;
            next.required_input = None;
            next.last_error = None;
            next.next_attempt_at = None;
            next.attempts = 0;
            next.updated_at = now;
            checkpoint_job_tx(tx, &next)?;

            append_audit_event_tx(
                tx,
                None,
                &AuditEvent::legacy(
                    "agent_deletion_conflict_root_retained",
                    json!({
                        "operator": operator,
                        "agent_id": agent,
                        "incarnation": incarnation,
                        "deletion_id": deletion_id,
                        "execution_root_id": execution_root_id,
                        "conflict_type": conflict_type,
                        "decision": decision,
                        "disposition": "retain_conflicting_registration_untouched",
                        "git_mutated": false,
                        "disk_mutated": false,
                    }),
                ),
            )?;
            record_force_delete_recovery_decision_tx(
                tx,
                deletion_id,
                &next,
                ForceDeleteRecoveryDecisionSummary {
                    decision: "retain_conflicting_root".into(),
                    operator: operator.to_owned(),
                    decided_at: now,
                    execution_root_id: Some(execution_root_id.to_owned()),
                },
            )?;
            Ok((next, cleanup_summary(tx, &current_job)?))
        })
    }

    /// Explicitly retry a stopped or retryable Archive phase failure on the
    /// original deletion job without altering its sealed archive destination
    /// (#5575).
    pub(crate) fn retry_deletion_archive(
        &self,
        identity: &AgentIdentityRecord,
        incarnation: u64,
        deletion_id: &str,
        operator: &str,
    ) -> Result<(AgentDeletionJob, AgentDeletionAbandonCleanup)> {
        ensure!(
            identity.incarnation == incarnation
                && !operator.trim().is_empty()
                && !deletion_id.is_empty(),
            "missing or mismatched retry_archive scope"
        );
        let db = self.runtime_db();
        let agent = &identity.agent_id;
        db.transaction(|tx| {
            let current_identity = fenced_identity_tx(tx, agent, incarnation)?;
            ensure!(current_identity == *identity, "identity changed during archive retry");
            let job = exact_job(tx, agent, deletion_id)?;
            ensure!(
                current_identity.status == AgentRegistryStatus::Deleting
                    && job.completed_at.is_none()
                    && job.phase == AgentDeletionPhase::Archive
                    && job.archive_path.is_some(),
                "retry_archive requires an incomplete Deleting job with archival enabled stopped at Archive phase"
            );
            if job.status == AgentDeletionStatus::Pending {
                return Ok((job.clone(), cleanup_summary(tx, &job)?));
            }
            ensure!(
                matches!(
                    job.status,
                    AgentDeletionStatus::NeedsAttention | AgentDeletionStatus::RetryableFailed
                ),
                "retry_archive requires job status needs_attention or retryable_failed"
            );
            let now = Utc::now();
            let mut next = job.clone();
            next.status = AgentDeletionStatus::Pending;
            next.failure_kind = None;
            next.required_input = None;
            next.last_error = None;
            next.next_attempt_at = None;
            next.attempts = 0;
            next.updated_at = now;
            checkpoint_job_tx(tx, &next)?;
            append_audit_event_tx(
                tx,
                None,
                &AuditEvent::legacy(
                    "agent_deletion_archive_retried",
                    json!({
                        "operator": operator,
                        "agent_id": agent,
                        "incarnation": incarnation,
                        "deletion_id": deletion_id,
                        "archive_path": next.archive_path,
                        "retried_at": now,
                    }),
                ),
            )?;
            record_force_delete_recovery_decision_tx(
                tx,
                deletion_id,
                &next,
                ForceDeleteRecoveryDecisionSummary {
                    decision: "retry_archive".into(),
                    operator: operator.to_owned(),
                    decided_at: now,
                    execution_root_id: None,
                },
            )?;
            Ok((next, cleanup_summary(tx, &job)?))
        })
    }
}
