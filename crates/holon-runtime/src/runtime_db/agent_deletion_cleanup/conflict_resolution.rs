//! Audited retained-resource recovery for Workspace registration conflicts
//! (#5574) and Archive phase retry (#5575).
//!
//! Never rewrites ambiguous `execution_root_entries` rows and never mutates Git
//! or disk. Only proven references belonging to the stopped target are released
//! during handoff, and only when all remaining resources can be safely handed off.
use super::handoff::{
    check_live_execution_exit_for_deletion, classify_occupancy_released_at,
    conflict_evidence_digest, is_resolvable_root_conflict_type,
    plan_handoff_collecting_conflicts_tx, plan_handoff_tx, policy_migration_evidence_digest,
    policy_tx, reverify_evidence_digest, sync_handoff_identity_state_tx,
    CURRENT_DELETION_HANDOFF_POLICY_VERSION, LEGACY_DELETION_HANDOFF_POLICY_VERSION,
};
use super::*;
use crate::host::RuntimeHost;
use crate::runtime::worktree_evidence;
use crate::runtime_db::{
    evidence::{append_audit_event_tx, upsert_execution_root_entry_tx},
    repositories::{
        count_retained_lineage_children_tx, enum_string, timestamp, workspace_entries_on,
    },
    workspace_context::WorkspaceContextChange,
    ExecutionRootEntryRepository,
};
use crate::system::WorkspaceProjectionKind;
use crate::types::deletion_failure::{deletion_failure_message, mark_workspace_conflict};
use holon_domain::{
    AgentDeletionAbandonCleanup, AgentDeletionFailureKind, AgentDeletionMode,
    AgentDeletionRequiredInput, AuditEvent, DeletionPolicyMigrationDecision,
    DeletionPolicyMigrationPreflight, ForceDeleteRecoveryDecisionSummary,
    RetainedConflictRootDecision, WorkspaceConflictDiagnostic, WorkspaceEntry,
    WorkspaceOccupancyRecord, WorkspaceReverifyDecision, WorktreeProvenance,
};
use rusqlite::Connection;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub(crate) const UNVERSIONED_MISSING_WORKTREE_CONFLICT_TYPE: &str = "unversioned_missing_worktree";
pub(crate) const UNVERSIONED_MISSING_WORKTREE_AMBIGUOUS_CONFLICT_TYPE: &str =
    "unversioned_missing_worktree_ambiguous";
pub(crate) const UNVERSIONED_MISSING_WORKTREE_UNRESOLVED_CONFLICT_TYPE: &str =
    "unversioned_missing_worktree_unresolved";
pub(crate) const UNVERSIONED_MISSING_WORKTREE_ERROR_PREFIX: &str =
    "missing worktree without a verified removal intent; review its registration by ID";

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
        // only while that root's decision is still active:
        // - already consumed, OR
        // - job is actively Pending/Running/Completed, OR
        // - job is still parked in a multi-root sequence advancing to a DIFFERENT
        //   active workspace conflict root (#5843).
        // Never silently re-return a re-parked job whose active conflict is the
        // same root with an unconsumed receipt.
        let matching_previous = job
            .workspace_conflict_resolutions_iter()
            .find(|r| {
                r.invalidated_at.is_none()
                    && r.execution_root_id == execution_root_id
                    && (r.consumed_at.is_some()
                        || !is_operator_stopped_status(job.status)
                        || job
                            .workspace_conflict
                            .as_ref()
                            .and_then(|c| c.execution_root_id.as_deref())
                            != Some(execution_root_id))
            })
            .cloned();
        if let Some(previous) = matching_previous {
            if previous.incarnation == incarnation {
                let report = db.transaction(|tx| cleanup_summary(tx, &job))?;
                return Ok((job, report));
            }
            bail!(
                "conflicting previous retained-conflict decision recorded for root {} (incarnation {}); inspect job {} before retrying",
                previous.execution_root_id,
                previous.incarnation,
                job.deletion_id
            );
        }
        // Reject if the job already moved past Workspace or has a conflicting
        // active single-root decision while not parked on a new conflict root.
        if !is_operator_stopped_status(job.status) {
            if let Some(previous) = job
                .workspace_conflict_resolutions_iter()
                .find(|r| r.invalidated_at.is_none())
            {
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
        check_live_execution_exit_for_deletion(
            &self.live_execution_observations(),
            agent,
            incarnation,
            deletion_id,
        )?;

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
                     do not repeatedly retry retain-conflicting-root for {execution_root_id} until registration evidence is restored/verified"
                );
            }

            let prior_approved: Vec<&RetainedConflictRootDecision> = current_job
                .workspace_conflict_resolutions_iter()
                .filter(|r| {
                    r.incarnation == incarnation
                        && r.consumed_at.is_none()
                        && r.invalidated_at.is_none()
                        && r.execution_root_id != execution_root_id
                })
                .collect();
            let pending_isolation = BTreeSet::from([execution_root_id.to_owned()]);

            let policy_version = policy_tx(tx, &current_job)?
                .map(|p| p.policy_version)
                .unwrap_or(CURRENT_DELETION_HANDOFF_POLICY_VERSION);

            // Validate full handoff isolating previously approved roots plus this
            // root. Non-resolvable blockers (undecodable rows, occupancy
            // conflicts, unproven occupancy incarnations, drifted prior receipts)
            // fail closed immediately with deduplicated missing-evidence details
            // and keep the job parked untouched.
            let (plan, remaining_conflicts) = plan_handoff_collecting_conflicts_tx(
                tx,
                &current_identity,
                &current_job,
                policy_version,
                &prior_approved,
                &pending_isolation,
            )
            .map_err(|error| {
                let detail = deletion_failure_message(&error);
                anyhow::anyhow!(
                    "cannot safely separate root {execution_root_id} while remaining evidence is unresolved ({detail}); \
                     read-only checks: run `holon agent status {agent}` and `holon workspace reconcile`; \
                     resolve missing or unresolvable evidence before re-verifying original job {deletion_id} (do not repeatedly retry {execution_root_id})"
                )
            })?;

            let Some(isolated) = plan
                .isolated_conflict_rows
                .iter()
                .find(|row| row.raw.col_id == execution_root_id)
            else {
                bail!(
                    "root {execution_root_id} is not an active registration conflict for job {deletion_id}; \
                     existing healthy registrations must use normal handoff, quarantine-worktree, or resume-workspace"
                );
            };

            if let Some(unresolvable) = remaining_conflicts
                .iter()
                .find(|c| {
                    !is_resolvable_root_conflict_type(&c.diagnostic.conflict_type)
                        || c.diagnostic.execution_root_id.is_none()
                })
            {
                bail!(
                    "cannot safely separate root {execution_root_id} while remaining evidence is unresolved ({}); \
                     read-only checks: run `holon agent status {agent}` and `holon workspace reconcile`; \
                     resolve missing or unresolvable evidence before re-verifying original job {deletion_id} (do not repeatedly retry {execution_root_id})",
                    unresolvable.message
                );
            }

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
            next.record_workspace_conflict_resolution(decision.clone());
            let next_conflict_root_id = remaining_conflicts
                .first()
                .and_then(|c| c.diagnostic.execution_root_id.clone());
            if let Some(next_conflict) = remaining_conflicts.first() {
                // Additional decodable root conflicts remain: record this root's
                // approved retention receipt, keep the job parked in its current
                // stopped status, and advance `workspace_conflict` to the next
                // unresolved root so the operator can resolve each root in turn
                // without editing the DB (#5843).
                next.workspace_conflict = Some(next_conflict.diagnostic.clone());
                next.last_error = Some(next_conflict.message.clone());
                if let Some(quarantine) = &mut next.quarantine {
                    quarantine.reason = next_conflict.message.clone();
                    quarantine.next_action = next_conflict.diagnostic.next_step.clone();
                }
                next.updated_at = now;
            } else {
                next.workspace_conflict = None;
                next.status = AgentDeletionStatus::Pending;
                next.failure_kind = None;
                next.required_input = None;
                next.last_error = None;
                next.next_attempt_at = None;
                next.attempts = 0;
                next.updated_at = now;
            }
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
                        "remaining_conflict_count": remaining_conflicts.len(),
                        "next_conflict_root_id": next_conflict_root_id,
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

        let has_versioned_policy = db.with_read(|connection| {
            let tx = connection.unchecked_transaction()?;
            let current_job = exact_job(&tx, agent, deletion_id)?;
            Ok(policy_tx(&tx, &current_job)?.is_some())
        })?;
        check_live_execution_exit_for_deletion(
            &self.live_execution_observations(),
            agent,
            incarnation,
            deletion_id,
        )?;
        if !has_versioned_policy {
            return self.reverify_unversioned_missing_worktree(
                identity,
                incarnation,
                deletion_id,
                operator,
            );
        }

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
            let is_execution_exit_unknown_class = current_job.failure_kind
                == Some(AgentDeletionFailureKind::TerminalInvariant)
                && current_job.required_input
                    == Some(AgentDeletionRequiredInput::OwnershipResolution)
                && current_job
                    .workspace_conflict
                    .as_ref()
                    .is_some_and(|c| c.conflict_type == "execution_exit_unknown");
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
                    || is_execution_exit_unknown_class
                    || is_reverify_drift_repark_class,
                "job {} is not eligible for reverify_workspace (requires Workspace needs_attention in legacy RetryBudgetExhausted/AbandonDecision occupancy class, TerminalInvariant/OwnershipResolution workspace_occupancy_conflict or execution_exit_unknown class, or an invalidated workspace_reverify_evidence_changed re-park); \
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

            // Run full target-scoped handoff preflight with no conflict isolation
            // or exemptions. Any real root conflict, undecodable target evidence,
            // or (for v1) real occupancy mismatch rejects here and leaves the
            // original job parked untouched.
            let empty_pending = BTreeSet::new();
            let plan = plan_handoff_tx(
                tx,
                &current_identity,
                &current_job,
                policy.policy_version,
                &[],
                &empty_pending,
            )
                .map_err(|error| {
                    let detail = deletion_failure_message(&error);
                    anyhow::anyhow!(
                        "reverify_workspace preflight failed for job {} ({detail}); \
                         inspect read-only (`holon agent deletions --deletion-id {deletion_id}`, `holon agent status {agent}`, `holon workspace reconcile`)",
                        current_job.deletion_id
                    )
                })?;

            // For legacy v1 #5597 occupancy classes (and drift re-parks originating
            // from them), positively reconstruct the legacy released_at format
            // false-positive from persisted occupancy evidence; never rely on
            // last_error alone. Under policy v2 (#5843), jobs blocked solely by
            // old occupancy or #5836 `execution_exit_unknown` may proceed once
            // target exit, settlement, and effective revocation preflight pass.
            let requires_legacy_occupancy_reconstruction =
                policy.policy_version == LEGACY_DELETION_HANDOFF_POLICY_VERSION
                    && (is_legacy_retry_exhausted_class
                        || is_marked_occupancy_conflict_class
                        || (is_reverify_drift_repark_class
                            && current_job
                                .workspace_reverify
                                .as_ref()
                                .is_some_and(|r| !r.legacy_occupancy_ids.is_empty())));
            if requires_legacy_occupancy_reconstruction {
                ensure!(
                    !plan.legacy_released_at_occupancy_ids.is_empty(),
                    "cannot reconstruct legacy released_at format false-positive for job {}: \
                     no persisted workspace_occupancies row for agent {agent} uses the legacy full-precision UTC format; \
                     refusing unconditional retry",
                    current_job.deletion_id
                );
            }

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
            if let Err(error) = check_live_execution_exit_for_deletion(
                &self.live_execution_observations(),
                agent,
                incarnation,
                deletion_id,
            ) {
                let detail = deletion_failure_message(&error);
                return Ok(reject(
                    "execution_exit_unknown",
                    format!("policy migration refused for job {deletion_id}: {detail}"),
                    vec!["confirmed_execution_exit".into()],
                    vec![format!(
                        "inspect `holon agent status {agent}` and confirm live execution exit read-only"
                    )],
                ));
            }
            if let Err(error) = assert_execution_settled_tx(&tx, agent) {
                let detail = deletion_failure_message(&error);
                return Ok(reject(
                    "execution_not_settled",
                    format!("policy migration refused for job {deletion_id}: {detail}"),
                    vec!["settled_execution_state".into()],
                    vec![format!("inspect `holon agent status {agent}` read-only")],
                ));
            }
            let empty_pending = BTreeSet::new();
            if policy.policy_version == LEGACY_DELETION_HANDOFF_POLICY_VERSION {
                if let Ok(v1_plan) = plan_handoff_tx(
                    &tx,
                    &current_identity,
                    &job,
                    LEGACY_DELETION_HANDOFF_POLICY_VERSION,
                    &[],
                    &empty_pending,
                ) {
                    if is_reverify_5597_recovery_candidate(&job, &v1_plan) {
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
                }
            }
            let plan = match plan_handoff_tx(
                &tx,
                &current_identity,
                &job,
                target_policy_version,
                &[],
                &empty_pending,
            ) {
                Ok(plan) => plan,
                Err(error) => {
                    let detail = deletion_failure_message(&error);
                    return Ok(reject(
                        "handoff_evidence_unresolved",
                        format!(
                            "policy migration refused for job {deletion_id}: workspace handoff preflight failed ({detail})"
                        ),
                        vec![detail],
                        vec![
                            format!("inspect `holon agent deletions --deletion-id {deletion_id}` and `holon workspace reconcile` read-only"),
                            "resolve missing or conflicting evidence before re-running policy migration preflight".into(),
                        ],
                    ));
                }
            };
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
            check_live_execution_exit_for_deletion(
                &self.live_execution_observations(),
                agent,
                incarnation,
                deletion_id,
            )?;
            assert_execution_settled_tx(tx, agent)?;

            let empty_pending = BTreeSet::new();
            if policy.policy_version == LEGACY_DELETION_HANDOFF_POLICY_VERSION {
                if let Ok(v1_plan) = plan_handoff_tx(
                    tx,
                    &current_identity,
                    &current_job,
                    LEGACY_DELETION_HANDOFF_POLICY_VERSION,
                    &[],
                    &empty_pending,
                ) {
                    ensure!(
                        !is_reverify_5597_recovery_candidate(&current_job, &v1_plan),
                        "use_reverify_workspace_5597: job {} belongs to the #5597 legacy released_at recovery flow; use reverify-workspace instead of policy migration",
                        current_job.deletion_id
                    );
                }
            }
            let plan = plan_handoff_tx(
                tx,
                &current_identity,
                &current_job,
                target_policy_version,
                &[],
                &empty_pending,
            )
                .map_err(|error| {
                    let detail = deletion_failure_message(&error);
                    anyhow::anyhow!(
                        "handoff_evidence_unresolved: policy migration preflight failed for job {} ({detail})",
                        current_job.deletion_id
                    )
                })?;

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

pub(crate) struct ProvenDeletingProjection {
    pub(crate) agent_id: String,
    pub(crate) incarnation: u64,
    pub(crate) deletion_id: String,
}

struct UnversionedWorkspaceEvidence {
    workspace: WorkspaceEntry,
    root: ExecutionRootEntry,
    digest: String,
}

impl UnversionedWorkspaceEvidence {
    fn inspect(&self) -> Result<()> {
        worktree_evidence::require_double_absent(&self.workspace, &self.root)
            .context("cannot confirm missing worktree absence on disk and in fresh Git inventory")
    }
}

fn is_unversioned_missing_worktree_job(job: &AgentDeletionJob) -> bool {
    job.mode == AgentDeletionMode::Delete
        && job.force_delete_audit.is_none()
        && job.completed_at.is_none()
        && job.status == AgentDeletionStatus::NeedsAttention
        && job.phase == AgentDeletionPhase::Workspace
        && job.failure_kind == Some(AgentDeletionFailureKind::TerminalInvariant)
        && job.required_input == Some(AgentDeletionRequiredInput::OwnershipResolution)
}

fn is_unversioned_missing_worktree_stop(job: &AgentDeletionJob, incarnation: u64) -> bool {
    if !is_unversioned_missing_worktree_job(job) {
        return false;
    }
    let original_missing = job
        .workspace_conflict
        .as_ref()
        .is_some_and(|c| c.conflict_type == UNVERSIONED_MISSING_WORKTREE_CONFLICT_TYPE)
        || (job.workspace_conflict.is_none()
            && job.last_error.as_deref().is_some_and(|err| {
                err.contains("missing worktree without a verified removal intent")
            }));
    let drift_repark = job
        .workspace_conflict
        .as_ref()
        .is_some_and(|c| c.conflict_type == "workspace_reverify_evidence_changed")
        && job.workspace_reverify.as_ref().is_some_and(|r| {
            r.invalidated_at.is_some()
                && r.incarnation == incarnation
                && r.legacy_occupancy_ids.is_empty()
        });
    original_missing || drift_repark
}

fn is_root_owned_by_unversioned_job(
    root: &ExecutionRootEntry,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
) -> bool {
    if root.root_kind != WorkspaceProjectionKind::GitWorktreeRoot
        || root.created_at < identity.created_at
        || root.created_at > job.created_at
        || !root
            .removed_at
            .is_none_or(|removed_at| removed_at >= job.created_at)
    {
        return false;
    }
    let Some(tree) = root.worktree.as_ref() else {
        return false;
    };
    tree.provenance == WorktreeProvenance::RuntimeCreated
        && tree.registered_by_agent_id.as_deref() == Some(identity.agent_id.as_str())
        && tree
            .registered_by_incarnation
            .is_none_or(|inc| inc == identity.incarnation)
        && !tree
            .authorized_agent_ids
            .iter()
            .any(|id| id != &identity.agent_id)
        && tree.removal_intent.is_none()
        && !worktree_evidence::has_legacy_removal_intent(tree)
        && worktree_evidence::has_registered_repository_identity(root)
}

fn path_matches_or_nested(candidate: &std::path::Path, root_path: &std::path::Path) -> bool {
    candidate == root_path || candidate.starts_with(root_path)
}

fn state_references_root(state: &AgentState, root: &ExecutionRootEntry) -> bool {
    state.active_workspace_entry.as_ref().is_some_and(|entry| {
        entry.execution_root_id == root.execution_root_id
            || entry.execution_root == root.filesystem_path
    }) || state.worktree_session.as_ref().is_some_and(|session| {
        path_matches_or_nested(&session.worktree_path, &root.filesystem_path)
    })
}

fn validate_passive_state_projection_match(
    state: &AgentState,
    agent_id: &str,
    root: &ExecutionRootEntry,
) -> Result<()> {
    ensure!(
        state.id == agent_id
            && state.current_run_id.is_none()
            && state.current_turn_id.is_none()
            && state.current_execution_binding.is_none(),
        "deleting holder agent state is not inactive"
    );
    if let Some(projection) = &state.active_workspace_entry {
        if projection.execution_root_id == root.execution_root_id
            || projection.execution_root == root.filesystem_path
        {
            ensure!(
                projection.execution_root_id == root.execution_root_id
                    && projection.workspace_id == root.workspace_id
                    && projection.execution_root == root.filesystem_path
                    && projection.projection_kind == root.root_kind,
                "deleting holder projection does not match registered execution root"
            );
        }
    }
    Ok(())
}

fn assert_unversioned_execution_quiescent_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: u64,
) -> Result<()> {
    ensure!(
        proof_tx(tx, agent)?
            .is_some_and(|p| p.incarnation == incarnation && p.settled && !p.purged),
        "missing current execution settlement proof for incarnation {incarnation}"
    );
    assert_execution_settled_tx(tx, agent)?;
    ensure!(
        !exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id = ?1 AND status = 'interjected')",
            agent
        )?,
        "unsettled deletion execution in queue_entries (interjected)"
    );
    if let Some(state) = payloads::<AgentState>(tx, "agent_states", agent)?.pop() {
        ensure!(
            state.id == agent
                && state.current_run_id.is_none()
                && state.current_turn_id.is_none()
                && state.current_execution_binding.is_none(),
            "deleting agent state still has active execution binding"
        );
    }
    Ok(())
}

fn nonterminal_tasks_reference_root_on(
    connection: &Connection,
    root: &ExecutionRootEntry,
) -> Result<bool> {
    let path = root
        .filesystem_path
        .to_str()
        .context("non-UTF-8 worktree path")?;
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks
         WHERE status NOT IN ('completed','failed','cancelled')
           AND (
             json_extract(payload_json, '$.detail.execution_root_id') = ?1
             OR json_extract(payload_json, '$.detail.workdir') = ?2
             OR instr(json_extract(payload_json, '$.detail.workdir'), ?2 || '/') = 1
             OR json_extract(payload_json, '$.detail.worktree.registration.execution_root_id') = ?1
             OR json_extract(payload_json, '$.detail.worktree.worktree_path') = ?2
             OR instr(json_extract(payload_json, '$.detail.worktree.worktree_path'), ?2 || '/') = 1
           ))",
        params![root.execution_root_id, path],
        |row| row.get(0),
    )?)
}

fn agent_states_referencing_root_on(
    connection: &Connection,
    root: &ExecutionRootEntry,
) -> Result<Vec<String>> {
    let path = root
        .filesystem_path
        .to_str()
        .context("non-UTF-8 worktree path")?;
    let mut stmt = connection.prepare(
        "SELECT agent_id FROM agent_states
         WHERE json_extract(payload_json, '$.active_workspace_entry.execution_root_id') = ?1
            OR json_extract(payload_json, '$.active_workspace_entry.execution_root') = ?2
            OR json_extract(payload_json, '$.worktree_session.worktree_path') = ?2
            OR instr(json_extract(payload_json, '$.worktree_session.worktree_path'), ?2 || '/') = 1
         ORDER BY agent_id",
    )?;
    let rows = stmt
        .query_map(params![root.execution_root_id, path], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(rows)
}

fn decode_checked_root_row(
    col_id: &str,
    col_workspace_id: &str,
    col_path: &str,
    col_root_kind: &str,
    col_removed_at: Option<&str>,
    payload_json: &str,
) -> Result<ExecutionRootEntry> {
    let root = decode_execution_root_entry_payload(payload_json)?;
    let expected_kind = enum_string(&root.root_kind)?;
    let expected_path = root
        .filesystem_path
        .to_str()
        .context("non-UTF-8 worktree path")?;
    ensure!(
        root.execution_root_id == col_id
            && root.workspace_id == col_workspace_id
            && expected_path == col_path
            && expected_kind == col_root_kind
            && root.removed_at.is_some() == col_removed_at.is_some(),
        "inconsistent execution_root_entries row for {col_id}"
    );
    Ok(root)
}

pub(crate) fn build_unversioned_missing_worktree_diagnostic(
    agent_id: &str,
    incarnation: u64,
    deletion_id: &str,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
    path_present_on_disk: bool,
) -> WorkspaceConflictDiagnostic {
    let ws = &workspace.workspace_id;
    let root_id = &root.execution_root_id;
    let path = root.filesystem_path.display();
    let next_step = if root.removed_at.is_some() {
        format!(
            "workspace {ws} root {root_id} ({path}) is already archived; verify read-only (`holon workspace reconcile {ws}`) \
             and recover the original job with: holon agent delete {agent_id} --resolve reverify-workspace \
             --expected-incarnation {incarnation} --deletion-id {deletion_id}"
        )
    } else if path_present_on_disk {
        format!(
            "workspace {ws} root {root_id} ({path}) reappeared on disk; inspect the path and \
             `git -C {} worktree list --porcelain` read-only — do not archive or remove while present",
            workspace.workspace_anchor.display()
        )
    } else {
        format!(
            "workspace {ws} root {root_id} ({path}) is missing without a verified removal intent; \
             verify read-only with `holon workspace reconcile {ws}` (optionally archive with `holon workspace reconcile {ws} --apply`), \
             then recover the original job with: holon agent delete {agent_id} --resolve reverify-workspace \
             --expected-incarnation {incarnation} --deletion-id {deletion_id}"
        )
    };
    WorkspaceConflictDiagnostic {
        conflict_type: UNVERSIONED_MISSING_WORKTREE_CONFLICT_TYPE.into(),
        execution_root_id: Some(root_id.clone()),
        payload_execution_root_id: None,
        next_step,
    }
}

/// Pure read-only diagnostic enrichment for historical unversioned Workspace
/// missing-worktree stops whose persisted job predates structured
/// `workspace_conflict` recording. Never writes, wakes, or runs Git.
pub(crate) fn enrich_unversioned_workspace_diagnostic_on(
    connection: &Connection,
    job: &mut AgentDeletionJob,
) {
    if job.workspace_conflict.is_some()
        || !is_unversioned_missing_worktree_job(job)
        || !job
            .last_error
            .as_deref()
            .is_some_and(|err| err.contains("missing worktree without a verified removal intent"))
    {
        return;
    }
    let has_handoff: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM deletion_handoffs WHERE deletion_id = ?1)",
            [&job.deletion_id],
            |r| r.get(0),
        )
        .unwrap_or(true);
    if has_handoff {
        return;
    }
    let Ok(Some(identity_json)) = connection
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&job.agent_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
    else {
        return;
    };
    let Ok(identity) = serde_json::from_str::<AgentIdentityRecord>(&identity_json) else {
        return;
    };
    if identity.status != AgentRegistryStatus::Deleting || identity.created_at > job.created_at {
        return;
    }
    let Ok(workspaces) = workspace_entries_on(connection) else {
        return;
    };
    let Ok(mut stmt) = connection.prepare(
        "SELECT execution_root_id, workspace_id, filesystem_path, root_kind, removed_at, payload_json
         FROM execution_root_entries
         ORDER BY created_at ASC, execution_root_id ASC",
    ) else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, String>(5)?,
        ))
    }) else {
        return;
    };
    let mut all_owned = Vec::new();
    for row in rows.flatten() {
        let (col_id, col_ws, col_path, col_kind, col_removed, payload) = row;
        let Ok(root) = decode_checked_root_row(
            &col_id,
            &col_ws,
            &col_path,
            &col_kind,
            col_removed.as_deref(),
            &payload,
        ) else {
            continue;
        };
        if !is_root_owned_by_unversioned_job(&root, &identity, job) {
            continue;
        }
        let Some(ws) = workspaces.iter().find(|ws| {
            ws.workspace_id == root.workspace_id
                && ws.workspace_kind.as_deref() != Some("agent_home")
        }) else {
            continue;
        };
        all_owned.push((ws.clone(), root));
    }

    let missing_or_archived: Vec<&(WorkspaceEntry, ExecutionRootEntry)> = all_owned
        .iter()
        .filter(|(_, root)| {
            root.removed_at.is_some() || matches!(worktree_evidence::path_is_absent(root), Ok(true))
        })
        .collect();

    job.workspace_conflict = Some(if missing_or_archived.len() == 1 {
        let (ws, root) = missing_or_archived[0];
        let present = root.removed_at.is_none()
            && matches!(worktree_evidence::path_is_absent(root), Ok(false));
        build_unversioned_missing_worktree_diagnostic(
            &job.agent_id,
            identity.incarnation,
            &job.deletion_id,
            ws,
            root,
            present,
        )
    } else if missing_or_archived.len() > 1 {
        WorkspaceConflictDiagnostic {
            conflict_type: UNVERSIONED_MISSING_WORKTREE_AMBIGUOUS_CONFLICT_TYPE.into(),
            execution_root_id: None,
            payload_execution_root_id: None,
            next_step: format!(
                "multiple candidate missing/archived worktree registrations ({}) exist for agent {} (incarnation {}, job {}); \
                 inspect registrations read-only with `holon workspace reconcile <workspace_id>` — candidate root ID is not guessed",
                missing_or_archived.len(),
                job.agent_id,
                identity.incarnation,
                job.deletion_id
            ),
        }
    } else if all_owned.len() == 1 {
        let (ws, root) = &all_owned[0];
        build_unversioned_missing_worktree_diagnostic(
            &job.agent_id,
            identity.incarnation,
            &job.deletion_id,
            ws,
            root,
            true,
        )
    } else if all_owned.len() > 1 {
        WorkspaceConflictDiagnostic {
            conflict_type: UNVERSIONED_MISSING_WORKTREE_AMBIGUOUS_CONFLICT_TYPE.into(),
            execution_root_id: None,
            payload_execution_root_id: None,
            next_step: format!(
                "multiple candidate worktree registrations ({}) exist for agent {} (incarnation {}, job {}); \
                 inspect registrations read-only with `holon workspace reconcile <workspace_id>` — candidate root ID is not guessed",
                all_owned.len(),
                job.agent_id,
                identity.incarnation,
                job.deletion_id
            ),
        }
    } else {
        WorkspaceConflictDiagnostic {
            conflict_type: UNVERSIONED_MISSING_WORKTREE_UNRESOLVED_CONFLICT_TYPE.into(),
            execution_root_id: None,
            payload_execution_root_id: None,
            next_step: format!(
                "could not uniquely reconstruct the missing worktree registration for agent {} (incarnation {}, job {}); \
                 inspect workspace registrations and `git worktree list --porcelain` read-only",
                job.agent_id, identity.incarnation, job.deletion_id
            ),
        }
    });
}

fn read_only_table_exists_on(connection: &Connection, table: &str) -> bool {
    connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .ok()
        .flatten()
        .is_some()
}

enum ReadOnlyProofState {
    Missing,
    Corrupt,
    Present(super::CleanupProof),
}

fn read_only_cleanup_proof_on(connection: &Connection, agent_id: &str) -> ReadOnlyProofState {
    let Ok(Some(raw)) = connection
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [super::proof_key(agent_id)],
            |row| row.get::<_, String>(0),
        )
        .optional()
    else {
        return ReadOnlyProofState::Missing;
    };
    match serde_json::from_str::<super::CleanupProof>(&raw) {
        Ok(proof) => ReadOnlyProofState::Present(proof),
        Err(_) => ReadOnlyProofState::Corrupt,
    }
}

fn read_only_proof_blocks_repair(
    proof: &ReadOnlyProofState,
    expected_incarnation: Option<u64>,
    phase: AgentDeletionPhase,
    handoff_settled: bool,
) -> bool {
    match proof {
        ReadOnlyProofState::Missing => false,
        ReadOnlyProofState::Corrupt => true,
        ReadOnlyProofState::Present(p) => {
            if expected_incarnation.is_some_and(|inc| p.incarnation != inc) {
                return phase > AgentDeletionPhase::Quiesce || handoff_settled;
            }
            if p.purged && !p.settled {
                return true;
            }
            if p.purge_started && !p.purged {
                return phase != AgentDeletionPhase::Index;
            }
            if p.settled && !p.purged {
                return phase > AgentDeletionPhase::Index
                    || (phase <= AgentDeletionPhase::Quiesce && handoff_settled);
            }
            if p.settled && p.purged && p.purge_started {
                return true;
            }
            false
        }
    }
}

fn read_only_handoff_settled_on(connection: &Connection, job: &AgentDeletionJob) -> bool {
    if job.phase > AgentDeletionPhase::Workspace {
        if !read_only_table_exists_on(connection, "deletion_handoffs") {
            return true;
        }
        let handed_off: Option<Option<String>> = connection
            .query_row(
                "SELECT handed_off_at FROM deletion_handoffs WHERE deletion_id = ?1",
                [job.deletion_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten();
        return !matches!(handed_off, Some(None));
    }
    if !read_only_table_exists_on(connection, "deletion_handoffs") {
        return false;
    }
    let handed_off: Option<Option<String>> = connection
        .query_row(
            "SELECT handed_off_at FROM deletion_handoffs WHERE deletion_id = ?1",
            [job.deletion_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    matches!(handed_off, Some(Some(_)))
}

fn read_only_has_residual_work_on(connection: &Connection, agent_id: &str) -> bool {
    let active_tasks: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE owner_agent_id = ?1 AND status IN ('queued','running','cancelling','interrupted')",
            [agent_id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if active_tasks > 0 {
        return true;
    }
    let queue_table = if read_only_table_exists_on(connection, "queue_entries_v2") {
        "queue_entries_v2"
    } else if read_only_table_exists_on(connection, "queue_entries") {
        "queue_entries"
    } else {
        return false;
    };
    let active_queue: i64 = connection
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM {queue_table} WHERE agent_id = ?1 AND status IN ('queued','dequeued','interjected','interrupted')"
            ),
            [agent_id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    active_queue > 0
}

/// Pure read-only reconciliation so list, single-record detail, and per-agent
/// status never advertise a `required_input` that control-plane admission
/// rejects (including historical rows persisted before this fix). Never writes.
pub(crate) fn reconcile_stopped_job_required_input_on(
    connection: &Connection,
    job: &mut AgentDeletionJob,
) {
    if !matches!(
        job.status,
        AgentDeletionStatus::NeedsAttention | AgentDeletionStatus::Quarantined
    ) {
        return;
    }
    let identity: Option<AgentIdentityRecord> = connection
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&job.agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok());
    let identity_status = identity.as_ref().map(|id| id.status);
    let expected_incarnation = identity.as_ref().map(|id| id.incarnation);

    if job.mode == AgentDeletionMode::CleanupRepair
        || identity_status == Some(AgentRegistryStatus::Deleted)
    {
        if matches!(
            job.required_input,
            Some(
                AgentDeletionRequiredInput::RetryQuarantined
                    | AgentDeletionRequiredInput::RepairReconcile
                    | AgentDeletionRequiredInput::AbandonDecision
            )
        ) {
            job.required_input = Some(AgentDeletionRequiredInput::ManualIntervention);
        }
        return;
    }

    if job.status != AgentDeletionStatus::NeedsAttention {
        return;
    }

    let proof = read_only_cleanup_proof_on(connection, &job.agent_id);
    let private_history_cleanup_started = matches!(
        &proof,
        ReadOnlyProofState::Present(p) if p.purge_started || p.purged
    );
    let irreversible =
        job.phase.is_irreversible_cleanup_started() || private_history_cleanup_started;
    let handoff_settled = read_only_handoff_settled_on(connection, job);
    let proof_blocks_repair =
        read_only_proof_blocks_repair(&proof, expected_incarnation, job.phase, handoff_settled);
    let repairable_in_db = handoff_settled
        && !proof_blocks_repair
        && !read_only_has_residual_work_on(connection, &job.agent_id);

    match job.required_input {
        Some(AgentDeletionRequiredInput::RetryQuarantined) => {
            job.required_input = Some(
                if !irreversible && identity_status == Some(AgentRegistryStatus::Deleting) {
                    AgentDeletionRequiredInput::AbandonDecision
                } else if repairable_in_db {
                    AgentDeletionRequiredInput::RepairReconcile
                } else {
                    AgentDeletionRequiredInput::ManualIntervention
                },
            );
        }
        Some(AgentDeletionRequiredInput::RepairReconcile) if !repairable_in_db => {
            job.required_input = Some(
                if !irreversible
                    && job.failure_kind == Some(AgentDeletionFailureKind::RetryBudgetExhausted)
                    && identity_status == Some(AgentRegistryStatus::Deleting)
                {
                    AgentDeletionRequiredInput::AbandonDecision
                } else {
                    AgentDeletionRequiredInput::ManualIntervention
                },
            );
        }
        Some(AgentDeletionRequiredInput::AbandonDecision) if irreversible => {
            job.required_input = Some(if repairable_in_db {
                AgentDeletionRequiredInput::RepairReconcile
            } else {
                AgentDeletionRequiredInput::ManualIntervention
            });
        }
        _ => {}
    }
}

pub(crate) fn enrich_deletion_job_diagnostics_on(
    connection: &Connection,
    job: &mut AgentDeletionJob,
) {
    enrich_unversioned_workspace_diagnostic_on(connection, job);
    reconcile_stopped_job_required_input_on(connection, job);
}

pub(crate) fn enrich_deletion_job_diagnostics(
    db: &crate::runtime_db::RuntimeDb,
    job: &mut AgentDeletionJob,
) {
    let needs_workspace =
        job.workspace_conflict.is_none() && is_unversioned_missing_worktree_job(job);
    let needs_required_input = matches!(
        job.status,
        AgentDeletionStatus::NeedsAttention | AgentDeletionStatus::Quarantined
    );
    if !needs_workspace && !needs_required_input {
        return;
    }
    let _ = db.with_read(|connection| {
        enrich_deletion_job_diagnostics_on(connection, job);
        Ok(())
    });
}

pub(crate) fn enrich_deletion_jobs_diagnostics(
    db: &crate::runtime_db::RuntimeDb,
    jobs: &mut [AgentDeletionJob],
) {
    if jobs.is_empty() {
        return;
    }
    let _ = db.with_read(|connection| {
        for job in jobs {
            enrich_deletion_job_diagnostics_on(connection, job);
        }
        Ok(())
    });
}

fn collect_unversioned_workspace_evidence_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
    stop: DateTime<Utc>,
    expected_root_id: Option<&str>,
) -> Result<UnversionedWorkspaceEvidence> {
    let agent = &identity.agent_id;
    let incarnation = identity.incarnation;
    let current_identity = fenced_identity_tx(tx, agent, incarnation)?;
    ensure!(
        current_identity == *identity
            && current_identity.status == AgentRegistryStatus::Deleting
            && current_identity.created_at <= job.created_at
            && job.created_at <= stop
            && stop <= Utc::now(),
        "requires original Deleting incarnation for unversioned Workspace recovery"
    );
    ensure!(
        job.mode == AgentDeletionMode::Delete
            && job.force_delete_audit.is_none()
            && job.completed_at.is_none()
            && job.phase == AgentDeletionPhase::Workspace,
        "requires an incomplete normal deletion job at phase Workspace"
    );
    ensure!(
        policy_tx(tx, job)?.is_none(),
        "expected an unversioned deletion job without deletion_handoffs policy"
    );
    assert_unversioned_execution_quiescent_tx(tx, agent, incarnation)?;

    let workspaces = workspace_entries_on(tx)?;
    let mut stmt = tx.prepare(
        "SELECT execution_root_id, workspace_id, filesystem_path, root_kind, removed_at, payload_json
         FROM execution_root_entries
         ORDER BY created_at ASC, execution_root_id ASC",
    )?;
    let raw_rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut all_decoded = Vec::with_capacity(raw_rows.len());
    let mut owned_candidates = Vec::new();
    for (col_id, col_ws, col_path, col_kind, col_removed, payload) in raw_rows {
        let decoded = decode_checked_root_row(
            &col_id,
            &col_ws,
            &col_path,
            &col_kind,
            col_removed.as_deref(),
            &payload,
        );
        let root = match decoded {
            Ok(root) => root,
            Err(error) => {
                if expected_root_id == Some(col_id.as_str()) {
                    return Err(error);
                }
                if let Ok(partial) = decode_execution_root_entry_payload(&payload) {
                    let related = partial.worktree.as_ref().is_some_and(|w| {
                        w.registered_by_agent_id.as_deref() == Some(agent.as_str())
                            || w.authorized_agent_ids.iter().any(|id| id == agent)
                    });
                    ensure!(!related, "{error:#}");
                }
                continue;
            }
        };
        if is_root_owned_by_unversioned_job(&root, &current_identity, job) {
            owned_candidates.push(root.clone());
        }
        all_decoded.push(root);
    }

    let root = if let Some(target_id) = expected_root_id {
        owned_candidates
            .into_iter()
            .find(|r| r.execution_root_id == target_id)
            .with_context(|| {
                format!(
                    "registration {target_id} is not an eligible unversioned missing-worktree root for job {} (agent {agent}, incarnation {incarnation})",
                    job.deletion_id
                )
            })?
    } else {
        let mut missing_or_archived = Vec::new();
        for candidate in owned_candidates {
            if candidate.removed_at.is_some() || worktree_evidence::path_is_absent(&candidate)? {
                missing_or_archived.push(candidate);
            }
        }
        ensure!(
            !missing_or_archived.is_empty(),
            "cannot reconstruct an absent or safely archived managed worktree registration for job {} (agent {agent}, incarnation {incarnation})",
            job.deletion_id
        );
        ensure!(
            missing_or_archived.len() == 1,
            "ambiguous unversioned missing-worktree recovery for job {}: {} candidate registrations found; refusing to guess",
            job.deletion_id,
            missing_or_archived.len()
        );
        missing_or_archived.pop().expect("single candidate")
    };

    let workspace = workspaces
        .into_iter()
        .find(|ws| {
            ws.workspace_id == root.workspace_id
                && ws.workspace_kind.as_deref() != Some("agent_home")
        })
        .context("registered repository workspace is unavailable")?;

    for other in &all_decoded {
        ensure!(
            other.execution_root_id == root.execution_root_id
                || other.removed_at.is_some()
                || other.filesystem_path != root.filesystem_path,
            "worktree path is reused by another active registration ({})",
            other.execution_root_id
        );
    }

    // Validate occupancies for this root and agent: no inconsistent rows, no
    // active occupancy by any holder, and no occupancy held by another agent.
    let mut occ_stmt = tx.prepare(
        "SELECT payload_json, occupancy_id, holder_agent_id, execution_root_id,
                workspace_id, acquired_at, released_at
         FROM workspace_occupancies
         WHERE execution_root_id = ?1 OR holder_agent_id = ?2
         ORDER BY occupancy_id",
    )?;
    let mut occ_rows = occ_stmt.query(params![root.execution_root_id, agent])?;
    let mut relevant_occupancies = Vec::new();
    while let Some(row) = occ_rows.next()? {
        let payload_json: String = row.get(0)?;
        let occ: WorkspaceOccupancyRecord = serde_json::from_str(&payload_json)?;
        let col_occ_id: String = row.get(1)?;
        let col_holder: String = row.get(2)?;
        let col_root_id: String = row.get(3)?;
        let col_ws_id: String = row.get(4)?;
        let col_acquired: String = row.get(5)?;
        let col_released: Option<String> = row.get(6)?;
        ensure!(
            occ.occupancy_id == col_occ_id
                && occ.holder_agent_id == col_holder
                && occ.execution_root_id == col_root_id
                && occ.workspace_id == col_ws_id
                && timestamp(occ.acquired_at) == col_acquired
                && classify_occupancy_released_at(occ.released_at, col_released.as_deref())
                    .is_consistent(),
            "inconsistent workspace occupancy record {col_occ_id}"
        );
        if occ.execution_root_id == root.execution_root_id {
            ensure!(
                occ.holder_agent_id == *agent,
                "execution root {} has occupancy held by another agent ({})",
                root.execution_root_id,
                occ.holder_agent_id
            );
            ensure!(
                occ.released_at.is_some(),
                "execution root {} still has active occupancy {}",
                root.execution_root_id,
                occ.occupancy_id
            );
        }
        relevant_occupancies.push((occ, col_released));
    }

    ensure!(
        !nonterminal_tasks_reference_root_on(tx, &root)?,
        "execution root {} is referenced by a nonterminal task",
        root.execution_root_id
    );

    let state = payloads::<AgentState>(tx, "agent_states", agent)?.pop();
    let referencing_agents = agent_states_referencing_root_on(tx, &root)?;
    if root.removed_at.is_some() {
        ensure!(
            referencing_agents.is_empty()
                && !ExecutionRootEntryRepository::has_live_worktree_references_on(
                    tx, &root, None, true, None
                )?,
            "archived execution root {} still has a live projection, task, or occupancy",
            root.execution_root_id
        );
    } else {
        for holder in &referencing_agents {
            ensure!(
                holder == agent,
                "execution root {} is referenced by another agent ({holder})",
                root.execution_root_id
            );
        }
        if let Some(agent_state) = &state {
            if state_references_root(agent_state, &root) {
                validate_passive_state_projection_match(agent_state, agent, &root)?;
            }
        }
    }

    let state_workspace_snapshot = state.as_ref().map(|s| {
        (
            &s.id,
            &s.attached_workspaces,
            &s.active_workspace_entry,
            &s.worktree_session,
            &s.current_run_id,
            &s.current_turn_id,
            &s.current_execution_binding,
        )
    });
    let snapshot = serde_json::to_vec(&(
        "unversioned_missing_worktree_reverify",
        &current_identity,
        &job.deletion_id,
        job.mode,
        job.created_at,
        stop,
        &workspace,
        &root,
        &relevant_occupancies,
        state_workspace_snapshot,
    ))?;
    Ok(UnversionedWorkspaceEvidence {
        workspace,
        root,
        digest: format!("{:x}", Sha256::digest(snapshot)),
    })
}

fn detach_deleting_agent_projection_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    root: &ExecutionRootEntry,
) -> Result<bool> {
    let Some(mut state) = payloads::<AgentState>(tx, "agent_states", agent_id)?.pop() else {
        return Ok(false);
    };
    if !state_references_root(&state, root) {
        return Ok(false);
    }
    validate_passive_state_projection_match(&state, agent_id, root)?;
    if state.active_workspace_entry.as_ref().is_some_and(|entry| {
        entry.execution_root_id == root.execution_root_id
            || entry.execution_root == root.filesystem_path
    }) {
        state.active_workspace_entry = None;
    }
    if state.worktree_session.as_ref().is_some_and(|session| {
        path_matches_or_nested(&session.worktree_path, &root.filesystem_path)
    }) {
        state.worktree_session = None;
    }
    upsert_agent_state_tx(tx, &state)?;
    Ok(true)
}

fn assert_unversioned_execution_quiescent_on(
    connection: &Connection,
    agent: &str,
    incarnation: u64,
) -> Result<()> {
    let proof: Option<CleanupProof> = connection
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [super::proof_key(agent)],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    ensure!(
        proof.is_some_and(|p| p.incarnation == incarnation && p.settled && !p.purged),
        "missing current execution settlement proof for incarnation {incarnation}"
    );
    for (table, predicate) in [
        ("turn_records", "terminal_kind IS NULL"),
        (
            "queue_entries",
            "status IN ('queued','dequeued','interrupted','interjected')",
        ),
        ("execution_protocol_attempts", "lifecycle_state = 'open'"),
        (
            "execution_protocol_work_items",
            "lifecycle_state = 'in_flight'",
        ),
        ("task_result_settlements", "state = 'caller_admitted'"),
        ("wait_conditions", "status IN ('active','triggered')"),
        (
            "scheduler_activations",
            "lifecycle_state IN ('admitted','running','settlement_missing')",
        ),
    ] {
        let has_unsettled: bool = connection.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE agent_id = ?1 AND {predicate})"),
            [agent],
            |row| row.get(0),
        )?;
        ensure!(!has_unsettled, "unsettled deletion execution in {table}");
    }
    let state_json: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(raw) = state_json {
        let state: AgentState = serde_json::from_str(&raw)?;
        ensure!(
            state.id == agent
                && state.current_run_id.is_none()
                && state.current_turn_id.is_none()
                && state.current_execution_binding.is_none(),
            "deleting agent state still has active execution binding"
        );
    }
    Ok(())
}

/// Check whether one agent's passive `agent_states` reference to `root` belongs
/// to an unloaded, settled, unversioned `Deleting` holder parked at the
/// matching `Workspace` stop and may be safely detached during explicit
/// workspace reconciliation (`#5080` + `#5785`).
pub(crate) fn verify_deleting_projection_detachable_on(
    connection: &Connection,
    root: &ExecutionRootEntry,
    agent_id: &str,
    runtime_absent: bool,
) -> Result<Option<ProvenDeletingProjection>> {
    if !runtime_absent || root.removed_at.is_some() {
        return Ok(None);
    }
    let Some(identity_json) = connection
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let identity: AgentIdentityRecord = serde_json::from_str(&identity_json)?;
    if identity.agent_id != agent_id || identity.status != AgentRegistryStatus::Deleting {
        return Ok(None);
    }
    let job_json: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM agent_deletion_jobs
             WHERE agent_id = ?1
             ORDER BY created_at DESC, deletion_id DESC LIMIT 1",
            [agent_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(job_json) = job_json else {
        return Ok(None);
    };
    let job: AgentDeletionJob = serde_json::from_str(&job_json)?;
    if job.agent_id != agent_id
        || identity.created_at > job.created_at
        || !is_unversioned_missing_worktree_stop(&job, identity.incarnation)
    {
        return Ok(None);
    }
    let has_handoff: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM deletion_handoffs WHERE deletion_id = ?1)",
        [&job.deletion_id],
        |r| r.get(0),
    )?;
    if has_handoff {
        return Ok(None);
    }
    if !is_root_owned_by_unversioned_job(root, &identity, &job) {
        return Ok(None);
    }
    if assert_unversioned_execution_quiescent_on(connection, agent_id, identity.incarnation)
        .is_err()
    {
        return Ok(None);
    }
    let Some(state_json) = connection
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let state: AgentState = serde_json::from_str(&state_json)?;
    if !state_references_root(&state, root)
        || validate_passive_state_projection_match(&state, agent_id, root).is_err()
    {
        return Ok(None);
    }
    Ok(Some(ProvenDeletingProjection {
        agent_id: agent_id.to_owned(),
        incarnation: identity.incarnation,
        deletion_id: job.deletion_id,
    }))
}

pub(crate) fn detach_deleting_projection_for_reconciliation_tx(
    tx: &Transaction<'_>,
    root: &ExecutionRootEntry,
    proof: &ProvenDeletingProjection,
    batch_id: &str,
) -> Result<()> {
    let rechecked = verify_deleting_projection_detachable_on(tx, root, &proof.agent_id, true)?;
    ensure!(
        rechecked.as_ref().is_some_and(|p| {
            p.agent_id == proof.agent_id
                && p.incarnation == proof.incarnation
                && p.deletion_id == proof.deletion_id
        }),
        "deleting holder projection evidence changed before reconciliation detach"
    );
    let detached = detach_deleting_agent_projection_tx(tx, &proof.agent_id, root)?;
    if detached {
        append_audit_event_tx(
            tx,
            None,
            &AuditEvent::legacy(
                "workspace_reconciliation_deleting_projection_detached",
                json!({
                    "batch_id": batch_id,
                    "workspace_id": root.workspace_id,
                    "execution_root_id": root.execution_root_id,
                    "agent_id": proof.agent_id,
                    "incarnation": proof.incarnation,
                    "deletion_id": proof.deletion_id,
                    "git_mutated": false,
                    "disk_mutated": false,
                }),
            ),
        )?;
    }
    Ok(())
}

const UNVERSIONED_REVERIFY_TARGET_PREFIX: &str = "agent_deletion_unversioned_reverify_target:";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct UnversionedReverifyTarget {
    agent_id: String,
    incarnation: u64,
    deletion_id: String,
    execution_root_id: String,
    stopped_at: DateTime<Utc>,
    decided_at: DateTime<Utc>,
    evidence_sha256: String,
}

fn unversioned_reverify_target_key(deletion_id: &str) -> String {
    format!("{UNVERSIONED_REVERIFY_TARGET_PREFIX}{deletion_id}")
}

fn write_unversioned_reverify_target_tx(
    tx: &Transaction<'_>,
    target: &UnversionedReverifyTarget,
    now: DateTime<Utc>,
) -> Result<()> {
    let ts = timestamp(now);
    tx.execute(
        "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![
            unversioned_reverify_target_key(&target.deletion_id),
            serde_json::to_string(target)?,
            ts
        ],
    )?;
    Ok(())
}

fn load_unversioned_reverify_target_on(
    connection: &Connection,
    job: &AgentDeletionJob,
    receipt: &WorkspaceReverifyDecision,
) -> Result<Option<String>> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [unversioned_reverify_target_key(&job.deletion_id)],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let target: UnversionedReverifyTarget = serde_json::from_str(&raw)
        .context("decoding persisted unversioned workspace reverify target")?;
    let matches = target.agent_id == job.agent_id
        && target.deletion_id == job.deletion_id
        && target.incarnation == receipt.incarnation
        && target.stopped_at == receipt.stopped_at
        && target.decided_at == receipt.decided_at
        && target.evidence_sha256 == receipt.evidence_sha256
        && !target.execution_root_id.is_empty();
    Ok(matches.then_some(target.execution_root_id))
}

impl RuntimeHost {
    fn reverify_unversioned_missing_worktree(
        &self,
        identity: &AgentIdentityRecord,
        incarnation: u64,
        deletion_id: &str,
        operator: &str,
    ) -> Result<(AgentDeletionJob, AgentDeletionAbandonCleanup)> {
        let db = self.runtime_db();
        let agent = &identity.agent_id;

        enum PreflightAction {
            Replay(AgentDeletionJob, AgentDeletionAbandonCleanup),
            Proceed {
                job: AgentDeletionJob,
                root_id: String,
            },
        }

        let action = db.transaction(|tx| {
            let current_job = exact_job(tx, agent, deletion_id)?;
            if let Some(previous) = &current_job.workspace_reverify {
                let receipt_active = previous.invalidated_at.is_none()
                    && !is_operator_stopped_status(current_job.status);
                if receipt_active {
                    if previous.incarnation == incarnation {
                        return Ok(PreflightAction::Replay(
                            current_job.clone(),
                            cleanup_summary(tx, &current_job)?,
                        ));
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
                policy_tx(tx, &current_job)?.is_none(),
                "deletion handoff policy appeared during workspace re-verification"
            );
            ensure!(
                is_unversioned_missing_worktree_stop(&current_job, incarnation),
                "job {} has no versioned deletion_handoffs policy and is not an eligible unversioned missing-worktree Workspace stop; \
                 use the matching recovery action for #5450 legacy/unowned roots, cleanup_repair, or versioned stops",
                current_job.deletion_id
            );
            let is_drift_repark = current_job
                .workspace_conflict
                .as_ref()
                .is_some_and(|c| c.conflict_type == "workspace_reverify_evidence_changed");
            let pinned_drift_root_id = if is_drift_repark {
                let previous = current_job
                    .workspace_reverify
                    .as_ref()
                    .context("missing invalidated workspace_reverify receipt")?;
                let Some(persisted) = load_unversioned_reverify_target_on(tx, &current_job, previous)? else {
                    bail!(
                        "cannot determine original execution_root_id for invalidated workspace_reverify receipt on job {}; refusing to guess",
                        current_job.deletion_id
                    );
                };
                if let Some(conflict_root_id) = current_job
                    .workspace_conflict
                    .as_ref()
                    .and_then(|c| c.execution_root_id.as_deref())
                {
                    ensure!(
                        conflict_root_id == persisted,
                        "drift conflict execution_root_id ({conflict_root_id}) does not match persisted receipt target ({persisted}) for job {}; refusing to guess",
                        current_job.deletion_id
                    );
                }
                Some(persisted)
            } else {
                None
            };
            let expected_root_id = pinned_drift_root_id.as_deref().or_else(|| {
                current_job
                    .workspace_conflict
                    .as_ref()
                    .and_then(|c| c.execution_root_id.as_deref())
            });
            let stop = current_job.updated_at;
            let evidence = collect_unversioned_workspace_evidence_tx(
                tx,
                &current_identity,
                &current_job,
                stop,
                expected_root_id,
            )?;
            Ok(PreflightAction::Proceed {
                job: current_job,
                root_id: evidence.root.execution_root_id,
            })
        })?;

        let (job, root_id) = match action {
            PreflightAction::Replay(job, summary) => return Ok((job, summary)),
            PreflightAction::Proceed { job, root_id } => (job, root_id),
        };

        let _lease = self.acquire_workspace_cleanup_lease(&root_id)?;
        let stop = job.updated_at;
        let evidence = db.transaction(|tx| {
            ensure!(
                exact_job(tx, agent, deletion_id)? == job,
                "deletion checkpoint changed before workspace re-verification"
            );
            collect_unversioned_workspace_evidence_tx(tx, identity, &job, stop, Some(&root_id))
        })?;
        evidence.inspect()?;

        db.transaction(|tx| {
            let current_job = exact_job(tx, agent, deletion_id)?;
            if let Some(previous) = &current_job.workspace_reverify {
                if previous.invalidated_at.is_none()
                    && !is_operator_stopped_status(current_job.status)
                    && previous.incarnation == incarnation
                {
                    return Ok((current_job.clone(), cleanup_summary(tx, &current_job)?));
                }
            }
            ensure!(
                current_job == job,
                "deletion checkpoint changed during workspace re-verification"
            );
            let rechecked = collect_unversioned_workspace_evidence_tx(
                tx,
                identity,
                &current_job,
                stop,
                Some(&root_id),
            )?;
            ensure!(
                rechecked.digest == evidence.digest
                    && worktree_evidence::path_is_absent(&evidence.root)?,
                "unversioned workspace evidence changed during inspection"
            );

            let now = Utc::now();
            let decision = WorkspaceReverifyDecision {
                incarnation,
                stopped_at: stop,
                decided_at: now,
                evidence_sha256: evidence.digest.clone(),
                legacy_occupancy_ids: Vec::new(),
                consumed_at: None,
                invalidated_at: None,
            };
            let mut next = current_job.clone();
            next.workspace_reverify = Some(decision.clone());
            next.workspace_conflict = None;
            next.status = AgentDeletionStatus::Pending;
            // Re-run from Workspace without skipping phases or resetting attempts.
            next.phase = AgentDeletionPhase::Workspace;
            next.failure_kind = None;
            next.required_input = None;
            next.last_error = None;
            next.next_attempt_at = None;
            next.updated_at = now;
            checkpoint_job_tx(tx, &next)?;
            write_unversioned_reverify_target_tx(
                tx,
                &UnversionedReverifyTarget {
                    agent_id: agent.clone(),
                    incarnation,
                    deletion_id: deletion_id.to_owned(),
                    execution_root_id: evidence.root.execution_root_id.clone(),
                    stopped_at: stop,
                    decided_at: now,
                    evidence_sha256: evidence.digest.clone(),
                },
                now,
            )?;

            append_audit_event_tx(
                tx,
                None,
                &AuditEvent::legacy(
                    "agent_deletion_workspace_reverified",
                    json!({
                        "mode": "unversioned_missing_worktree",
                        "operator": operator,
                        "agent_id": agent,
                        "incarnation": incarnation,
                        "deletion_id": deletion_id,
                        "workspace_id": evidence.workspace.workspace_id,
                        "execution_root_id": evidence.root.execution_root_id,
                        "already_archived": evidence.root.removed_at.is_some(),
                        "attempts_preserved": next.attempts,
                        "decision": decision,
                        "git_mutated": false,
                        "disk_mutated": false,
                    }),
                ),
            )?;
            Ok((next, cleanup_summary(tx, &current_job)?))
        })
    }

    /// Worker-side re-verification and consumption of an explicit unversioned
    /// missing-worktree `workspace_reverify` decision. Re-checks runtime
    /// absence, settlement/quiescence, registration consistency, evidence
    /// digest, and double-absence under the per-root cleanup lease before
    /// detaching passive projection / archiving (when unarchived) or confirming
    /// already-archived status.
    pub(crate) async fn consume_unversioned_workspace_reverify(
        &self,
        job: &AgentDeletionJob,
    ) -> Result<DateTime<Utc>> {
        let agent = job.agent_id.clone();
        let deletion_id = job.deletion_id.clone();
        let receipt = job
            .workspace_reverify
            .clone()
            .context("missing workspace re-verification receipt")?;
        let drift_error = |root_id: Option<String>, detail: String| {
            mark_workspace_conflict(
                format!(
                    "unversioned workspace re-verification blocked for job {deletion_id} (phase workspace): {detail}"
                ),
                WorkspaceConflictDiagnostic {
                    conflict_type: "workspace_reverify_evidence_changed".into(),
                    execution_root_id: root_id,
                    payload_execution_root_id: None,
                    next_step: format!(
                        "inspect drifted workspace evidence for job {deletion_id} (agent {agent}, incarnation {}) read-only \
                         (`holon agent deletions --deletion-id {deletion_id}`, `holon agent status {agent}`, `holon workspace reconcile`); \
                         once verified, re-submit: holon agent delete {agent} --resolve reverify-workspace \
                         --expected-incarnation {} --deletion-id {deletion_id}",
                        receipt.incarnation, receipt.incarnation
                    ),
                },
            )
        };
        if !self.deletion_runtime_absent(&agent).await {
            let persisted = self
                .runtime_db()
                .with_read(|conn| load_unversioned_reverify_target_on(conn, job, &receipt))
                .ok()
                .flatten();
            return Err(drift_error(persisted, "runtime is still loaded".into()));
        }

        let host = self.clone();
        let job = job.clone();
        tokio::task::spawn_blocking(move || -> Result<DateTime<Utc>> {
            let db = host.runtime_db();
            let agent = &job.agent_id;
            let deletion_id = &job.deletion_id;
            let incarnation = receipt.incarnation;
            let make_drift = |root_id: Option<String>, detail: String| {
                mark_workspace_conflict(
                    format!(
                        "unversioned workspace re-verification blocked for job {deletion_id} (phase workspace): {detail}"
                    ),
                    WorkspaceConflictDiagnostic {
                        conflict_type: "workspace_reverify_evidence_changed".into(),
                        execution_root_id: root_id,
                        payload_execution_root_id: None,
                        next_step: format!(
                            "inspect drifted workspace evidence for job {deletion_id} (agent {agent}, incarnation {incarnation}) read-only \
                             (`holon agent deletions --deletion-id {deletion_id}`, `holon agent status {agent}`, `holon workspace reconcile`); \
                             once verified, re-submit: holon agent delete {agent} --resolve reverify-workspace \
                             --expected-incarnation {incarnation} --deletion-id {deletion_id}"
                        ),
                    },
                )
            };

            let (identity, matched) = db.transaction(|tx| -> Result<_> {
                let current_job = exact_job(tx, agent, deletion_id)
                    .map_err(|e| make_drift(None, format!("{e:#}")))?;
                let target_root_id = load_unversioned_reverify_target_on(tx, &current_job, &receipt)
                    .map_err(|e| make_drift(None, format!("{e:#}")))?;
                let Some(target_root_id) = target_root_id else {
                    return Err(make_drift(
                        None,
                        "missing persisted target execution_root_id for workspace re-verification receipt; refusing to guess".into(),
                    ));
                };
                if current_job != job
                    || current_job.status != AgentDeletionStatus::Running
                    || current_job.phase != AgentDeletionPhase::Workspace
                    || policy_tx(tx, &current_job)?.is_some()
                {
                    return Err(make_drift(
                        Some(target_root_id),
                        "deletion checkpoint or policy changed before worker execution".into(),
                    ));
                }
                let identity = fenced_identity_tx(tx, agent, incarnation)
                    .map_err(|e| make_drift(Some(target_root_id.clone()), format!("{e:#}")))?;
                let ev = collect_unversioned_workspace_evidence_tx(
                    tx,
                    &identity,
                    &current_job,
                    receipt.stopped_at,
                    Some(&target_root_id),
                )
                .map_err(|e| make_drift(Some(target_root_id.clone()), format!("{e:#}")))?;
                if ev.digest != receipt.evidence_sha256 {
                    return Err(make_drift(
                        Some(target_root_id),
                        "workspace re-verification evidence changed before worker execution".into(),
                    ));
                }
                Ok((identity, ev))
            })?;

            let root_id = matched.root.execution_root_id.clone();
            let _lease = host
                .acquire_workspace_cleanup_lease(&root_id)
                .map_err(|e| make_drift(Some(root_id.clone()), format!("{e:#}")))?;
            matched
                .inspect()
                .map_err(|e| make_drift(Some(root_id.clone()), format!("{e:#}")))?;

            db.write_workspace_context(|tx, ready| {
                let current_job = exact_job(tx, agent, deletion_id)
                    .map_err(|e| make_drift(Some(root_id.clone()), format!("{e:#}")))?;
                let persisted_target = load_unversioned_reverify_target_on(tx, &current_job, &receipt)
                    .map_err(|e| make_drift(Some(root_id.clone()), format!("{e:#}")))?;
                if current_job != job || persisted_target.as_deref() != Some(root_id.as_str()) {
                    return Err(make_drift(
                        Some(root_id.clone()),
                        "deletion checkpoint or persisted target changed during worker re-verification".into(),
                    ));
                }
                let current = collect_unversioned_workspace_evidence_tx(
                    tx,
                    &identity,
                    &current_job,
                    receipt.stopped_at,
                    Some(&root_id),
                )
                .map_err(|e| make_drift(Some(root_id.clone()), format!("{e:#}")))?;
                if current.digest != receipt.evidence_sha256
                    || !worktree_evidence::path_is_absent(&current.root)
                        .map_err(|e| make_drift(Some(root_id.clone()), format!("{e:#}")))?
                {
                    return Err(make_drift(
                        Some(root_id.clone()),
                        "workspace evidence changed during worker inspection".into(),
                    ));
                }

                let now = Utc::now();
                let mut change = None;
                if current.root.removed_at.is_none() {
                    let detached = detach_deleting_agent_projection_tx(tx, agent, &current.root)
                        .map_err(|e| make_drift(Some(root_id.clone()), format!("{e:#}")))?;
                    if ExecutionRootEntryRepository::has_live_worktree_references_on(
                        tx,
                        &current.root,
                        None,
                        true,
                        None,
                    )? {
                        return Err(make_drift(
                            Some(root_id.clone()),
                            "execution root acquired a live projection, task, or occupancy".into(),
                        ));
                    }
                    let mut archived = current.root.clone();
                    archived.removed_at = Some(now);
                    let previous = upsert_execution_root_entry_tx(tx, &archived)?;
                    change = ready
                        .then(|| {
                            WorkspaceContextChange::roots(
                                tx,
                                &archived.workspace_id,
                                previous.as_deref(),
                            )
                        })
                        .transpose()?;
                    append_audit_event_tx(
                        tx,
                        None,
                        &AuditEvent::legacy(
                            "agent_deletion_unversioned_worktree_archived",
                            json!({
                                "agent_id": agent,
                                "incarnation": incarnation,
                                "deletion_id": deletion_id,
                                "workspace_id": current.workspace.workspace_id,
                                "execution_root_id": root_id,
                                "projection_detached": detached,
                                "archived_at": now,
                                "disposition": "archived_missing_registration",
                                "git_mutated": false,
                                "disk_mutated": false,
                            }),
                        ),
                    )?;
                } else {
                    if ExecutionRootEntryRepository::has_live_worktree_references_on(
                        tx,
                        &current.root,
                        None,
                        true,
                        None,
                    )? {
                        return Err(make_drift(
                            Some(root_id.clone()),
                            "archived execution root acquired a live reference".into(),
                        ));
                    }
                    append_audit_event_tx(
                        tx,
                        None,
                        &AuditEvent::legacy(
                            "agent_deletion_unversioned_worktree_verified",
                            json!({
                                "agent_id": agent,
                                "incarnation": incarnation,
                                "deletion_id": deletion_id,
                                "workspace_id": current.workspace.workspace_id,
                                "execution_root_id": root_id,
                                "already_archived": true,
                                "verified_at": now,
                                "git_mutated": false,
                                "disk_mutated": false,
                            }),
                        ),
                    )?;
                }

                let mut updated = current_job;
                updated
                    .workspace_reverify
                    .as_mut()
                    .context("missing workspace reverify receipt")?
                    .consumed_at = Some(now);
                updated.updated_at = now;
                ensure!(
                    tx.execute(
                        "UPDATE agent_deletion_jobs SET updated_at=?1, payload_json=?2
                         WHERE agent_id=?3 AND deletion_id=?4",
                        params![
                            timestamp(now),
                            serde_json::to_string(&updated)?,
                            agent,
                            deletion_id
                        ]
                    )? == 1,
                    "lost deletion checkpoint while recording unversioned workspace reverify consumption"
                );
                Ok((now, change))
            })
        })
        .await?
    }
}
