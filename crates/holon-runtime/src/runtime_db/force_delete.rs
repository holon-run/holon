//! Durable validation, preview-scope binding, and atomic admission for
//! explicit control-plane force delete of deletable non-root identities.
//!
//! Reuses the existing `AgentDeletionMode::Delete` deletion engine and
//! `deletion_handoffs` policy (`policy_version = 1`). Never relaxes
//! `DeleteAgent`, `parent_cleanup`, non-force CLI/HTTP routes, or bootstrap
//! recovery criteria.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, ensure, Context, Result};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use super::{
    agent_relations::canonical_relations_from_connection,
    evidence::append_audit_event_tx,
    repositories::{decode_agent_identity_payload, enum_string, timestamp},
};
use crate::types::{
    AgentCanonicalDurability, AgentCanonicalResolution, AgentDeletionJob, AgentDeletionMode,
    AgentDeletionPhase, AgentDeletionStatus, AgentForceDeleteAudit, AgentIdentityRecord, AgentKind,
    AgentLifecycleAttachment, AgentOwnership, AgentRegistryStatus, AgentState, AgentStatus,
    AgentSupervisionState, AuditEvent, ForceDeleteDispositionSummary, ForceDeleteExecutionBlocker,
    ForceDeletePendingWorkSummary, ForceDeleteScopeTarget,
};

pub(crate) const FORCE_DELETE_AUDIT_EVENT_KIND: &str = "agent_force_delete_requested";
const CONFIRMATION_TOKEN_PREFIX: &str = "fdp1_";
pub(crate) const MAX_FORCE_DELETE_REASON_CHARS: usize = 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ForceDeleteScopeToken {
    pub(crate) target_agent_id: String,
    pub(crate) target_incarnation: u64,
    revisions: BTreeMap<String, u64>,
    pub(crate) cascade_supervised_children: bool,
    pub(crate) archive_enabled: bool,
    pub(crate) descendants: Vec<ForceDeleteScopeTarget>,
    pub(crate) external_root_ids: Vec<String>,
    pub(crate) active_timers: usize,
    pub(crate) pending_timer_wakes: usize,
    pub(crate) active_waits: usize,
    pub(crate) queued_inputs: usize,
    pub(crate) pending_deliveries: usize,
    pub(crate) open_work_items: usize,
    pub(crate) unfinished_inbound_tasks: usize,
    pub(crate) has_sleep: bool,
    pub(crate) has_pending_wake: bool,
}

impl ForceDeleteScopeToken {
    pub(crate) fn encode(&self) -> Result<String> {
        let bytes = serde_json::to_vec(self)?;
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        Ok(format!("{CONFIRMATION_TOKEN_PREFIX}{encoded}"))
    }

    pub(crate) fn decode(raw: &str) -> Result<Self> {
        let encoded = raw
            .strip_prefix(CONFIRMATION_TOKEN_PREFIX)
            .ok_or_else(|| anyhow!("malformed confirmation_token: invalid prefix"))?;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded)
            .context("malformed confirmation_token: invalid base64url")?;
        serde_json::from_slice(&bytes).context("malformed confirmation_token: invalid payload")
    }

    /// Reject if target/incarnation/cascade changed, a new descendant or
    /// external root appeared, or pending cancellation impact widened.
    pub(crate) fn verify_against(&self, current: &Self) -> Result<()> {
        if self.target_agent_id != current.target_agent_id
            || self.target_incarnation != current.target_incarnation
        {
            anyhow::bail!(
                "force_delete_scope_changed: confirmation_token does not match target {} incarnation {}",
                current.target_agent_id,
                current.target_incarnation
            );
        }
        if self.revisions != current.revisions
            || self.cascade_supervised_children != current.cascade_supervised_children
            || self.archive_enabled != current.archive_enabled
        {
            anyhow::bail!(
                "force_delete_scope_changed: identity revision, cascade or archive option changed since preview; re-run --force --dry-run and confirm again"
            );
        }
        let preview_descendants: BTreeSet<(&str, u64)> = self
            .descendants
            .iter()
            .map(|d| (d.agent_id.as_str(), d.incarnation))
            .collect();
        let added_descendants: Vec<String> = current
            .descendants
            .iter()
            .filter(|d| !preview_descendants.contains(&(d.agent_id.as_str(), d.incarnation)))
            .map(|d| format!("{}@{}", d.agent_id, d.incarnation))
            .collect();
        if !added_descendants.is_empty() {
            anyhow::bail!(
                "force_delete_scope_changed: new or changed supervised descendants appeared since preview ({}); re-run --force --dry-run and re-confirm",
                added_descendants.join(", ")
            );
        }
        let preview_roots: BTreeSet<&str> =
            self.external_root_ids.iter().map(String::as_str).collect();
        let added_roots: Vec<&str> = current
            .external_root_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !preview_roots.contains(id))
            .collect();
        if !added_roots.is_empty() {
            anyhow::bail!(
                "force_delete_scope_changed: new external execution roots appeared since preview ({}); re-run --force --dry-run and re-confirm",
                added_roots.join(", ")
            );
        }
        let widened = current.active_timers > self.active_timers
            || current.pending_timer_wakes > self.pending_timer_wakes
            || current.active_waits > self.active_waits
            || current.queued_inputs > self.queued_inputs
            || current.pending_deliveries > self.pending_deliveries
            || current.open_work_items > self.open_work_items
            || current.unfinished_inbound_tasks > self.unfinished_inbound_tasks
            || (current.has_sleep && !self.has_sleep)
            || (current.has_pending_wake && !self.has_pending_wake);
        if widened {
            anyhow::bail!(
                "force_delete_scope_changed: pending cancellation impact widened since preview; re-run --force --dry-run and re-confirm"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DurableExecutionFacts {
    pub(crate) agent_id: String,
    pub(crate) incarnation: u64,
    pub(crate) status_running: bool,
    pub(crate) current_run_id: Option<String>,
    pub(crate) current_turn_id: Option<String>,
    pub(crate) has_execution_binding: bool,
    pub(crate) open_turn_ids: Vec<String>,
    pub(crate) open_attempt_ids: Vec<String>,
    pub(crate) active_command_tasks: Vec<(String, String)>,
    pub(crate) stale_projection: bool,
}

impl DurableExecutionFacts {
    pub(crate) fn has_persisted_running_state(&self) -> bool {
        self.status_running
            || self.current_run_id.is_some()
            || self.current_turn_id.is_some()
            || self.has_execution_binding
            || !self.open_turn_ids.is_empty()
            || !self.open_attempt_ids.is_empty()
    }

    pub(crate) fn has_any_blocker(&self) -> bool {
        self.has_persisted_running_state() || !self.active_command_tasks.is_empty()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AgentForceDeleteFacts {
    pub(crate) identity: AgentIdentityRecord,
    pub(crate) existing_stopped_job: Option<AgentDeletionJob>,
    pub(crate) preserve_existing_in_flight_job: Option<AgentDeletionJob>,
    pub(crate) original_sleeping_until: Option<DateTime<Utc>>,
    pub(crate) pending_work: ForceDeletePendingWorkSummary,
    pub(crate) execution: DurableExecutionFacts,
    pub(crate) external_root_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum ForceDeleteTargetEvaluation {
    NotFound,
    NotApplicable {
        identity: Option<AgentIdentityRecord>,
        reason_code: &'static str,
        message: String,
        next_steps: Vec<String>,
    },
    StaleIncarnation {
        identity: AgentIdentityRecord,
        message: String,
    },
    ExistingMatchingForceJob {
        identity: AgentIdentityRecord,
        job: AgentDeletionJob,
    },
    ExistingConflictingJob {
        identity: AgentIdentityRecord,
        job: AgentDeletionJob,
        message: String,
        next_steps: Vec<String>,
    },
    Evaluated {
        target: AgentForceDeleteFacts,
        direct_supervised_children: Vec<ForceDeleteScopeTarget>,
        affected_descendants: Vec<AgentForceDeleteFacts>,
        scope_token: ForceDeleteScopeToken,
    },
}

pub(crate) fn validate_force_delete_reason(reason: Option<&str>) -> Result<String> {
    let trimmed = reason.unwrap_or("").trim();
    if trimmed.is_empty() {
        anyhow::bail!("force delete requires a non-empty --reason / reason");
    }
    if trimmed.chars().count() > MAX_FORCE_DELETE_REASON_CHARS {
        anyhow::bail!(
            "force delete reason must be at most {MAX_FORCE_DELETE_REASON_CHARS} characters"
        );
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        anyhow::bail!("force delete reason must not contain control characters");
    }
    Ok(trimmed.to_owned())
}

/// Force deletion accepts every non-root identity, including corrupted or
/// legacy records whose canonical relations are missing or unresolved.
fn validate_delete_target_tx(
    _tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    default_agent_id: &str,
) -> Result<std::result::Result<(), (&'static str, String, Vec<String>)>> {
    if identity.agent_id == default_agent_id || identity.kind == AgentKind::Default {
        return Ok(Err((
            "force_delete_target_forbidden",
            "the configured default agent cannot be force-deleted".into(),
            vec![],
        )));
    }
    Ok(Ok(()))
}

/// Reuse the exact cascade eligibility rule from `should_cascade_supervised_child`
/// (#5183): only directly supervised, `SupervisionAttached` children in
/// `Active | CleanupRequired` state. Never expands by creation lineage history.
fn direct_supervised_cascade_children_tx(
    tx: &Transaction<'_>,
    parent_agent_id: &str,
) -> Result<Vec<AgentIdentityRecord>> {
    let mut stmt = tx.prepare(
        "SELECT payload_json FROM agent_identities
         WHERE agent_id != ?1 AND status != 'deleted'
         ORDER BY agent_id",
    )?;
    let rows = stmt
        .query_map([parent_agent_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut children = Vec::new();
    for raw in rows {
        let identity = decode_agent_identity_payload(&raw)?;
        if is_direct_supervised_cascade_child_tx(tx, parent_agent_id, &identity)? {
            children.push(identity);
        }
    }
    Ok(children)
}

fn is_direct_supervised_cascade_child_tx(
    tx: &Transaction<'_>,
    parent_agent_id: &str,
    identity: &AgentIdentityRecord,
) -> Result<bool> {
    if identity.agent_id == parent_agent_id || identity.status == AgentRegistryStatus::Deleted {
        return Ok(false);
    }
    if let Some(relations) = canonical_relations_from_connection(tx, &identity.agent_id)? {
        let has_any = relations.lifecycle_attachment.is_some() || relations.supervision.is_some();
        if has_any {
            let attached = relations
                .lifecycle_attachment
                .as_ref()
                .is_some_and(|rec| rec.attachment == AgentLifecycleAttachment::SupervisionAttached);
            let supervised_by_parent = relations.supervision.as_ref().is_some_and(|rec| {
                rec.supervisor_agent_id == parent_agent_id
                    && matches!(
                        rec.state,
                        AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
                    )
            });
            return Ok(attached && supervised_by_parent);
        }
    }
    Ok(identity.ownership() == AgentOwnership::ParentSupervised
        && identity.parent_agent_id.as_deref() == Some(parent_agent_id)
        && identity.status != AgentRegistryStatus::Deleted)
}

fn collect_agent_facts_tx(
    tx: &Transaction<'_>,
    identity: AgentIdentityRecord,
    now: DateTime<Utc>,
) -> Result<AgentForceDeleteFacts> {
    let agent_id = identity.agent_id.clone();
    let state: Option<AgentState> = tx
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [&agent_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|raw| serde_json::from_str::<AgentState>(&raw))
        .transpose()?;

    let original_sleeping_until = state.as_ref().and_then(|s| s.sleeping_until);
    let sleep_expired = original_sleeping_until.is_some_and(|deadline| deadline <= now);
    let had_pending_wake_hint = state
        .as_ref()
        .is_some_and(|s| s.pending_wake_hint.is_some());
    let had_inbox_wake = state.as_ref().is_some_and(|s| s.inbox_wake.is_some());

    let open_turn_ids = {
        let mut stmt = tx.prepare(
            "SELECT turn_id FROM turn_records WHERE agent_id = ?1 AND terminal_kind IS NULL ORDER BY turn_id",
        )?;
        let rows = stmt
            .query_map([&agent_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let open_attempt_ids = {
        let mut stmt = tx.prepare(
            "SELECT attempt_id FROM execution_protocol_attempts WHERE agent_id = ?1 AND lifecycle_state = 'open' ORDER BY attempt_id",
        )?;
        let rows = stmt
            .query_map([&agent_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let active_command_tasks = {
        let mut stmt = tx.prepare(
            "SELECT task_id, status FROM tasks
             WHERE owner_agent_id = ?1
               AND kind = 'command_task'
               AND status IN ('queued', 'running', 'cancelling')
             ORDER BY task_id",
        )?;
        let rows = stmt
            .query_map([&agent_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };

    let active_timers: usize = tx.query_row(
        "SELECT COUNT(*) FROM timers WHERE agent_id = ?1 AND status IN ('active', 'paused')",
        [&agent_id],
        |r| r.get::<_, i64>(0),
    )? as usize;
    let pending_timer_wakes: usize = tx.query_row(
        "SELECT COUNT(*) FROM timers t JOIN timer_wakes w USING(timer_id)
         WHERE t.agent_id = ?1 AND w.status = 'pending'",
        [&agent_id],
        |r| r.get::<_, i64>(0),
    )? as usize;
    let active_waits: usize = tx.query_row(
        "SELECT COUNT(*) FROM wait_conditions WHERE agent_id = ?1 AND status IN ('active', 'triggered')",
        [&agent_id],
        |r| r.get::<_, i64>(0),
    )? as usize;
    let queued_inputs: usize = tx.query_row(
        "SELECT COUNT(*) FROM queue_entries WHERE agent_id = ?1 AND status IN ('queued', 'dequeued', 'interrupted')",
        [&agent_id],
        |r| r.get::<_, i64>(0),
    )? as usize;
    let pending_deliveries: usize = tx.query_row(
        "SELECT COUNT(*) FROM agent_message_deliveries WHERE target_agent_id = ?1 AND state IN ('queued', 'dispatched')",
        [&agent_id],
        |r| r.get::<_, i64>(0),
    )? as usize;
    let open_work_items: usize = tx.query_row(
        "SELECT COUNT(*) FROM work_items WHERE agent_id = ?1 AND state != 'completed'",
        [&agent_id],
        |r| r.get::<_, i64>(0),
    )? as usize;
    let unfinished_inbound_tasks: usize = tx.query_row(
        "SELECT COUNT(*) FROM tasks
         WHERE status IN ('queued', 'running', 'cancelling')
           AND (
               child_agent_id = ?1
               OR (
                   child_agent_id IS NULL
                   AND (
                       json_extract(payload_json, '$.detail.child_agent_id') = ?1
                       OR (
                           json_extract(payload_json, '$.detail.target.kind') = 'child_agent'
                           AND json_extract(payload_json, '$.detail.target.agent_id') = ?1
                       )
                   )
               )
           )",
        [&agent_id],
        |r| r.get::<_, i64>(0),
    )? as usize;

    // Associated external execution root IDs (read-only, resilient to invalid JSON).
    let mut external_roots = BTreeSet::new();
    if let Some(entry) = state
        .as_ref()
        .and_then(|s| s.active_workspace_entry.as_ref())
    {
        if entry.projection_kind
            == holon_domain::execution_types::WorkspaceProjectionKind::GitWorktreeRoot
        {
            external_roots.insert(entry.execution_root_id.clone());
        }
    }
    // Discover target-scoped external worktree roots via indexed lookups only
    // (`PK(execution_root_id)` + `idx_execution_root_entries_workspace`), never
    // full-table scanning unrelated `execution_root_entries` or associating
    // roots solely from historical `authorized_agent_ids` (#5843).
    {
        let mut scoped_workspaces = BTreeSet::new();
        if let Some(state) = state.as_ref() {
            for ws in &state.attached_workspaces {
                scoped_workspaces.insert(ws.clone());
            }
            if let Some(entry) = state.active_workspace_entry.as_ref() {
                scoped_workspaces.insert(entry.workspace_id.clone());
            }
        }
        if !scoped_workspaces.is_empty() {
            let ws_json = serde_json::to_string(&scoped_workspaces)?;
            let mut stmt = tx.prepare(
                "SELECT execution_root_id, payload_json FROM execution_root_entries
                 WHERE workspace_id IN (SELECT value FROM json_each(?1))
                   AND removed_at IS NULL",
            )?;
            let rows = stmt
                .query_map([ws_json], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (col_id, raw) in rows {
                if let Ok(root) = super::repositories::decode_execution_root_entry_payload(&raw) {
                    if root.root_kind
                        != holon_domain::execution_types::WorkspaceProjectionKind::GitWorktreeRoot
                    {
                        continue;
                    }
                    let associated = root.worktree.as_ref().is_some_and(|w| {
                        w.registered_by_agent_id.as_deref() == Some(&agent_id)
                            && w.registered_by_incarnation
                                .is_none_or(|i| i == identity.incarnation)
                    }) || state
                        .as_ref()
                        .and_then(|s| s.worktree_session.as_ref())
                        .is_some_and(|s| s.worktree_path == root.filesystem_path);
                    if associated {
                        external_roots.insert(col_id);
                    }
                }
            }
        }
    }

    let execution = DurableExecutionFacts {
        stale_projection: match &state {
            Some(state) if state.id == agent_id => {
                super::deletion_admission::stale_projection_tx(tx, state)?
            }
            Some(_) => anyhow::bail!("unknown_execution: state owner mismatch"),
            None => false,
        },
        agent_id: agent_id.clone(),
        incarnation: identity.incarnation,
        status_running: state
            .as_ref()
            .is_some_and(|s| s.status == AgentStatus::AwakeRunning),
        current_run_id: state.as_ref().and_then(|s| s.current_run_id.clone()),
        current_turn_id: state.as_ref().and_then(|s| s.current_turn_id.clone()),
        has_execution_binding: state.as_ref().is_some_and(|s| {
            s.current_execution_binding.is_some() || s.current_turn_work_item_id.is_some()
        }),
        open_turn_ids,
        open_attempt_ids,
        active_command_tasks,
    };

    Ok(AgentForceDeleteFacts {
        identity,
        existing_stopped_job: None,
        preserve_existing_in_flight_job: None,
        original_sleeping_until,
        pending_work: ForceDeletePendingWorkSummary {
            sleeping_until: original_sleeping_until,
            sleep_expired,
            had_pending_wake_hint,
            had_inbox_wake,
            active_timers,
            pending_timer_wakes,
            active_waits,
            queued_inputs,
            pending_deliveries,
            open_work_items,
            unfinished_inbound_tasks,
        },
        execution,
        external_root_ids: external_roots.into_iter().collect(),
    })
}

fn existing_job_recovery_steps(
    agent_id: &str,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
) -> Vec<String> {
    let mut steps = vec![format!(
        "inspect existing deletion job {} (mode={:?}, status={:?}, phase={:?}): holon agent status {}",
        job.deletion_id, job.mode, job.status, job.phase, agent_id
    )];
    if matches!(
        job.status,
        AgentDeletionStatus::NeedsAttention | AgentDeletionStatus::Quarantined
    ) {
        if let Some(conflict) = &job.workspace_conflict {
            steps.push(conflict.next_step.clone());
        } else if job.phase == AgentDeletionPhase::Archive && job.archive_path.is_some() {
            steps.push(format!(
                "retry archive without changing destination: holon agent delete {agent_id} --resolve retry-archive --expected-incarnation {} --deletion-id {}",
                identity.incarnation, job.deletion_id
            ));
        } else if job.phase == AgentDeletionPhase::Workspace {
            steps.push(format!(
                "inspect parked workspace deletion via `holon agent deletions` and resolve with `--resolve quarantine-worktree`, `--resolve resume-workspace`, or `--resolve retain-conflicting-root`"
            ));
        } else if let Some(quarantine) = &job.quarantine {
            steps.push(quarantine.next_action.clone());
        } else {
            steps.push(format!(
                "inspect parked deletion via `holon agent deletions` or cancel with `holon agent delete {agent_id} --resolve abandon`"
            ));
        }
    }
    steps
}

enum ExistingForceJobDisposition {
    AlreadyDeletedClean,
    MatchingInFlight(AgentDeletionJob),
    Conflict {
        job: AgentDeletionJob,
        message: String,
        next_steps: Vec<String>,
    },
    Takeover(AgentDeletionJob),
    StartFresh,
}

fn classify_existing_job_for_force_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: AgentDeletionJob,
    cascade_matches_policy: bool,
    archive_enabled: bool,
    descendant_context: bool,
) -> Result<ExistingForceJobDisposition> {
    let agent_id = identity.agent_id.as_str();
    let subject = if descendant_context {
        format!("cascaded descendant {agent_id}")
    } else {
        format!("agent {agent_id}")
    };
    if identity.status == AgentRegistryStatus::Deleted
        && job.status == AgentDeletionStatus::Completed
        && super::agent_deletion_cleanup::assert_private_history_cleared_tx(tx, agent_id).is_ok()
    {
        return Ok(ExistingForceJobDisposition::AlreadyDeletedClean);
    }

    let same_force_policy = job.force_delete_audit.is_some()
        && job.mode == AgentDeletionMode::Delete
        && cascade_matches_policy
        && job.archive_path.is_some() == archive_enabled;
    let in_flight = matches!(
        job.status,
        AgentDeletionStatus::Pending | AgentDeletionStatus::Running
    );
    if same_force_policy && in_flight {
        return Ok(ExistingForceJobDisposition::MatchingInFlight(job));
    }
    if in_flight {
        let next_steps = existing_job_recovery_steps(agent_id, identity, &job);
        let message = format!(
            "force_delete_existing_job_conflict: {} already has in-flight deletion job {} with a different policy (mode={:?}, status={:?}, phase={:?}, cascade={}, archive={}, force={}); existing jobs are not upgraded while running",
            subject,
            job.deletion_id,
            job.mode,
            job.status,
            job.phase,
            job.cascade_supervised_children,
            job.archive_path.is_some(),
            job.force_delete_audit.is_some()
        );
        return Ok(ExistingForceJobDisposition::Conflict {
            job,
            message,
            next_steps,
        });
    }

    let protected_archive_stop = matches!(
        job.status,
        AgentDeletionStatus::Quarantined | AgentDeletionStatus::NeedsAttention
    ) && job.phase == AgentDeletionPhase::Archive
        && job.archive_path.is_some();
    if protected_archive_stop {
        let next_steps = existing_job_recovery_steps(agent_id, identity, &job);
        let message = format!(
            "force_delete_existing_job_conflict: {} already has stopped archive job {} (status={:?}, phase=Archive); retry archive via `--resolve retry-archive` or cancel via `--resolve abandon` first",
            subject, job.deletion_id, job.status
        );
        return Ok(ExistingForceJobDisposition::Conflict {
            job,
            message,
            next_steps,
        });
    }

    if job.archive_path.is_some() && !archive_enabled {
        let next_steps = existing_job_recovery_steps(agent_id, identity, &job);
        let message = format!(
            "force_delete_existing_job_conflict: {} already has archive-enabled deletion job {} (status={:?}, phase={:?}); `--no-archive` cannot strip archival from an existing job",
            subject, job.deletion_id, job.status, job.phase
        );
        return Ok(ExistingForceJobDisposition::Conflict {
            job,
            message,
            next_steps,
        });
    }

    if !matches!(
        job.status,
        AgentDeletionStatus::Completed | AgentDeletionStatus::Abandoned
    ) || identity.status != AgentRegistryStatus::Active
    {
        return Ok(ExistingForceJobDisposition::Takeover(job));
    }

    Ok(ExistingForceJobDisposition::StartFresh)
}

pub(crate) fn evaluate_force_delete_target_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    default_agent_id: &str,
    expected_incarnation: Option<u64>,
    cascade_supervised_children: bool,
    archive_enabled: bool,
    now: DateTime<Utc>,
) -> Result<ForceDeleteTargetEvaluation> {
    let Some(payload) = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(ForceDeleteTargetEvaluation::NotFound);
    };
    let identity = decode_agent_identity_payload(&payload)?;

    let existing_job = tx
        .query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
            [agent_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|raw| {
            serde_json::from_str::<AgentDeletionJob>(&raw)
                .context("decoding existing agent deletion job")
        })
        .transpose()?;

    if let Some(expected) = expected_incarnation {
        if identity.incarnation != expected {
            return Ok(ForceDeleteTargetEvaluation::StaleIncarnation {
                message: format!(
                    "force_delete_stale_incarnation: requested incarnation {} does not match current incarnation {}",
                    expected, identity.incarnation
                ),
                identity,
            });
        }
    }

    // Existing non-active identity or existing deletion job:
    // - Actively running jobs with a different policy (`Pending | Running`) keep
    //   mutual exclusion so concurrent ordinary/force admissions never race or
    //   overwrite an in-flight force-delete policy/audit.
    // - Already-completed, provably cleared Deleted tombstones are not applicable.
    // - Stopped archive-enabled `Archive` jobs and `--no-archive` against any
    //   archive-enabled job reject bypass so admitted archival is never stripped.
    // - All other stopped/stuck jobs (`NeedsAttention`, `Quarantined`, `RetryableFailed`)
    //   or orphaned `Deleting`/`Deleted` identities are taken over in-place by `--force`.
    let mut takeover_target_job: Option<AgentDeletionJob> = None;
    if identity.status != AgentRegistryStatus::Active || existing_job.is_some() {
        if let Some(job) = existing_job {
            let cascade_matches = job.cascade_supervised_children == cascade_supervised_children;
            match classify_existing_job_for_force_tx(
                tx,
                &identity,
                job,
                cascade_matches,
                archive_enabled,
                false,
            )? {
                ExistingForceJobDisposition::AlreadyDeletedClean => {
                    return Ok(ForceDeleteTargetEvaluation::NotApplicable {
                        identity: Some(identity),
                        reason_code: "force_delete_identity_not_active",
                        message: format!("agent {agent_id} is already deleted and verified clean"),
                        next_steps: vec![format!("inspect `holon agent status {agent_id}`")],
                    });
                }
                ExistingForceJobDisposition::MatchingInFlight(job) => {
                    return Ok(ForceDeleteTargetEvaluation::ExistingMatchingForceJob {
                        identity,
                        job,
                    });
                }
                ExistingForceJobDisposition::Conflict {
                    job,
                    message,
                    next_steps,
                } => {
                    return Ok(ForceDeleteTargetEvaluation::ExistingConflictingJob {
                        identity,
                        job,
                        message,
                        next_steps,
                    });
                }
                ExistingForceJobDisposition::Takeover(job) => {
                    takeover_target_job = Some(job);
                }
                ExistingForceJobDisposition::StartFresh => {}
            }
        } else if identity.status == AgentRegistryStatus::Deleted
            && super::agent_deletion_cleanup::assert_private_history_cleared_tx(tx, agent_id)
                .is_ok()
        {
            return Ok(ForceDeleteTargetEvaluation::NotApplicable {
                identity: Some(identity),
                reason_code: "force_delete_identity_not_active",
                message: format!("agent {agent_id} is already deleted"),
                next_steps: vec![format!("inspect `holon agent status {agent_id}`")],
            });
        }
    }

    if let Err((reason_code, message, next_steps)) =
        validate_delete_target_tx(tx, &identity, default_agent_id)?
    {
        return Ok(ForceDeleteTargetEvaluation::NotApplicable {
            identity: Some(identity),
            reason_code,
            message,
            next_steps,
        });
    }

    // Collect direct supervised children using existing cascade eligibility.
    let direct_children = direct_supervised_cascade_children_tx(tx, agent_id)?;
    let direct_supervised_children: Vec<ForceDeleteScopeTarget> = direct_children
        .iter()
        .map(|c| ForceDeleteScopeTarget {
            agent_id: c.agent_id.clone(),
            incarnation: c.incarnation,
        })
        .collect();

    // When cascading, walk the full supervised-attached descendant tree (BFS,
    // cycle-safe) so every descendant is verified for execution & policy conflicts
    // before any agent is fenced.
    let mut affected_descendants = Vec::new();
    if cascade_supervised_children {
        let mut visited = BTreeSet::from([agent_id.to_owned()]);
        let mut queue: VecDeque<AgentIdentityRecord> = direct_children.into_iter().collect();
        while let Some(desc) = queue.pop_front() {
            if !visited.insert(desc.agent_id.clone()) {
                continue;
            }
            if desc.agent_id == default_agent_id || desc.kind == AgentKind::Default {
                return Ok(ForceDeleteTargetEvaluation::NotApplicable {
                    identity: Some(identity),
                    reason_code: "force_delete_target_forbidden",
                    message: "cannot cascade into a root identity".into(),
                    next_steps: vec![],
                });
            }
            let desc_job = tx
                .query_row(
                    "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
                    [&desc.agent_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .map(|raw| serde_json::from_str::<AgentDeletionJob>(&raw))
                .transpose()?;
            let grandchildren = direct_supervised_cascade_children_tx(tx, &desc.agent_id)?;
            if let Some(job) = desc_job {
                let cascade_matches = grandchildren.is_empty() || job.cascade_supervised_children;
                match classify_existing_job_for_force_tx(
                    tx,
                    &desc,
                    job,
                    cascade_matches,
                    archive_enabled,
                    true,
                )? {
                    ExistingForceJobDisposition::AlreadyDeletedClean => continue,
                    ExistingForceJobDisposition::Conflict {
                        job,
                        message,
                        next_steps,
                    } => {
                        return Ok(ForceDeleteTargetEvaluation::ExistingConflictingJob {
                            identity,
                            job,
                            message,
                            next_steps,
                        });
                    }
                    ExistingForceJobDisposition::MatchingInFlight(job) => {
                        for gc in grandchildren {
                            if !visited.contains(&gc.agent_id) {
                                queue.push_back(gc);
                            }
                        }
                        let mut desc_facts = collect_agent_facts_tx(tx, desc, now)?;
                        desc_facts.preserve_existing_in_flight_job = Some(job);
                        affected_descendants.push(desc_facts);
                        continue;
                    }
                    ExistingForceJobDisposition::Takeover(job) => {
                        for gc in grandchildren {
                            if !visited.contains(&gc.agent_id) {
                                queue.push_back(gc);
                            }
                        }
                        let mut desc_facts = collect_agent_facts_tx(tx, desc, now)?;
                        desc_facts.existing_stopped_job = Some(job);
                        affected_descendants.push(desc_facts);
                        continue;
                    }
                    ExistingForceJobDisposition::StartFresh => {}
                }
            } else if desc.status == AgentRegistryStatus::Deleted
                && super::agent_deletion_cleanup::assert_private_history_cleared_tx(
                    tx,
                    &desc.agent_id,
                )
                .is_ok()
            {
                continue;
            }
            for gc in grandchildren {
                if !visited.contains(&gc.agent_id) {
                    queue.push_back(gc);
                }
            }
            let desc_facts = collect_agent_facts_tx(tx, desc, now)?;
            affected_descendants.push(desc_facts);
        }
        affected_descendants.sort_by(|a, b| a.identity.agent_id.cmp(&b.identity.agent_id));
    }

    let mut target_facts = collect_agent_facts_tx(tx, identity, now)?;
    target_facts.existing_stopped_job = takeover_target_job;

    // Build scope token over target + affected descendants.
    let mut all_roots: BTreeSet<String> = target_facts.external_root_ids.iter().cloned().collect();
    let mut active_timers = target_facts.pending_work.active_timers;
    let mut pending_timer_wakes = target_facts.pending_work.pending_timer_wakes;
    let mut active_waits = target_facts.pending_work.active_waits;
    let mut queued_inputs = target_facts.pending_work.queued_inputs;
    let mut pending_deliveries = target_facts.pending_work.pending_deliveries;
    let mut open_work_items = target_facts.pending_work.open_work_items;
    let mut unfinished_inbound_tasks = target_facts.pending_work.unfinished_inbound_tasks;
    let mut has_sleep = target_facts.original_sleeping_until.is_some();
    let mut has_pending_wake =
        target_facts.pending_work.had_pending_wake_hint || target_facts.pending_work.had_inbox_wake;

    for desc in &affected_descendants {
        all_roots.extend(desc.external_root_ids.iter().cloned());
        active_timers += desc.pending_work.active_timers;
        pending_timer_wakes += desc.pending_work.pending_timer_wakes;
        active_waits += desc.pending_work.active_waits;
        queued_inputs += desc.pending_work.queued_inputs;
        pending_deliveries += desc.pending_work.pending_deliveries;
        open_work_items += desc.pending_work.open_work_items;
        unfinished_inbound_tasks += desc.pending_work.unfinished_inbound_tasks;
        has_sleep |= desc.original_sleeping_until.is_some();
        has_pending_wake |=
            desc.pending_work.had_pending_wake_hint || desc.pending_work.had_inbox_wake;
    }

    let scope_token = ForceDeleteScopeToken {
        target_agent_id: target_facts.identity.agent_id.clone(),
        target_incarnation: target_facts.identity.incarnation,
        revisions: std::iter::once(&target_facts)
            .chain(&affected_descendants)
            .map(|facts| (facts.identity.agent_id.clone(), facts.identity.revision))
            .collect(),
        cascade_supervised_children,
        archive_enabled,
        descendants: affected_descendants
            .iter()
            .map(|d| ForceDeleteScopeTarget {
                agent_id: d.identity.agent_id.clone(),
                incarnation: d.identity.incarnation,
            })
            .collect(),
        external_root_ids: all_roots.into_iter().collect(),
        active_timers,
        pending_timer_wakes,
        active_waits,
        queued_inputs,
        pending_deliveries,
        open_work_items,
        unfinished_inbound_tasks,
        has_sleep,
        has_pending_wake,
    };

    Ok(ForceDeleteTargetEvaluation::Evaluated {
        target: target_facts,
        direct_supervised_children,
        affected_descendants,
        scope_token,
    })
}

/// Build private-child-compatible execution blocker diagnostics.
/// Never recommends `holon agent stop` (which returns 403 on private children).
pub(crate) fn build_execution_blockers(
    durable: &DurableExecutionFacts,
    live: Option<&crate::runtime::force_delete_gate::LiveExecutionSnapshot>,
) -> Vec<ForceDeleteExecutionBlocker> {
    let mut blockers = Vec::new();
    let agent_id = &durable.agent_id;
    let incarnation = durable.incarnation;

    // 1. Live or active command tasks (supported on private children via `holon task stop`).
    let mut seen_tasks = BTreeSet::new();
    for (task_id, status) in &durable.active_command_tasks {
        seen_tasks.insert(task_id.clone());
        blockers.push(ForceDeleteExecutionBlocker {
            agent_id: agent_id.clone(),
            incarnation,
            kind: "live_execution".into(),
            run_id: None,
            turn_id: None,
            attempt_id: None,
            task_id: Some(task_id.clone()),
            task_status: Some(status.clone()),
            message: format!(
                "agent {agent_id} has active command task {task_id} (status={status}); stop and wait for exit before force deleting"
            ),
            recovery_steps: vec![
                format!("stop command task: holon task stop {task_id} --agent {agent_id}"),
                format!("wait for terminal exit: holon task status {task_id} --agent {agent_id}"),
                format!("re-preview before retrying: holon agent delete {agent_id} --force --dry-run"),
            ],
        });
    }
    if let Some(live) = live {
        for task_id in &live.live_task_ids {
            if seen_tasks.insert(task_id.clone()) {
                blockers.push(ForceDeleteExecutionBlocker {
                    agent_id: agent_id.clone(),
                    incarnation,
                    kind: "live_execution".into(),
                    run_id: None,
                    turn_id: None,
                    attempt_id: None,
                    task_id: Some(task_id.clone()),
                    task_status: Some("running".into()),
                    message: format!(
                        "agent {agent_id} has live in-memory task handle {task_id}; stop and wait for exit before force deleting"
                    ),
                    recovery_steps: vec![
                        format!("stop task: holon task stop {task_id} --agent {agent_id}"),
                        format!("check exit: holon task status {task_id} --agent {agent_id}"),
                        format!("re-preview: holon agent delete {agent_id} --force --dry-run"),
                    ],
                });
            }
        }
    }

    // 2. Live run in loaded runtime vs stale/unproven persisted running state.
    let live_run_id = live.and_then(|l| l.run_id.clone());
    let live_turn_id = live.and_then(|l| l.turn_id.clone());
    let live_exiting = live.and_then(|l| l.exiting_or_in_flight);

    if live_run_id.is_some() || live_turn_id.is_some() || live_exiting == Some("live_execution") {
        let run_id = live_run_id.or_else(|| durable.current_run_id.clone());
        let turn_id = live_turn_id
            .or_else(|| durable.current_turn_id.clone())
            .or_else(|| durable.open_turn_ids.first().cloned());
        let attempt_id = durable.open_attempt_ids.first().cloned();
        let run_label = run_id.as_deref().unwrap_or("active_run");
        blockers.push(ForceDeleteExecutionBlocker {
            agent_id: agent_id.clone(),
            incarnation,
            kind: "live_execution".into(),
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            attempt_id,
            task_id: None,
            task_status: None,
            message: format!(
                "agent {agent_id} has a live running turn ({run_label}); abort and wait for exit before force deleting"
            ),
            recovery_steps: vec![
                format!("abort active run (supported for private children): holon agent abort {agent_id}"),
                format!("wait until run exits and status settles: holon agent status {agent_id}"),
                format!("re-preview before retrying: holon agent delete {agent_id} --force --dry-run"),
            ],
        });
    } else if let Some(reason) = live_exiting {
        blockers.push(ForceDeleteExecutionBlocker {
            agent_id: agent_id.clone(),
            incarnation,
            kind: "live_execution".into(),
            run_id: durable.current_run_id.clone(),
            turn_id: durable.current_turn_id.clone(),
            attempt_id: durable.open_attempt_ids.first().cloned(),
            task_id: None,
            task_status: None,
            message: format!(
                "agent {agent_id} runtime exit/admission ({reason}) is still in progress; wait for exit to settle"
            ),
            recovery_steps: vec![
                format!("wait and inspect runtime status: holon agent status {agent_id}"),
                format!("re-preview once settled: holon agent delete {agent_id} --force --dry-run"),
            ],
        });
    } else if durable.has_persisted_running_state() {
        // Stale or unprovable exit: NEVER clear running markers by elapsed time.
        let run_id = durable.current_run_id.clone();
        let turn_id = durable
            .current_turn_id
            .clone()
            .or_else(|| durable.open_turn_ids.first().cloned());
        let attempt_id = durable.open_attempt_ids.first().cloned();
        blockers.push(ForceDeleteExecutionBlocker {
            agent_id: agent_id.clone(),
            incarnation,
            kind: if durable.stale_projection {
                "stale_projection"
            } else {
                "unknown_execution"
            }.into(),
            run_id,
            turn_id,
            attempt_id,
            task_id: None,
            task_status: None,
            message: if durable.stale_projection {
                format!("agent {agent_id} has a terminal projection that will be reconciled at admission")
            } else { format!(
                "agent {agent_id} has persisted running/open execution state without a proven live exit; cannot clear running markers by time alone"
            ) },
            recovery_steps: if durable.stale_projection { Vec::new() } else { vec![
                format!("inspect persisted state read-only: holon agent status {agent_id}"),
                format!("audit exit evidence read-only: holon debug scheduler-recovery --agent {agent_id} (or `holon debug runtime-db turn-settlement` for started dispatch checkpoints)"),
                format!("after confirming exit evidence, apply evidence-based reconciliation (`--apply`) and re-preview: holon agent delete {agent_id} --force --dry-run"),
            ] },
        });
    }

    blockers
}

pub(crate) struct CommitForceDeleteParams<'a> {
    pub(crate) commands: &'a crate::runtime::force_delete_gate::DeletionCommands,
    pub(crate) agent_id: &'a str,
    pub(crate) default_agent_id: &'a str,
    pub(crate) expected_incarnation: u64,
    pub(crate) cascade_supervised_children: bool,
    pub(crate) archive_enabled: bool,
    pub(crate) archive_root: &'a Path,
    pub(crate) control_principal: &'a str,
    pub(crate) declared_caller_agent_id: Option<&'a str>,
    pub(crate) reason: &'a str,
    pub(crate) confirmation_token: Option<&'a ForceDeleteScopeToken>,
    #[cfg(any(test, feature = "http-test-support"))]
    pub(crate) fail_audit_persistence: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum CommitForceDeleteOutcome {
    Committed {
        target_identity: AgentIdentityRecord,
        target_job: AgentDeletionJob,
        created: bool,
        fenced_identities: Vec<AgentIdentityRecord>,
        cascaded_jobs: Vec<AgentDeletionJob>,
    },
    Rejected {
        code: &'static str,
        not_found: bool,
        message: String,
        next_steps: Vec<String>,
        execution_blockers: Vec<ForceDeleteExecutionBlocker>,
    },
}

pub(crate) enum ForceDeletePreflightOutcome {
    ExistingMatchingJob {
        identity: AgentIdentityRecord,
        job: AgentDeletionJob,
    },
    Rejected {
        code: &'static str,
        not_found: bool,
        message: String,
        next_steps: Vec<String>,
    },
    Confirmed {
        target: AgentForceDeleteFacts,
        affected_descendants: Vec<AgentForceDeleteFacts>,
    },
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn preflight_force_delete_admission_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    default_agent_id: &str,
    expected_incarnation: u64,
    cascade_supervised_children: bool,
    archive_enabled: bool,
    confirmation_token: Option<&ForceDeleteScopeToken>,
    now: DateTime<Utc>,
) -> Result<ForceDeletePreflightOutcome> {
    let eval = evaluate_force_delete_target_tx(
        tx,
        agent_id,
        default_agent_id,
        Some(expected_incarnation),
        cascade_supervised_children,
        archive_enabled,
        now,
    )?;

    match eval {
        ForceDeleteTargetEvaluation::NotFound => Ok(ForceDeletePreflightOutcome::Rejected {
            code: "agent_not_found",
            not_found: true,
            message: format!("agent {agent_id} not found"),
            next_steps: Vec::new(),
        }),
        ForceDeleteTargetEvaluation::NotApplicable {
            reason_code,
            message,
            next_steps,
            ..
        } => Ok(ForceDeletePreflightOutcome::Rejected {
            code: reason_code,
            not_found: false,
            message,
            next_steps,
        }),
        ForceDeleteTargetEvaluation::StaleIncarnation { message, .. } => {
            Ok(ForceDeletePreflightOutcome::Rejected {
                code: "force_delete_stale_incarnation",
                not_found: false,
                message,
                next_steps: vec![format!(
                    "re-preview current incarnation: holon agent delete {agent_id} --force --dry-run"
                )],
            })
        }
        ForceDeleteTargetEvaluation::ExistingMatchingForceJob { identity, job } => {
            Ok(ForceDeletePreflightOutcome::ExistingMatchingJob { identity, job })
        }
        ForceDeleteTargetEvaluation::ExistingConflictingJob {
            message,
            next_steps,
            ..
        } => Ok(ForceDeletePreflightOutcome::Rejected {
            code: "force_delete_existing_job_conflict",
            not_found: false,
            message,
            next_steps,
        }),
        ForceDeleteTargetEvaluation::Evaluated {
            target,
            direct_supervised_children,
            affected_descendants,
            scope_token,
        } => {
            if !cascade_supervised_children && !direct_supervised_children.is_empty() {
                let names: Vec<String> = direct_supervised_children
                    .iter()
                    .map(|c| format!("{}@{}", c.agent_id, c.incarnation))
                    .collect();
                return Ok(ForceDeletePreflightOutcome::Rejected {
                    code: "force_delete_blocked_descendants",
                    not_found: false,
                    message: format!(
                        "agent {agent_id} still has actively supervised children ({}); force delete refuses to remove descendants without --cascade-supervised-children",
                        names.join(", ")
                    ),
                    next_steps: vec![format!(
                        "handle supervised children individually first, or re-preview with cascade: holon agent delete {agent_id} --force --cascade-supervised-children --dry-run"
                    )],
                });
            }

            if let Some(expected_scope) = confirmation_token {
                if let Err(err) = expected_scope.verify_against(&scope_token) {
                    return Ok(ForceDeletePreflightOutcome::Rejected {
                        code: "force_delete_scope_changed",
                        not_found: false,
                        message: format!("{err:#}"),
                        next_steps: vec![format!(
                            "re-run read-only preview and confirm the updated scope: holon agent delete {agent_id} --force{} --dry-run",
                            if cascade_supervised_children {
                                " --cascade-supervised-children"
                            } else {
                                ""
                            }
                        )],
                    });
                }
            }

            Ok(ForceDeletePreflightOutcome::Confirmed {
                target,
                affected_descendants,
            })
        }
    }
}

/// Atomically establish the durable deletion barrier (`Active -> Deleting`),
/// persist the deletion job(s), handoff policy row(s), and durable
/// `agent_force_delete_requested` audit record(s) in ONE transaction.
/// Any failure rolls back everything with zero partial state.
pub(crate) fn commit_force_delete_tx(
    tx: &Transaction<'_>,
    params: &CommitForceDeleteParams<'_>,
) -> Result<CommitForceDeleteOutcome> {
    let now = Utc::now();
    let preflight = preflight_force_delete_admission_tx(
        tx,
        params.agent_id,
        params.default_agent_id,
        params.expected_incarnation,
        params.cascade_supervised_children,
        params.archive_enabled,
        params.confirmation_token,
        now,
    )?;

    match preflight {
        ForceDeletePreflightOutcome::ExistingMatchingJob { identity, job } => {
            Ok(CommitForceDeleteOutcome::Committed {
                target_identity: identity.clone(),
                target_job: job,
                created: false,
                fenced_identities: vec![identity],
                cascaded_jobs: Vec::new(),
            })
        }
        ForceDeletePreflightOutcome::Rejected {
            code,
            not_found,
            message,
            next_steps,
        } => Ok(CommitForceDeleteOutcome::Rejected {
            code,
            not_found,
            message,
            next_steps,
            execution_blockers: Vec::new(),
        }),
        ForceDeletePreflightOutcome::Confirmed {
            target,
            affected_descendants,
        } => {
            // Re-verify durable execution facts across EVERY affected agent
            // inside the transaction. Note that `admit_force_delete_reserved_many`
            // has already proven zero live in-memory runs or unhanded-off live
            // tasks exist on any loaded runtime: any remaining durable markers
            // are unloaded/orphaned crash residue that `fence_single_force_delete_tx`
            // and `Quiesce` will force-settle with an explicit audit receipt.
            let mut blockers = build_execution_blockers(&target.execution, None);
            for desc in &affected_descendants {
                if desc.preserve_existing_in_flight_job.is_none() {
                    blockers.extend(build_execution_blockers(&desc.execution, None));
                }
            }
            for ((agent, task), command) in params.commands {
                let blocker = blockers
                    .iter()
                    .find(|b| &b.agent_id == agent && b.task_id.as_ref() == Some(task))
                    .context("unknown_execution: original command has no durable active task")?;
                let raw: String = tx.query_row(
                    "SELECT payload_json FROM tasks WHERE owner_agent_id=?1 AND task_id=?2",
                    [agent, task],
                    |r| r.get(0),
                )?;
                let row: crate::types::TaskRecord = serde_json::from_str(&raw)?;
                anyhow::ensure!(
                    row.agent_id == *agent
                        && row.id == *task
                        && command.matches(&row, blocker.incarnation),
                    "unknown_execution: original command generation changed"
                );
            }

            let descendant_targets: Vec<ForceDeleteScopeTarget> = affected_descendants
                .iter()
                .map(|d| ForceDeleteScopeTarget {
                    agent_id: d.identity.agent_id.clone(),
                    incarnation: d.identity.incarnation,
                })
                .collect();

            // Helper to atomically fence one agent + persist its job + handoff + audit.
            let mut fenced_identities = Vec::with_capacity(1 + affected_descendants.len());
            let mut cascaded_jobs = Vec::with_capacity(affected_descendants.len());

            // Pre-compute parent cascade children map so multi-level trees retain cascade flag.
            let mut has_children_in_scope: BTreeMap<String, bool> = BTreeMap::new();
            has_children_in_scope.insert(
                target.identity.agent_id.clone(),
                params.cascade_supervised_children,
            );
            for desc in &affected_descendants {
                let gc = direct_supervised_cascade_children_tx(tx, &desc.identity.agent_id)?;
                has_children_in_scope.insert(desc.identity.agent_id.clone(), !gc.is_empty());
            }

            let target_result = fence_single_force_delete_tx(
                tx,
                &target,
                params,
                now,
                params.cascade_supervised_children,
                descendant_targets.clone(),
            )?;
            fenced_identities.push(target_result.0.clone());

            for desc in &affected_descendants {
                if let Some(existing_in_flight) = &desc.preserve_existing_in_flight_job {
                    cascaded_jobs.push(existing_in_flight.clone());
                    continue;
                }
                let desc_cascade = *has_children_in_scope
                    .get(&desc.identity.agent_id)
                    .unwrap_or(&false);
                let (desc_identity, desc_job) =
                    fence_single_force_delete_tx(tx, desc, params, now, desc_cascade, Vec::new())?;
                fenced_identities.push(desc_identity);
                cascaded_jobs.push(desc_job);
            }

            Ok(CommitForceDeleteOutcome::Committed {
                target_identity: target_result.0,
                target_job: target_result.1,
                created: true,
                fenced_identities,
                cascaded_jobs,
            })
        }
    }
}

fn reconcile_unloaded_execution_projection_for_force_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    incarnation: u64,
    control_principal: &str,
) -> Result<()> {
    let Some(raw) = tx
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(());
    };
    let Ok(mut state) = serde_json::from_str::<AgentState>(&raw) else {
        // Replace undecodable agent_states payload so downstream handoff and
        // deletion admission never wedge on corrupted state JSON.
        let clean = AgentState::new(agent_id);
        super::evidence::upsert_agent_state_tx(tx, &clean)?;
        return Ok(());
    };
    if state.status == AgentStatus::AwakeRunning
        || state.current_run_id.is_some()
        || state.current_turn_id.is_some()
        || state.current_execution_binding.is_some()
        || state.current_turn_work_item_id.is_some()
    {
        if !super::deletion_admission::stale_projection_tx(tx, &state).unwrap_or(false) {
            append_audit_event_tx(
                tx,
                None,
                &AuditEvent::legacy(
                    "agent_force_delete_execution_reconciled",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "incarnation": incarnation,
                        "operator": control_principal,
                        "previous_run_id": state.current_run_id,
                        "previous_turn_id": state.current_turn_id,
                    }),
                ),
            )?;
            crate::runtime::scheduler::clear_active_execution_projection(&mut state);
            state.current_run_id = None;
            if state.status == AgentStatus::AwakeRunning {
                state.status = AgentStatus::Stopped;
            }
            super::evidence::upsert_agent_state_tx(tx, &state)?;
        }
    }
    Ok(())
}

fn fence_single_force_delete_tx(
    tx: &Transaction<'_>,
    facts: &AgentForceDeleteFacts,
    params: &CommitForceDeleteParams<'_>,
    now: DateTime<Utc>,
    cascade_supervised_children: bool,
    cascade_descendants: Vec<ForceDeleteScopeTarget>,
) -> Result<(AgentIdentityRecord, AgentDeletionJob)> {
    let mut identity = facts.identity.clone();
    let agent_id = identity.agent_id.clone();
    let expected_revision = identity.revision;
    let commit_at = std::cmp::max(now, identity.updated_at + chrono::Duration::nanoseconds(1));

    if identity.status != AgentRegistryStatus::Deleted {
        reconcile_unloaded_execution_projection_for_force_tx(
            tx,
            &agent_id,
            identity.incarnation,
            params.control_principal,
        )?;
    }

    if let Some(mut job) = facts.existing_stopped_job.clone() {
        let deletion_id = job.deletion_id.clone();
        let archive_artifact_name = params
            .archive_enabled
            .then(|| PathBuf::from(format!("{deletion_id}.tar.gz")));
        let archive_path: Option<PathBuf> = params
            .archive_enabled
            .then(|| params.archive_root.join(format!("{deletion_id}.tar.gz")));
        let audit = AgentForceDeleteAudit {
            command_leases: params
                .commands
                .iter()
                .filter(|((id, _), _)| id == &agent_id)
                .map(|((_, task), command)| (task.clone(), command.lease_id().to_owned()))
                .collect(),
            event_kind: FORCE_DELETE_AUDIT_EVENT_KIND.to_owned(),
            deletion_id: deletion_id.clone(),
            control_principal: params.control_principal.to_owned(),
            declared_caller_agent_id: params.declared_caller_agent_id.map(str::to_owned),
            target_agent_id: agent_id.clone(),
            target_incarnation: identity.incarnation,
            reason: params.reason.to_owned(),
            requested_at: commit_at,
            original_sleeping_until: facts.original_sleeping_until,
            cascade_supervised_children,
            cascade_descendants,
            disposition_summary: ForceDeleteDispositionSummary {
                archive_enabled: params.archive_enabled,
                archive_path: archive_artifact_name,
                pending_timers: facts.pending_work.active_timers,
                pending_timer_wakes: facts.pending_work.pending_timer_wakes,
                active_waits: facts.pending_work.active_waits,
                queued_inputs: facts.pending_work.queued_inputs,
                pending_deliveries: facts.pending_work.pending_deliveries,
                open_work_items: facts.pending_work.open_work_items,
                unfinished_inbound_tasks: facts.pending_work.unfinished_inbound_tasks,
                had_pending_wake_hint: facts.pending_work.had_pending_wake_hint
                    || facts.pending_work.had_inbox_wake,
                external_root_ids: facts.external_root_ids.clone(),
            },
        };

        if identity.status == AgentRegistryStatus::Active {
            identity.status = AgentRegistryStatus::Deleting;
            identity.revision = identity.revision.saturating_add(1);
            identity.updated_at = commit_at;
            super::evidence::upsert_agent_identity_tx(tx, &identity)?;
        }
        job.mode = if identity.status == AgentRegistryStatus::Deleted {
            AgentDeletionMode::CleanupRepair
        } else {
            AgentDeletionMode::Delete
        };
        if !params.archive_enabled && job.archive_path.is_none() {
            job.archive_path = None;
        } else if job.archive_path.is_none()
            && !super::agent_deletion_cleanup::private_history_cleanup_started_tx(tx, &agent_id)?
            && identity.status != AgentRegistryStatus::Deleted
        {
            job.archive_path = archive_path;
            if job.phase > AgentDeletionPhase::Archive {
                job.phase = AgentDeletionPhase::Archive;
            }
        }
        if !super::agent_deletion_cleanup::private_history_cleanup_started_tx(tx, &agent_id)?
            && super::agent_deletion_cleanup::assert_execution_settled_tx(tx, &agent_id).is_err()
            && job.phase > AgentDeletionPhase::Quiesce
        {
            job.phase = AgentDeletionPhase::Quiesce;
        }
        job.status = AgentDeletionStatus::Pending;
        job.cascade_supervised_children = cascade_supervised_children;
        job.attempts = 0;
        job.last_error = None;
        job.failure_kind = None;
        job.required_input = None;
        job.abandon_cleanup = None;
        job.next_attempt_at = None;
        job.completed_at = None;
        job.workspace_conflict = None;
        job.quarantine = None;
        if let Some(existing_audit) = job.force_delete_audit.as_mut() {
            existing_audit
                .command_leases
                .extend(audit.command_leases.clone());
        } else {
            job.force_delete_audit = Some(audit.clone());
        }
        job.updated_at = commit_at;

        if identity.status == AgentRegistryStatus::Deleting {
            if job.phase <= AgentDeletionPhase::Workspace {
                tx.execute(
                    "INSERT OR IGNORE INTO deletion_handoffs(
                        deletion_id, agent_id, incarnation, policy_version, identity_status, identity_phase
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        deletion_id,
                        agent_id,
                        identity.incarnation,
                        super::agent_deletion_cleanup::handoff::CURRENT_DELETION_HANDOFF_POLICY_VERSION,
                        enum_string(&job.status)?,
                        enum_string(&job.phase)?,
                    ],
                )?;
            }
            tx.execute(
                "UPDATE deletion_handoffs
                 SET policy_version = CASE WHEN handed_off_at IS NULL THEN ?2 ELSE policy_version END,
                     identity_status = ?3,
                     identity_phase = ?4,
                     identity_blocker = NULL
                 WHERE deletion_id = ?1",
                params![
                    deletion_id,
                    super::agent_deletion_cleanup::handoff::CURRENT_DELETION_HANDOFF_POLICY_VERSION,
                    enum_string(&job.status)?,
                    enum_string(&job.phase)?,
                ],
            )?;
        }

        tx.execute(
            "UPDATE agent_deletion_jobs
             SET status = ?1, phase = ?2, updated_at = ?3, completed_at = NULL,
                 next_attempt_at = NULL, payload_json = ?4
             WHERE deletion_id = ?5 AND agent_id = ?6",
            params![
                enum_string(&job.status)?,
                enum_string(&job.phase)?,
                timestamp(job.updated_at),
                serde_json::to_string(&job)?,
                deletion_id,
                agent_id,
            ],
        )?;
        if identity.status == AgentRegistryStatus::Deleted {
            reconcile_unloaded_execution_projection_for_force_tx(
                tx,
                &agent_id,
                identity.incarnation,
                params.control_principal,
            )?;
        }

        #[cfg(any(test, feature = "http-test-support"))]
        if params.fail_audit_persistence {
            anyhow::bail!("injected_force_delete_audit_failure: simulated audit persistence error");
        }

        let audit_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_force_delete_audits WHERE deletion_id = ?1)",
            [&deletion_id],
            |r| r.get(0),
        )?;
        if audit_exists {
            super::agent_deletion_cleanup::conflict_resolution::record_force_delete_recovery_decision_tx(
                tx,
                &deletion_id,
                &job,
                crate::types::ForceDeleteRecoveryDecisionSummary {
                    decision: "force_delete_takeover".into(),
                    operator: params.control_principal.to_owned(),
                    decided_at: commit_at,
                    execution_root_id: None,
                },
            )?;
        } else {
            let audit_json = serde_json::to_string(&audit)?;
            tx.execute(
                "INSERT INTO agent_force_delete_audits(
                    deletion_id, event_kind, agent_id, incarnation,
                    control_principal, declared_caller_agent_id, requested_at,
                    audit_json, job_status, job_phase, completed_at, recovery_decisions_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11)",
                params![
                    deletion_id,
                    FORCE_DELETE_AUDIT_EVENT_KIND,
                    agent_id,
                    identity.incarnation,
                    params.control_principal,
                    params.declared_caller_agent_id,
                    timestamp(commit_at),
                    audit_json,
                    enum_string(&job.status)?,
                    enum_string(&job.phase)?,
                    serde_json::to_string(&vec![
                        crate::types::ForceDeleteRecoveryDecisionSummary {
                            decision: "force_delete_takeover".into(),
                            operator: params.control_principal.to_owned(),
                            decided_at: commit_at,
                            execution_root_id: None,
                        }
                    ])?,
                ],
            )?;
        }
        append_audit_event_tx(
            tx,
            None,
            &AuditEvent::legacy(FORCE_DELETE_AUDIT_EVENT_KIND, serde_json::to_value(&audit)?),
        )?;
        return Ok((identity, job));
    }

    // Clear any completed/abandoned predecessor job row for this agent_id.
    let existing_job_status: Option<String> = tx
        .query_row(
            "SELECT status FROM agent_deletion_jobs WHERE agent_id = ?1",
            [&agent_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(status) = existing_job_status {
        ensure!(
            matches!(status.as_str(), "completed" | "abandoned"),
            "agent {agent_id} already has a non-terminal deletion job ({status})"
        );
        tx.execute(
            "DELETE FROM agent_deletion_jobs WHERE agent_id = ?1",
            [&agent_id],
        )?;
    }

    let deletion_id = crate::ids::agent_deletion_id();
    let archive_artifact_name = params
        .archive_enabled
        .then(|| PathBuf::from(format!("{deletion_id}.tar.gz")));
    let archive_path: Option<PathBuf> = params
        .archive_enabled
        .then(|| params.archive_root.join(format!("{deletion_id}.tar.gz")));

    let audit = AgentForceDeleteAudit {
        command_leases: params
            .commands
            .iter()
            .filter(|((id, _), _)| id == &agent_id)
            .map(|((_, task), command)| (task.clone(), command.lease_id().to_owned()))
            .collect(),
        event_kind: FORCE_DELETE_AUDIT_EVENT_KIND.to_owned(),
        deletion_id: deletion_id.clone(),
        control_principal: params.control_principal.to_owned(),
        declared_caller_agent_id: params.declared_caller_agent_id.map(str::to_owned),
        target_agent_id: agent_id.clone(),
        target_incarnation: identity.incarnation,
        reason: params.reason.to_owned(),
        requested_at: commit_at,
        original_sleeping_until: facts.original_sleeping_until,
        cascade_supervised_children,
        cascade_descendants,
        disposition_summary: ForceDeleteDispositionSummary {
            archive_enabled: params.archive_enabled,
            archive_path: archive_artifact_name,
            pending_timers: facts.pending_work.active_timers,
            pending_timer_wakes: facts.pending_work.pending_timer_wakes,
            active_waits: facts.pending_work.active_waits,
            queued_inputs: facts.pending_work.queued_inputs,
            pending_deliveries: facts.pending_work.pending_deliveries,
            open_work_items: facts.pending_work.open_work_items,
            unfinished_inbound_tasks: facts.pending_work.unfinished_inbound_tasks,
            had_pending_wake_hint: facts.pending_work.had_pending_wake_hint
                || facts.pending_work.had_inbox_wake,
            external_root_ids: facts.external_root_ids.clone(),
        },
    };

    let job_mode = if identity.status == AgentRegistryStatus::Deleted {
        AgentDeletionMode::CleanupRepair
    } else {
        AgentDeletionMode::Delete
    };
    let job_phase = if identity.status == AgentRegistryStatus::Deleted {
        AgentDeletionPhase::Quiesce
    } else {
        AgentDeletionPhase::Fence
    };
    let job = AgentDeletionJob {
        deletion_id: deletion_id.clone(),
        agent_id: agent_id.clone(),
        mode: job_mode,
        status: AgentDeletionStatus::Pending,
        phase: job_phase,
        requested_by: params.control_principal.to_owned(),
        expected_identity_revision: expected_revision,
        cascade_supervised_children,
        archive_path: if identity.status == AgentRegistryStatus::Deleted {
            None
        } else {
            archive_path
        },
        attempts: 0,
        last_error: None,
        failure_kind: None,
        required_input: None,
        abandon_cleanup: None,
        next_attempt_at: None,
        created_at: commit_at,
        updated_at: commit_at,
        completed_at: None,
        residue_verified_at: None,
        workspace_resume: None,
        workspace_conflict: None,
        workspace_conflict_resolution: None,
        workspace_conflict_resolutions: Vec::new(),
        workspace_reverify: None,
        policy_migration: None,
        force_delete_audit: Some(audit.clone()),
        cleanup_deferred: Vec::new(),
        execution_blockers: Vec::new(),
        quarantine: None,
    };

    super::repositories::commit_deletion_fence_tx(tx, &mut identity, &job)?;
    if identity.status == AgentRegistryStatus::Deleted {
        reconcile_unloaded_execution_projection_for_force_tx(
            tx,
            &agent_id,
            identity.incarnation,
            params.control_principal,
        )?;
    }

    #[cfg(any(test, feature = "http-test-support"))]
    if params.fail_audit_persistence {
        anyhow::bail!("injected_force_delete_audit_failure: simulated audit persistence error");
    }

    // Durable audit stored independently of AgentHome and runtime-history GC.
    let audit_json = serde_json::to_string(&audit)?;
    tx.execute(
        "INSERT INTO agent_force_delete_audits(
            deletion_id, event_kind, agent_id, incarnation,
            control_principal, declared_caller_agent_id, requested_at,
            audit_json, job_status, job_phase, completed_at, recovery_decisions_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, '[]')",
        params![
            deletion_id,
            FORCE_DELETE_AUDIT_EVENT_KIND,
            agent_id,
            identity.incarnation,
            params.control_principal,
            params.declared_caller_agent_id,
            timestamp(commit_at),
            audit_json,
            enum_string(&job.status)?,
            enum_string(&job.phase)?,
        ],
    )?;

    // Also emit a host-scoped audit event in the same transaction (never copies
    // full messages or sensitive payloads).
    append_audit_event_tx(
        tx,
        None,
        &AuditEvent::legacy(FORCE_DELETE_AUDIT_EVENT_KIND, serde_json::to_value(&audit)?),
    )?;

    Ok((identity, job))
}
