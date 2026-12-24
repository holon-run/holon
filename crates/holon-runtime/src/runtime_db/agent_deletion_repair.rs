//! Read-only diagnosis and explicit repair/reconcile for historical deletion
//! limbo: identities left `Active` after the irreversible cleanup boundary
//! (or stopped deletion jobs eligible to be reattached to cleanup).
//!
//! Repair only reattaches `Deleting`/`Deleted` cleanup. It never restores
//! `Active`, never bypasses Workspace handoff, and always records an audit row.

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use holon_domain::AuditEvent;
use rusqlite::{params, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use super::{agent_deletion_cleanup::private_history_cleanup_started_tx, RuntimeDb};
use crate::types::{
    AgentDeletionJob, AgentDeletionPhase, AgentDeletionRepairAudit, AgentDeletionRepairBeforeAfter,
    AgentDeletionRepairNextAction, AgentDeletionRepairRequest, AgentDeletionRepairResponse,
    AgentDeletionRepairVerdict, AgentDeletionStatus, AgentHistoryLimboDiagnostic,
    AgentHistoryLimboInvariants, AgentHistoryLimboState, AgentIdentityRecord, AgentRegistryStatus,
};

#[derive(Debug, Clone)]
pub(crate) enum DeletionRepairError {
    NotFound {
        agent_id: String,
    },
    Stale {
        agent_id: String,
        reason: String,
    },
    Blocked {
        agent_id: String,
        blockers: Vec<String>,
        reason: String,
    },
}

impl std::fmt::Display for DeletionRepairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { agent_id } => write!(f, "agent {agent_id} not found"),
            Self::Stale { agent_id, reason } => {
                write!(f, "agent {agent_id} repair evidence is stale: {reason}")
            }
            Self::Blocked {
                agent_id, reason, ..
            } => {
                write!(f, "agent {agent_id} deletion repair is blocked: {reason}")
            }
        }
    }
}

impl std::error::Error for DeletionRepairError {}

pub(crate) fn deletion_repair_error(error: &anyhow::Error) -> Option<&DeletionRepairError> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<DeletionRepairError>())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex(&hasher.finalize())
}

fn stable_u64(input: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    u64::from_be_bytes(digest[..8].try_into().expect("sha256 prefix"))
}

fn identity_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<AgentIdentityRecord>> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let identity: AgentIdentityRecord =
        serde_json::from_str(&payload).context("decoding agent identity payload")?;
    ensure!(
        identity.agent_id == agent_id,
        "canonical identity ownership mismatch"
    );
    Ok(Some(identity))
}

fn latest_job_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<AgentDeletionJob>> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    payload
        .map(|raw| serde_json::from_str(&raw).context("decoding agent deletion job payload"))
        .transpose()
}

fn table_exists_tx(tx: &Transaction<'_>, table: &str) -> Result<bool> {
    let found: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn scalar_tx(tx: &Transaction<'_>, sql: &str, agent_id: &str) -> Result<i64> {
    Ok(tx.query_row(sql, [agent_id], |row| row.get(0))?)
}

pub(crate) fn job_revision(job: &AgentDeletionJob) -> u64 {
    job.updated_at
        .timestamp_nanos_opt()
        .map(|nanos| nanos.max(0) as u64)
        .unwrap_or_else(|| job.updated_at.timestamp_millis().max(0) as u64)
}

fn evidence_hash(
    agent_id: &str,
    identity: &AgentIdentityRecord,
    job: Option<&AgentDeletionJob>,
    projection_present: bool,
    relations_present: bool,
    irreversible: bool,
    runtime_present: bool,
) -> String {
    let job_part = match job {
        Some(job) => format!(
            "{}|{}|{:?}|{}|{}",
            job.deletion_id,
            job.status as u8,
            job.phase,
            job.updated_at.to_rfc3339(),
            job.attempts
        ),
        None => "none".to_owned(),
    };
    sha256_hex(&format!(
        "deletion-repair-v2|{agent_id}|{}|{}|{:?}|{job_part}|projection={projection_present}|relations={relations_present}|irreversible={irreversible}|runtime_present={runtime_present}",
        identity.incarnation, identity.revision, identity.status
    ))
}

struct RepairFacts {
    identity: AgentIdentityRecord,
    job: Option<AgentDeletionJob>,
    projection_present: bool,
    relations_present: bool,
    irreversible: bool,
    job_revision: u64,
    evidence_revision: u64,
    evidence_hash: String,
}

fn has_canonical_relation_source(
    projection: &crate::types::AgentCanonicalRelationsProjection,
) -> bool {
    use crate::types::AgentCanonicalValueSource as Source;
    [
        projection.sources.lineage,
        projection.sources.supervision,
        projection.sources.durability,
        projection.sources.lifecycle_attachment,
        projection.sources.capability_policy,
        projection.sources.message_policy,
    ]
    .iter()
    .flatten()
    .any(|source| matches!(source, Source::Canonical))
}

fn is_stopped_deletion_job(job: Option<&AgentDeletionJob>) -> bool {
    job.is_some_and(|job| {
        matches!(
            job.status,
            AgentDeletionStatus::Abandoned
                | AgentDeletionStatus::NeedsAttention
                | AgentDeletionStatus::Quarantined
        )
    })
}

fn is_irreversible_cleanup_started_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    job: Option<&AgentDeletionJob>,
) -> Result<bool> {
    let cleanup_started = match job {
        Some(_) => private_history_cleanup_started_tx(tx, agent_id)?,
        None => false,
    };
    Ok(cleanup_started
        || job.is_some_and(|job| {
            job.phase.is_irreversible_cleanup_started()
                || job
                    .quarantine
                    .as_ref()
                    .is_some_and(|q| q.phase.is_irreversible_cleanup_started())
        }))
}

fn finish_facts_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    identity: AgentIdentityRecord,
    job: Option<AgentDeletionJob>,
    relations_present: bool,
    irreversible: bool,
    runtime_present: bool,
) -> Result<RepairFacts> {
    let projection_present = scalar_tx(
        tx,
        "SELECT EXISTS(SELECT 1 FROM agents WHERE agent_id = ?1)",
        agent_id,
    )? != 0;
    let job_revision = job.as_ref().map(job_revision).unwrap_or(0);
    let hash = evidence_hash(
        agent_id,
        &identity,
        job.as_ref(),
        projection_present,
        relations_present,
        irreversible,
        runtime_present,
    );
    Ok(RepairFacts {
        identity,
        job,
        projection_present,
        relations_present,
        irreversible,
        job_revision,
        evidence_revision: stable_u64(&hash),
        evidence_hash: hash,
    })
}

fn collect_facts_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    runtime_present: bool,
) -> Result<Option<RepairFacts>> {
    let Some(identity) = identity_tx(tx, agent_id)? else {
        return Ok(None);
    };
    let job = latest_job_tx(tx, agent_id)?;
    let relations_present =
        super::agent_relations::canonical_relations_from_connection(tx, agent_id)?
            .as_ref()
            .is_some_and(has_canonical_relation_source);
    let irreversible = is_irreversible_cleanup_started_tx(tx, agent_id, job.as_ref())?;
    Ok(Some(finish_facts_tx(
        tx,
        agent_id,
        identity,
        job,
        relations_present,
        irreversible,
        runtime_present,
    )?))
}

fn workspace_handoff_unsettled_tx(
    tx: &Transaction<'_>,
    job: Option<&AgentDeletionJob>,
) -> Result<bool> {
    let Some(job) = job else {
        return Ok(false);
    };
    if job.phase > AgentDeletionPhase::Workspace {
        // Handoff is behind the job; only a contradictory unsettled row
        // (missing `handed_off_at`) blocks. `completed_at` is set only at
        // `Finalize`, not when Workspace handoff completes.
        if !table_exists_tx(tx, "deletion_handoffs")? {
            return Ok(false);
        }
        let handed_off: Option<Option<String>> = tx
            .query_row(
                "SELECT handed_off_at FROM deletion_handoffs WHERE deletion_id = ?1",
                [job.deletion_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        return Ok(matches!(handed_off, Some(None)));
    }
    if !table_exists_tx(tx, "deletion_handoffs")? {
        return Ok(true);
    }
    let handed_off: Option<Option<String>> = tx
        .query_row(
            "SELECT handed_off_at FROM deletion_handoffs WHERE deletion_id = ?1",
            [job.deletion_id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(!matches!(handed_off, Some(Some(_))))
}

fn active_task_count_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<i64> {
    scalar_tx(
        tx,
        "SELECT COUNT(*) FROM tasks WHERE owner_agent_id = ?1 AND status IN ('queued','running','cancelling','interrupted')",
        agent_id,
    )
}

fn active_queue_count_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<i64> {
    let table = if table_exists_tx(tx, "queue_entries_v2")? {
        "queue_entries_v2"
    } else {
        "queue_entries"
    };
    if !table_exists_tx(tx, table)? {
        return Ok(0);
    }
    scalar_tx(
        tx,
        &format!(
            "SELECT COUNT(*) FROM {table} WHERE agent_id = ?1 AND status IN ('queued','dequeued','interjected','interrupted')"
        ),
        agent_id,
    )
}

fn blockers_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: Option<&AgentDeletionJob>,
    runtime_present: bool,
) -> Result<Vec<String>> {
    let mut blockers = Vec::new();
    if runtime_present {
        blockers.push("active_runtime".to_owned());
    }
    if workspace_handoff_unsettled_tx(tx, job)? {
        blockers.push("workspace_handoff_unsettled".to_owned());
    }
    let tasks = active_task_count_tx(tx, &identity.agent_id)?;
    if tasks > 0 {
        blockers.push(format!("residual_tasks:{tasks}"));
    }
    let queue = active_queue_count_tx(tx, &identity.agent_id)?;
    if queue > 0 {
        blockers.push(format!("residual_queue_entries:{queue}"));
    }
    if job.is_none() {
        blockers.push("deletion_job_missing".to_owned());
    }
    Ok(blockers)
}

fn before_after(
    identity: &AgentIdentityRecord,
    job: Option<&AgentDeletionJob>,
    projection_present: bool,
) -> AgentDeletionRepairBeforeAfter {
    AgentDeletionRepairBeforeAfter {
        identity_status: identity.status,
        projection_status: if projection_present {
            "present".into()
        } else {
            "missing".into()
        },
        deletion_status: job.map(|job| job.status),
        deletion_id: job.map(|job| job.deletion_id.clone()),
        observed_phase: job.map(|job| job.phase),
    }
}

fn planned_after(
    before: &AgentDeletionRepairBeforeAfter,
    repair: bool,
) -> AgentDeletionRepairBeforeAfter {
    if repair {
        AgentDeletionRepairBeforeAfter {
            identity_status: AgentRegistryStatus::Deleting,
            deletion_status: Some(AgentDeletionStatus::Pending),
            ..before.clone()
        }
    } else {
        before.clone()
    }
}

/// Audits the repair through the standard transactional event append path
/// (#5808): the audit shares the repair transaction and replays through the
/// same idempotency scan, while both the trusted payload format and the
/// historical direct format stay replayable.
fn write_audit_tx(tx: &Transaction<'_>, audit: &AgentDeletionRepairAudit) -> Result<()> {
    let mut event = AuditEvent::legacy(
        "agent_deletion_repair",
        serde_json::to_value(audit).context("serializing deletion repair audit")?,
    );
    event.id = audit.audit_id.clone();
    event.created_at = audit.created_at;
    super::evidence::append_audit_event_tx(tx, Some(&audit.agent_id), &event)?;
    Ok(())
}

fn status_label(status: AgentDeletionStatus) -> String {
    format!("{status:?}").to_lowercase()
}

fn build_diagnostic_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    runtime_present: bool,
) -> Result<Option<(AgentHistoryLimboDiagnostic, RepairFacts)>> {
    let Some(facts) = collect_facts_tx(tx, agent_id, runtime_present)? else {
        return Ok(None);
    };
    build_diagnostic_from_facts_tx(tx, agent_id, runtime_present, facts)
}

fn build_diagnostic_from_facts_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    runtime_present: bool,
    facts: RepairFacts,
) -> Result<Option<(AgentHistoryLimboDiagnostic, RepairFacts)>> {
    let stopped_job = is_stopped_deletion_job(facts.job.as_ref());
    let abandoned_after_boundary = facts
        .job
        .as_ref()
        .is_some_and(|job| job.status == AgentDeletionStatus::Abandoned && facts.irreversible);
    let active_limbo = facts.identity.status == AgentRegistryStatus::Active
        && (abandoned_after_boundary || !facts.relations_present);
    let show = active_limbo
        || stopped_job && facts.identity.status != AgentRegistryStatus::Deleted
        || facts.identity.status == AgentRegistryStatus::Deleting;
    if !show {
        return Ok(None);
    }

    let blockers = blockers_tx(tx, &facts.identity, facts.job.as_ref(), runtime_present)?;
    let has_blockers = !blockers.is_empty();
    let workspace_blocked = blockers.iter().any(|b| b == "workspace_handoff_unsettled");
    let needs_repair = (active_limbo || stopped_job) && facts.job.is_some();
    let safe_to_repair = needs_repair && !has_blockers;
    let safe_to_delete = facts.identity.status == AgentRegistryStatus::Deleting && !has_blockers;

    let verdict = if workspace_blocked {
        AgentDeletionRepairVerdict::BlockedWorkspaceHandoff
    } else if has_blockers || !safe_to_repair {
        AgentDeletionRepairVerdict::ManualIntervention
    } else {
        AgentDeletionRepairVerdict::RepairRequired
    };
    let next_action = if safe_to_repair {
        AgentDeletionRepairNextAction::RepairReconcile
    } else if facts
        .job
        .as_ref()
        .is_some_and(|job| job.status == AgentDeletionStatus::Quarantined)
        && !has_blockers
    {
        AgentDeletionRepairNextAction::RetryQuarantined
    } else if has_blockers {
        AgentDeletionRepairNextAction::ManualIntervention
    } else {
        AgentDeletionRepairNextAction::InspectOnly
    };

    let before = before_after(
        &facts.identity,
        facts.job.as_ref(),
        facts.projection_present,
    );
    let after = planned_after(&before, safe_to_repair);
    let confirmation_token = if safe_to_repair {
        facts.job.as_ref().map(|job| {
            format!(
                "repair:{}:{}:{}",
                agent_id,
                job.deletion_id,
                &facts.evidence_hash[..16]
            )
        })
    } else {
        None
    };
    let diagnostic = AgentHistoryLimboDiagnostic {
        state: AgentHistoryLimboState::HistoryLimbo,
        agent_id: agent_id.to_owned(),
        identity_status: facts.identity.status,
        expected_incarnation: facts.identity.incarnation,
        deletion_id: facts.job.as_ref().map(|job| job.deletion_id.clone()),
        deletion_status: facts.job.as_ref().map(|job| job.status),
        observed_phase: facts.job.as_ref().map(|job| job.phase),
        identity_revision: facts.identity.revision,
        job_revision: facts.job.as_ref().map(|_| facts.job_revision),
        evidence_revision: facts.evidence_revision,
        projection_status: if facts.projection_present {
            "present".into()
        } else {
            "missing".into()
        },
        canonical_relations_status: if facts.relations_present {
            "present".into()
        } else {
            "missing".into()
        },
        runtime_presence: if runtime_present {
            "present".into()
        } else {
            "absent".into()
        },
        deletion_job: facts
            .job
            .as_ref()
            .map(|job| status_label(job.status))
            .unwrap_or_else(|| "missing".into()),
        safe_to_delete,
        safe_to_repair,
        irreversible_cleanup_started: facts.irreversible,
        verdict,
        next_action,
        blockers,
        missing_evidence: if facts.relations_present {
            Vec::new()
        } else {
            vec!["canonical_relations_missing".into()]
        },
        invariants: AgentHistoryLimboInvariants {
            never_restore_active: true,
            workspace_handoff_guarded: true,
        },
        before: before.clone(),
        after,
        evidence_hash: facts.evidence_hash.clone(),
        confirmation_token,
    };
    Ok(Some((diagnostic, facts)))
}

fn audit_record(
    agent_id: &str,
    operator: &str,
    diagnostic: &AgentHistoryLimboDiagnostic,
    result: &str,
    repair_response: Option<Box<AgentDeletionRepairResponse>>,
    now: DateTime<Utc>,
) -> AgentDeletionRepairAudit {
    AgentDeletionRepairAudit {
        audit_id: crate::ids::audit_event_id(),
        agent_id: agent_id.to_owned(),
        operator: operator.to_owned(),
        scope: format!(
            "deletion_repair:{}:{}",
            diagnostic
                .deletion_id
                .as_deref()
                .unwrap_or("no_deletion_id"),
            diagnostic
                .observed_phase
                .map(|phase| format!("{phase:?}").to_lowercase())
                .unwrap_or_else(|| "none".into())
        ),
        evidence_hash: diagnostic.evidence_hash.clone(),
        verdict: diagnostic.verdict,
        before: diagnostic.before.clone(),
        after: diagnostic.after.clone(),
        blockers: diagnostic.blockers.clone(),
        result: result.to_owned(),
        created_at: now,
        repair_response,
    }
}

fn read_deferred_tx<T>(db: &RuntimeDb, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
    db.with_read(|connection| {
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    })
}

fn evaluate_history_limbo_with_preloaded_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    runtime_present: bool,
    identity: AgentIdentityRecord,
    job: Option<AgentDeletionJob>,
    relations_present: bool,
) -> Result<Option<AgentHistoryLimboDiagnostic>> {
    if identity.status != AgentRegistryStatus::Active {
        return Ok(None);
    }
    let abandoned_job = job
        .as_ref()
        .is_some_and(|job| job.status == AgentDeletionStatus::Abandoned);
    if relations_present && !abandoned_job {
        return Ok(None);
    }
    let irreversible = is_irreversible_cleanup_started_tx(tx, agent_id, job.as_ref())?;
    if relations_present && !(abandoned_job && irreversible) {
        return Ok(None);
    }
    let facts = finish_facts_tx(
        tx,
        agent_id,
        identity,
        job,
        relations_present,
        irreversible,
        runtime_present,
    )?;
    let Some((diagnostic, facts)) =
        build_diagnostic_from_facts_tx(tx, agent_id, runtime_present, facts)?
    else {
        return Ok(None);
    };
    let is_active_limbo = facts.identity.status == AgentRegistryStatus::Active
        && (!facts.relations_present
            || facts
                .job
                .as_ref()
                .is_some_and(|job| job.status == AgentDeletionStatus::Abandoned)
                && facts.irreversible);
    Ok(is_active_limbo.then_some(diagnostic))
}

pub(crate) fn detail_deletion_and_limbo_snapshot(
    db: &RuntimeDb,
    agent_id: &str,
    runtime_present: bool,
) -> Result<(
    Option<AgentDeletionJob>,
    Option<AgentHistoryLimboDiagnostic>,
    Option<crate::types::AgentCanonicalRelationsProjection>,
)> {
    read_deferred_tx(db, |tx| {
        let identity = identity_tx(tx, agent_id)?;
        let job = latest_job_tx(tx, agent_id)?;
        let relations = super::agent_relations::canonical_relations_from_connection(tx, agent_id)?;
        let relations_present = relations
            .as_ref()
            .is_some_and(has_canonical_relation_source);
        let history_limbo = match identity {
            Some(identity) => evaluate_history_limbo_with_preloaded_tx(
                tx,
                agent_id,
                runtime_present,
                identity,
                job.clone(),
                relations_present,
            )?,
            None => None,
        };
        Ok((job, history_limbo, relations))
    })
}

pub(crate) fn history_limbo_diagnostic(
    db: &RuntimeDb,
    agent_id: &str,
    runtime_present: bool,
) -> Result<Option<AgentHistoryLimboDiagnostic>> {
    read_deferred_tx(db, |tx| {
        let Some(identity) = identity_tx(tx, agent_id)? else {
            return Ok(None);
        };
        if identity.status != AgentRegistryStatus::Active {
            return Ok(None);
        }
        let job = latest_job_tx(tx, agent_id)?;
        let relations_present =
            super::agent_relations::canonical_relations_from_connection(tx, agent_id)?
                .as_ref()
                .is_some_and(has_canonical_relation_source);
        evaluate_history_limbo_with_preloaded_tx(
            tx,
            agent_id,
            runtime_present,
            identity,
            job,
            relations_present,
        )
    })
}

pub(crate) fn inspect_deletion_repair(
    db: &RuntimeDb,
    agent_id: &str,
    runtime_present: bool,
) -> Result<Option<AgentDeletionRepairResponse>> {
    read_deferred_tx(db, |tx| {
        let Some(identity) = identity_tx(tx, agent_id)? else {
            return Ok(None);
        };
        if identity.status == AgentRegistryStatus::Deleted {
            return Ok(None);
        }
        let job = latest_job_tx(tx, agent_id)?;
        let stopped_job = is_stopped_deletion_job(job.as_ref());
        let relations_present =
            super::agent_relations::canonical_relations_from_connection(tx, agent_id)?
                .as_ref()
                .is_some_and(has_canonical_relation_source);
        if identity.status != AgentRegistryStatus::Deleting
            && !stopped_job
            && !(identity.status == AgentRegistryStatus::Active && !relations_present)
        {
            return Ok(None);
        }
        let irreversible = is_irreversible_cleanup_started_tx(tx, agent_id, job.as_ref())?;
        let facts = finish_facts_tx(
            tx,
            agent_id,
            identity,
            job,
            relations_present,
            irreversible,
            runtime_present,
        )?;
        let Some((diagnostic, _)) =
            build_diagnostic_from_facts_tx(tx, agent_id, runtime_present, facts)?
        else {
            return Ok(None);
        };
        let response = AgentDeletionRepairResponse {
            applied: false,
            dry_run: true,
            idempotent: false,
            agent_id: agent_id.to_owned(),
            diagnostic: diagnostic.clone(),
            before: diagnostic.before.clone(),
            after: diagnostic.after.clone(),
            audit_id: None,
        };
        Ok(Some(response))
    })
}

fn find_applied_replay_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    request: &AgentDeletionRepairRequest,
    runtime_present: bool,
) -> Result<Option<AgentDeletionRepairResponse>> {
    let mut statement = tx.prepare(
        "SELECT data_json FROM audit_events WHERE agent_id = ?1 AND kind = 'agent_deletion_repair' ORDER BY created_at DESC LIMIT 100",
    )?;
    let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
    for raw in rows {
        let raw = raw?;
        // Trusted-path rows carry the audit in the event payload; rows written
        // before that path stored the audit directly at the top level. A
        // lenient `AuditEvent` parse must never make a direct-format row
        // silently unskippable, so always fall back to a direct parse.
        let audit = serde_json::from_str::<AgentDeletionRepairAudit>(&raw)
            .ok()
            .or_else(|| {
                serde_json::from_str::<AuditEvent>(&raw)
                    .ok()
                    .and_then(|event| {
                        serde_json::from_value::<AgentDeletionRepairAudit>(event.data).ok()
                    })
            });
        let Some(audit) = audit else { continue };
        if audit.evidence_hash == request.evidence_hash && audit.result == "applied" {
            if let Some(mut response) = audit.repair_response {
                if response.diagnostic.runtime_presence
                    != if runtime_present { "present" } else { "absent" }
                {
                    return Err(stale(
                        agent_id,
                        "runtime presence changed since the applied repair evidence",
                    ));
                }
                if validate_evidence(request, &response.diagnostic, agent_id).is_err() {
                    continue;
                }
                response.applied = true;
                response.dry_run = false;
                response.idempotent = true;
                response.audit_id = Some(audit.audit_id);
                return Ok(Some(*response));
            }
        }
    }
    Ok(None)
}

fn stale(agent_id: &str, reason: impl Into<String>) -> anyhow::Error {
    DeletionRepairError::Stale {
        agent_id: agent_id.to_owned(),
        reason: reason.into(),
    }
    .into()
}

fn validate_evidence(
    request: &AgentDeletionRepairRequest,
    diagnostic: &AgentHistoryLimboDiagnostic,
    agent_id: &str,
) -> Result<()> {
    if request.expected_incarnation != diagnostic.expected_incarnation {
        return Err(stale(
            agent_id,
            format!(
                "expected_incarnation changed: request {} observed {}",
                request.expected_incarnation, diagnostic.expected_incarnation
            ),
        ));
    }
    if request.deletion_id != diagnostic.deletion_id {
        return Err(stale(
            agent_id,
            format!(
                "deletion_id changed: request {:?} observed {:?}",
                request.deletion_id, diagnostic.deletion_id
            ),
        ));
    }
    if Some(request.observed_phase) != diagnostic.observed_phase {
        return Err(stale(
            agent_id,
            format!(
                "observed_phase changed: request {:?} observed {:?}",
                request.observed_phase, diagnostic.observed_phase
            ),
        ));
    }
    if request.identity_revision != diagnostic.identity_revision {
        return Err(stale(
            agent_id,
            format!(
                "identity_revision changed: request {} observed {}",
                request.identity_revision, diagnostic.identity_revision
            ),
        ));
    }
    if Some(request.job_revision) != diagnostic.job_revision {
        return Err(stale(
            agent_id,
            format!(
                "job_revision changed: request {} observed {:?}",
                request.job_revision, diagnostic.job_revision
            ),
        ));
    }
    if request.evidence_revision != diagnostic.evidence_revision {
        return Err(stale(
            agent_id,
            format!(
                "evidence_revision changed: request {} observed {}",
                request.evidence_revision, diagnostic.evidence_revision
            ),
        ));
    }
    if request.evidence_hash != diagnostic.evidence_hash {
        return Err(stale(
            agent_id,
            format!(
                "evidence_hash changed: request {} observed {}",
                request.evidence_hash, diagnostic.evidence_hash
            ),
        ));
    }
    Ok(())
}

pub(crate) fn apply_deletion_repair(
    db: &RuntimeDb,
    agent_id: &str,
    operator: &str,
    runtime_present: bool,
    request: &AgentDeletionRepairRequest,
) -> Result<AgentDeletionRepairResponse> {
    db.transaction(|tx| {
        if request.apply {
            if let Some(mut replay) =
                find_applied_replay_tx(tx, agent_id, request, runtime_present)?
            {
                if request.confirmation_token.as_deref()
                    != replay
                        .diagnostic
                        .confirmation_token
                        .as_deref()
                {
                    return Err(stale(
                        agent_id,
                        "confirmation_token does not match the applied repair evidence",
                    ));
                }
                replay.idempotent = true;
                return Ok(replay);
            }
        }
        let Some((mut diagnostic, facts)) =
            build_diagnostic_tx(tx, agent_id, runtime_present)?
        else {
            return Err(DeletionRepairError::NotFound {
                agent_id: agent_id.to_owned(),
            }
            .into());
        };
        validate_evidence(request, &diagnostic, agent_id)?;
        if !diagnostic.blockers.is_empty() || !diagnostic.safe_to_repair {
            return Err(DeletionRepairError::Blocked {
                agent_id: agent_id.to_owned(),
                blockers: diagnostic.blockers.clone(),
                reason: if diagnostic.blockers.is_empty() {
                    "state is not repairable through the deletion repair entry".into()
                } else {
                    diagnostic.blockers.join(", ")
                },
            }
            .into());
        }
        if !request.apply {
            let now = Utc::now();
            let audit = audit_record(agent_id, operator, &diagnostic, "dry_run", None, now);
            write_audit_tx(tx, &audit)?;
            return Ok(AgentDeletionRepairResponse {
                applied: false,
                dry_run: true,
                idempotent: false,
                agent_id: agent_id.to_owned(),
                before: diagnostic.before.clone(),
                after: diagnostic.after.clone(),
                diagnostic,
                audit_id: Some(audit.audit_id),
            });
        }
        let expected_token = diagnostic.confirmation_token.as_deref().ok_or_else(|| {
            stale(agent_id, "repair did not produce a confirmation token")
        })?;
        if request.confirmation_token.as_deref() != Some(expected_token) {
            return Err(stale(
                agent_id,
                format!(
                    "confirmation_token missing or mismatched; dry-run token is {expected_token}"
                ),
            ));
        }

        let now = Utc::now();
        let Some(mut job) = facts.job.clone() else {
            return Err(DeletionRepairError::Blocked {
                agent_id: agent_id.to_owned(),
                blockers: vec!["deletion_job_missing".into()],
                reason: "deletion_job_missing".into(),
            }
            .into());
        };

        let mut identity = facts.identity.clone();
        identity.status = AgentRegistryStatus::Deleting;
        identity.revision = identity.revision.saturating_add(1);
        identity.updated_at = now;
        identity.deleted_at = None;
        let identity_status = serde_json::to_value(identity.status)?
            .as_str()
            .unwrap_or("deleting")
            .to_owned();
        tx.execute(
            "UPDATE agent_identities SET status = ?1, updated_at = ?2, payload_json = ?3 WHERE agent_id = ?4",
            params![
                identity_status,
                identity.updated_at.to_rfc3339(),
                serde_json::to_string(&identity)?,
                agent_id,
            ],
        )?;

        job.status = AgentDeletionStatus::Pending;
        // Never regress the observed phase: cleanup phases are idempotent and
        // reattaching resumes from exactly where the job stopped.
        job.updated_at = now;
        job.completed_at = None;
        job.next_attempt_at = Some(now);
        job.last_error = None;
        job.failure_kind = None;
        job.required_input = None;
        job.abandon_cleanup = None;
        job.quarantine = None;
        let job_status = status_label(job.status);
        let phase_label = format!("{:?}", job.phase).to_lowercase();
        tx.execute(
            "UPDATE agent_deletion_jobs SET status = ?1, phase = ?2, updated_at = ?3, completed_at = NULL, payload_json = ?4 WHERE deletion_id = ?5 AND agent_id = ?6",
            params![
                job_status,
                phase_label,
                job.updated_at.to_rfc3339(),
                serde_json::to_string(&job)?,
                job.deletion_id,
                agent_id,
            ],
        )?;

        let after = before_after(&identity, Some(&job), facts.projection_present);
        diagnostic.after = after.clone();
        diagnostic.identity_status = identity.status;
        diagnostic.deletion_status = Some(job.status);
        diagnostic.observed_phase = Some(job.phase);
        diagnostic.safe_to_repair = false;

        let audit_id = crate::ids::audit_event_id();
        let response = AgentDeletionRepairResponse {
            applied: true,
            dry_run: false,
            idempotent: false,
            agent_id: agent_id.to_owned(),
            diagnostic: diagnostic.clone(),
            before: diagnostic.before.clone(),
            after: after.clone(),
            audit_id: Some(audit_id.clone()),
        };
        let mut audit = audit_record(
            agent_id,
            operator,
            &diagnostic,
            "applied",
            Some(Box::new(response.clone())),
            now,
        );
        audit.audit_id = audit_id;
        audit.before = diagnostic.before.clone();
        audit.after = after.clone();
        write_audit_tx(tx, &audit)?;
        Ok(response)
    })
}
