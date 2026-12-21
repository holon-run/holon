//! Offline, evidence-fenced repair for #3816 stranded registrations.
//!
//! Audit lists every registered open WorkItem whose execution registration
//! source revision trails its durable revision, together with the
//! per-revision attribution evidence verdict. Apply adopts a drifted
//! registration back to the durable revision only when the WorkItem is
//! open, its agent has no open execution attempt, and every intermediate revision has a
//! `work_item_written` attribution event. The repair never rewrites
//! admitted fences, generations, wait state, or attempt history, and it is
//! idempotent: a consistent registration is reported and left untouched.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use holon_storage::execution::{insert_repair_command_receipt_tx, ExecutionCommandReceipt};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{
    domain::execution_protocol::{self, WorkItemExecutionState},
    runtime_db::{
        connection::ensure_runtime_db_sidecars_are_consistent,
        evidence::append_audit_event_tx,
        transitions::{
            execution_protocol_repository::{
                load_state_unchecked_tx, missing_revision_attribution_tx,
            },
            persist_state_tx,
        },
        RuntimeDb, RUNTIME_DB_BUSY_TIMEOUT,
    },
    types::{AuditEvent, WorkItemRecord, WorkItemState},
};

/// Retained for the offline repair JSON report's compatibility fields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct InputEvidenceRefreezeTable {
    pub candidates: usize,
    pub refreshed: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct InputEvidenceRefreezeCounts {
    pub current: InputEvidenceRefreezeTable,
    pub eligibility: InputEvidenceRefreezeTable,
    pub seed_recovery: InputEvidenceRefreezeTable,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkItemSourceRevisionRepairEntry {
    pub agent_id: String,
    pub work_item_id: String,
    pub source_revision: u64,
    pub durable_revision: u64,
    pub registration_state: String,
    pub missing_revision_evidence: Vec<u64>,
    pub verdict: &'static str,
    pub repaired: bool,
    pub already_consistent: bool,
    /// Retired compatibility fields; canonical ownership needs no proofs.
    pub input_evidence_pre_repair_digest: Option<String>,
    pub input_evidence_post_repair_digest: Option<String>,
    pub input_evidence_refreeze: Option<InputEvidenceRefreezeCounts>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkItemSourceRevisionRepairReport {
    pub apply: bool,
    pub agent_id: Option<String>,
    pub work_item_id: Option<String>,
    pub scanned_registrations: usize,
    pub repaired: usize,
    pub backup_path: Option<PathBuf>,
    pub entries: Vec<WorkItemSourceRevisionRepairEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkItemSourceRevisionBatchFailure {
    pub agent_id: String,
    pub work_item_id: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkItemSourceRevisionBatchEntry {
    pub agent_id: String,
    pub work_item_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkItemSourceRevisionBatchReport {
    pub agent_id: Option<String>,
    pub scanned_registrations: usize,
    pub repairable: usize,
    pub repaired: usize,
    pub failed: Option<WorkItemSourceRevisionBatchFailure>,
    pub untried: Vec<WorkItemSourceRevisionBatchEntry>,
    pub backup_path: Option<PathBuf>,
    pub entries: Vec<WorkItemSourceRevisionRepairEntry>,
}

impl RuntimeDb {
    pub fn create_work_item_source_revision_repair_backup(&self) -> Result<PathBuf> {
        self.create_verified_backup("work-item-source-revision")
    }

    pub fn audit_work_item_source_revision_repair_read_only(
        path: &Path,
        agent_id: Option<&str>,
        work_item_id: Option<&str>,
    ) -> Result<WorkItemSourceRevisionRepairReport> {
        let mut connection = open_existing_read_only(path)?;
        audit_with_connection(&mut connection, agent_id, work_item_id)
    }

    /// Apply is offline-only: the caller must hold the maintenance and
    /// migration locks so `holon serve` cannot race the repair.
    pub fn apply_work_item_source_revision_repair(
        &self,
        agent_id: &str,
        work_item_id: &str,
        backup_path: Option<PathBuf>,
    ) -> Result<WorkItemSourceRevisionRepairReport> {
        let mut report = self.transaction(|tx| {
            let mut report = audit_tx(tx, Some(agent_id), Some(work_item_id))?;
            for entry in report.entries.iter_mut() {
                if entry.verdict != "repairable" {
                    continue;
                }
                apply_entry_tx(tx, entry)?;
            }
            Ok(report)
        })?;
        report.apply = true;
        report.backup_path = backup_path;
        report.repaired = report.entries.iter().filter(|entry| entry.repaired).count();
        Ok(report)
    }

    /// Offline batch variant of the single-item repair. The caller holds
    /// the maintenance and migration locks for the whole batch. The audit
    /// runs first: with nothing repairable, no backup is created and no
    /// write happens. Otherwise one verified backup is created before the
    /// first repair (unless `no_backup`) and reused for every item, each
    /// in its own fenced transaction. The first real error stops the
    /// batch; committed repairs stay committed and the report names the
    /// failure and the untried remainder. Re-running re-audits and is
    /// idempotent.
    pub fn apply_work_item_source_revision_repair_batch(
        &self,
        agent_id: Option<&str>,
        no_backup: bool,
    ) -> Result<WorkItemSourceRevisionBatchReport> {
        let audit = self.transaction(|tx| audit_tx(tx, agent_id, None))?;
        let plan: Vec<(String, String)> = audit
            .entries
            .iter()
            .filter(|entry| entry.verdict == "repairable")
            .map(|entry| (entry.agent_id.clone(), entry.work_item_id.clone()))
            .collect();
        let mut report = WorkItemSourceRevisionBatchReport {
            agent_id: agent_id.map(str::to_string),
            scanned_registrations: audit.scanned_registrations,
            repairable: plan.len(),
            repaired: 0,
            failed: None,
            untried: Vec::new(),
            backup_path: None,
            entries: audit.entries,
        };
        if plan.is_empty() {
            return Ok(report);
        }
        if !no_backup {
            report.backup_path = Some(self.create_work_item_source_revision_repair_backup()?);
        }
        let executed = execute_repair_plan(&plan, |agent, work_item| {
            self.apply_work_item_source_revision_repair(agent, work_item, None)
                .map(|applied| applied.repaired)
        });
        report.repaired = executed.repaired;
        report.failed = executed.failed;
        report.untried = executed.untried;
        // Refresh entries so the report reflects the state after whatever
        // prefix of the plan actually committed.
        report.entries = self.transaction(|tx| audit_tx(tx, agent_id, None))?.entries;
        Ok(report)
    }
}

fn open_existing_read_only(path: &Path) -> Result<Connection> {
    if !path.is_file() {
        bail!(
            "WorkItem source revision repair requires an existing runtime database: {}",
            path.display()
        );
    }
    ensure_runtime_db_sidecars_are_consistent(path)?;
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening runtime db read-only {}", path.display()))?;
    connection.busy_timeout(RUNTIME_DB_BUSY_TIMEOUT)?;
    connection.execute_batch("PRAGMA query_only = ON;")?;
    ensure_runtime_db_sidecars_are_consistent(path)?;
    Ok(connection)
}

fn audit_with_connection(
    connection: &mut Connection,
    agent_id: Option<&str>,
    work_item_id: Option<&str>,
) -> Result<WorkItemSourceRevisionRepairReport> {
    let mut report = WorkItemSourceRevisionRepairReport {
        apply: false,
        agent_id: agent_id.map(str::to_string),
        work_item_id: work_item_id.map(str::to_string),
        scanned_registrations: 0,
        repaired: 0,
        backup_path: None,
        entries: Vec::new(),
    };
    let mut statement = connection.prepare(
        "SELECT w.agent_id, w.work_item_id, w.payload_json, e.payload_json
         FROM work_items w JOIN execution_protocol_work_items e
           ON e.agent_id = w.agent_id AND e.work_item_id = w.work_item_id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(statement);
    for (row_agent, row_work_item, work_payload, execution_payload) in rows {
        if agent_id.is_some_and(|filter| filter != row_agent)
            || work_item_id.is_some_and(|filter| filter != row_work_item)
        {
            continue;
        }
        report.scanned_registrations += 1;
        let Ok(work) = serde_json::from_str::<WorkItemRecord>(&work_payload) else {
            continue;
        };
        let Ok(execution) =
            serde_json::from_str::<execution_protocol::WorkItemExecutionRecord>(&execution_payload)
        else {
            continue;
        };
        if work.state != WorkItemState::Open {
            continue;
        }
        let entry = inspect_entry(connection, &row_agent, &row_work_item, &work, &execution)?;
        report.entries.push(entry);
    }
    Ok(report)
}

fn inspect_entry(
    connection: &mut Connection,
    agent_id: &str,
    work_item_id: &str,
    work: &WorkItemRecord,
    execution: &execution_protocol::WorkItemExecutionRecord,
) -> Result<WorkItemSourceRevisionRepairEntry> {
    let tx = connection.transaction()?;
    let entry = inspect_entry_tx(&tx, agent_id, work_item_id, work, execution)?;
    tx.commit()?;
    Ok(entry)
}

pub(super) fn agent_has_open_attempt(connection: &Connection, agent_id: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM execution_protocol_attempts
         WHERE agent_id = ?1 AND lifecycle_state = 'open')",
        [agent_id],
        |row| row.get(0),
    )?)
}

fn registration_state_label(state: &WorkItemExecutionState) -> String {
    match state {
        WorkItemExecutionState::Runnable { .. } => "runnable".into(),
        WorkItemExecutionState::Waiting { .. } => "waiting".into(),
        WorkItemExecutionState::Paused { .. } => "paused".into(),
        WorkItemExecutionState::Terminal { .. } => "terminal".into(),
    }
}

fn audit_tx(
    tx: &rusqlite::Transaction<'_>,
    agent_id: Option<&str>,
    work_item_id: Option<&str>,
) -> Result<WorkItemSourceRevisionRepairReport> {
    let mut report = WorkItemSourceRevisionRepairReport {
        apply: false,
        agent_id: agent_id.map(str::to_string),
        work_item_id: work_item_id.map(str::to_string),
        scanned_registrations: 0,
        repaired: 0,
        backup_path: None,
        entries: Vec::new(),
    };
    let mut statement = tx.prepare(
        "SELECT w.agent_id, w.work_item_id, w.payload_json, e.payload_json
         FROM work_items w JOIN execution_protocol_work_items e
           ON e.agent_id = w.agent_id AND e.work_item_id = w.work_item_id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (row_agent, row_work_item, work_payload, execution_payload) in rows {
        if agent_id.is_some_and(|filter| filter != row_agent)
            || work_item_id.is_some_and(|filter| filter != row_work_item)
        {
            continue;
        }
        report.scanned_registrations += 1;
        let Ok(work) = serde_json::from_str::<WorkItemRecord>(&work_payload) else {
            continue;
        };
        let Ok(execution) =
            serde_json::from_str::<execution_protocol::WorkItemExecutionRecord>(&execution_payload)
        else {
            continue;
        };
        if work.state != WorkItemState::Open {
            continue;
        }
        let entry = inspect_entry_tx(tx, &row_agent, &row_work_item, &work, &execution)?;
        report.entries.push(entry);
    }
    Ok(report)
}

fn inspect_entry_tx(
    tx: &rusqlite::Transaction<'_>,
    agent_id: &str,
    work_item_id: &str,
    work: &WorkItemRecord,
    execution: &execution_protocol::WorkItemExecutionRecord,
) -> Result<WorkItemSourceRevisionRepairEntry> {
    let mut entry = WorkItemSourceRevisionRepairEntry {
        agent_id: agent_id.to_string(),
        work_item_id: work_item_id.to_string(),
        source_revision: execution.source_revision,
        durable_revision: work.revision,
        registration_state: registration_state_label(&execution.state),
        missing_revision_evidence: Vec::new(),
        verdict: "consistent",
        repaired: false,
        already_consistent: false,
        input_evidence_pre_repair_digest: None,
        input_evidence_post_repair_digest: None,
        input_evidence_refreeze: None,
    };
    if execution.source_revision == work.revision {
        entry.already_consistent = true;
        return Ok(entry);
    }
    if work.revision < execution.source_revision {
        entry.verdict = "blocked_registration_ahead";
        return Ok(entry);
    }
    if agent_has_open_attempt(tx, agent_id)? {
        entry.verdict = "blocked_in_flight";
        return Ok(entry);
    }
    entry.missing_revision_evidence = missing_revision_attribution_tx(
        tx,
        agent_id,
        work_item_id,
        execution.source_revision + 1,
        work.revision,
    )?;
    entry.verdict = if entry.missing_revision_evidence.is_empty() {
        "repairable"
    } else {
        "blocked_missing_evidence"
    };
    Ok(entry)
}

fn apply_entry_tx(
    tx: &rusqlite::Transaction<'_>,
    entry: &mut WorkItemSourceRevisionRepairEntry,
) -> Result<()> {
    let state = load_state_unchecked_tx(tx, &entry.agent_id)?;
    let Some(execution) = state.work_items.get(&entry.work_item_id) else {
        bail!(
            "WorkItem source revision repair target vanished: {}/{}",
            entry.agent_id,
            entry.work_item_id
        );
    };
    if execution.source_revision != entry.source_revision {
        bail!(
            "WorkItem source revision repair fence changed for {}/{}",
            entry.agent_id,
            entry.work_item_id
        );
    }
    let command = build_reconcile_work_item_source_revision_command_tx(
        tx,
        &entry.agent_id,
        &entry.work_item_id,
        entry.source_revision,
        entry.durable_revision,
    )?;
    let transition = execution_protocol::reconcile_work_item_source_revision(&state, &command)
        .map_err(|error| {
            anyhow!(
                "WorkItem source revision repair rejected for {}/{}: {error}",
                entry.agent_id,
                entry.work_item_id
            )
        })?;
    persist_state_tx(tx, &transition.state)?;
    // Offline repair receipts hash the bare reconciliation payload.
    insert_repair_command_receipt_tx(
        tx,
        &entry.agent_id,
        &ExecutionCommandReceipt {
            command_kind: "reconcile_work_item_source_revision",
            payload_hash: execution_protocol::command_payload_hash(&command)?,
            command_identity: command.command_id,
            references: transition.references,
        },
    )?;
    append_audit_event_tx(
        tx,
        Some(&entry.agent_id),
        &AuditEvent::legacy(
            "work_item_source_revision_reconciled",
            serde_json::json!({
                "work_item_id": entry.work_item_id,
                "source_revision": entry.source_revision,
                "durable_revision": entry.durable_revision,
                "evidence_fingerprint": command.evidence_fingerprint,
                "repair": "work_item_source_revision_repair",
            }),
        ),
    )?;
    entry.repaired = true;
    Ok(())
}

/// Shared evidence-fenced `ReconcileWorkItemSourceRevision` command builder
/// used by both offline repair and startup crash recovery (#4698 / #5087).
pub(crate) fn build_reconcile_work_item_source_revision_command_tx(
    tx: &rusqlite::Transaction<'_>,
    agent_id: &str,
    work_item_id: &str,
    source_revision: u64,
    durable_revision: u64,
) -> Result<execution_protocol::ReconcileWorkItemSourceRevision> {
    let fingerprint = evidence_fingerprint(
        tx,
        agent_id,
        work_item_id,
        source_revision,
        durable_revision,
    )?;
    Ok(execution_protocol::ReconcileWorkItemSourceRevision {
        command_id: format!(
            "work_item:reconcile_source_revision:{work_item_id}:{durable_revision}"
        ),
        work_item_id: work_item_id.to_owned(),
        expected_source_revision: source_revision,
        source_revision: durable_revision,
        evidence_fingerprint: fingerprint,
    })
}

pub(crate) fn evidence_fingerprint(
    tx: &rusqlite::Transaction<'_>,
    agent_id: &str,
    work_item_id: &str,
    source_revision: u64,
    durable_revision: u64,
) -> Result<String> {
    let mut statement = tx.prepare(
        "SELECT audit_event_id FROM audit_events
         WHERE agent_id = ?1 AND kind = 'work_item_written'
         ORDER BY audit_event_id",
    )?;
    let ids = statement
        .query_map([agent_id], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut hasher = Sha256::new();
    for id in ids {
        hasher.update(id.as_bytes());
    }
    hasher.update(work_item_id.as_bytes());
    hasher.update(source_revision.to_le_bytes());
    hasher.update(durable_revision.to_le_bytes());
    Ok(format!("{:x}", hasher.finalize()))
}

struct RepairPlanOutcome {
    repaired: usize,
    failed: Option<WorkItemSourceRevisionBatchFailure>,
    untried: Vec<WorkItemSourceRevisionBatchEntry>,
}

/// Applies the plan one item at a time, stopping at the first real error.
/// Blocked or already-consistent items never reach this loop; audit
/// verdicts are outcomes, not errors.
fn execute_repair_plan(
    plan: &[(String, String)],
    mut apply_one: impl FnMut(&str, &str) -> Result<usize>,
) -> RepairPlanOutcome {
    let mut repaired = 0;
    let mut failed = None;
    let mut untried = Vec::new();
    for (agent_id, work_item_id) in plan {
        if failed.is_some() {
            untried.push(WorkItemSourceRevisionBatchEntry {
                agent_id: agent_id.clone(),
                work_item_id: work_item_id.clone(),
            });
            continue;
        }
        match apply_one(agent_id, work_item_id) {
            Ok(count) => repaired += count,
            Err(error) => {
                failed = Some(WorkItemSourceRevisionBatchFailure {
                    agent_id: agent_id.clone(),
                    work_item_id: work_item_id.clone(),
                    error: error.to_string(),
                });
            }
        }
    }
    RepairPlanOutcome {
        repaired,
        failed,
        untried,
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
