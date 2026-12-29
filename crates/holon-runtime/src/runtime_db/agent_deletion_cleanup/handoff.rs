//! One transaction owns both candidate discovery and revocation. No Git or
//! filesystem queries here: a registration is evidence, not removal authority.
use super::*;
use crate::runtime::workspace::{
    check_worktree_real_references_on, usage::strict_usage_reader_tx,
    WorkspaceExecutionObservation, WorkspaceExecutionState, WorkspaceUsageQuery,
    WorktreeCleanupAllowance,
};
use crate::runtime_db::evidence::append_audit_event_tx;
use crate::runtime_db::repositories::{enum_string, timestamp, workspace_entries_on};
use crate::types::deletion_failure::mark_workspace_conflict;
use holon_domain::{
    execution_types::WorkspaceProjectionKind, is_terminal_task_status, AuditEvent,
    DeletionPolicyMigrationDecision, RetainedConflictRootDecision, TaskRecord,
    WorkspaceConflictDiagnostic, WorkspaceOccupancyRecord, WorktreeProvenance,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub(crate) const REGISTRATION_CONFLICT_RETAINED_REASON: &str = "registration_conflict_retained";

pub(crate) const HANDOFF_SQL_AGENT_STATE_BY_PK: &str =
    "SELECT payload_json FROM agent_states WHERE agent_id = ?1";
pub(crate) const HANDOFF_SQL_OWNED_TASKS_BY_OWNER: &str =
    "SELECT task_id, identity_incarnation, payload_json
 FROM tasks
 WHERE owner_agent_id = ?1
 ORDER BY task_id";
pub(crate) const HANDOFF_SQL_CHILD_TASKS_BY_CHILD: &str = "SELECT task_id, payload_json
 FROM tasks
 WHERE child_agent_id = ?1
 ORDER BY task_id";
pub(crate) const HANDOFF_SQL_ROOTS_BY_PK_SET: &str =
    "SELECT execution_root_id, workspace_id, filesystem_path, root_kind, removed_at, payload_json
 FROM execution_root_entries
 WHERE execution_root_id IN (SELECT value FROM json_each(?1))
 ORDER BY execution_root_id";
pub(crate) const HANDOFF_SQL_ROOTS_BY_WORKSPACE_SET: &str =
    "SELECT execution_root_id, workspace_id, filesystem_path, root_kind, removed_at, payload_json
 FROM execution_root_entries
 WHERE workspace_id IN (SELECT value FROM json_each(?1))
 ORDER BY execution_root_id";
pub(crate) const LEGACY_DELETION_HANDOFF_POLICY_VERSION: u32 = 1;
pub(crate) const CURRENT_DELETION_HANDOFF_POLICY_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HandoffPolicyState {
    pub(crate) incarnation: u64,
    pub(crate) policy_version: u32,
    pub(crate) handed_off: bool,
    pub(crate) completed: bool,
}

pub(crate) enum HandoffOutcome {
    /// Unversioned legacy job without a `deletion_handoffs` row.
    Unversioned,
    /// Versioned handoff completed (or was already handed off).
    Completed {
        foreign_workspace: bool,
        auto_isolated_resolutions: Vec<RetainedConflictRootDecision>,
        conflict_resolution_consumed_at: Option<DateTime<Utc>>,
        reverify_consumed_at: Option<DateTime<Utc>>,
        policy_migration_consumed_at: Option<DateTime<Utc>>,
    },
}

/// Result of comparing a `workspace_occupancies.released_at` column string
/// against the decoded `payload_json.released_at` timestamp (#5597).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OccupancyReleasedAtMatch {
    /// Both sides are NULL, or the column equals the canonical millisecond `Z`
    /// projection (`codec::timestamp`) of the payload timestamp.
    Canonical,
    /// Both sides are present, the column is not the canonical millisecond `Z`
    /// projection, and the column equals the legacy writer's exact
    /// full-precision UTC representation (`DateTime<Utc>::to_rfc3339()`).
    LegacyFullPrecisionUtc,
    /// NULL mismatch, invalid format, non-UTC offset, arbitrary truncation, or
    /// a different instant (including same-millisecond, different-nanosecond).
    Inconsistent,
}

impl OccupancyReleasedAtMatch {
    pub(crate) fn is_consistent(self) -> bool {
        !matches!(self, Self::Inconsistent)
    }
}

/// Shared `released_at` consistency check for `handoff` and `workspace_resume`
/// (#5597). Accepts only NULL parity, the canonical millisecond `Z` projection
/// (`codec::timestamp`), or the exact full-precision UTC legacy writer format
/// (`to_rfc3339()`) for the same instant. Never truncates arbitrary timestamps
/// to milliseconds and never rewrites historical rows.
pub(crate) fn classify_occupancy_released_at(
    payload_released_at: Option<DateTime<Utc>>,
    col_released_at: Option<&str>,
) -> OccupancyReleasedAtMatch {
    match (payload_released_at, col_released_at) {
        (None, None) => OccupancyReleasedAtMatch::Canonical,
        (Some(payload_ts), Some(col_raw)) => {
            if col_raw == timestamp(payload_ts) {
                OccupancyReleasedAtMatch::Canonical
            } else if col_raw == payload_ts.to_rfc3339() {
                OccupancyReleasedAtMatch::LegacyFullPrecisionUtc
            } else {
                OccupancyReleasedAtMatch::Inconsistent
            }
        }
        (None, Some(_)) | (Some(_), None) => OccupancyReleasedAtMatch::Inconsistent,
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RawOccupancyRow {
    pub(crate) col_occ_id: String,
    pub(crate) col_root_id: String,
    pub(crate) col_holder: String,
    pub(crate) col_acquired: String,
    pub(crate) col_released: Option<String>,
    pub(crate) payload_json: String,
}

pub(crate) struct RawRootRow {
    pub(crate) col_id: String,
    pub(crate) col_workspace_id: String,
    pub(crate) col_path: String,
    pub(crate) col_root_kind: String,
    pub(crate) col_removed_at: Option<String>,
    pub(crate) payload_json: String,
}

impl RawRootRow {
    pub(crate) fn col_removed(&self) -> bool {
        self.col_removed_at.is_some()
    }
}

pub(crate) struct DecodedRootCandidate {
    pub(crate) raw: RawRootRow,
    pub(crate) root: ExecutionRootEntry,
    pub(crate) id_mismatch: bool,
    pub(crate) removed_mismatch: bool,
    pub(crate) associated: bool,
    /// The SQL tombstone is authoritative, but an interrupted historical
    /// write may have failed to copy it into the payload. Once the row is
    /// proven unrelated to this deletion, repair only that payload drift.
    pub(crate) tombstone_payload_repair: bool,
}

impl DecodedRootCandidate {
    pub(crate) fn inconsistent(&self) -> bool {
        self.id_mismatch || self.removed_mismatch
    }

    pub(crate) fn conflict_type(&self) -> &'static str {
        match (self.id_mismatch, self.removed_mismatch) {
            (true, true) => "root_id_and_removed_at_mismatch",
            (true, false) => "execution_root_id_mismatch",
            (false, true) => "removed_at_mismatch",
            (false, false) => "none",
        }
    }

    /// Positive proof that an inconsistent row belongs to another owner/prior
    /// incarnation and cannot belong to this deleting incarnation.
    pub(crate) fn proven_unrelated(
        &self,
        agent: &str,
        incarnation: u64,
        attached_workspaces: &BTreeSet<String>,
    ) -> bool {
        if self.associated {
            return false;
        }
        if self.root.root_kind == WorkspaceProjectionKind::GitWorktreeRoot {
            let Some(tree) = &self.root.worktree else {
                return false;
            };
            let Some(registrar) = tree.registered_by_agent_id.as_deref() else {
                return false;
            };
            if registrar != agent {
                return true;
            }
            // Same agent ID from a strictly earlier incarnation with no
            // association signals (checked via `!self.associated`) belongs to
            // the prior retired incarnation.
            return tree
                .registered_by_incarnation
                .is_some_and(|prior| prior < incarnation);
        }
        self.raw.col_root_kind != "git_worktree_root"
            && self.root.worktree.is_none()
            && self.raw.col_workspace_id == self.root.workspace_id
            && !attached_workspaces.contains(&self.root.workspace_id)
    }
}

pub(crate) struct RemainingRootConflict {
    pub(crate) diagnostic: WorkspaceConflictDiagnostic,
    pub(crate) message: String,
}

pub(crate) fn is_resolvable_root_conflict_type(conflict_type: &str) -> bool {
    matches!(
        conflict_type,
        "removed_at_mismatch"
            | "execution_root_id_mismatch"
            | "root_id_and_removed_at_mismatch"
            | "ambiguous_removed_at_mismatch"
            | "ambiguous_execution_root_id_mismatch"
            | "ambiguous_root_id_and_removed_at_mismatch"
    )
}

/// Fail closed when live runtime execution observations for `(agent, incarnation)`
/// still report `Running`, `Cancelling`, or `ExitUnknown` (#5836 / #5843).
///
/// A stopped schedule, cleared active binding, or unloaded runtime never proves
/// exit while an `ExitUnknown` (or unknown-incarnation) observation persists.
pub(crate) fn check_live_execution_exit_for_deletion(
    live_executions: &[WorkspaceExecutionObservation],
    agent: &str,
    incarnation: u64,
    deletion_id: &str,
) -> Result<()> {
    let mut active_non_unknown: Option<&WorkspaceExecutionObservation> = None;
    for obs in live_executions {
        if obs.holder_agent_id != agent || obs.state == WorkspaceExecutionState::Exited {
            continue;
        }
        if obs
            .holder_incarnation
            .is_some_and(|recorded| recorded != incarnation)
        {
            continue;
        }
        if obs.state == WorkspaceExecutionState::ExitUnknown || obs.holder_incarnation.is_none() {
            let root_hint = obs
                .execution_root_id
                .as_deref()
                .map(|root| format!(", root {root}"))
                .unwrap_or_default();
            return Err(mark_workspace_conflict(
                format!(
                    "workspace handoff blocked for job {deletion_id} (phase workspace{root_hint}): \
                     execution exit unknown for live execution {} (state={:?}, missing_evidence=[execution_exit_proof:{}])",
                    obs.execution_id, obs.state, obs.execution_id
                ),
                WorkspaceConflictDiagnostic {
                    conflict_type: "execution_exit_unknown".into(),
                    execution_root_id: obs.execution_root_id.clone(),
                    payload_execution_root_id: None,
                    next_step: format!(
                        "inspect agent {agent} (incarnation {incarnation}) and execution {} read-only \
                         (`holon agent status {agent}`, `holon agent deletions --deletion-id {deletion_id}`); \
                         confirm the original execution exited before resuming the original job with \
                         `holon agent delete {agent} --resolve reverify-workspace --expected-incarnation {incarnation} --deletion-id {deletion_id}`",
                        obs.execution_id
                    ),
                },
            ));
        }
        active_non_unknown.get_or_insert(obs);
    }
    if let Some(obs) = active_non_unknown {
        anyhow::bail!(
            "agent exit not confirmed for job {deletion_id}: live execution {} is {:?} for incarnation {incarnation}",
            obs.execution_id,
            obs.state
        );
    }
    Ok(())
}

pub(crate) struct HandoffPlan {
    pub(crate) state: Option<AgentState>,
    pub(crate) candidates: BTreeSet<String>,
    pub(crate) occupancies_to_release: Vec<WorkspaceOccupancyRecord>,
    pub(crate) occupancy_evidence: Vec<WorkspaceOccupancyRecord>,
    pub(crate) raw_occupancy_rows: Vec<RawOccupancyRow>,
    pub(crate) legacy_released_at_occupancy_ids: Vec<String>,
    pub(crate) skipped_historical_occupancy_count: u64,
    pub(crate) skipped_unrelated_root_count: u64,
    pub(crate) healthy_rows: Vec<DecodedRootCandidate>,
    pub(crate) isolated_conflict_rows: Vec<DecodedRootCandidate>,
}

pub(crate) fn policy_migration_evidence_digest(
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
    stopped_at: DateTime<Utc>,
    from_policy_version: u32,
    to_policy_version: u32,
    plan: &HandoffPlan,
) -> Result<String> {
    let base = reverify_evidence_digest(identity, job, stopped_at, plan)?;
    let snapshot = serde_json::to_vec(&(
        "policy_migration",
        from_policy_version,
        to_policy_version,
        job.phase,
        base,
    ))?;
    Ok(format!("{:x}", Sha256::digest(snapshot)))
}

pub(crate) fn reverify_evidence_digest(
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
    stopped_at: DateTime<Utc>,
    plan: &HandoffPlan,
) -> Result<String> {
    let state_workspace_snapshot = plan.state.as_ref().map(|s| {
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
    let relevant_roots: Vec<_> = plan
        .healthy_rows
        .iter()
        .filter(|row| {
            row.associated
                || plan.candidates.contains(&row.raw.col_id)
                || plan.candidates.contains(&row.root.execution_root_id)
        })
        .map(|row| {
            (
                &row.raw.col_id,
                &row.raw.col_workspace_id,
                &row.raw.col_path,
                &row.raw.col_root_kind,
                &row.raw.col_removed_at,
                &row.raw.payload_json,
            )
        })
        .collect();
    let snapshot = serde_json::to_vec(&(
        identity,
        &job.deletion_id,
        job.mode,
        job.created_at,
        stopped_at,
        &plan.raw_occupancy_rows,
        &plan.legacy_released_at_occupancy_ids,
        &plan.candidates,
        state_workspace_snapshot,
        relevant_roots,
    ))?;
    Ok(format!("{:x}", Sha256::digest(snapshot)))
}

pub(crate) fn conflict_evidence_digest(
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
    stopped_at: DateTime<Utc>,
    raw: &RawRootRow,
    agent_occupancies: &[WorkspaceOccupancyRecord],
) -> Result<String> {
    let snapshot = serde_json::to_vec(&(
        identity,
        &job.deletion_id,
        job.mode,
        job.created_at,
        stopped_at,
        &raw.col_id,
        &raw.col_workspace_id,
        &raw.col_path,
        &raw.col_root_kind,
        &raw.col_removed_at,
        &raw.payload_json,
        agent_occupancies,
    ))?;
    Ok(format!("{:x}", Sha256::digest(snapshot)))
}

fn next_step_for_resolvable_conflict(
    agent: &str,
    incarnation: u64,
    deletion_id: &str,
    root_id: &str,
) -> String {
    format!(
        "inspect registration read-only (`holon agent status {agent}`, `holon workspace reconcile`); \
         if safe to preserve the conflicting registration untouched and release only this stopped agent's references, run: \
         holon agent delete {agent} --resolve retain-conflicting-root --expected-incarnation {incarnation} \
         --deletion-id {deletion_id} --execution-root-id {root_id}"
    )
}

fn next_step_for_unresolvable_conflict(
    agent: &str,
    incarnation: u64,
    deletion_id: &str,
    root_id: Option<&str>,
) -> String {
    let root_hint = root_id
        .map(|id| format!(" for root {id}"))
        .unwrap_or_default();
    format!(
        "inspect deletion job {deletion_id} (agent {agent}, incarnation {incarnation}) and its workspace records{root_hint} read-only \
         (`holon agent deletions`, `holon agent deletions --deletion-id {deletion_id}`, `holon agent status {agent}`, `holon workspace reconcile`); \
         restore or verify missing/undecodable evidence before re-verifying the original job — do not edit the database directly, abandon as a fix, or force-delete to bypass"
    )
}

fn next_step_for_occupancy_conflict(
    agent: &str,
    incarnation: u64,
    deletion_id: &str,
    root_id: &str,
) -> String {
    format!(
        "inspect deletion job {deletion_id} (agent {agent}, incarnation {incarnation}) and occupancy records for root {root_id} read-only \
         (`holon agent deletions`, `holon agent deletions --deletion-id {deletion_id}`, `holon agent status {agent}`, `holon workspace reconcile`); \
         verify occupancy consistency before re-verifying the original job (`holon agent delete {agent} --resolve reverify-workspace \
         --expected-incarnation {incarnation} --deletion-id {deletion_id}`) — do not edit the database directly, abandon as a fix, or force-delete to bypass"
    )
}

pub(crate) fn assert_unused(
    tx: &Transaction<'_>,
    root: &ExecutionRootEntry,
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<()> {
    // Consume #5841's real reference judgment (active selections, nonterminal
    // tasks, in-flight/ExitUnknown executions, and sibling active registrations
    // including symlink aliases) without consulting legacy workspace_occupancies.
    check_worktree_real_references_on(tx, root, live_executions, WorktreeCleanupAllowance::None)?;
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
    let path = root.filesystem_path.to_str().ok_or_else(|| {
        mark_ownership_unresolved(anyhow::anyhow!(
            "invalid checkout path for execution root {}",
            root.execution_root_id
        ))
    })?;
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE
           json_extract(payload_json,'$.detail.worktree.retained_for_review') = 1 AND
           (json_extract(payload_json,'$.detail.worktree.registration.execution_root_id')=?1
            OR json_extract(payload_json,'$.detail.worktree.worktree_path')=?2))",
        params![root.execution_root_id, path],
        |r| r.get(0),
    )?)
}

pub(crate) fn policy_tx(
    tx: &Transaction<'_>,
    job: &AgentDeletionJob,
) -> Result<Option<HandoffPolicyState>> {
    let row = tx
        .query_row(
            "SELECT agent_id, incarnation, policy_version,
                    handed_off_at IS NOT NULL, completed_at IS NOT NULL
             FROM deletion_handoffs WHERE deletion_id = ?1",
            [&job.deletion_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, bool>(3)?,
                    r.get::<_, bool>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((agent, incarnation, version, handed_off, completed)) = row else {
        return Ok(None);
    };
    let policy_version = u32::try_from(version).ok().filter(|v| {
        matches!(
            *v,
            LEGACY_DELETION_HANDOFF_POLICY_VERSION | CURRENT_DELETION_HANDOFF_POLICY_VERSION
        )
    });
    let Some(policy_version) = policy_version else {
        return Err(mark_ownership_unresolved(anyhow::anyhow!(
            "invalid deletion resource policy version {version} for job {}",
            job.deletion_id
        )));
    };
    if agent != job.agent_id {
        return Err(mark_ownership_unresolved(anyhow::anyhow!(
            "invalid deletion resource policy owner for job {}",
            job.deletion_id
        )));
    }
    Ok(Some(HandoffPolicyState {
        incarnation,
        policy_version,
        handed_off,
        completed,
    }))
}

pub(crate) fn sync_handoff_identity_state_tx(
    tx: &Transaction<'_>,
    job: &AgentDeletionJob,
) -> Result<()> {
    tx.execute(
        "UPDATE deletion_handoffs
         SET identity_status = ?1, identity_phase = ?2, identity_blocker = ?3
         WHERE deletion_id = ?4",
        params![
            enum_string(&job.status)?,
            enum_string(&job.phase)?,
            job.last_error.as_deref(),
            job.deletion_id,
        ],
    )?;
    Ok(())
}

pub(crate) fn complete_tx(
    tx: &Transaction<'_>,
    job: &AgentDeletionJob,
    identity: &AgentIdentityRecord,
) -> Result<()> {
    if let Some(policy) = policy_tx(tx, job)? {
        ensure!(
            policy.handed_off
                && policy.incarnation == identity.incarnation
                && matches!(
                    identity.status,
                    AgentRegistryStatus::Deleting | AgentRegistryStatus::Deleted
                ),
            "deletion requires the original incarnation's workspace handoff"
        );
        let approved_conflict_roots = approved_conflict_roots_for_job(job, policy.incarnation);
        assert_revoked_for_deletion(
            tx,
            &job.agent_id,
            &job.deletion_id,
            policy.incarnation,
            policy.policy_version,
            &approved_conflict_roots,
        )?;
        ensure!(
            tx.execute(
                "UPDATE deletion_handoffs
                 SET completed_at = COALESCE(completed_at, ?2),
                     identity_status = 'completed',
                     identity_phase = 'finalize',
                     identity_blocker = NULL
                 WHERE deletion_id = ?1",
                params![job.deletion_id, timestamp(Utc::now())]
            )? == 1,
            "invalid handoff completion"
        );
    }
    Ok(())
}

fn approved_conflict_roots_for_job<'a>(
    job: &'a AgentDeletionJob,
    incarnation: u64,
) -> Vec<&'a str> {
    let mut roots = Vec::new();
    for receipt in job.workspace_conflict_resolutions_iter() {
        if receipt.incarnation == incarnation
            && receipt.consumed_at.is_some()
            && receipt.invalidated_at.is_none()
            && !roots.contains(&receipt.execution_root_id.as_str())
        {
            roots.push(receipt.execution_root_id.as_str());
        }
    }
    roots
}

/// Verify an already handed-off deletion still satisfies effective revocation
/// before reusing `handed_off_at` in recovery/repair paths (#5843).
pub(crate) fn verify_existing_handoff_revoked_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
) -> Result<bool> {
    let Some(policy) = policy_tx(tx, job)? else {
        return Ok(false);
    };
    if !policy.handed_off || policy.incarnation != identity.incarnation {
        return Ok(false);
    }
    let approved_conflict_roots = approved_conflict_roots_for_job(job, policy.incarnation);
    Ok(assert_revoked_for_deletion(
        tx,
        &job.agent_id,
        &job.deletion_id,
        policy.incarnation,
        policy.policy_version,
        &approved_conflict_roots,
    )
    .is_ok())
}

/// Target-scoped revocation proof (#5843):
/// - Verifies old-generation identity fence (`agent_identities` PK lookup),
/// - Verifies effective workspace grants (`attached_workspaces`), active
///   selection, legacy `worktree_session`, and active execution bindings in
///   `agent_states` (PK lookup; undecodable JSON fails closed),
/// - Verifies zero active nonterminal tasks owned by the target (indexed by
///   `owner_agent_id`),
/// - Verifies every handed-off `deletion_resources` root for `(deletion_id,
///   incarnation)` (PK lookup; undecodable root JSON fails closed) unless
///   covered by an approved consumed conflict-retention receipt,
/// - Never scans unrelated `execution_root_entries` or `workspace_occupancies`.
fn assert_revoked_for_deletion(
    tx: &Transaction<'_>,
    agent: &str,
    deletion_id: &str,
    incarnation: u64,
    policy_version: u32,
    approved_conflict_roots: &[&str],
) -> Result<()> {
    let identity = fenced_identity_tx(tx, agent, incarnation).map_err(|_| {
        mark_ownership_unresolved(anyhow::anyhow!(
            "old-generation admission fence not active for agent {agent} incarnation {incarnation}"
        ))
    })?;
    if identity.status == AgentRegistryStatus::Active {
        return Err(mark_ownership_unresolved(anyhow::anyhow!(
            "old-generation admission fence not active for agent {agent}"
        )));
    }

    let raw_state: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(raw_state) = raw_state {
        let state: AgentState = serde_json::from_str(&raw_state).map_err(|_| {
            mark_ownership_unresolved(anyhow::anyhow!(
                "cannot prove workspace revocation for agent {agent}: agent_states payload is undecodable"
            ))
        })?;
        if state.id != agent {
            return Err(mark_ownership_unresolved(anyhow::anyhow!(
                "cannot prove workspace revocation for agent {agent}: agent_states identity mismatch"
            )));
        }
        if !state.attached_workspaces.is_empty()
            || state.active_workspace_entry.is_some()
            || state.worktree_session.is_some()
        {
            return Err(mark_ownership_unresolved(anyhow::anyhow!(
                "workspace authorization still active for agent {agent}"
            )));
        }
        if state.current_run_id.is_some()
            || state.current_turn_id.is_some()
            || state.current_execution_binding.is_some()
        {
            return Err(mark_ownership_unresolved(anyhow::anyhow!(
                "active execution binding remains in agent_states for agent {agent}"
            )));
        }
    }

    {
        let mut owned_stmt = tx.prepare(
            "SELECT task_id, identity_incarnation, status, payload_json
             FROM tasks
             WHERE owner_agent_id = ?1
             ORDER BY task_id",
        )?;
        let mut owned_rows = owned_stmt.query([agent])?;
        while let Some(row) = owned_rows.next()? {
            let task_id: String = row.get(0)?;
            let col_inc: Option<i64> = row.get(1)?;
            let col_status: String = row.get(2)?;
            let payload_json: String = row.get(3)?;
            if let Some(recorded_inc) = col_inc.and_then(|v| u64::try_from(v).ok()) {
                if recorded_inc != incarnation {
                    continue;
                }
            }
            if matches!(col_status.as_str(), "queued" | "running" | "cancelling") {
                return Err(mark_ownership_unresolved(anyhow::anyhow!(
                    "nonterminal task {task_id} still active for agent {agent}"
                )));
            }
            let task: TaskRecord = serde_json::from_str(&payload_json).map_err(|_| {
                mark_ownership_unresolved(anyhow::anyhow!(
                    "cannot prove task settlement for agent {agent}: task {task_id} payload is undecodable"
                ))
            })?;
            if !is_terminal_task_status(&task.status) {
                return Err(mark_ownership_unresolved(anyhow::anyhow!(
                    "nonterminal task {task_id} still active for agent {agent}"
                )));
            }
        }
    }

    // A bare `registration_conflict_retained` row in `deletion_resources` is
    // NOT revocation proof on its own (#5602): only exact roots approved via
    // `workspace_conflict_resolution(s)` on the original job may retain the
    // untouched conflicting `execution_root_entries` rows.
    let approved_set: BTreeSet<&str> = approved_conflict_roots.iter().copied().collect();
    let mut res_stmt = tx.prepare(
        "SELECT dr.execution_root_id, dr.status, dr.reason, r.payload_json
         FROM deletion_resources dr
         LEFT JOIN execution_root_entries r ON r.execution_root_id = dr.execution_root_id
         WHERE dr.deletion_id = ?1 AND dr.incarnation = ?2
         ORDER BY dr.execution_root_id",
    )?;
    let mut rows = res_stmt.query(params![deletion_id, incarnation])?;
    while let Some(row) = rows.next()? {
        let root_id: String = row.get(0)?;
        let res_status: String = row.get(1)?;
        let res_reason: Option<String> = row.get(2)?;
        let raw_root: Option<String> = row.get(3)?;
        let Some(raw_root) = raw_root else {
            continue;
        };
        let is_approved_conflict = approved_set.contains(root_id.as_str())
            && res_status == "retained"
            && res_reason.as_deref() == Some(REGISTRATION_CONFLICT_RETAINED_REASON);
        if is_approved_conflict {
            continue;
        }
        let decoded = decode_execution_root_entry_payload(&raw_root).map_err(|_| {
            mark_ownership_unresolved(anyhow::anyhow!(
                "cannot prove revocation on handed-off root {root_id} for agent {agent}: root payload is undecodable"
            ))
        })?;
        if decoded
            .worktree
            .as_ref()
            .is_some_and(|w| w.authorized_agent_ids.iter().any(|a| a == agent))
        {
            return Err(mark_ownership_unresolved(anyhow::anyhow!(
                "workspace authorization still active for agent {agent} on handed-off root {root_id}"
            )));
        }
    }

    // Legacy v1 handoffs retain active-occupancy release verification strictly
    // through `idx_workspace_occupancies_holder` (never scanning unrelated rows).
    if policy_version == LEGACY_DELETION_HANDOFF_POLICY_VERSION {
        let has_active_occ: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM workspace_occupancies
                WHERE holder_agent_id = ?1 AND released_at IS NULL
            )",
            [agent],
            |row| row.get(0),
        )?;
        if has_active_occ {
            return Err(mark_ownership_unresolved(anyhow::anyhow!(
                "workspace authorization still active for agent {agent}"
            )));
        }
    }
    Ok(())
}

/// Evaluate target-scoped Workspace handoff candidates, bindings, tasks, and
/// registered roots without writing any database rows and without scanning
/// unrelated root or occupancy history (#5843).
pub(crate) fn plan_handoff_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
    policy_version: u32,
    approved_conflict_resolutions: &[&RetainedConflictRootDecision],
    pending_isolation_root_ids: &BTreeSet<String>,
) -> Result<HandoffPlan> {
    let (plan, remaining_conflicts) = plan_handoff_collecting_conflicts_tx(
        tx,
        identity,
        job,
        policy_version,
        approved_conflict_resolutions,
        pending_isolation_root_ids,
    )?;
    if let Some(first) = remaining_conflicts.into_iter().next() {
        return Err(mark_workspace_conflict(first.message, first.diagnostic));
    }
    Ok(plan)
}

/// Like [`plan_handoff_tx`], but collects all remaining resolvable root
/// registration conflicts in Pass 3 instead of short-circuiting on the first
/// one so sequential `retain_conflicting_root` can verify the target root and
/// advance diagnostics to the next unresolved root (#5843).
pub(crate) fn plan_handoff_collecting_conflicts_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
    policy_version: u32,
    approved_conflict_resolutions: &[&RetainedConflictRootDecision],
    pending_isolation_root_ids: &BTreeSet<String>,
) -> Result<(HandoffPlan, Vec<RemainingRootConflict>)> {
    let agent = &job.agent_id;
    let incarnation = identity.incarnation;
    let is_legacy_v1 = policy_version == LEGACY_DELETION_HANDOFF_POLICY_VERSION;
    let mut candidates = BTreeSet::new();
    let mut known_root_ids = BTreeSet::new();
    let mut scoped_workspace_ids = BTreeSet::new();
    let mut active_projection_root_ids = BTreeSet::new();
    let mut active_projection_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut attached_workspaces = BTreeSet::new();
    let mut session_worktree_path: Option<PathBuf> = None;

    // 1. Target current bindings and still-effective workspace grants (`agent_states` PK).
    let state = {
        let mut stmt = tx.prepare(HANDOFF_SQL_AGENT_STATE_BY_PK)?;
        let mut rows = stmt
            .query_map([agent], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if let Some(raw_state) = rows.pop() {
            let state: AgentState = serde_json::from_str(&raw_state).map_err(|_| {
                mark_workspace_conflict(
                    format!(
                        "workspace handoff blocked for job {} (phase workspace): agent_states payload is undecodable",
                        job.deletion_id
                    ),
                    WorkspaceConflictDiagnostic {
                        conflict_type: "agent_state_undecodable".into(),
                        execution_root_id: None,
                        payload_execution_root_id: None,
                        next_step: next_step_for_unresolvable_conflict(
                            agent,
                            incarnation,
                            &job.deletion_id,
                            None,
                        ),
                    },
                )
            })?;
            Some(state)
        } else {
            None
        }
    };
    if let Some(state) = &state {
        if state.id != *agent {
            return Err(mark_workspace_conflict(
                format!(
                    "workspace handoff blocked for job {} (phase workspace): agent_states identity mismatch",
                    job.deletion_id
                ),
                WorkspaceConflictDiagnostic {
                    conflict_type: "agent_state_identity_mismatch".into(),
                    execution_root_id: None,
                    payload_execution_root_id: None,
                    next_step: next_step_for_unresolvable_conflict(
                        agent,
                        incarnation,
                        &job.deletion_id,
                        None,
                    ),
                },
            ));
        }
        ensure!(
            state.current_run_id.is_none()
                && state.current_turn_id.is_none()
                && state.current_execution_binding.is_none(),
            "active workspace during handoff"
        );
        for ws in &state.attached_workspaces {
            attached_workspaces.insert(ws.clone());
            scoped_workspace_ids.insert(ws.clone());
        }
        if let Some(entry) = &state.active_workspace_entry {
            active_projection_root_ids.insert(entry.execution_root_id.clone());
            active_projection_paths.insert(entry.execution_root.clone());
            known_root_ids.insert(entry.execution_root_id.clone());
            scoped_workspace_ids.insert(entry.workspace_id.clone());
            if entry.projection_kind == WorkspaceProjectionKind::GitWorktreeRoot {
                candidates.insert(entry.execution_root_id.clone());
            }
        }
        if let Some(session) = &state.worktree_session {
            session_worktree_path = Some(session.worktree_path.clone());
        }
    }

    // 2. Target-scoped tasks (`idx_tasks_owner_agent` + `idx_tasks_child_agent`).
    //    Verifies target owns no nonterminal tasks and discovers any task-referenced
    //    execution roots for this incarnation without scanning unrelated agents.
    {
        let mut owned_stmt = tx.prepare(HANDOFF_SQL_OWNED_TASKS_BY_OWNER)?;
        let mut owned_rows = owned_stmt.query([agent])?;
        while let Some(row) = owned_rows.next()? {
            let task_id: String = row.get(0)?;
            let col_inc: Option<i64> = row.get(1)?;
            let payload_json: String = row.get(2)?;
            if let Some(recorded_inc) = col_inc.and_then(|v| u64::try_from(v).ok()) {
                if recorded_inc != incarnation {
                    continue;
                }
            }
            let task: TaskRecord = serde_json::from_str(&payload_json).map_err(|_| {
                mark_workspace_conflict(
                    format!(
                        "workspace handoff blocked for job {} (phase workspace): task {} payload is undecodable",
                        job.deletion_id, task_id
                    ),
                    WorkspaceConflictDiagnostic {
                        conflict_type: "task_evidence_undecodable".into(),
                        execution_root_id: None,
                        payload_execution_root_id: None,
                        next_step: next_step_for_unresolvable_conflict(
                            agent,
                            incarnation,
                            &job.deletion_id,
                            None,
                        ),
                    },
                )
            })?;
            if !is_terminal_task_status(&task.status) {
                return Err(mark_workspace_conflict(
                    format!(
                        "workspace handoff blocked for job {} (phase workspace): nonterminal task {} still active (status={:?})",
                        job.deletion_id, task_id, task.status
                    ),
                    WorkspaceConflictDiagnostic {
                        conflict_type: "nonterminal_task_active".into(),
                        execution_root_id: None,
                        payload_execution_root_id: None,
                        next_step: next_step_for_unresolvable_conflict(
                            agent,
                            incarnation,
                            &job.deletion_id,
                            None,
                        ),
                    },
                ));
            }
            if let Some(detail) = task.detail.as_ref() {
                if let Some(root_id) = detail
                    .pointer("/worktree/registration/execution_root_id")
                    .and_then(serde_json::Value::as_str)
                    .or_else(|| {
                        detail
                            .get("execution_root_id")
                            .and_then(serde_json::Value::as_str)
                    })
                {
                    known_root_ids.insert(root_id.to_owned());
                }
                if let Some(ws_id) = detail
                    .pointer("/worktree/registration/workspace_id")
                    .and_then(serde_json::Value::as_str)
                    .or_else(|| {
                        detail
                            .get("workspace_id")
                            .and_then(serde_json::Value::as_str)
                    })
                {
                    scoped_workspace_ids.insert(ws_id.to_owned());
                }
            }
        }

        let mut child_stmt = tx.prepare(HANDOFF_SQL_CHILD_TASKS_BY_CHILD)?;
        let mut child_rows = child_stmt.query([agent])?;
        while let Some(row) = child_rows.next()? {
            let task_id: String = row.get(0)?;
            let payload_json: String = row.get(1)?;
            let task: TaskRecord = serde_json::from_str(&payload_json).map_err(|_| {
                mark_workspace_conflict(
                    format!(
                        "workspace handoff blocked for job {} (phase workspace): child-referencing task {} payload is undecodable",
                        job.deletion_id, task_id
                    ),
                    WorkspaceConflictDiagnostic {
                        conflict_type: "task_evidence_undecodable".into(),
                        execution_root_id: None,
                        payload_execution_root_id: None,
                        next_step: next_step_for_unresolvable_conflict(
                            agent,
                            incarnation,
                            &job.deletion_id,
                            None,
                        ),
                    },
                )
            })?;
            let matches_inc = task
                .target()
                .and_then(|t| t.incarnation)
                .is_none_or(|t_inc| t_inc == incarnation);
            if !matches_inc {
                continue;
            }
            if let Some(detail) = task.detail.as_ref() {
                if let Some(root_id) = detail
                    .pointer("/worktree/registration/execution_root_id")
                    .and_then(serde_json::Value::as_str)
                {
                    known_root_ids.insert(root_id.to_owned());
                }
                if let Some(ws_id) = detail
                    .pointer("/worktree/registration/workspace_id")
                    .and_then(serde_json::Value::as_str)
                {
                    scoped_workspace_ids.insert(ws_id.to_owned());
                }
            }
        }
    }

    // 3. Approved/pending conflict roots and any already-recorded deletion_resources.
    for decision in approved_conflict_resolutions {
        known_root_ids.insert(decision.execution_root_id.clone());
    }
    for root_id in pending_isolation_root_ids {
        known_root_ids.insert(root_id.clone());
    }
    {
        let mut existing_res = tx.prepare(
            "SELECT execution_root_id FROM deletion_resources
             WHERE deletion_id = ?1 AND incarnation = ?2
             ORDER BY execution_root_id",
        )?;
        for id in existing_res.query_map(params![job.deletion_id, incarnation], |r| {
            r.get::<_, String>(0)
        })? {
            known_root_ids.insert(id?);
        }
    }

    // 4. Legacy v1 `workspace_occupancies` lookup (explicit legacy compatibility
    //    only; #5845 removes all Policy v2 reads of `workspace_occupancies`).
    //
    //    - Policy v2 (#5843/#5845): Never queries, decodes, or mutates
    //      `workspace_occupancies`. Stale, missing, or abnormal rows in the
    //      retired table have zero effect on Policy v2 handoff.
    //    - Policy v1 (legacy compatibility): Preserves explicit legacy job
    //      validation & #5597 `legacy_released_at_occupancy_ids`.
    let mut occupancies_to_release = Vec::new();
    let mut occupancy_evidence = Vec::new();
    let mut raw_occupancy_rows = Vec::new();
    let mut legacy_released_at_occupancy_ids = Vec::new();
    let mut skipped_historical_occupancy_count: u64 = 0;
    if is_legacy_v1 {
        let agent_home_root_id = format!("canonical_root:agent_home:{agent}");
        let mut select = tx.prepare(
            "SELECT occupancy_id, execution_root_id, holder_agent_id, acquired_at, released_at, payload_json
             FROM workspace_occupancies
             WHERE holder_agent_id = ?1 OR execution_root_id = ?2
             ORDER BY occupancy_id",
        )?;
        let mut rows = select.query(params![agent, agent_home_root_id])?;
        while let Some(row) = rows.next()? {
            let col_occ_id: String = row.get(0)?;
            let col_root_id: String = row.get(1)?;
            let col_holder: String = row.get(2)?;
            let col_acquired: String = row.get(3)?;
            let col_released: Option<String> = row.get(4)?;
            let payload_json: String = row.get(5)?;
            let occ: WorkspaceOccupancyRecord =
                serde_json::from_str(&payload_json).map_err(|_| {
                    mark_workspace_conflict(
                        format!(
                            "workspace handoff blocked for job {} (phase workspace, root {}): workspace occupancy payload is undecodable",
                            job.deletion_id, col_root_id
                        ),
                        WorkspaceConflictDiagnostic {
                            conflict_type: "workspace_occupancy_undecodable".into(),
                            execution_root_id: Some(col_root_id.clone()),
                            payload_execution_root_id: None,
                            next_step: next_step_for_unresolvable_conflict(
                                agent,
                                incarnation,
                                &job.deletion_id,
                                Some(&col_root_id),
                            ),
                        },
                    )
                })?;
            if col_holder != *agent && occ.holder_agent_id != *agent {
                continue;
            }
            let released_at_match =
                classify_occupancy_released_at(occ.released_at, col_released.as_deref());
            if occ.occupancy_id != col_occ_id
                || occ.execution_root_id != col_root_id
                || occ.holder_agent_id != *agent
                || col_holder != *agent
                || timestamp(occ.acquired_at) != col_acquired
                || !released_at_match.is_consistent()
            {
                let payload_root =
                    (occ.execution_root_id != col_root_id).then(|| occ.execution_root_id.clone());
                return Err(mark_workspace_conflict(
                    format!(
                        "workspace handoff blocked for job {} (phase workspace, root {}): inconsistent workspace occupancy",
                        job.deletion_id, col_root_id
                    ),
                    WorkspaceConflictDiagnostic {
                        conflict_type: "workspace_occupancy_conflict".into(),
                        execution_root_id: Some(col_root_id.clone()),
                        payload_execution_root_id: payload_root,
                        next_step: next_step_for_occupancy_conflict(
                            agent,
                            incarnation,
                            &job.deletion_id,
                            &col_root_id,
                        ),
                    },
                ));
            }
            if released_at_match == OccupancyReleasedAtMatch::LegacyFullPrecisionUtc {
                legacy_released_at_occupancy_ids.push(occ.occupancy_id.clone());
            }
            raw_occupancy_rows.push(RawOccupancyRow {
                col_occ_id,
                col_root_id,
                col_holder,
                col_acquired,
                col_released,
                payload_json,
            });
            occupancy_evidence.push(occ.clone());
            if occ.released_at.is_some_and(|t| t < job.created_at) {
                skipped_historical_occupancy_count += 1;
                continue;
            }
            known_root_ids.insert(occ.execution_root_id.clone());
            candidates.insert(occ.execution_root_id.clone());
            if occ.released_at.is_none() {
                if occ.acquired_at < identity.created_at {
                    return Err(mark_workspace_conflict(
                        format!(
                            "workspace handoff blocked for job {} (phase workspace, root {}): cannot prove workspace occupancy belongs to incarnation {}",
                            job.deletion_id, occ.execution_root_id, incarnation
                        ),
                        WorkspaceConflictDiagnostic {
                            conflict_type: "workspace_occupancy_incarnation_unproven".into(),
                            execution_root_id: Some(occ.execution_root_id.clone()),
                            payload_execution_root_id: None,
                            next_step: next_step_for_unresolvable_conflict(
                                agent,
                                incarnation,
                                &job.deletion_id,
                                Some(&occ.execution_root_id),
                            ),
                        },
                    ));
                }
                occupancies_to_release.push(occ);
            }
        }
    }

    // If a legacy `worktree_session` path is present while `scoped_workspace_ids`
    // is empty, check the small `workspace_entries` registry to include its workspace.
    if let Some(session_path) = session_worktree_path.as_ref() {
        if scoped_workspace_ids.is_empty() {
            for ws in workspace_entries_on(tx)? {
                if session_path.starts_with(&ws.workspace_anchor)
                    || ws
                        .workspace_anchor
                        .parent()
                        .is_some_and(|p| session_path.starts_with(p))
                {
                    scoped_workspace_ids.insert(ws.workspace_id);
                }
            }
        }
    }

    // 5. Pass 1 (Target-Scoped Indexed Lookup — ZERO full-table scan of
    //    `execution_root_entries`!): query ONLY by Primary Key (`known_root_ids`)
    //    and `idx_execution_root_entries_workspace` (`scoped_workspace_ids`).
    let raw_rows = {
        let mut by_id: BTreeMap<String, RawRootRow> = BTreeMap::new();
        if !known_root_ids.is_empty() {
            let ids_json = serde_json::to_string(&known_root_ids)?;
            let mut select = tx.prepare(HANDOFF_SQL_ROOTS_BY_PK_SET)?;
            let rows = select.query_map([ids_json], |r| {
                Ok(RawRootRow {
                    col_id: r.get(0)?,
                    col_workspace_id: r.get(1)?,
                    col_path: r.get(2)?,
                    col_root_kind: r.get(3)?,
                    col_removed_at: r.get(4)?,
                    payload_json: r.get(5)?,
                })
            })?;
            for row in rows {
                let raw = row?;
                by_id.insert(raw.col_id.clone(), raw);
            }
        }
        if !scoped_workspace_ids.is_empty() {
            let ws_json = serde_json::to_string(&scoped_workspace_ids)?;
            let mut select = tx.prepare(HANDOFF_SQL_ROOTS_BY_WORKSPACE_SET)?;
            let rows = select.query_map([ws_json], |r| {
                Ok(RawRootRow {
                    col_id: r.get(0)?,
                    col_workspace_id: r.get(1)?,
                    col_path: r.get(2)?,
                    col_root_kind: r.get(3)?,
                    col_removed_at: r.get(4)?,
                    payload_json: r.get(5)?,
                })
            })?;
            for row in rows {
                let raw = row?;
                by_id.entry(raw.col_id.clone()).or_insert(raw);
            }
        }
        by_id.into_values().collect::<Vec<_>>()
    };

    let mut decoded_rows: Vec<DecodedRootCandidate> = Vec::with_capacity(raw_rows.len());
    for raw in raw_rows {
        let Ok(root) = decode_execution_root_entry_payload(&raw.payload_json) else {
            // Undecodable row cannot be proven unrelated: roll back the entire
            // handoff and park immediately without leaking raw payload bytes.
            return Err(mark_workspace_conflict(
                format!(
                    "workspace handoff blocked for job {} (phase workspace, root {}): root registration payload is undecodable",
                    job.deletion_id, raw.col_id
                ),
                WorkspaceConflictDiagnostic {
                    conflict_type: "root_registration_undecodable".into(),
                    execution_root_id: Some(raw.col_id.clone()),
                    payload_execution_root_id: None,
                    next_step: next_step_for_unresolvable_conflict(
                        agent,
                        incarnation,
                        &job.deletion_id,
                        Some(&raw.col_id),
                    ),
                },
            ));
        };
        let id_mismatch = root.execution_root_id != raw.col_id;
        let removed_mismatch = raw.col_removed() != root.removed_at.is_some();
        decoded_rows.push(DecodedRootCandidate {
            raw,
            root,
            id_mismatch,
            removed_mismatch,
            associated: false,
            tombstone_payload_repair: false,
        });
    }

    // Pass 2: Fixpoint association expansion across column ID, payload ID
    // (including cross-references), registrar & incarnation (kept separate from
    // historical `authorized_agent_ids`), active projections, session path, and
    // candidate set. Historical `authorized_agent_ids` alone does NOT grant
    // access or associate an unrelated peer root (#5843).
    let mut associated_ids: BTreeSet<String> = candidates
        .iter()
        .chain(active_projection_root_ids.iter())
        .chain(known_root_ids.iter())
        .cloned()
        .collect();
    if is_legacy_v1 {
        for occ in occupancy_evidence
            .iter()
            .filter(|occ| occ.acquired_at >= identity.created_at)
        {
            associated_ids.insert(occ.execution_root_id.clone());
        }
    }
    loop {
        let mut changed = false;
        for row in &mut decoded_rows {
            if row.associated {
                continue;
            }
            let by_id = associated_ids.contains(&row.raw.col_id)
                || associated_ids.contains(&row.root.execution_root_id);
            let by_active_path = active_projection_paths.contains(&row.root.filesystem_path)
                || active_projection_paths
                    .iter()
                    .any(|p| p.to_str() == Some(row.raw.col_path.as_str()));
            let by_session_path = session_worktree_path.as_ref().is_some_and(|session_path| {
                *session_path == row.root.filesystem_path
                    || session_path.to_str() == Some(row.raw.col_path.as_str())
            });
            // Check `registered_by_agent_id` + `registered_by_incarnation`
            // separately from historical `authorized_agent_ids` (#5843).
            let by_registrar = row.root.worktree.as_ref().is_some_and(|tree| {
                let registrar = tree.registered_by_agent_id.as_deref() == Some(agent);
                let owner = registrar && tree.registered_by_incarnation == Some(incarnation);
                let legacy_registrar = registrar && tree.registered_by_incarnation.is_none();
                owner || legacy_registrar
            });
            let by_non_worktree_attachment = row.root.root_kind
                != WorkspaceProjectionKind::GitWorktreeRoot
                && (attached_workspaces.contains(&row.root.workspace_id)
                    || attached_workspaces.contains(&row.raw.col_workspace_id));
            if by_id
                || by_active_path
                || by_session_path
                || by_registrar
                || by_non_worktree_attachment
            {
                row.associated = true;
                changed = true;
                associated_ids.insert(row.raw.col_id.clone());
                associated_ids.insert(row.root.execution_root_id.clone());
            }
        }
        if !changed {
            break;
        }
    }

    // Pass 3: Decide on every inconsistent row BEFORE mutating any state.
    let mut healthy_rows = Vec::new();
    let mut isolated_conflict_rows = Vec::new();
    let mut matched_approved_ids = BTreeSet::new();
    let mut remaining_conflicts = Vec::new();
    let mut skipped_unrelated_root_count: u64 = 0;
    for mut row in decoded_rows {
        if !row.inconsistent() {
            healthy_rows.push(row);
            continue;
        }
        if row.proven_unrelated(agent, incarnation, &attached_workspaces) {
            // Positively proven unrelated to this deleting agent/incarnation:
            // count, skip, and leave the row untouched in execution_root_entries.
            skipped_unrelated_root_count += 1;
            continue;
        }
        // A column tombstone with a missing payload tombstone is a recoverable
        // interrupted metadata write, but only when the row is wholly
        // unrelated to this deleting incarnation. Do not broaden this to
        // payload->column resurrection or to ID drift: those remain explicit
        // conflicts requiring operator evidence.
        if confirmed_stale_tombstone_tx(tx, &row, job, is_legacy_v1)? {
            let removed_at = row
                .raw
                .col_removed_at
                .as_deref()
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                .map(|value| value.with_timezone(&chrono::Utc))
                .expect("confirmed stale tombstone has a parseable removed_at");
            row.root.removed_at = Some(removed_at);
            row.tombstone_payload_repair = true;
            healthy_rows.push(row);
            continue;
        }
        let conflict_type = if row.associated {
            row.conflict_type().to_owned()
        } else {
            format!("ambiguous_{}", row.conflict_type())
        };
        let payload_root_id = row.id_mismatch.then(|| row.root.execution_root_id.clone());

        if pending_isolation_root_ids.contains(&row.raw.col_id) || job.force_delete_audit.is_some()
        {
            isolated_conflict_rows.push(row);
            continue;
        }
        if let Some(decision) = approved_conflict_resolutions
            .iter()
            .copied()
            .find(|d| d.execution_root_id == row.raw.col_id)
        {
            let live_digest = conflict_evidence_digest(
                identity,
                job,
                decision.stopped_at,
                &row.raw,
                &occupancy_evidence,
            )?;
            if decision.incarnation == incarnation && live_digest == decision.evidence_sha256 {
                matched_approved_ids.insert(decision.execution_root_id.clone());
                isolated_conflict_rows.push(row);
                continue;
            }
            return Err(mark_workspace_conflict(
                format!(
                    "workspace handoff blocked for job {} (phase workspace, root {}): retained-conflict resolution evidence changed before consumption",
                    job.deletion_id, row.raw.col_id
                ),
                WorkspaceConflictDiagnostic {
                    conflict_type: "conflict_resolution_evidence_changed".into(),
                    execution_root_id: Some(row.raw.col_id.clone()),
                    payload_execution_root_id: payload_root_id,
                    next_step: next_step_for_resolvable_conflict(
                        agent,
                        incarnation,
                        &job.deletion_id,
                        &row.raw.col_id,
                    ),
                },
            ));
        }

        let next_step = next_step_for_resolvable_conflict(
            agent,
            incarnation,
            &job.deletion_id,
            &row.raw.col_id,
        );
        remaining_conflicts.push(RemainingRootConflict {
            message: format!(
                "workspace handoff blocked for job {} (phase workspace, root {}): inconsistent root registration ({conflict_type})",
                job.deletion_id, row.raw.col_id
            ),
            diagnostic: WorkspaceConflictDiagnostic {
                conflict_type,
                execution_root_id: Some(row.raw.col_id.clone()),
                payload_execution_root_id: payload_root_id,
                next_step,
            },
        });
    }

    for decision in approved_conflict_resolutions {
        if !matched_approved_ids.contains(&decision.execution_root_id) {
            return Err(mark_workspace_conflict(
                format!(
                    "workspace handoff blocked for job {} (phase workspace, root {}): approved conflict registration disappeared or changed before consumption",
                    job.deletion_id, decision.execution_root_id
                ),
                WorkspaceConflictDiagnostic {
                    conflict_type: "conflict_resolution_evidence_changed".into(),
                    execution_root_id: Some(decision.execution_root_id.clone()),
                    payload_execution_root_id: None,
                    next_step: next_step_for_unresolvable_conflict(
                        agent,
                        incarnation,
                        &job.deletion_id,
                        Some(&decision.execution_root_id),
                    ),
                },
            ));
        }
    }

    Ok((
        HandoffPlan {
            state,
            candidates,
            occupancies_to_release,
            occupancy_evidence,
            raw_occupancy_rows,
            legacy_released_at_occupancy_ids,
            skipped_historical_occupancy_count,
            skipped_unrelated_root_count,
            healthy_rows,
            isolated_conflict_rows,
        },
        remaining_conflicts,
    ))
}

fn confirmed_stale_tombstone_tx(
    tx: &Transaction<'_>,
    row: &DecodedRootCandidate,
    job: &AgentDeletionJob,
    is_legacy_v1: bool,
) -> Result<bool> {
    if row.associated
        || row.id_mismatch
        || row.raw.col_removed_at.is_none()
        || row.root.removed_at.is_some()
        || row.root.worktree.is_some()
        || row.root.root_kind != WorkspaceProjectionKind::GitWorktreeRoot
    {
        return Ok(false);
    }

    let Some(removed_at) = row
        .raw
        .col_removed_at
        .as_deref()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&chrono::Utc))
    else {
        return Ok(false);
    };

    // A row written immediately before this deletion is ambiguous; only a
    // historical tombstone may be repaired without operator evidence.
    if removed_at >= job.created_at - chrono::Duration::seconds(1) {
        return Ok(false);
    }
    if Path::new(&row.raw.col_path).exists() || row.root.filesystem_path.exists() {
        return Ok(false);
    }

    if crate::runtime_db::ExecutionRootEntryRepository::has_live_worktree_references_on(
        tx,
        &row.root,
        None,
        is_legacy_v1,
        None,
    )? {
        return Ok(false);
    }

    let has_deletion_resource: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM deletion_resources
            WHERE execution_root_id = ?1
        )",
        [&row.raw.col_id],
        |r| r.get(0),
    )?;
    Ok(!has_deletion_resource)
}

fn ownership_unproven_basis(
    root: &ExecutionRootEntry,
    agent: &str,
    incarnation: u64,
) -> &'static str {
    let Some(tree) = &root.worktree else {
        return "occupancy_only_missing_worktree_metadata";
    };
    if tree.registered_by_agent_id.as_deref() != Some(agent) {
        return "registered_by_other_or_unknown_agent";
    }
    match tree.registered_by_incarnation {
        None => "missing_registrar_incarnation",
        Some(recorded) if recorded != incarnation => "registered_by_other_incarnation",
        Some(_) => {
            if tree.provenance != WorktreeProvenance::RuntimeCreated {
                "non_runtime_created_provenance"
            } else if tree.generation.is_none() {
                "missing_checkout_generation"
            } else {
                "ownership_unproven"
            }
        }
    }
}

fn validate_post_commit_handoff_tx(
    tx: &Transaction<'_>,
    job: &AgentDeletionJob,
    policy: HandoffPolicyState,
) -> Result<()> {
    if policy.completed {
        return Err(mark_ownership_unresolved(anyhow::anyhow!(
            "workspace handoff marker contradiction for job {}: deletion_handoffs.completed_at is already set while job is in Workspace",
            job.deletion_id
        )));
    }
    for receipt in job.workspace_conflict_resolutions_iter() {
        if receipt.invalidated_at.is_none() {
            if receipt.incarnation != policy.incarnation || receipt.consumed_at.is_none() {
                return Err(mark_ownership_unresolved(anyhow::anyhow!(
                    "workspace handoff marker contradiction for job {}: handed_off_at is set but workspace_conflict_resolution receipt for {} is unconsumed or mismatched",
                    job.deletion_id,
                    receipt.execution_root_id
                )));
            }
            let retained_exists: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM deletion_resources
                    WHERE deletion_id = ?1
                      AND incarnation = ?2
                      AND execution_root_id = ?3
                      AND status = 'retained'
                      AND reason = ?4
                )",
                params![
                    job.deletion_id,
                    policy.incarnation,
                    receipt.execution_root_id,
                    REGISTRATION_CONFLICT_RETAINED_REASON
                ],
                |row| row.get(0),
            )?;
            if !retained_exists {
                return Err(mark_ownership_unresolved(anyhow::anyhow!(
                    "workspace handoff marker contradiction for job {}: consumed conflict resolution root {} missing from deletion_resources",
                    job.deletion_id,
                    receipt.execution_root_id
                )));
            }
        }
    }
    if let Some(receipt) = &job.policy_migration {
        if receipt.invalidated_at.is_none()
            && (receipt.incarnation != policy.incarnation || receipt.consumed_at.is_none())
        {
            return Err(mark_ownership_unresolved(anyhow::anyhow!(
                "workspace handoff marker contradiction for job {}: handed_off_at is set but policy_migration receipt is unconsumed or mismatched",
                job.deletion_id
            )));
        }
    }
    let approved_conflict_roots = approved_conflict_roots_for_job(job, policy.incarnation);
    assert_revoked_for_deletion(
        tx,
        &job.agent_id,
        &job.deletion_id,
        policy.incarnation,
        policy.policy_version,
        &approved_conflict_roots,
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn transfer_fixture(db: &RuntimeDb, job: &AgentDeletionJob) -> Result<()> {
    let mut running = job.clone();
    running.status = AgentDeletionStatus::Running;
    running.phase = AgentDeletionPhase::Workspace;
    db.agent_deletions().update(&running)?;
    let _ = transfer(db, &running)?;
    db.agent_deletions().update(job)?;
    Ok(())
}

/// Execute the atomic Workspace handoff transaction.
///
/// `HandoffOutcome::Unversioned` means an unversioned checkpoint; only that
/// case uses the legacy worker.
#[allow(dead_code)]
pub(crate) fn transfer(db: &RuntimeDb, job: &AgentDeletionJob) -> Result<HandoffOutcome> {
    transfer_with_live_executions(db, job, &[])
}

pub(crate) fn transfer_with_live_executions(
    db: &RuntimeDb,
    job: &AgentDeletionJob,
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<HandoffOutcome> {
    db.transaction(|tx| {
        #[cfg(all(test, holon_lib_test_shard = "b"))]
        super::tests::handoff_tests::mark("identity");
        let Some(policy) = policy_tx(tx, job)? else {
            return Ok(HandoffOutcome::Unversioned);
        };
        let incarnation = policy.incarnation;
        let agent = &job.agent_id;
        let identity = fenced_identity_tx(tx, agent, incarnation)?;
        let payload: String = tx.query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id=?1 AND deletion_id=?2 AND status=?3 AND phase=?4",
            params![
                agent,
                job.deletion_id,
                enum_string(&AgentDeletionStatus::Running)?,
                enum_string(&AgentDeletionPhase::Workspace)?
            ],
            |r| r.get(0),
        )?;
        ensure!(
            identity.status == AgentRegistryStatus::Deleting
                && serde_json::from_str::<AgentDeletionJob>(&payload)? == *job
                && proof_tx(tx, agent)?
                    .is_some_and(|p| p.incarnation == incarnation && p.settled && !p.purged),
            "workspace handoff requires current settled incarnation"
        );
        assert_execution_settled_tx(tx, agent)?;
        #[cfg(all(test, holon_lib_test_shard = "b"))]
        super::tests::handoff_tests::mark("audit");
        // Rebuild on every transaction attempt. Strict usage indexes even removed
        // roots and ignores occupancy rows and authorization lists. Tombstone
        // repairs and pruning therefore leave the usage inputs unchanged through
        // the last owner check. Peer authorization is checked separately.
        let mut usage_for = strict_usage_reader_tx(tx, live_executions);
        let mut foreign_workspace = false;
        if let Some(audit) = &job.force_delete_audit {
            for root_id in &audit.disposition_summary.external_root_ids {
                if let Some(root) =
                    crate::runtime_db::ExecutionRootEntryRepository::get_on(tx, root_id)?
                {
                    let peer_authorized = root.worktree.as_ref().is_some_and(|w| {
                        w.authorized_agent_ids.iter().any(|a| a != agent)
                    });
                    let peer_active_occ = if policy.policy_version
                        == LEGACY_DELETION_HANDOFF_POLICY_VERSION
                    {
                        tx.query_row(
                            "SELECT EXISTS(
                                SELECT 1 FROM workspace_occupancies
                                WHERE execution_root_id = ?1
                                  AND released_at IS NULL
                                  AND holder_agent_id != ?2
                            )",
                            params![root_id, agent],
                            |r| r.get::<_, bool>(0),
                        )?
                    } else {
                        false
                    };
                    if peer_authorized || peer_active_occ {
                        foreign_workspace = true;
                        break;
                    }
                    #[cfg(all(test, holon_lib_test_shard = "b"))]
                    super::tests::handoff_tests::mark("audit_usage");
                    let usage = usage_for(
                        &WorkspaceUsageQuery::for_workspace(&root.workspace_id)
                            .with_execution_root(&root.execution_root_id),
                    )?;
                    #[cfg(all(test, holon_lib_test_shard = "b"))]
                    super::tests::handoff_tests::mark("audit");
                    if usage.has_other_holders(agent, Some(incarnation)) || !usage.is_complete() {
                        foreign_workspace = true;
                        break;
                    }
                }
            }
        }
        if policy.handed_off {
            validate_post_commit_handoff_tx(tx, job, policy)?;
            return Ok(HandoffOutcome::Completed {
                foreign_workspace,
                auto_isolated_resolutions: Vec::new(),
                conflict_resolution_consumed_at: job
                    .workspace_conflict_resolution
                    .as_ref()
                    .and_then(|r| r.consumed_at),
                reverify_consumed_at: job
                    .workspace_reverify
                    .as_ref()
                    .and_then(|r| r.consumed_at),
                policy_migration_consumed_at: job
                    .policy_migration
                    .as_ref()
                    .and_then(|r| r.consumed_at),
            });
        }

        let active_resolutions: Vec<&RetainedConflictRootDecision> = job
            .workspace_conflict_resolutions_iter()
            .filter(|r| r.consumed_at.is_none() && r.invalidated_at.is_none())
            .collect();
        let active_reverify = job
            .workspace_reverify
            .as_ref()
            .filter(|r| r.consumed_at.is_none() && r.invalidated_at.is_none());
        let active_policy_migration: Option<&DeletionPolicyMigrationDecision> = job
            .policy_migration
            .as_ref()
            .filter(|r| r.consumed_at.is_none() && r.invalidated_at.is_none());

        let empty_pending = BTreeSet::new();
        #[cfg(all(test, holon_lib_test_shard = "b"))]
        super::tests::handoff_tests::mark("plan");
        let mut plan = plan_handoff_tx(
            tx,
            &identity,
            job,
            policy.policy_version,
            &active_resolutions,
            &empty_pending,
        )?;
        if let Some(decision) = active_reverify {
            let live_digest = reverify_evidence_digest(&identity, job, decision.stopped_at, &plan)?;
            if decision.incarnation != incarnation
                || plan.legacy_released_at_occupancy_ids != decision.legacy_occupancy_ids
                || live_digest != decision.evidence_sha256
            {
                return Err(mark_workspace_conflict(
                    format!(
                        "workspace handoff blocked for job {} (phase workspace): workspace re-verification evidence changed before execution",
                        job.deletion_id
                    ),
                    WorkspaceConflictDiagnostic {
                        conflict_type: "workspace_reverify_evidence_changed".into(),
                        execution_root_id: None,
                        payload_execution_root_id: None,
                        next_step: format!(
                            "inspect drifted workspace evidence for job {} (agent {agent}, incarnation {incarnation}) read-only \
                             (`holon agent deletions --deletion-id {}`, `holon agent status {agent}`, `holon workspace reconcile`); \
                             once verified, re-submit: holon agent delete {agent} --resolve reverify-workspace \
                             --expected-incarnation {incarnation} --deletion-id {} — \
                             do not edit the database directly, abandon as a fix, or force-delete to bypass",
                            job.deletion_id, job.deletion_id, job.deletion_id
                        ),
                    },
                ));
            }
        }
        if let Some(decision) = active_policy_migration {
            let live_digest = policy_migration_evidence_digest(
                &identity,
                job,
                decision.stopped_at,
                decision.from_policy_version,
                decision.to_policy_version,
                &plan,
            )?;
            if decision.incarnation != incarnation
                || decision.to_policy_version != policy.policy_version
                || live_digest != decision.evidence_sha256
            {
                return Err(mark_workspace_conflict(
                    format!(
                        "workspace handoff blocked for job {} (phase workspace): policy migration evidence changed before execution",
                        job.deletion_id
                    ),
                    WorkspaceConflictDiagnostic {
                        conflict_type: "policy_migration_evidence_changed".into(),
                        execution_root_id: None,
                        payload_execution_root_id: None,
                        next_step: format!(
                            "inspect drifted workspace evidence for job {} (agent {agent}, incarnation {incarnation}) read-only \
                             (`holon agent deletions --deletion-id {}`, `holon agent status {agent}`, `holon workspace reconcile`) \
                             before re-running policy migration preflight",
                            job.deletion_id, job.deletion_id
                        ),
                    },
                ));
            }
        }
        let now = Utc::now();

        // All validation passed; now apply mutations atomically.
        #[cfg(all(test, holon_lib_test_shard = "b"))]
        super::tests::handoff_tests::mark("write");
        let released_occupancy_count = plan.occupancies_to_release.len() as u64;
        for occ in &mut plan.occupancies_to_release {
            occ.released_at = Some(now);
            crate::runtime_db::evidence::upsert_workspace_occupancy_tx(tx, occ)?;
        }

        // Preserve every isolated conflicting registration untouched in
        // execution_root_entries and record each as a non-retryable retained
        // resource so it is never misclassified as `registration_missing` and
        // never removed from Git or disk.
        let mut isolated_root_ids = BTreeMap::new();
        let mut handed_off_resource_count: u64 = 0;
        for isolated in &plan.isolated_conflict_rows {
            plan.candidates.remove(&isolated.raw.col_id);
            plan.candidates.remove(&isolated.root.execution_root_id);
            isolated_root_ids.insert(isolated.raw.col_id.clone(), isolated.conflict_type());
            let basis = format!("registration_conflict_isolated:{}", isolated.conflict_type());
            tx.execute(
                "INSERT INTO deletion_resources(deletion_id,incarnation,execution_root_id,
                    registration_hash,generation_token,status,reason,evidence_basis,updated_at)
                 VALUES (?1,?2,?3,NULL,NULL,'retained',?4,?5,?6)",
                params![
                    job.deletion_id,
                    incarnation,
                    isolated.raw.col_id,
                    REGISTRATION_CONFLICT_RETAINED_REASON,
                    basis,
                    timestamp(now)
                ],
            )?;
            handed_off_resource_count += 1;
        }

        // Count active (non-removed) roots per filesystem path so multi-candidate
        // paths are recorded for inspection without claiming a checkout by path (#5843).
        let mut active_path_counts: BTreeMap<PathBuf, usize> = BTreeMap::new();
        for entry in &plan.healthy_rows {
            if !entry.raw.col_removed() {
                *active_path_counts
                    .entry(entry.root.filesystem_path.clone())
                    .or_insert(0) += 1;
            }
        }

        for entry in plan.healthy_rows {
            let removed = entry.raw.col_removed();
            let id = entry.raw.col_id;
            let mut root = entry.root;
            let multi_candidate_path = !removed
                && active_path_counts
                    .get(&root.filesystem_path)
                    .copied()
                    .unwrap_or(0)
                    > 1;
            // Separate `registered_by_agent_id` + incarnation ownership from
            // historical `authorized_agent_ids`: a historical list hit alone
            // never proves ownership or associates a non-owned peer root into
            // `deletion_resources` (#5843).
            let mut associated = plan.candidates.remove(&id)
                || plan
                    .state
                    .as_ref()
                    .and_then(|s| s.worktree_session.as_ref())
                    .is_some_and(|s| s.worktree_path == root.filesystem_path);
            let mut reason = Some("ownership_unproven");
            let mut evidence_basis = ownership_unproven_basis(&root, agent, incarnation);
            if let Some(tree) = &mut root.worktree {
                let registrar = tree.registered_by_agent_id.as_ref() == Some(agent);
                let owner = registrar && tree.registered_by_incarnation == Some(incarnation);
                let legacy_registrar = registrar && tree.registered_by_incarnation.is_none();
                let authorized = tree.authorized_agent_ids.contains(agent);
                associated |= owner || legacy_registrar;
                // Only prune target's entry from `authorized_agent_ids` on roots
                // already associated with this target's scoped handoff; leave
                // unrelated/shared peer registrations untouched.
                let prune_authorized = authorized && associated;
                if prune_authorized {
                    tree.authorized_agent_ids.retain(|a| a != agent);
                }
                if multi_candidate_path {
                    reason = Some("registration_changed");
                    evidence_basis = "multiple_candidate_registrations_for_path";
                } else if owner
                    && tree.provenance == WorktreeProvenance::RuntimeCreated
                    && tree.generation.is_some()
                {
                    if tree.removal_intent.is_some() {
                        reason = Some("existing_intent");
                        evidence_basis = "existing_worktree_removal_intent";
                    } else if !tree.authorized_agent_ids.is_empty() {
                        reason = Some("shared");
                        evidence_basis = "shared_with_other_authorized_holders";
                    } else {
                        #[cfg(all(test, holon_lib_test_shard = "b"))]
                        super::tests::handoff_tests::mark("owner_usage");
                        let usage = usage_for(
                            &WorkspaceUsageQuery::for_workspace(&root.workspace_id)
                                .with_execution_root(&id),
                        )?;
                        #[cfg(all(test, holon_lib_test_shard = "b"))]
                        super::tests::handoff_tests::mark("write");
                        if usage.has_other_holders(agent, Some(incarnation)) || !usage.is_complete()
                        {
                            reason = Some("shared");
                            evidence_basis = "shared_with_other_active_holders";
                        } else {
                            reason = None;
                            evidence_basis = "owned_runtime_worktree_pending_reclaim";
                        }
                    }
                }
                if prune_authorized || entry.tombstone_payload_repair {
                    holon_storage::evidence::upsert_execution_root_entry_unchecked_tx(tx, &root)?;
                }
            } else if multi_candidate_path {
                reason = Some("registration_changed");
                evidence_basis = "multiple_candidate_registrations_for_path";
            }
            if entry.tombstone_payload_repair && root.worktree.is_none() {
                holon_storage::evidence::upsert_execution_root_entry_unchecked_tx(tx, &root)?;
            }
            if associated && root.root_kind == WorkspaceProjectionKind::GitWorktreeRoot && !removed {
                if task_retained(tx, &root)? {
                    reason = Some("task_retained");
                    evidence_basis = "task_retained_for_review";
                }
                let resource_status = if multi_candidate_path {
                    "retained"
                } else {
                    "pending"
                };
                tx.execute(
                    "INSERT INTO deletion_resources(deletion_id,incarnation,execution_root_id,
                        registration_hash,generation_token,status,reason,evidence_basis,updated_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                    params![
                        job.deletion_id,
                        incarnation,
                        id,
                        (!multi_candidate_path)
                            .then(|| registration_hash(&root))
                            .transpose()?,
                        (!multi_candidate_path)
                            .then(|| {
                                root.worktree
                                    .as_ref()
                                    .and_then(|w| w.generation.as_ref())
                                    .map(|g| g.token.as_str())
                            })
                            .flatten(),
                        resource_status,
                        reason,
                        evidence_basis,
                        timestamp(now)
                    ],
                )?;
                handed_off_resource_count += 1;
            }
        }

        for id in plan.candidates {
            tx.execute(
                "INSERT INTO deletion_resources(deletion_id,incarnation,execution_root_id,status,reason,evidence_basis,updated_at)
                 VALUES (?1,?2,?3,'pending','registration_missing','associated_without_root_registration',?4)",
                params![job.deletion_id, incarnation, id, timestamp(now)],
            )?;
            handed_off_resource_count += 1;
        }

        if let Some(state) = &mut plan.state {
            state.attached_workspaces.clear();
            state.active_workspace_entry = None;
            state.worktree_session = None;
            upsert_agent_state_tx(tx, state)?;
        }

        // Record minimal content-free handoff audit inside the transaction
        // (host-scoped, agent_id = None so it survives private history purge).
        // Failure here rolls back the entire handoff transaction (#5602).
        append_audit_event_tx(
            tx,
            None,
            &AuditEvent::legacy(
                "agent_deletion_workspace_handed_off",
                json!({
                    "deletion_id": job.deletion_id,
                    "agent_id": agent,
                    "incarnation": incarnation,
                    "policy_version": policy.policy_version,
                    "handed_off_at": now,
                    "released_occupancy_count": released_occupancy_count,
                    "skipped_historical_occupancy_count": plan.skipped_historical_occupancy_count,
                    "skipped_unrelated_root_count": plan.skipped_unrelated_root_count,
                    "handed_off_resource_count": handed_off_resource_count,
                    "isolated_conflict_count": isolated_root_ids.len(),
                    "git_mutated": false,
                }),
            ),
        )?;

        let mut auto_isolated_resolutions = Vec::new();
        if let Some(force_audit) = &job.force_delete_audit {
            for isolated in &plan.isolated_conflict_rows {
                let already_approved = active_resolutions
                    .iter()
                    .any(|r| r.execution_root_id == isolated.raw.col_id);
                if !already_approved {
                    let conflict_label = if isolated.associated {
                        isolated.conflict_type().to_owned()
                    } else {
                        format!("ambiguous_{}", isolated.conflict_type())
                    };
                    let digest = conflict_evidence_digest(
                        &identity,
                        job,
                        now,
                        &isolated.raw,
                        &plan.occupancy_evidence,
                    )?;
                    auto_isolated_resolutions.push(RetainedConflictRootDecision {
                        incarnation,
                        execution_root_id: isolated.raw.col_id.clone(),
                        conflict_type: conflict_label,
                        stopped_at: now,
                        decided_at: now,
                        evidence_sha256: digest,
                        consumed_at: Some(now),
                        invalidated_at: None,
                    });
                    super::conflict_resolution::record_force_delete_recovery_decision_tx(
                        tx,
                        &job.deletion_id,
                        job,
                        crate::types::ForceDeleteRecoveryDecisionSummary {
                            decision: "retain_conflicting_root".into(),
                            operator: force_audit.control_principal.clone(),
                            decided_at: now,
                            execution_root_id: Some(isolated.raw.col_id.clone()),
                        },
                    )?;
                }
            }
        }

        let record_conflict_consumed =
            !isolated_root_ids.is_empty() && (!active_resolutions.is_empty() || !auto_isolated_resolutions.is_empty());
        let record_reverify_consumed = active_reverify.is_some();
        let record_policy_migration_consumed = active_policy_migration.is_some();
        let mut updated_job_after_consumption = job.clone();
        for decision in &auto_isolated_resolutions {
            updated_job_after_consumption.record_workspace_conflict_resolution(decision.clone());
        }
        let (conflict_resolution_consumed_at, reverify_consumed_at, policy_migration_consumed_at) =
            if record_conflict_consumed
                || record_reverify_consumed
                || record_policy_migration_consumed
            {
                if record_conflict_consumed {
                    updated_job_after_consumption.mark_unconsumed_conflict_resolutions_consumed(now);
                }
                if record_reverify_consumed {
                    if let Some(receipt) = &mut updated_job_after_consumption.workspace_reverify {
                        receipt.consumed_at = Some(now);
                    }
                }
                if record_policy_migration_consumed {
                    if let Some(receipt) = &mut updated_job_after_consumption.policy_migration {
                        receipt.consumed_at = Some(now);
                    }
                }
                updated_job_after_consumption.updated_at = now;
                ensure!(
                    tx.execute(
                        "UPDATE agent_deletion_jobs SET updated_at=?1, payload_json=?2
                         WHERE agent_id=?3 AND deletion_id=?4",
                        params![
                            timestamp(now),
                            serde_json::to_string(&updated_job_after_consumption)?,
                            agent,
                            job.deletion_id
                        ]
                    )? == 1,
                    "lost deletion checkpoint while recording workspace decision consumption"
                );
                (
                    record_conflict_consumed.then_some(now),
                    record_reverify_consumed.then_some(now),
                    record_policy_migration_consumed.then_some(now),
                )
            } else {
                (None, None, None)
            };

        let approved_conflict_roots =
            approved_conflict_roots_for_job(&updated_job_after_consumption, incarnation);
        assert_revoked_for_deletion(
            tx,
            agent,
            &job.deletion_id,
            incarnation,
            policy.policy_version,
            &approved_conflict_roots,
        )?;

        // Mark `handed_off_at` LAST in the transaction after revocation,
        // pending/retained resource writes, minimal audit, and admission re-check.
        ensure!(
            tx.execute(
                "UPDATE deletion_handoffs
                 SET handed_off_at = ?2,
                     identity_status = 'running',
                     identity_phase = 'workspace',
                     identity_blocker = NULL
                 WHERE deletion_id = ?1 AND handed_off_at IS NULL",
                params![job.deletion_id, timestamp(now)]
            )? == 1,
            "workspace handoff not recorded"
        );

        Ok(HandoffOutcome::Completed {
            foreign_workspace,
            auto_isolated_resolutions,
            conflict_resolution_consumed_at,
            reverify_consumed_at,
            policy_migration_consumed_at,
        })
    })
}
