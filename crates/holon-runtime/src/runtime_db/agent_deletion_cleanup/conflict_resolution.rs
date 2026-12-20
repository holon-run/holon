//! Audited retained-resource recovery for Workspace registration conflicts
//! (#5574) and Archive phase retry (#5575).
//!
//! Never rewrites ambiguous `execution_root_entries` rows and never mutates Git
//! or disk. Only proven references belonging to the stopped target are released
//! during handoff, and only when all remaining resources can be safely handed off.
use super::handoff::{
    conflict_evidence_digest, plan_handoff_tx, policy_migration_evidence_digest, policy_tx,
    reverify_evidence_digest, sync_handoff_identity_state_tx,
    CURRENT_DELETION_HANDOFF_POLICY_VERSION, LEGACY_DELETION_HANDOFF_POLICY_VERSION,
};
use super::*;
use crate::host::RuntimeHost;
use crate::runtime_db::{
    evidence::append_audit_event_tx,
    repositories::{count_retained_lineage_children_tx, enum_string, timestamp},
};
use holon_domain::{
    AgentDeletionAbandonCleanup, AgentDeletionFailureKind, AgentDeletionMode,
    AgentDeletionRequiredInput, AuditEvent, DeletionPolicyMigrationDecision,
    DeletionPolicyMigrationPreflight, ForceDeleteRecoveryDecisionSummary,
    RetainedConflictRootDecision, WorkspaceReverifyDecision,
};
use serde_json::json;

fn is_operator_stopped_status(status: AgentDeletionStatus) -> bool {
    matches!(
        status,
        AgentDeletionStatus::NeedsAttention | AgentDeletionStatus::Quarantined
    )
}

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
    sync_handoff_identity_state_tx(tx, job)?;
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
        // re-parked NeedsAttention/Quarantined job with an unconsumed receipt).
        if let Some(previous) = &job.workspace_conflict_resolution {
            let receipt_active = previous.invalidated_at.is_none()
                && (previous.consumed_at.is_some() || !is_operator_stopped_status(job.status));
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
            is_operator_stopped_status(job.status)
                && job.phase == AgentDeletionPhase::Workspace
                && job.failure_kind == Some(AgentDeletionFailureKind::TerminalInvariant)
                && job.required_input == Some(AgentDeletionRequiredInput::OwnershipResolution),
            "requires a Workspace ownership stop in needs_attention or quarantined with terminal_invariant/ownership_resolution"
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

    /// Explicitly re-verify a stopped Workspace occupancy conflict or legacy
    /// `released_at` format false-positive on the original deletion job (#5597).
    ///
    /// Narrow scope: accepts only jobs parked at `Workspace` phase in either:
    /// - legacy `RetryBudgetExhausted / AbandonDecision` with an
    ///   `inconsistent workspace occupancy` error, or
    /// - `TerminalInvariant / OwnershipResolution` explicitly marked with
    ///   `workspace_conflict.conflict_type == "workspace_occupancy_conflict"`.
    ///
    /// Never relies on `last_error` alone: requires reconstructing at least one
    /// legacy full-precision UTC `released_at` occupancy row and passing full
    /// new-rule `plan_handoff_tx` preflight with zero other anomalies inside
    /// the same transaction. Keeps `phase = Workspace` and preserves `attempts`.
    pub(crate) fn reverify_workspace(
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
            "missing or mismatched reverify_workspace scope"
        );
        let db = self.runtime_db();
        let agent = &identity.agent_id;

        db.transaction(|tx| {
            let current_job = exact_job(tx, agent, deletion_id)?;

            // Idempotent replay for the exact same (incarnation, deletion_id)
            // while the receipt is still active (already consumed, or job is
            // Pending/Running/Completed — never silently re-returning a
            // re-parked NeedsAttention/Quarantined job with an unconsumed/invalidated receipt).
            if let Some(previous) = &current_job.workspace_reverify {
                let receipt_active = previous.invalidated_at.is_none()
                    && (previous.consumed_at.is_some()
                        || !is_operator_stopped_status(current_job.status));
                if receipt_active {
                    if previous.incarnation == incarnation {
                        return Ok((current_job.clone(), cleanup_summary(tx, &current_job)?));
                    }
                    bail!(
                        "conflicting previous workspace re-verification decision recorded for incarnation {}; inspect job {} before retrying",
                        previous.incarnation,
                        current_job.deletion_id
                    );
                }
            }

            let current_identity = fenced_identity_tx(tx, agent, incarnation)?;
            ensure!(
                current_identity == *identity,
                "identity changed during workspace re-verification"
            );
            ensure!(
                current_identity.status == AgentRegistryStatus::Deleting
                    && current_job.mode != AgentDeletionMode::CleanupRepair
                    && current_job.completed_at.is_none()
                    && is_operator_stopped_status(current_job.status)
                    && current_job.phase == AgentDeletionPhase::Workspace,
                "reverify_workspace requires an incomplete Deleting job parked in needs_attention or quarantined at phase Workspace"
            );

            let is_legacy_retry_exhausted_class = current_job.failure_kind
                == Some(AgentDeletionFailureKind::RetryBudgetExhausted)
                && current_job.required_input == Some(AgentDeletionRequiredInput::AbandonDecision)
                && current_job
                    .last_error
                    .as_deref()
                    .is_some_and(|err| err.contains("inconsistent workspace occupancy"));
            let is_marked_occupancy_conflict_class = current_job.failure_kind
                == Some(AgentDeletionFailureKind::TerminalInvariant)
                && current_job.required_input
                    == Some(AgentDeletionRequiredInput::OwnershipResolution)
                && current_job
                    .workspace_conflict
                    .as_ref()
                    .is_some_and(|c| c.conflict_type == "workspace_occupancy_conflict");
            let is_reverify_drift_repark_class = current_job.failure_kind
                == Some(AgentDeletionFailureKind::TerminalInvariant)
                && current_job.required_input
                    == Some(AgentDeletionRequiredInput::OwnershipResolution)
                && current_job
                    .workspace_conflict
                    .as_ref()
                    .is_some_and(|c| c.conflict_type == "workspace_reverify_evidence_changed")
                && current_job
                    .workspace_reverify
                    .as_ref()
                    .is_some_and(|r| r.invalidated_at.is_some() && r.incarnation == incarnation);

            ensure!(
                is_legacy_retry_exhausted_class
                    || is_marked_occupancy_conflict_class
                    || is_reverify_drift_repark_class,
                "job {} is not eligible for reverify_workspace (requires Workspace needs_attention in legacy RetryBudgetExhausted/AbandonDecision occupancy class, TerminalInvariant/OwnershipResolution workspace_occupancy_conflict class, or an invalidated workspace_reverify_evidence_changed re-park); \
                 use the matching recovery action for worktree or root-registration stops",
                current_job.deletion_id
            );

            let Some(policy) = policy_tx(tx, &current_job)? else {
                bail!(
                    "job {} has no versioned deletion_handoffs policy; cannot reconstruct legacy workspace occupancy handoff false-positive",
                    current_job.deletion_id
                );
            };
            ensure!(
                policy.incarnation == incarnation && !policy.handed_off,
                "workspace handoff policy mismatch or handoff already completed for job {}",
                current_job.deletion_id
            );
            ensure!(
                proof_tx(tx, agent)?
                    .is_some_and(|p| p.incarnation == incarnation && p.settled && !p.purged),
                "missing current settlement proof"
            );
            assert_execution_settled_tx(tx, agent)?;

            // Run full new-rule handoff preflight with no conflict isolation or
            // exemptions. Any real occupancy mismatch, undecodable payload,
            // unproven active occupancy, or root conflict rejects here and
            // leaves the original job parked untouched.
            let plan = plan_handoff_tx(tx, &current_identity, &current_job, None, None).map_err(
                |error| {
                    anyhow::anyhow!(
                        "reverify_workspace preflight failed for job {} ({error:#}); \
                         inspect read-only (`holon agent deletions --deletion-id {deletion_id}`, `holon agent status {agent}`, `holon workspace reconcile`)",
                        current_job.deletion_id
                    )
                },
            )?;

            // Positively reconstruct the legacy released_at format false-positive
            // from persisted occupancy evidence; never rely on last_error alone.
            ensure!(
                !plan.legacy_released_at_occupancy_ids.is_empty(),
                "cannot reconstruct legacy released_at format false-positive for job {}: \
                 no persisted workspace_occupancies row for agent {agent} uses the legacy full-precision UTC format; \
                 refusing unconditional retry",
                current_job.deletion_id
            );

            let stop = current_job.updated_at;
            let digest = reverify_evidence_digest(&current_identity, &current_job, stop, &plan)?;
            let now = Utc::now();
            let decision = WorkspaceReverifyDecision {
                incarnation,
                stopped_at: stop,
                decided_at: now,
                evidence_sha256: digest,
                legacy_occupancy_ids: plan.legacy_released_at_occupancy_ids.clone(),
                consumed_at: None,
                invalidated_at: None,
            };

            let mut next = current_job.clone();
            next.workspace_reverify = Some(decision.clone());
            next.workspace_conflict = None;
            next.status = AgentDeletionStatus::Pending;
            // Preserve phase = Workspace and do not reset the general retry budget (`attempts`).
            next.phase = AgentDeletionPhase::Workspace;
            next.failure_kind = None;
            next.required_input = None;
            next.last_error = None;
            next.next_attempt_at = None;
            next.updated_at = now;
            checkpoint_job_tx(tx, &next)?;

            append_audit_event_tx(
                tx,
                None,
                &AuditEvent::legacy(
                    "agent_deletion_workspace_reverified",
                    json!({
                        "operator": operator,
                        "agent_id": agent,
                        "incarnation": incarnation,
                        "deletion_id": deletion_id,
                        "previous_failure_kind": current_job.failure_kind,
                        "previous_required_input": current_job.required_input,
                        "attempts_preserved": next.attempts,
                        "legacy_occupancy_ids": decision.legacy_occupancy_ids,
                        "decision": decision,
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
                    decision: "reverify_workspace".into(),
                    operator: operator.to_owned(),
                    decided_at: now,
                    execution_root_id: None,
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
                    AgentDeletionStatus::NeedsAttention
                        | AgentDeletionStatus::Quarantined
                        | AgentDeletionStatus::RetryableFailed
                ),
                "retry_archive requires job status needs_attention, quarantined, or retryable_failed"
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

    /// Explicitly retry a force-delete job parked in the terminal quarantine
    /// state on the original job, without creating a new deletion identity or
    /// clearing its durable quarantine evidence.
    pub(crate) fn retry_quarantined(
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
            "missing or mismatched retry_quarantined scope"
        );
        let db = self.runtime_db();
        let agent = &identity.agent_id;
        db.transaction(|tx| {
            let current_identity = fenced_identity_tx(tx, agent, incarnation)?;
            ensure!(
                current_identity == *identity,
                "identity changed during quarantine retry"
            );
            let job = exact_job(tx, agent, deletion_id)?;
            ensure!(
                current_identity.status == AgentRegistryStatus::Deleting
                    && job.completed_at.is_none()
                    && job.force_delete_audit.is_some(),
                "retry_quarantined requires an incomplete Deleting force-delete job"
            );
            if job.status == AgentDeletionStatus::Pending {
                return Ok((job.clone(), cleanup_summary(tx, &job)?));
            }
            ensure!(
                job.status == AgentDeletionStatus::Quarantined,
                "retry_quarantined requires job status quarantined"
            );
            let now = Utc::now();
            let mut next = job.clone();
            next.status = AgentDeletionStatus::Pending;
            next.failure_kind = None;
            next.required_input = None;
            next.last_error = None;
            next.next_attempt_at = None;
            next.attempts = 0;
            next.completed_at = None;
            next.updated_at = now;
            checkpoint_job_tx(tx, &next)?;
            append_audit_event_tx(
                tx,
                None,
                &AuditEvent::legacy(
                    "agent_deletion_quarantine_retried",
                    json!({
                        "operator": operator,
                        "agent_id": agent,
                        "incarnation": incarnation,
                        "deletion_id": deletion_id,
                        "phase": next.phase,
                        "attempts_reset": true,
                        "retried_at": now,
                    }),
                ),
            )?;
            record_force_delete_recovery_decision_tx(
                tx,
                deletion_id,
                &next,
                ForceDeleteRecoveryDecisionSummary {
                    decision: "retry_quarantined".into(),
                    operator: operator.to_owned(),
                    decided_at: now,
                    execution_root_id: None,
                },
            )?;
            Ok((next, cleanup_summary(tx, &job)?))
        })
    }

    /// Read-only preflight for explicit handoff policy migration
    /// (`policy_version 1 -> 2`) on a paused pre-handoff Workspace job (#5602).
    /// Performs zero database writes, wakes, runtime loads, or Git mutations.
    pub(crate) fn preflight_migrate_handoff_policy_sync(
        &self,
        identity: &AgentIdentityRecord,
        incarnation: u64,
        deletion_id: &str,
        target_policy_version: u32,
        runtime_absent: bool,
    ) -> Result<DeletionPolicyMigrationPreflight> {
        let agent = &identity.agent_id;
        let db = self.runtime_db();
        db.with_read(|connection| {
            let tx = connection.unchecked_transaction()?;
            let current_identity = identity_tx(&tx, agent)?;
            let job = exact_job(&tx, agent, deletion_id)?;
            let policy = policy_tx(&tx, &job)?;
            let current_policy_version = policy.map(|p| p.policy_version);
            let handed_off = policy.is_some_and(|p| p.handed_off);

            let reject = |reason_code: &str,
                          message: String,
                          missing_evidence: Vec<String>,
                          next_steps: Vec<String>| {
                DeletionPolicyMigrationPreflight {
                    agent_id: agent.clone(),
                    deletion_id: deletion_id.to_owned(),
                    incarnation,
                    identity_status: current_identity.status,
                    job_status: job.status,
                    job_phase: job.phase,
                    current_policy_version,
                    target_policy_version,
                    handed_off,
                    eligible: false,
                    reason_code: reason_code.into(),
                    message,
                    confirmation_token: None,
                    missing_evidence,
                    next_steps,
                }
            };

            if !runtime_absent {
                return Ok(reject(
                    "runtime_still_loaded",
                    format!(
                        "policy migration refused for job {deletion_id}: runtime for agent {agent} is still loaded"
                    ),
                    vec!["unloaded_runtime_absent".into()],
                    vec![format!("inspect agent activity (`holon agent status {agent}`) and wait for target exit")],
                ));
            }
            if current_identity.incarnation != incarnation
                || current_identity.status != AgentRegistryStatus::Deleting
            {
                return Ok(reject(
                    "incarnation_or_status_mismatch",
                    format!(
                        "policy migration requires Deleting incarnation {incarnation}, found {:?} incarnation {}",
                        current_identity.status, current_identity.incarnation
                    ),
                    vec!["deleting_target_incarnation".into()],
                    vec![format!("inspect `holon agent status {agent}` read-only")],
                ));
            }
            if job.mode == AgentDeletionMode::CleanupRepair
                || job.completed_at.is_some()
                || !is_operator_stopped_status(job.status)
                || job.phase != AgentDeletionPhase::Workspace
            {
                return Ok(reject(
                    "job_not_paused_pre_handoff",
                    format!(
                        "policy migration requires an incomplete non-repair job parked in needs_attention or quarantined at phase Workspace (found status={:?}, phase={:?})",
                        job.status, job.phase
                    ),
                    vec!["paused_workspace_job".into()],
                    vec![format!("inspect `holon agent deletions --deletion-id {deletion_id}` read-only")],
                ));
            }
            let Some(policy) = policy else {
                return Ok(reject(
                    "unversioned_policy",
                    format!(
                        "policy migration refused for job {deletion_id}: job has no identifiable deletion_handoffs policy version"
                    ),
                    vec!["deletion_handoffs_policy_version".into()],
                    vec![format!(
                        "unversioned legacy jobs keep their original recovery rules; inspect `holon agent deletions --deletion-id {deletion_id}` read-only"
                    )],
                ));
            };
            if policy.incarnation != incarnation {
                return Ok(reject(
                    "policy_incarnation_mismatch",
                    format!(
                        "policy migration refused for job {deletion_id}: deletion_handoffs incarnation {} does not match {incarnation}",
                        policy.incarnation
                    ),
                    vec!["matching_handoff_incarnation".into()],
                    vec![format!("inspect `holon agent deletions --deletion-id {deletion_id}` read-only")],
                ));
            }
            if policy.handed_off || policy.completed {
                return Ok(reject(
                    "already_handed_off",
                    format!(
                        "policy migration refused for job {deletion_id}: workspace handoff is already recorded"
                    ),
                    vec!["pre_handoff_state".into()],
                    vec![format!(
                        "inspect handed-off resources read-only with `holon agent deletions --resources --include-incomplete --deletion-id {deletion_id} --incarnation {incarnation}`"
                    )],
                ));
            }
            let is_migration_drift_repark =
                is_policy_migration_drift_repark(&job, incarnation, policy.policy_version);
            if !is_migration_drift_repark
                && (policy.policy_version != LEGACY_DELETION_HANDOFF_POLICY_VERSION
                    || target_policy_version != CURRENT_DELETION_HANDOFF_POLICY_VERSION)
            {
                return Ok(reject(
                    "unsupported_policy_version_transition",
                    format!(
                        "policy migration only supports policy_version {} -> {} (found current={}, requested target={})",
                        LEGACY_DELETION_HANDOFF_POLICY_VERSION,
                        CURRENT_DELETION_HANDOFF_POLICY_VERSION,
                        policy.policy_version,
                        target_policy_version
                    ),
                    vec!["supported_policy_version_transition".into()],
                    vec![format!("inspect `holon agent deletions --deletion-id {deletion_id}` read-only")],
                ));
            }
            if is_migration_drift_repark
                && target_policy_version != CURRENT_DELETION_HANDOFF_POLICY_VERSION
            {
                return Ok(reject(
                    "unsupported_policy_version_transition",
                    format!(
                        "re-verifying a policy_migration_evidence_changed stop requires target_policy_version={} (requested {})",
                        CURRENT_DELETION_HANDOFF_POLICY_VERSION, target_policy_version
                    ),
                    vec!["supported_policy_version_transition".into()],
                    vec![format!("inspect `holon agent deletions --deletion-id {deletion_id}` read-only")],
                ));
            }
            if !proof_tx(&tx, agent)?
                .is_some_and(|p| p.incarnation == incarnation && p.settled && !p.purged)
            {
                return Ok(reject(
                    "missing_settlement_evidence",
                    format!(
                        "policy migration refused for job {deletion_id}: missing current execution settlement proof for incarnation {incarnation}"
                    ),
                    vec!["execution_settlement_proof".into()],
                    vec![format!("inspect `holon agent status {agent}` read-only")],
                ));
            }
            if let Err(error) = assert_execution_settled_tx(&tx, agent) {
                return Ok(reject(
                    "execution_not_settled",
                    format!("policy migration refused for job {deletion_id}: {error:#}"),
                    vec!["settled_execution_state".into()],
                    vec![format!("inspect `holon agent status {agent}` read-only")],
                ));
            }
            let plan = match plan_handoff_tx(&tx, &current_identity, &job, None, None) {
                Ok(plan) => plan,
                Err(error) => {
                    return Ok(reject(
                        "handoff_evidence_unresolved",
                        format!(
                            "policy migration refused for job {deletion_id}: workspace handoff preflight failed ({error:#})"
                        ),
                        vec![format!("{error:#}")],
                        vec![
                            format!("inspect `holon agent deletions --deletion-id {deletion_id}` and `holon workspace reconcile` read-only"),
                            "resolve missing or conflicting evidence before re-running policy migration preflight".into(),
                        ],
                    ));
                }
            };
            if is_reverify_5597_recovery_candidate(&job, &plan) {
                return Ok(reject(
                    "use_reverify_workspace_5597",
                    format!(
                        "policy migration refused for job {deletion_id}: job belongs to the #5597 legacy released_at occupancy recovery flow and must not bypass reverify-workspace"
                    ),
                    vec!["independent_5597_reverify_flow_required".into()],
                    vec![format!(
                        "holon agent delete {agent} --resolve reverify-workspace --expected-incarnation {incarnation} --deletion-id {deletion_id}"
                    )],
                ));
            }
            let effective_from_version = if is_migration_drift_repark {
                LEGACY_DELETION_HANDOFF_POLICY_VERSION
            } else {
                policy.policy_version
            };
            let token = policy_migration_evidence_digest(
                &current_identity,
                &job,
                job.updated_at,
                effective_from_version,
                target_policy_version,
                &plan,
            )?;
            Ok(DeletionPolicyMigrationPreflight {
                agent_id: agent.clone(),
                deletion_id: deletion_id.to_owned(),
                incarnation,
                identity_status: current_identity.status,
                job_status: job.status,
                job_phase: job.phase,
                current_policy_version: Some(policy.policy_version),
                target_policy_version,
                handed_off: false,
                eligible: true,
                reason_code: "eligible".into(),
                message: format!(
                    "job {deletion_id} is eligible for explicit handoff policy migration {} -> {} (will re-run Workspace under policy v{} without skipping phases)",
                    effective_from_version, target_policy_version, target_policy_version
                ),
                confirmation_token: Some(token.clone()),
                missing_evidence: Vec::new(),
                next_steps: vec![format!(
                    "holon agent delete {agent} --resolve migrate-handoff-policy --expected-incarnation {incarnation} --deletion-id {deletion_id} --reason \"<reason>\" --confirmation-token {token}"
                )],
            })
        })
    }

    /// Explicitly migrate a paused pre-handoff Workspace deletion job from an
    /// identifiable handoff policy version (`1`) to `2` after read-only
    /// preflight confirmation (#5602).
    pub(crate) fn migrate_handoff_policy(
        &self,
        identity: &AgentIdentityRecord,
        incarnation: u64,
        deletion_id: &str,
        expected_from_policy_version: u32,
        target_policy_version: u32,
        reason: &str,
        confirmation_token: &str,
        operator: &str,
    ) -> Result<(AgentDeletionJob, AgentDeletionAbandonCleanup)> {
        ensure!(
            identity.incarnation == incarnation
                && !operator.trim().is_empty()
                && !deletion_id.is_empty()
                && !reason.trim().is_empty()
                && !confirmation_token.trim().is_empty(),
            "missing or mismatched migrate_handoff_policy scope (requires non-empty reason and preflight confirmation_token)"
        );
        ensure!(
            matches!(
                expected_from_policy_version,
                LEGACY_DELETION_HANDOFF_POLICY_VERSION | CURRENT_DELETION_HANDOFF_POLICY_VERSION
            ) && target_policy_version == CURRENT_DELETION_HANDOFF_POLICY_VERSION,
            "migrate_handoff_policy only supports migrating policy_version {} -> {} (or re-verifying a {} drift re-park)",
            LEGACY_DELETION_HANDOFF_POLICY_VERSION,
            CURRENT_DELETION_HANDOFF_POLICY_VERSION,
            CURRENT_DELETION_HANDOFF_POLICY_VERSION
        );
        let db = self.runtime_db();
        let agent = &identity.agent_id;

        db.transaction(|tx| {
            let current_job = exact_job(tx, agent, deletion_id)?;

            // Idempotent replay for the exact same migration decision while
            // active (consumed, or Pending/Running/Completed).
            if let Some(previous) = &current_job.policy_migration {
                let receipt_active = previous.invalidated_at.is_none()
                    && (previous.consumed_at.is_some()
                        || !is_operator_stopped_status(current_job.status));
                if receipt_active {
                    if previous.incarnation == incarnation
                        && previous.from_policy_version == expected_from_policy_version
                        && previous.to_policy_version == target_policy_version
                        && previous.evidence_sha256 == confirmation_token
                    {
                        return Ok((current_job.clone(), cleanup_summary(tx, &current_job)?));
                    }
                    bail!(
                        "conflicting previous policy migration decision recorded for job {}",
                        current_job.deletion_id
                    );
                }
            }

            let current_identity = fenced_identity_tx(tx, agent, incarnation)?;
            ensure!(
                current_identity == *identity,
                "identity changed during policy migration"
            );
            ensure!(
                current_identity.status == AgentRegistryStatus::Deleting
                    && current_job.mode != AgentDeletionMode::CleanupRepair
                    && current_job.completed_at.is_none()
                    && is_operator_stopped_status(current_job.status)
                    && current_job.phase == AgentDeletionPhase::Workspace,
                "migrate_handoff_policy requires an incomplete Deleting non-repair job parked in needs_attention or quarantined at phase Workspace"
            );

            let Some(policy) = policy_tx(tx, &current_job)? else {
                bail!(
                    "unversioned_policy: job {} has no identifiable deletion_handoffs policy version; refusing migration",
                    current_job.deletion_id
                );
            };
            ensure!(
                policy.incarnation == incarnation,
                "policy_incarnation_mismatch: deletion_handoffs incarnation {} does not match {incarnation}",
                policy.incarnation
            );
            ensure!(
                !policy.handed_off && !policy.completed,
                "already_handed_off: job {} has already completed Workspace handoff; refusing migration",
                current_job.deletion_id
            );
            let is_migration_drift_repark =
                is_policy_migration_drift_repark(&current_job, incarnation, policy.policy_version);
            if is_migration_drift_repark {
                ensure!(
                    matches!(
                        expected_from_policy_version,
                        LEGACY_DELETION_HANDOFF_POLICY_VERSION
                            | CURRENT_DELETION_HANDOFF_POLICY_VERSION
                    ),
                    "policy_version_mismatch: job {} is parked on policy_migration_evidence_changed (policy v{})",
                    current_job.deletion_id,
                    policy.policy_version
                );
            } else {
                ensure!(
                    expected_from_policy_version == LEGACY_DELETION_HANDOFF_POLICY_VERSION
                        && policy.policy_version == expected_from_policy_version,
                    "policy_version_mismatch: job {} has policy_version {}, expected {}",
                    current_job.deletion_id,
                    policy.policy_version,
                    expected_from_policy_version
                );
            }
            let effective_from_version = LEGACY_DELETION_HANDOFF_POLICY_VERSION;
            ensure!(
                proof_tx(tx, agent)?
                    .is_some_and(|p| p.incarnation == incarnation && p.settled && !p.purged),
                "missing_settlement_evidence: missing current execution settlement proof for incarnation {incarnation}"
            );
            assert_execution_settled_tx(tx, agent)?;

            let plan = plan_handoff_tx(tx, &current_identity, &current_job, None, None).map_err(
                |error| {
                    anyhow::anyhow!(
                        "handoff_evidence_unresolved: policy migration preflight failed for job {} ({error:#})",
                        current_job.deletion_id
                    )
                },
            )?;
            ensure!(
                !is_reverify_5597_recovery_candidate(&current_job, &plan),
                "use_reverify_workspace_5597: job {} belongs to the #5597 legacy released_at recovery flow; use reverify-workspace instead of policy migration",
                current_job.deletion_id
            );

            let stop = current_job.updated_at;
            let live_digest = policy_migration_evidence_digest(
                &current_identity,
                &current_job,
                stop,
                effective_from_version,
                target_policy_version,
                &plan,
            )?;
            ensure!(
                live_digest == confirmation_token,
                "migration_evidence_changed: workspace or job evidence changed since read-only preflight; re-run preflight before confirming migration"
            );

            let now = Utc::now();
            let updated_handoff = tx.execute(
                "UPDATE deletion_handoffs
                 SET policy_version = ?2,
                     previous_policy_version = ?3,
                     migrated_at = ?4,
                     migrated_by = ?5,
                     migration_reason = ?6,
                     identity_status = 'pending',
                     identity_phase = 'workspace',
                     identity_blocker = NULL
                 WHERE deletion_id = ?1
                   AND agent_id = ?7
                   AND incarnation = ?8
                   AND policy_version = ?9
                   AND handed_off_at IS NULL
                   AND completed_at IS NULL",
                params![
                    deletion_id,
                    target_policy_version,
                    effective_from_version,
                    timestamp(now),
                    operator.trim(),
                    reason.trim(),
                    agent,
                    incarnation,
                    policy.policy_version,
                ],
            )?;
            ensure!(
                updated_handoff == 1,
                "migration_handoff_state_changed: deletion_handoffs row changed before migration commit"
            );

            let decision = DeletionPolicyMigrationDecision {
                incarnation,
                from_policy_version: effective_from_version,
                to_policy_version: target_policy_version,
                operator: operator.trim().to_owned(),
                reason: reason.trim().to_owned(),
                stopped_at: stop,
                migrated_at: now,
                evidence_sha256: live_digest,
                consumed_at: None,
                invalidated_at: None,
            };

            let mut next = current_job.clone();
            next.policy_migration = Some(decision.clone());
            next.workspace_conflict = None;
            next.status = AgentDeletionStatus::Pending;
            // Never skip Workspace; re-run Workspace handoff under the migrated policy.
            next.phase = AgentDeletionPhase::Workspace;
            next.failure_kind = None;
            next.required_input = None;
            next.last_error = None;
            next.next_attempt_at = None;
            next.updated_at = now;
            checkpoint_job_tx(tx, &next)?;

            append_audit_event_tx(
                tx,
                None,
                &AuditEvent::legacy(
                    "agent_deletion_policy_migrated",
                    json!({
                        "operator": decision.operator,
                        "reason": decision.reason,
                        "agent_id": agent,
                        "incarnation": incarnation,
                        "deletion_id": deletion_id,
                        "from_policy_version": effective_from_version,
                        "to_policy_version": target_policy_version,
                        "evidence_sha256": decision.evidence_sha256,
                        "migrated_at": now,
                        "attempts_preserved": next.attempts,
                        "reverified_after_drift": is_migration_drift_repark,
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
                    decision: "migrate_handoff_policy".into(),
                    operator: decision.operator.clone(),
                    decided_at: now,
                    execution_root_id: None,
                },
            )?;
            Ok((next, cleanup_summary(tx, &current_job)?))
        })
    }
}

fn is_policy_migration_drift_repark(
    job: &AgentDeletionJob,
    incarnation: u64,
    current_policy_version: u32,
) -> bool {
    current_policy_version == CURRENT_DELETION_HANDOFF_POLICY_VERSION
        && job.failure_kind == Some(AgentDeletionFailureKind::TerminalInvariant)
        && job.required_input == Some(AgentDeletionRequiredInput::OwnershipResolution)
        && job
            .workspace_conflict
            .as_ref()
            .is_some_and(|c| c.conflict_type == "policy_migration_evidence_changed")
        && job.policy_migration.as_ref().is_some_and(|m| {
            m.invalidated_at.is_some()
                && m.incarnation == incarnation
                && m.from_policy_version == LEGACY_DELETION_HANDOFF_POLICY_VERSION
                && m.to_policy_version == CURRENT_DELETION_HANDOFF_POLICY_VERSION
        })
}

fn is_reverify_5597_recovery_candidate(
    job: &AgentDeletionJob,
    plan: &super::handoff::HandoffPlan,
) -> bool {
    if plan.legacy_released_at_occupancy_ids.is_empty() {
        return false;
    }
    let legacy_retry_exhausted = job.failure_kind
        == Some(AgentDeletionFailureKind::RetryBudgetExhausted)
        && job.required_input == Some(AgentDeletionRequiredInput::AbandonDecision)
        && job
            .last_error
            .as_deref()
            .is_some_and(|err| err.contains("inconsistent workspace occupancy"));
    let occupancy_conflict = job.failure_kind == Some(AgentDeletionFailureKind::TerminalInvariant)
        && job.required_input == Some(AgentDeletionRequiredInput::OwnershipResolution)
        && job.workspace_conflict.as_ref().is_some_and(|c| {
            matches!(
                c.conflict_type.as_str(),
                "workspace_occupancy_conflict" | "workspace_reverify_evidence_changed"
            )
        });
    legacy_retry_exhausted || occupancy_conflict
}
