//! Read-only diagnosis and explicit repair/reconcile for historical deletion
//! limbo: identities left `Active` after the irreversible cleanup boundary
//! (or stopped deletion jobs eligible to be reattached to cleanup).
//!
//! Repair only reattaches `Deleting`/`Deleted` cleanup. It never restores
//! `Active`, never bypasses Workspace handoff, and always records an audit row.

mod sealed;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use holon_domain::AuditEvent;
use rusqlite::{params, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use super::{
    agent_deletion_cleanup::{
        assert_execution_settled_tx, assert_no_live_resources_tx,
        assert_private_history_cleared_except_proven_repair_audits_tx,
        assert_private_history_cleared_tx, check_archive_ownership_readiness_tx,
        check_index_pre_purge_readiness_tx, handoff::sync_handoff_identity_state_tx,
        inspect_private_history_cleanup_tx, is_storage_or_io_error, read_cleanup_proof_tx,
        CleanupProofRead,
    },
    RuntimeDb,
};
use crate::runtime::workspace::{WorkspaceExecutionObservation, WorkspaceExecutionState};
use crate::types::{
    AgentDeletionJob, AgentDeletionMode, AgentDeletionPhase, AgentDeletionRepairAudit,
    AgentDeletionRepairBeforeAfter, AgentDeletionRepairNextAction, AgentDeletionRepairRequest,
    AgentDeletionRepairResponse, AgentDeletionRepairVerdict, AgentDeletionStatus,
    AgentHistoryLimboDiagnostic, AgentHistoryLimboInvariants, AgentHistoryLimboState,
    AgentIdentityRecord, AgentRegistryStatus,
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
    target_phase: Option<AgentDeletionPhase>,
    proven_legacy_audits: &[ProvenLegacyRepairAudit],
    live_execution_blockers: &[String],
    sealed_suffix: &str,
) -> String {
    let job_part = match job {
        Some(job) => format!(
            "{}|{:?}|{}|{:?}|{}|{}",
            job.deletion_id,
            job.mode,
            job.status as u8,
            job.phase,
            job.updated_at.to_rfc3339(),
            job.attempts
        ),
        None => "none".to_owned(),
    };
    let recovery_suffix =
        if target_phase != job.map(|j| j.phase) || !proven_legacy_audits.is_empty() {
            let ids = proven_legacy_audits
                .iter()
                .map(|row| row.audit_event_id.as_str())
                .collect::<Vec<_>>()
                .join(",");
            format!("|target_phase={target_phase:?}|legacy_audits={ids}")
        } else {
            String::new()
        };
    let live_exec_suffix = if live_execution_blockers.is_empty() {
        String::new()
    } else {
        format!("|live_exec={}", live_execution_blockers.join(","))
    };
    sha256_hex(&format!(
        "deletion-repair-v2|{agent_id}|{}|{}|{:?}|{job_part}|projection={projection_present}|relations={relations_present}|irreversible={irreversible}|runtime_present={runtime_present}{recovery_suffix}{live_exec_suffix}{sealed_suffix}",
        identity.incarnation, identity.revision, identity.status
    ))
}

fn live_execution_blockers_for_target(
    live_executions: &[WorkspaceExecutionObservation],
    agent_id: &str,
    incarnation: u64,
) -> (Vec<String>, Vec<String>) {
    let mut blockers = BTreeSet::new();
    let mut missing = BTreeSet::new();
    for obs in live_executions {
        if obs.holder_agent_id != agent_id || obs.state == WorkspaceExecutionState::Exited {
            continue;
        }
        if obs
            .holder_incarnation
            .is_some_and(|recorded| recorded != incarnation)
        {
            continue;
        }
        if obs.state == WorkspaceExecutionState::ExitUnknown || obs.holder_incarnation.is_none() {
            blockers.insert("execution_exit_unknown".to_owned());
        } else {
            blockers.insert("live_execution_active".to_owned());
        }
        missing.insert(format!("execution_exit_proof:{}", obs.execution_id));
    }
    (
        blockers.into_iter().collect(),
        missing.into_iter().collect(),
    )
}

#[derive(Clone)]
struct ProvenLegacyRepairAudit {
    audit_event_id: String,
    kind: String,
    parsed_envelope: Option<AuditEvent>,
    raw_data_json: String,
}

enum ParsedRepairAudit {
    Direct(AgentDeletionRepairAudit),
    Envelope {
        event: AuditEvent,
        audit: AgentDeletionRepairAudit,
    },
}

fn parse_repair_audit_json(raw: &str) -> Option<ParsedRepairAudit> {
    // Trusted-path rows carry the audit in the `AuditEvent` envelope; pre-trusted
    // rows stored `AgentDeletionRepairAudit` directly at top level. Always
    // support both formats without letting a lenient parse hide a direct row.
    if let Ok(audit) = serde_json::from_str::<AgentDeletionRepairAudit>(raw) {
        return Some(ParsedRepairAudit::Direct(audit));
    }
    let event = serde_json::from_str::<AuditEvent>(raw).ok()?;
    if event.kind != "agent_deletion_repair" {
        return None;
    }
    let audit = serde_json::from_value::<AgentDeletionRepairAudit>(event.data.clone()).ok()?;
    Some(ParsedRepairAudit::Envelope { event, audit })
}

fn has_exact_json_keys(
    obj: &serde_json::Map<String, serde_json::Value>,
    expected: &[&str],
) -> bool {
    obj.len() == expected.len() && expected.iter().all(|key| obj.contains_key(*key))
}

fn is_valid_connector_binding_write_event(
    event: &AuditEvent,
    expected_event_id: &str,
    identity: &AgentIdentityRecord,
) -> bool {
    let Some(obj) = event.data.as_object() else {
        return false;
    };
    event.id == expected_event_id
        && event.kind == "connector_binding_write"
        && event.created_at >= identity.created_at
        && has_exact_json_keys(
            obj,
            &[
                "source",
                "agent_id",
                "connector_id",
                "operation",
                "tools",
                "events",
                "event_scopes",
                "result",
            ],
        )
        && obj.get("agent_id").and_then(serde_json::Value::as_str)
            == Some(identity.agent_id.as_str())
        && obj
            .get("connector_id")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.is_empty())
        && matches!(
            obj.get("operation").and_then(serde_json::Value::as_str),
            Some("bind" | "unbind")
        )
        && obj.get("result").and_then(serde_json::Value::as_str) == Some("prepared")
        && obj.get("source").is_some_and(serde_json::Value::is_string)
        && obj.get("tools").is_some_and(serde_json::Value::is_array)
        && obj.get("events").is_some_and(serde_json::Value::is_array)
        && obj
            .get("event_scopes")
            .is_some_and(serde_json::Value::is_array)
}

fn proven_host_connector_binding_write_created_at_tx(
    tx: &Transaction<'_>,
    prepared_event_id: &str,
    identity: &AgentIdentityRecord,
    has_incarnation_col: bool,
) -> Result<Option<DateTime<Utc>>> {
    let sql = if has_incarnation_col {
        "SELECT data_json, identity_incarnation FROM audit_events
         WHERE audit_event_id = ?1
           AND agent_id IS NULL
           AND kind = 'connector_binding_write'"
    } else {
        "SELECT data_json, NULL FROM audit_events
         WHERE audit_event_id = ?1
           AND agent_id IS NULL
           AND kind = 'connector_binding_write'"
    };
    let row: Option<(String, Option<i64>)> = tx
        .query_row(sql, [prepared_event_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((raw, row_incarnation)) = row else {
        return Ok(None);
    };
    if let Some(inc) = row_incarnation {
        if u64::try_from(inc).ok() != Some(identity.incarnation) {
            return Ok(None);
        }
    }
    let Ok(event) = serde_json::from_str::<AuditEvent>(&raw) else {
        return Ok(None);
    };
    if !is_valid_connector_binding_write_event(&event, prepared_event_id, identity) {
        return Ok(None);
    }
    Ok(Some(event.created_at))
}

fn table_has_column_tx(tx: &Transaction<'_>, table: &str, column: &str) -> Result<bool> {
    if !table_exists_tx(tx, table)? {
        return Ok(false);
    }
    let statement = tx.prepare(&format!("SELECT * FROM \"{table}\" LIMIT 0"))?;
    Ok(statement.column_names().iter().any(|name| *name == column))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Inspect all target-scoped `audit_events` rows (`agent_id = target`).
/// Returns `Ok(Ok(rows))` ONLY when every single row is proven to be either:
/// 1. a legacy pre-#5855 `agent_deletion_repair` audit belonging to this exact
///    `(agent_id, incarnation, deletion_id)`, or
/// 2. a pre-#5939 control-plane connector audit (`connector_binding_write`,
///    `connector_write_outcome`, `connector_sync`) belonging to this exact
///    target `agent_id` (and correlated `prepared_event_id`).
/// Any runtime/business, malformed, foreign, wrong-job, or wrong-incarnation
/// row fails closed with `Ok(Err(blocker))`.
fn inspect_target_repair_audits_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
) -> Result<std::result::Result<Vec<ProvenLegacyRepairAudit>, String>> {
    if !table_exists_tx(tx, "audit_events")? {
        return Ok(Ok(Vec::new()));
    }
    let has_incarnation_col = table_has_column_tx(tx, "audit_events", "identity_incarnation")?;
    let sql = if has_incarnation_col {
        "SELECT audit_event_id, kind, data_json, identity_incarnation
         FROM audit_events
         WHERE agent_id = ?1
         ORDER BY event_seq ASC, created_at ASC, audit_event_id ASC"
    } else {
        "SELECT audit_event_id, kind, data_json, NULL
         FROM audit_events
         WHERE agent_id = ?1
         ORDER BY event_seq ASC, created_at ASC, audit_event_id ASC"
    };
    let mut statement = tx.prepare(sql)?;
    let rows = statement.query_map([identity.agent_id.as_str()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    })?;
    let expected_scope_prefix = format!("deletion_repair:{}:", job.deletion_id);
    let mut proven = Vec::new();
    let mut proven_binding_writes = BTreeMap::new();
    let mut pending_outcomes = Vec::new();
    for row in rows {
        let (audit_event_id, kind, data_json, row_incarnation) = row?;
        if let Some(inc) = row_incarnation {
            if u64::try_from(inc).ok() != Some(identity.incarnation) {
                return Ok(Err("unproven_private_audit_residue".to_owned()));
            }
        }
        match kind.as_str() {
            "agent_deletion_repair" => {
                let Some(parsed) = parse_repair_audit_json(&data_json) else {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                };
                let (parsed_envelope, audit) = match parsed {
                    ParsedRepairAudit::Direct(audit) => (None, audit),
                    ParsedRepairAudit::Envelope { event, audit } => {
                        if event.id != audit_event_id || event.kind != "agent_deletion_repair" {
                            return Ok(Err("unproven_private_audit_residue".to_owned()));
                        }
                        (Some(event), audit)
                    }
                };
                let provenance_matches = audit.audit_id == audit_event_id
                    && audit.agent_id == identity.agent_id
                    && audit.before.deletion_id.as_deref() == Some(job.deletion_id.as_str())
                    && audit.after.deletion_id.as_deref() == Some(job.deletion_id.as_str())
                    && audit.scope.starts_with(&expected_scope_prefix)
                    && audit.created_at >= job.created_at
                    && is_sha256_hex(&audit.evidence_hash);
                if !provenance_matches {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                }
                let result_matches = match audit.result.as_str() {
                    "applied" => audit.repair_response.as_ref().is_some_and(|response| {
                        response.agent_id == identity.agent_id
                            && response.diagnostic.agent_id == identity.agent_id
                            && response.diagnostic.expected_incarnation == identity.incarnation
                            && response.diagnostic.deletion_id.as_deref()
                                == Some(job.deletion_id.as_str())
                    }),
                    "dry_run" => {
                        audit.repair_response.is_none() && audit.created_at >= identity.created_at
                    }
                    _ => false,
                };
                if !result_matches {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                }
                proven.push(ProvenLegacyRepairAudit {
                    audit_event_id,
                    kind,
                    parsed_envelope,
                    raw_data_json: data_json,
                });
            }
            "connector_binding_write" => {
                let Ok(event) = serde_json::from_str::<AuditEvent>(&data_json) else {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                };
                if !is_valid_connector_binding_write_event(&event, &audit_event_id, identity) {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                }
                proven_binding_writes.insert(audit_event_id.clone(), event.created_at);
                proven.push(ProvenLegacyRepairAudit {
                    audit_event_id,
                    kind,
                    parsed_envelope: Some(event),
                    raw_data_json: data_json,
                });
            }
            "connector_sync" => {
                let Ok(event) = serde_json::from_str::<AuditEvent>(&data_json) else {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                };
                let Some(obj) = event.data.as_object() else {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                };
                let shape_ok = event.id == audit_event_id
                    && event.kind == "connector_sync"
                    && event.created_at >= identity.created_at
                    && has_exact_json_keys(
                        obj,
                        &["source", "agent_id", "connector_id", "operation", "result"],
                    )
                    && obj.get("agent_id").and_then(serde_json::Value::as_str)
                        == Some(identity.agent_id.as_str())
                    && obj
                        .get("connector_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                    && obj.get("operation").and_then(serde_json::Value::as_str) == Some("sync")
                    && obj.get("result").and_then(serde_json::Value::as_str) == Some("started")
                    && obj.get("source").is_some_and(serde_json::Value::is_string);
                if !shape_ok {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                }
                proven.push(ProvenLegacyRepairAudit {
                    audit_event_id,
                    kind,
                    parsed_envelope: Some(event),
                    raw_data_json: data_json,
                });
            }
            "connector_write_outcome" => {
                let Ok(event) = serde_json::from_str::<AuditEvent>(&data_json) else {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                };
                let Some(obj) = event.data.as_object() else {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                };
                let Some(prepared_id) = obj
                    .get("prepared_event_id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                };
                let shape_ok = event.id == audit_event_id
                    && event.kind == "connector_write_outcome"
                    && event.created_at >= identity.created_at
                    && has_exact_json_keys(obj, &["prepared_event_id", "result", "durability"])
                    && matches!(
                        obj.get("result").and_then(serde_json::Value::as_str),
                        Some("applied" | "not_applied")
                    )
                    && matches!(
                        obj.get("durability").and_then(serde_json::Value::as_str),
                        Some("confirmed" | "unconfirmed" | "not_applicable")
                    );
                if !shape_ok {
                    return Ok(Err("unproven_private_audit_residue".to_owned()));
                }
                pending_outcomes.push((prepared_id.to_owned(), event.created_at));
                proven.push(ProvenLegacyRepairAudit {
                    audit_event_id,
                    kind,
                    parsed_envelope: Some(event),
                    raw_data_json: data_json,
                });
            }
            _ => return Ok(Err("unproven_private_audit_residue".to_owned())),
        }
    }
    for (prepared_id, outcome_created_at) in pending_outcomes {
        let prepared_created_at = match proven_binding_writes.get(&prepared_id).copied() {
            Some(ts) => Some(ts),
            None => proven_host_connector_binding_write_created_at_tx(
                tx,
                &prepared_id,
                identity,
                has_incarnation_col,
            )?,
        };
        let Some(prepared_created_at) = prepared_created_at else {
            return Ok(Err("unproven_private_audit_residue".to_owned()));
        };
        if !(identity.created_at <= prepared_created_at
            && prepared_created_at <= outcome_created_at)
        {
            return Ok(Err("unproven_private_audit_residue".to_owned()));
        }
    }
    Ok(Ok(proven))
}

/// Atomically re-home proven legacy target-scoped control-plane rows
/// (`agent_deletion_repair` and pre-#5939 `connector_*`) to host scope
/// (`agent_id IS NULL`) with fresh host `event_seq` values while preserving
/// `audit_event_id`, `created_at`, and audit payload traceability.
fn rehome_legacy_repair_audits_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    proven: &[ProvenLegacyRepairAudit],
) -> Result<()> {
    if proven.is_empty() {
        return Ok(());
    }
    let has_incarnation_col = table_has_column_tx(tx, "audit_events", "identity_incarnation")?;
    let has_revision_col = table_has_column_tx(tx, "audit_events", "current_read_revision")?;
    for row in proven {
        let host_seq = super::evidence::allocate_runtime_sequence_tx(
            tx,
            super::evidence::AUDIT_EVENT_SEQUENCE_DOMAIN,
            "host",
        )?;
        let host_seq_i64 =
            i64::try_from(host_seq).context("host audit sequence exceeds SQLite integer range")?;
        let data_json = match &row.parsed_envelope {
            Some(envelope) => {
                let mut updated = envelope.clone();
                updated.event_seq = host_seq;
                serde_json::to_string(&updated)
                    .context("serializing re-homed control-plane audit envelope")?
            }
            None => row.raw_data_json.clone(),
        };
        let updated = if has_incarnation_col && has_revision_col {
            tx.execute(
                "UPDATE audit_events
                 SET agent_id = NULL,
                     event_seq = ?1,
                     data_json = ?2,
                     identity_incarnation = NULL,
                     current_read_revision = NULL
                 WHERE audit_event_id = ?3
                   AND agent_id = ?4
                   AND kind = ?5",
                params![
                    host_seq_i64,
                    data_json,
                    row.audit_event_id,
                    agent_id,
                    row.kind
                ],
            )?
        } else {
            tx.execute(
                "UPDATE audit_events
                 SET agent_id = NULL,
                     event_seq = ?1,
                     data_json = ?2
                 WHERE audit_event_id = ?3
                   AND agent_id = ?4
                   AND kind = ?5",
                params![
                    host_seq_i64,
                    data_json,
                    row.audit_event_id,
                    agent_id,
                    row.kind
                ],
            )?
        };
        ensure!(
            updated == 1,
            "legacy control-plane audit {} changed before host-scope migration",
            row.audit_event_id
        );
    }
    Ok(())
}

/// When an agent already carries a current same-incarnation completed purge
/// proof (`settled && purged && !purge_started`) and EVERY target-scoped
/// `audit_events` row is a proven pre-#5855 `agent_deletion_repair` or
/// pre-#5939 `connector_*` control-plane audit, losslessly re-home those rows
/// to host scope (`agent_id IS NULL`). Any unproven row leaves `audit_events`
/// completely untouched (`Ok(false)`).
pub(crate) fn rehome_proven_post_purge_target_audits_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
) -> Result<bool> {
    let CleanupProofRead::Present(proof) = read_cleanup_proof_tx(tx, &identity.agent_id)? else {
        return Ok(false);
    };
    if proof.incarnation != identity.incarnation
        || !proof.settled
        || !proof.purged
        || proof.purge_started
    {
        return Ok(false);
    }
    if !table_exists_tx(tx, "audit_events")?
        || scalar_tx(
            tx,
            "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id = ?1)",
            &identity.agent_id,
        )? == 0
    {
        return Ok(false);
    }
    let Ok(proven) = inspect_target_repair_audits_tx(tx, identity, job)? else {
        return Ok(false);
    };
    if proven.is_empty() {
        return Ok(false);
    }
    let allowed_ids: BTreeSet<String> = proven
        .iter()
        .map(|row| row.audit_event_id.clone())
        .collect();
    if assert_private_history_cleared_except_proven_repair_audits_tx(
        tx,
        &identity.agent_id,
        &allowed_ids,
    )
    .is_err()
    {
        return Ok(false);
    }
    rehome_legacy_repair_audits_tx(tx, &identity.agent_id, &proven)?;
    Ok(true)
}

pub(crate) fn rehome_proven_post_purge_target_audits_for_agent_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<bool> {
    let Some(identity) = identity_tx(tx, agent_id)? else {
        return Ok(false);
    };
    let Some(job) = latest_job_tx(tx, agent_id)? else {
        return Ok(false);
    };
    rehome_proven_post_purge_target_audits_tx(tx, &identity, &job)
}

pub(crate) fn rehome_proven_post_purge_target_audits(
    db: &RuntimeDb,
    agent_id: &str,
) -> Result<bool> {
    let needs_rehome = read_deferred_tx(db, |tx| {
        let Some(identity) = identity_tx(tx, agent_id)? else {
            return Ok(false);
        };
        let CleanupProofRead::Present(proof) = read_cleanup_proof_tx(tx, agent_id)? else {
            return Ok(false);
        };
        if proof.incarnation != identity.incarnation
            || !proof.settled
            || !proof.purged
            || proof.purge_started
        {
            return Ok(false);
        }
        if !table_exists_tx(tx, "audit_events")?
            || scalar_tx(
                tx,
                "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id = ?1)",
                agent_id,
            )? == 0
        {
            return Ok(false);
        }
        let Some(job) = latest_job_tx(tx, agent_id)? else {
            return Ok(false);
        };
        let Ok(proven) = inspect_target_repair_audits_tx(tx, &identity, &job)? else {
            return Ok(false);
        };
        if proven.is_empty() {
            return Ok(false);
        }
        let allowed_ids: BTreeSet<String> = proven
            .iter()
            .map(|row| row.audit_event_id.clone())
            .collect();
        Ok(
            assert_private_history_cleared_except_proven_repair_audits_tx(
                tx,
                agent_id,
                &allowed_ids,
            )
            .is_ok(),
        )
    })?;
    if !needs_rehome {
        return Ok(false);
    }
    db.transaction(|tx| rehome_proven_post_purge_target_audits_for_agent_tx(tx, agent_id))
}

fn classify_private_history_blocker(error: &anyhow::Error) -> String {
    let message = error.to_string();
    if let Some(table) = message.strip_prefix("private history remains in ") {
        let safe_table: String = table
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !safe_table.is_empty() {
            return format!("private_history_residue:{safe_table}");
        }
    }
    if message.contains("scheduler conflict") {
        return "private_history_residue:scheduler_protocol_command_conflict_attempts".to_owned();
    }
    if message.contains("ownership") {
        return "private_history_ownership_unresolved".to_owned();
    }
    if message.contains("search") || message.contains("fts") {
        return "private_history_search_schema_unresolved".to_owned();
    }
    "private_history_not_cleared".to_owned()
}

fn classify_index_pre_purge_blocker(error: &anyhow::Error) -> String {
    let message = format!("{error:#}");
    if message.contains("live resources") {
        return "live_resources_present".to_owned();
    }
    if message.contains("memory projection")
        || message.contains("search")
        || message.contains("fts")
    {
        return "private_history_search_schema_unresolved".to_owned();
    }
    if message.contains("ownership") {
        return "private_history_ownership_unresolved".to_owned();
    }
    classify_private_history_blocker(error)
}

struct PostPurgeAssessment {
    blockers: Vec<String>,
    target_phase: Option<AgentDeletionPhase>,
    proven_legacy_audits: Vec<ProvenLegacyRepairAudit>,
    post_purge_verified: bool,
}

fn assess_cleanup_proof_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: Option<&AgentDeletionJob>,
    proof: &CleanupProofRead,
    workspace_unsettled: bool,
) -> Result<PostPurgeAssessment> {
    let Some(job) = job else {
        return Ok(PostPurgeAssessment {
            blockers: Vec::new(),
            target_phase: None,
            proven_legacy_audits: Vec::new(),
            post_purge_verified: false,
        });
    };
    let mut blockers = Vec::new();
    let mut target_phase = Some(job.phase);
    let mut proven_legacy_audits = Vec::new();
    let mut post_purge_verified = false;

    match proof {
        CleanupProofRead::Corrupt(_) => {
            blockers.push("cleanup_proof_unreadable".to_owned());
        }
        CleanupProofRead::Present(p) if p.incarnation != identity.incarnation => {
            if job.phase > AgentDeletionPhase::Quiesce || !workspace_unsettled {
                blockers.push("cleanup_proof_incarnation_mismatch".to_owned());
            }
        }
        CleanupProofRead::Present(p) => {
            if p.purged && !p.settled {
                blockers.push("cleanup_proof_inconsistent".to_owned());
            } else if p.purge_started && !p.purged {
                if job.phase != AgentDeletionPhase::Index {
                    blockers.push("private_history_purge_incomplete".to_owned());
                } else {
                    if let Err(err) = assert_execution_settled_tx(tx, &identity.agent_id) {
                        if is_storage_or_io_error(&err) {
                            return Err(err);
                        }
                        blockers.push("unsettled_execution".to_owned());
                    }
                    if let Err(err) =
                        check_index_pre_purge_readiness_tx(tx, &identity.agent_id, true)
                    {
                        if is_storage_or_io_error(&err) {
                            return Err(err);
                        }
                        let blocker = classify_index_pre_purge_blocker(&err);
                        if !blockers.contains(&blocker) {
                            blockers.push(blocker);
                        }
                    }
                    target_phase = Some(AgentDeletionPhase::Index);
                }
            } else if p.settled && !p.purged {
                if job.phase > AgentDeletionPhase::Index {
                    blockers.push("private_history_purge_incomplete".to_owned());
                } else if job.phase <= AgentDeletionPhase::Quiesce {
                    if !workspace_unsettled {
                        blockers.push("private_history_purge_incomplete".to_owned());
                    }
                } else {
                    if let Err(err) = assert_execution_settled_tx(tx, &identity.agent_id) {
                        if is_storage_or_io_error(&err) {
                            return Err(err);
                        }
                        blockers.push("unsettled_execution".to_owned());
                    }
                    if matches!(
                        job.phase,
                        AgentDeletionPhase::Archive | AgentDeletionPhase::Index
                    ) || (job.phase == AgentDeletionPhase::Workspace && !workspace_unsettled)
                    {
                        if let Err(err) =
                            check_index_pre_purge_readiness_tx(tx, &identity.agent_id, false)
                        {
                            if is_storage_or_io_error(&err) {
                                return Err(err);
                            }
                            let blocker = classify_index_pre_purge_blocker(&err);
                            if !blockers.contains(&blocker) {
                                blockers.push(blocker);
                            }
                        }
                    }
                }
            } else if p.settled && p.purged && !p.purge_started {
                // Same-incarnation completed settlement & purge proof: re-verify
                // live execution quiescence, zero live resources, and full
                // private history clearance (allowing only provably owned
                // legacy repair audit rows that `apply` will re-home).
                if let Err(err) = assert_execution_settled_tx(tx, &identity.agent_id) {
                    if is_storage_or_io_error(&err) {
                        return Err(err);
                    }
                    blockers.push("unsettled_execution".to_owned());
                }
                if let Err(err) = assert_no_live_resources_tx(tx, &identity.agent_id) {
                    if is_storage_or_io_error(&err) {
                        return Err(err);
                    }
                    blockers.push("live_resources_present".to_owned());
                }
                match inspect_target_repair_audits_tx(tx, identity, job)? {
                    Err(audit_blocker) => {
                        blockers.push(audit_blocker);
                    }
                    Ok(proven) => {
                        let allowed_ids: BTreeSet<String> = proven
                            .iter()
                            .map(|row| row.audit_event_id.clone())
                            .collect();
                        match assert_private_history_cleared_except_proven_repair_audits_tx(
                            tx,
                            &identity.agent_id,
                            &allowed_ids,
                        ) {
                            Ok(()) => {
                                if blockers.is_empty() {
                                    post_purge_verified = true;
                                    proven_legacy_audits = proven;
                                    target_phase = if job.phase > AgentDeletionPhase::Index {
                                        Some(job.phase)
                                    } else {
                                        // Recover regressed Fence/Quiesce (or pre-Index) jobs
                                        // to Index so remaining Index work (shared index, MCP
                                        // subscriptions, inbox purge) and Home checkout guards
                                        // both run idempotently without re-entering Quiesce.
                                        Some(AgentDeletionPhase::Index)
                                    };
                                }
                            }
                            Err(err) if is_storage_or_io_error(&err) => return Err(err),
                            Err(err) => {
                                blockers.push(classify_private_history_blocker(&err));
                            }
                        }
                    }
                }
            }
        }
        CleanupProofRead::Missing => {
            if identity.status != AgentRegistryStatus::Deleted
                && matches!(
                    job.phase,
                    AgentDeletionPhase::Archive | AgentDeletionPhase::Index
                )
            {
                if let Err(err) = check_archive_ownership_readiness_tx(tx, &identity.agent_id) {
                    if is_storage_or_io_error(&err) {
                        return Err(err);
                    }
                    let blocker = classify_index_pre_purge_blocker(&err);
                    if !blockers.contains(&blocker) {
                        blockers.push(blocker);
                    }
                }
            }
        }
    }

    Ok(PostPurgeAssessment {
        blockers,
        target_phase,
        proven_legacy_audits,
        post_purge_verified,
    })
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
    proof: CleanupProofRead,
    workspace_unsettled: bool,
    proof_blockers: Vec<String>,
    live_execution_blockers: Vec<String>,
    live_execution_missing_evidence: Vec<String>,
    target_phase: Option<AgentDeletionPhase>,
    proven_legacy_audits: Vec<ProvenLegacyRepairAudit>,
    post_purge_verified: bool,
    deleted_finish: Option<sealed::Assessment>,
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
) -> Result<(bool, CleanupProofRead)> {
    let proof = read_cleanup_proof_tx(tx, agent_id)?;
    let cleanup_started = job.is_some()
        && matches!(
            &proof,
            CleanupProofRead::Present(p) if p.purge_started || p.purged
        );
    let irreversible = cleanup_started
        || job.is_some_and(|job| {
            job.phase.is_irreversible_cleanup_started()
                || job
                    .quarantine
                    .as_ref()
                    .is_some_and(|q| q.phase.is_irreversible_cleanup_started())
        });
    Ok((irreversible, proof))
}

#[allow(clippy::too_many_arguments)]
fn finish_facts_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    identity: AgentIdentityRecord,
    job: Option<AgentDeletionJob>,
    relations_present: bool,
    irreversible: bool,
    proof: CleanupProofRead,
    runtime_present: bool,
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<RepairFacts> {
    let projection_present = scalar_tx(
        tx,
        "SELECT EXISTS(SELECT 1 FROM agents WHERE agent_id = ?1)",
        agent_id,
    )? != 0;
    let workspace_unsettled = workspace_handoff_unsettled_tx(tx, &identity, job.as_ref(), &proof)?;
    let assessment =
        assess_cleanup_proof_tx(tx, &identity, job.as_ref(), &proof, workspace_unsettled)?;
    let (live_execution_blockers, live_execution_missing_evidence) =
        live_execution_blockers_for_target(live_executions, agent_id, identity.incarnation);
    let job_revision = job.as_ref().map(job_revision).unwrap_or(0);
    let mut deleted_finish = if identity.status == AgentRegistryStatus::Deleted
        && matches!(proof, CleanupProofRead::Missing)
    {
        job.as_ref()
            .map(|job| sealed::inspect(tx, &identity, job))
            .transpose()?
            .flatten()
    } else {
        None
    };
    if let Some(finish) = &mut deleted_finish {
        // The entire ID must be sealed, even if a live holder reports a
        // different incarnation than the tombstone.
        if live_executions.iter().any(|obs| {
            obs.holder_agent_id == agent_id && obs.state != WorkspaceExecutionState::Exited
        }) {
            finish
                .blockers
                .insert(0, "deleted_cleanup_live_holder".into());
        }
    }
    let sealed_suffix = deleted_finish
        .as_ref()
        .map(|a| format!("|finish_deleted_cleanup={}", a.digest))
        .unwrap_or_default();
    let hash = evidence_hash(
        agent_id,
        &identity,
        job.as_ref(),
        projection_present,
        relations_present,
        irreversible,
        runtime_present,
        assessment.target_phase,
        &assessment.proven_legacy_audits,
        &live_execution_blockers,
        &sealed_suffix,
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
        proof,
        workspace_unsettled,
        proof_blockers: assessment.blockers,
        live_execution_blockers,
        live_execution_missing_evidence,
        target_phase: assessment.target_phase,
        proven_legacy_audits: assessment.proven_legacy_audits,
        post_purge_verified: assessment.post_purge_verified,
        deleted_finish,
    })
}

fn collect_facts_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    runtime_present: bool,
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<Option<RepairFacts>> {
    let Some(identity) = identity_tx(tx, agent_id)? else {
        return Ok(None);
    };
    let job = latest_job_tx(tx, agent_id)?;
    let relations_present =
        super::agent_relations::canonical_relations_from_connection(tx, agent_id)?
            .as_ref()
            .is_some_and(has_canonical_relation_source);
    let (irreversible, proof) = is_irreversible_cleanup_started_tx(tx, agent_id, job.as_ref())?;
    Ok(Some(finish_facts_tx(
        tx,
        agent_id,
        identity,
        job,
        relations_present,
        irreversible,
        proof,
        runtime_present,
        live_executions,
    )?))
}

fn workspace_handoff_unsettled_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: Option<&AgentDeletionJob>,
    proof: &CleanupProofRead,
) -> Result<bool> {
    let Some(job) = job else {
        return Ok(false);
    };
    let same_incarnation_purged = matches!(
        proof,
        CleanupProofRead::Present(p)
            if p.incarnation == identity.incarnation
                && p.settled
                && p.purged
                && !p.purge_started
    );
    let handoff_row: Option<(String, i64, Option<String>)> =
        if table_exists_tx(tx, "deletion_handoffs")? {
            tx.query_row(
                "SELECT agent_id, incarnation, handed_off_at
                 FROM deletion_handoffs
                 WHERE deletion_id = ?1",
                [job.deletion_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
        } else {
            None
        };
    if let Some((row_agent, row_incarnation, handed_off_at)) = handoff_row {
        let matches_identity = row_agent == identity.agent_id
            && u64::try_from(row_incarnation).ok() == Some(identity.incarnation);
        if !matches_identity || handed_off_at.is_none() {
            return Ok(true);
        }
        // Reuse an existing handoff only after verifying effective revocation (#5843).
        if matches!(
            identity.status,
            AgentRegistryStatus::Deleting | AgentRegistryStatus::Deleted
        ) && !same_incarnation_purged
        {
            let revoked =
                super::agent_deletion_cleanup::handoff::verify_existing_handoff_revoked_tx(
                    tx, identity, job,
                )?;
            return Ok(!revoked);
        }
        return Ok(false);
    }
    if job.phase > AgentDeletionPhase::Workspace || same_incarnation_purged {
        // Unversioned job past Workspace (or with a current same-incarnation
        // completed purge proof) has no `deletion_handoffs` row by design.
        return Ok(false);
    }
    Ok(true)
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

fn blockers_and_missing_evidence_tx(
    tx: &Transaction<'_>,
    facts: &RepairFacts,
    runtime_present: bool,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut blockers = Vec::new();
    let mut missing_evidence = Vec::new();
    if !facts.relations_present {
        missing_evidence.push("canonical_relations_missing".to_owned());
    }
    if runtime_present {
        blockers.push("active_runtime".to_owned());
    }
    if facts.workspace_unsettled {
        blockers.push("workspace_handoff_unsettled".to_owned());
    }
    let tasks = active_task_count_tx(tx, &facts.identity.agent_id)?;
    if tasks > 0 {
        blockers.push(format!("residual_tasks:{tasks}"));
    }
    let queue = active_queue_count_tx(tx, &facts.identity.agent_id)?;
    if queue > 0 {
        blockers.push(format!("residual_queue_entries:{queue}"));
    }
    if facts.job.is_none() {
        blockers.push("deletion_job_missing".to_owned());
    }
    blockers.extend(facts.live_execution_blockers.iter().cloned());
    missing_evidence.extend(facts.live_execution_missing_evidence.iter().cloned());
    blockers.extend(facts.proof_blockers.iter().cloned());
    let _ = &facts.proof;
    if let Some(finish) = &facts.deleted_finish {
        for reason in &finish.blockers {
            if !blockers.contains(reason) {
                blockers.push(reason.clone());
            }
        }
        if finish.blockers.is_empty() && blockers.is_empty() {
            return Ok((blockers, missing_evidence));
        }
        if matches!(facts.proof, CleanupProofRead::Missing)
            && finish
                .blockers
                .iter()
                .any(|b| b.starts_with("private_history_residue:"))
        {
            blockers.push("identity_already_deleted".to_owned());
            if !blockers
                .iter()
                .any(|b| b == "private_history_cleanup_proof_missing")
            {
                blockers.push("private_history_cleanup_proof_missing".to_owned());
            }
            missing_evidence.push("private_history_cleanup_proof_missing".to_owned());
            return Ok((blockers, missing_evidence));
        }
    }
    if facts.identity.status == AgentRegistryStatus::Deleted {
        blockers.push("identity_already_deleted".to_owned());
        if facts.job.as_ref().is_some_and(|job| {
            job.mode == AgentDeletionMode::CleanupRepair
                || job.phase.is_irreversible_cleanup_started()
        }) {
            let cleanup = inspect_private_history_cleanup_tx(tx, &facts.identity)?;
            if cleanup.proof_missing {
                if !blockers
                    .iter()
                    .any(|b| b == "private_history_cleanup_proof_missing")
                {
                    blockers.push("private_history_cleanup_proof_missing".to_owned());
                }
                missing_evidence.push("private_history_cleanup_proof_missing".to_owned());
            } else if cleanup.proof_incomplete {
                if !blockers.iter().any(|b| {
                    b == "private_history_cleanup_proof_incomplete"
                        || b == "private_history_purge_incomplete"
                        || b == "cleanup_proof_incarnation_mismatch"
                        || b == "cleanup_proof_inconsistent"
                        || b == "cleanup_proof_unreadable"
                }) {
                    blockers.push("private_history_cleanup_proof_incomplete".to_owned());
                }
                missing_evidence.push("private_history_cleanup_proof_incomplete".to_owned());
            }
            if let Some(table) = cleanup.residual_table {
                let blocker = format!("private_history_residue:{table}");
                if !blockers.iter().any(|b| b == &blocker) {
                    blockers.push(blocker);
                }
            }
            if let Some(code) = cleanup.verification_blocker {
                if !blockers.iter().any(|b| b.starts_with("private_history_")) {
                    blockers.push(code);
                }
            }
        }
    }
    Ok((blockers, missing_evidence))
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
    target_phase: Option<AgentDeletionPhase>,
    repair: bool,
) -> AgentDeletionRepairBeforeAfter {
    if repair {
        AgentDeletionRepairBeforeAfter {
            identity_status: AgentRegistryStatus::Deleting,
            deletion_status: Some(AgentDeletionStatus::Pending),
            observed_phase: target_phase.or(before.observed_phase),
            ..before.clone()
        }
    } else {
        before.clone()
    }
}

/// Audits the repair through the standard host-scoped control-plane event
/// append path (`agent_id = None`, matching `agent_deletion_admitted` and
/// `agent_deletion_workspace_handed_off`): the audit shares the repair
/// transaction, survives private-history purge and reincarnation, and never
/// re-populates the target agent's private `audit_events` rows after `Index`.
fn write_audit_tx(tx: &Transaction<'_>, audit: &AgentDeletionRepairAudit) -> Result<()> {
    let mut event = AuditEvent::legacy(
        "agent_deletion_repair",
        serde_json::to_value(audit).context("serializing deletion repair audit")?,
    );
    event.id = audit.audit_id.clone();
    event.created_at = audit.created_at;
    super::evidence::append_audit_event_tx(tx, None, &event)?;
    Ok(())
}

fn status_label(status: AgentDeletionStatus) -> String {
    format!("{status:?}").to_lowercase()
}

fn build_diagnostic_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    runtime_present: bool,
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<Option<(AgentHistoryLimboDiagnostic, RepairFacts)>> {
    let Some(facts) = collect_facts_tx(tx, agent_id, runtime_present, live_executions)? else {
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
    let show =
        active_limbo || stopped_job || facts.identity.status == AgentRegistryStatus::Deleting;
    if !show {
        return Ok(None);
    }

    let (blockers, missing_evidence) =
        blockers_and_missing_evidence_tx(tx, &facts, runtime_present)?;
    let has_blockers = !blockers.is_empty();
    let workspace_blocked = blockers.iter().any(|b| b == "workspace_handoff_unsettled");
    let needs_repair = (active_limbo || stopped_job)
        && facts.job.is_some()
        && facts.identity.status != AgentRegistryStatus::Deleted;
    let safe_to_repair = needs_repair && !has_blockers;
    let safe_to_delete = facts.identity.status == AgentRegistryStatus::Deleting && !has_blockers;

    let finish = facts.deleted_finish.is_some() && !has_blockers;
    let safe_to_repair = safe_to_repair || finish;
    let verdict = if workspace_blocked {
        AgentDeletionRepairVerdict::BlockedWorkspaceHandoff
    } else if has_blockers || !safe_to_repair {
        AgentDeletionRepairVerdict::ManualIntervention
    } else {
        AgentDeletionRepairVerdict::RepairRequired
    };
    let next_action = if finish {
        AgentDeletionRepairNextAction::FinishDeletedCleanup
    } else if safe_to_repair {
        AgentDeletionRepairNextAction::RepairReconcile
    } else if facts.job.as_ref().is_some_and(|job| {
        job.status == AgentDeletionStatus::Quarantined && job.force_delete_audit.is_some()
    }) && !has_blockers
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
    let after = if finish {
        AgentDeletionRepairBeforeAfter {
            deletion_status: Some(AgentDeletionStatus::Completed),
            ..before.clone()
        }
    } else {
        planned_after(&before, facts.target_phase, safe_to_repair)
    };
    let confirmation_token = if safe_to_repair {
        if finish {
            Some(sealed::token(&facts.evidence_hash))
        } else {
            let prefix = "repair";
            facts.job.as_ref().map(|job| {
                format!(
                    "{prefix}:{}:{}:{}",
                    agent_id,
                    job.deletion_id,
                    &facts.evidence_hash[..16]
                )
            })
        }
    } else {
        None
    };
    let diagnostic = AgentHistoryLimboDiagnostic {
        sealed_id_cleanup: facts.deleted_finish.as_ref().map(|a| a.counts.clone()),
        legacy_job_metadata: facts
            .deleted_finish
            .as_ref()
            .map(|a| a.legacy_metadata.clone())
            .unwrap_or_default(),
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
        missing_evidence,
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
    live_executions: &[WorkspaceExecutionObservation],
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
    let (irreversible, proof) = is_irreversible_cleanup_started_tx(tx, agent_id, job.as_ref())?;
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
        proof,
        runtime_present,
        live_executions,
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

#[allow(dead_code)]
pub(crate) fn detail_deletion_and_limbo_snapshot(
    db: &RuntimeDb,
    agent_id: &str,
    runtime_present: bool,
) -> Result<(
    Option<AgentDeletionJob>,
    Option<AgentHistoryLimboDiagnostic>,
    Option<crate::types::AgentCanonicalRelationsProjection>,
)> {
    detail_deletion_and_limbo_snapshot_with_live_executions(db, agent_id, runtime_present, &[])
}

pub(crate) fn detail_deletion_and_limbo_snapshot_with_live_executions(
    db: &RuntimeDb,
    agent_id: &str,
    runtime_present: bool,
    live_executions: &[WorkspaceExecutionObservation],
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
                live_executions,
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
            &[],
            identity,
            job,
            relations_present,
        )
    })
}

#[allow(dead_code)]
pub(crate) fn inspect_deletion_repair(
    db: &RuntimeDb,
    agent_id: &str,
    runtime_present: bool,
) -> Result<Option<AgentDeletionRepairResponse>> {
    inspect_deletion_repair_with_live_executions(db, agent_id, runtime_present, &[])
}

pub(crate) fn inspect_deletion_repair_with_live_executions(
    db: &RuntimeDb,
    agent_id: &str,
    runtime_present: bool,
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<Option<AgentDeletionRepairResponse>> {
    read_deferred_tx(db, |tx| {
        let Some(identity) = identity_tx(tx, agent_id)? else {
            return Ok(None);
        };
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
        let (irreversible, proof) = is_irreversible_cleanup_started_tx(tx, agent_id, job.as_ref())?;
        let facts = finish_facts_tx(
            tx,
            agent_id,
            identity,
            job,
            relations_present,
            irreversible,
            proof,
            runtime_present,
            live_executions,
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
    operator: &str,
    tx: &Transaction<'_>,
    agent_id: &str,
    current_identity: &AgentIdentityRecord,
    current_job: Option<&AgentDeletionJob>,
    request: &AgentDeletionRepairRequest,
    runtime_present: bool,
) -> Result<Option<AgentDeletionRepairResponse>> {
    // Use SQLite append order across legacy target and host rows. Their
    // event_seq counters are independent, and rehoming updates rows in
    // place, preserving potentially skewed timestamps.
    let mut statement = tx.prepare(
        "SELECT data_json FROM audit_events
         WHERE kind = 'agent_deletion_repair'
           AND (
             agent_id = ?1
             OR (
               agent_id IS NULL
               AND (
                 json_extract(data_json, '$.data.agent_id') = ?1
                 OR json_extract(data_json, '$.agent_id') = ?1
               )
             )
           )
         ORDER BY rowid DESC
         LIMIT 100",
    )?;
    let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
    for raw in rows {
        let raw = raw?;
        let audit = match parse_repair_audit_json(&raw) {
            Some(ParsedRepairAudit::Direct(audit)) => audit,
            Some(ParsedRepairAudit::Envelope { audit, .. }) => audit,
            None => continue,
        };
        if audit.agent_id != agent_id || audit.result != "applied" {
            continue;
        }
        let Some(mut response) = audit.repair_response else {
            continue;
        };
        if response.agent_id != agent_id || response.diagnostic.agent_id != agent_id {
            continue;
        }
        if response.diagnostic.expected_incarnation != current_identity.incarnation {
            continue;
        }
        if response.diagnostic.deletion_id != request.deletion_id {
            continue;
        }
        if audit.evidence_hash != request.evidence_hash {
            // A more recent repair was already applied for this same
            // (agent_id, incarnation, deletion_id), so this older request is
            // superseded and must not replay idempotently.
            return Ok(None);
        }
        let Some(job) = current_job else {
            return Err(stale(
                agent_id,
                "deletion job is missing for the applied repair evidence",
            ));
        };
        if Some(job.deletion_id.as_str()) != request.deletion_id.as_deref() {
            return Err(stale(
                agent_id,
                "deletion_id changed since the applied repair evidence",
            ));
        }
        if current_identity.status == AgentRegistryStatus::Active {
            return Ok(None);
        }
        if matches!(
            job.status,
            AgentDeletionStatus::NeedsAttention
                | AgentDeletionStatus::Quarantined
                | AgentDeletionStatus::Abandoned
        ) {
            // The job stopped again after this repair was applied; force the
            // caller to re-inspect and submit fresh evidence.
            return Ok(None);
        }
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
        if response.diagnostic.sealed_id_cleanup.is_some() {
            if current_identity.status != AgentRegistryStatus::Deleted
                || current_identity.revision != request.identity_revision
                || job.expected_identity_revision != current_identity.revision
                || job.mode != AgentDeletionMode::CleanupRepair
                || job.status != AgentDeletionStatus::Completed
                || job.phase != AgentDeletionPhase::Finalize
                || job.completed_at.is_none()
                || job.agent_id != agent_id
                || audit.scope != format!("finish_deleted_cleanup:{}", job.deletion_id)
                || audit.operator != operator
                || !response.applied
                || response.after.deletion_status != Some(AgentDeletionStatus::Completed)
            {
                return Ok(None);
            }
            assert_private_history_cleared_tx(tx, agent_id)?;
            if request.confirmation_token.as_deref() != Some(&sealed::token(&audit.evidence_hash)) {
                return Err(stale(
                    agent_id,
                    "missing or mismatched sealed cleanup token",
                ));
            }
        }
        response.applied = true;
        response.dry_run = false;
        response.idempotent = true;
        response.audit_id = Some(audit.audit_id);
        return Ok(Some(*response));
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

#[allow(dead_code)]
pub(crate) fn apply_deletion_repair(
    db: &RuntimeDb,
    agent_id: &str,
    operator: &str,
    runtime_present: bool,
    request: &AgentDeletionRepairRequest,
) -> Result<AgentDeletionRepairResponse> {
    apply_deletion_repair_with_live_executions(
        db,
        agent_id,
        operator,
        runtime_present,
        &[],
        request,
    )
}

pub(crate) fn apply_deletion_repair_with_live_executions(
    db: &RuntimeDb,
    agent_id: &str,
    operator: &str,
    runtime_present: bool,
    live_executions: &[WorkspaceExecutionObservation],
    request: &AgentDeletionRepairRequest,
) -> Result<AgentDeletionRepairResponse> {
    let response = db.transaction(|tx| {
        let Some(current_identity) = identity_tx(tx, agent_id)? else {
            return Err(DeletionRepairError::NotFound {
                agent_id: agent_id.to_owned(),
            }
            .into());
        };
        if current_identity.incarnation != request.expected_incarnation {
            return Err(stale(
                agent_id,
                format!(
                    "expected_incarnation changed: request {} observed {}",
                    request.expected_incarnation, current_identity.incarnation
                ),
            ));
        }
        let current_job = latest_job_tx(tx, agent_id)?;
        if request.apply {
            if let Some(mut replay) = find_applied_replay_tx(
                operator, tx,
                agent_id,
                &current_identity,
                current_job.as_ref(),
                request,
                runtime_present,
            )? {
                if replay.diagnostic.sealed_id_cleanup.is_none() && request.confirmation_token.as_deref()
                    != replay.diagnostic.confirmation_token.as_deref()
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
            build_diagnostic_tx(tx, agent_id, runtime_present, live_executions)?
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
        if !request.apply && diagnostic.sealed_id_cleanup.is_some() {
            return Ok(AgentDeletionRepairResponse {applied:false, dry_run:true,idempotent:false,agent_id:agent_id.to_owned(),before:diagnostic.before.clone(),after:diagnostic.after.clone(),diagnostic,audit_id:None});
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
                "confirmation_token missing or mismatched",
            ));
        }
        if diagnostic.next_action == AgentDeletionRepairNextAction::FinishDeletedCleanup {
            return sealed::apply(tx, agent_id, operator, diagnostic, &facts);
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

        if !facts.proven_legacy_audits.is_empty() {
            rehome_legacy_repair_audits_tx(tx, agent_id, &facts.proven_legacy_audits)?;
        }
        if facts.post_purge_verified {
            // Re-run the full unmodified private-history clearance check in
            // this write transaction after re-homing proven legacy repair
            // audits, before advancing or reattaching the job.
            assert_private_history_cleared_tx(tx, agent_id)?;
        }

        job.status = AgentDeletionStatus::Pending;
        // Preserve Home/Finalize when proven clean; for already-regressed
        // Fence/Quiesce jobs with verified same-incarnation purge proof,
        // resume at Index so remaining Index work and Home checkout guards
        // run without re-entering Quiesce.
        if let Some(target_phase) = facts.target_phase {
            job.phase = target_phase;
        }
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
        if table_exists_tx(tx, "deletion_handoffs")? {
            sync_handoff_identity_state_tx(tx, &job)?;
        }

        let after = before_after(&identity, Some(&job), facts.projection_present);
        diagnostic.after = after.clone();
        diagnostic.identity_status = identity.status;
        diagnostic.deletion_status = Some(job.status);
        // Keep `diagnostic.observed_phase` as the pre-apply observed phase so
        // idempotent replay validates the caller's original request cleanly
        // even when a regressed job recovers to `Index`.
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
    })?;
    if response.applied && !response.idempotent && response.diagnostic.sealed_id_cleanup.is_some() {
        db.evidence_cache().evict_agent(agent_id);
    }
    Ok(response)
}
