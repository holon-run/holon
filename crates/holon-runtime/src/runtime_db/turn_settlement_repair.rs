use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    domain::execution_protocol::{ExecutionAttempt, ExecutionAttemptState, InterruptExecution},
    runtime_db::{
        connection::ensure_runtime_db_sidecars_are_consistent,
        evidence::{append_audit_event_tx, upsert_agent_state_tx},
        offline_dispatch_repair::{self, OfflineDispatchRepairCandidate},
        repositories::{upsert_queue_entry_tx, upsert_turn_record_tx},
        RuntimeDb, RUNTIME_DB_BUSY_TIMEOUT,
    },
    types::{
        AgentState, AgentStatus, AuditEvent, BriefKind, BriefRecord, MessageEnvelope,
        QueueEntryRecord, QueueEntryStatus, RuntimeFailurePhase, RuntimeFailureSummary,
        ToolExecutionRecord, ToolExecutionStatus, TurnNoBriefReason, TurnRecord, TurnTerminalKind,
        TurnTerminalRecord, TurnTerminalSummary,
    },
};

const PLAN_FORMAT: &str = "holon.turn-settlement-repair.v1";
const REPAIR_REASON: &str = "historical_terminal_settlement_reconciliation";
const PAGE_SIZE: i64 = 256;

#[derive(Debug, Clone, Serialize)]
pub struct TurnSettlementRepairReport {
    pub apply: bool,
    pub agent_id: Option<String>,
    pub turn_id: Option<String>,
    pub plan_path: Option<PathBuf>,
    pub scanned_turns: usize,
    pub repairable_turns: usize,
    pub repaired_turns: usize,
    pub already_settled_turns: usize,
    pub skipped_turns: usize,
    pub backup_path: Option<PathBuf>,
    pub diagnostics: Vec<TurnSettlementRepairDiagnostic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnSettlementRepairDiagnostic {
    pub agent_id: String,
    pub turn_id: String,
    pub status: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnSettlementRepairPhase {
    Scanning,
    Applying,
    Complete,
}

#[derive(Debug, Clone, Serialize)]
pub struct TurnSettlementRepairProgress {
    pub phase: TurnSettlementRepairPhase,
    pub scanned_turns: usize,
    pub repairable_turns: usize,
    pub skipped_turns: usize,
}

impl fmt::Display for TurnSettlementRepairProgress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "phase={:?} scanned={} repairable={} skipped={}",
            self.phase, self.scanned_turns, self.repairable_turns, self.skipped_turns
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TurnSettlementRepairPlan {
    format: String,
    source_path: String,
    schema_version: i64,
    created_at: String,
    agent_id: Option<String>,
    turn_id: Option<String>,
    candidates: Vec<PlanCandidate>,
}

// Preserve the existing plan representation for attempts. Older binaries
// reject an offline candidate instead of applying an attempt-only repair.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum PlanCandidate {
    Attempt(TurnSettlementRepairCandidate),
    OfflineDispatch {
        offline_dispatch: OfflineDispatchRepairCandidate,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TurnSettlementRepairCandidate {
    agent_id: String,
    turn_id: String,
    message_id: String,
    attempt_id: String,
    terminal_tool_ids: Vec<String>,
    brief_ids: Vec<String>,
    wait_ids: Vec<String>,
    source_fingerprint: String,
}

#[derive(Debug, Clone, Serialize)]
struct WaitEvidence {
    wait_id: String,
    status: String,
}

struct CandidateSnapshot {
    turn: TurnRecord,
    queue: QueueEntryRecord,
    attempt: ExecutionAttempt,
    agent_state: Option<AgentState>,
    briefs: Vec<BriefRecord>,
    tools: Vec<ToolExecutionRecord>,
    waits: Vec<WaitEvidence>,
    terminal_tool_ids: Vec<String>,
    source_fingerprint: String,
}

enum CandidateInspection {
    Repairable {
        candidate: TurnSettlementRepairCandidate,
        snapshot: CandidateSnapshot,
    },
    OfflineDispatch(OfflineDispatchRepairCandidate),
    Skipped(TurnSettlementRepairDiagnostic),
}

enum ApplyDisposition {
    Applied,
    AlreadySettled,
}

impl RuntimeDb {
    pub fn create_turn_settlement_repair_backup(&self) -> Result<PathBuf> {
        self.create_verified_backup("turn-settlement")
    }

    pub fn prepare_turn_settlement_repair(
        &self,
        plan_path: Option<&Path>,
        agent_id: Option<&str>,
        turn_id: Option<&str>,
        diagnostic_sample_limit: usize,
        progress: impl FnMut(&TurnSettlementRepairProgress),
    ) -> Result<TurnSettlementRepairReport> {
        let connection = self.connection()?;
        prepare_turn_settlement_repair_with_connection(
            &connection,
            self.path(),
            plan_path,
            agent_id,
            turn_id,
            diagnostic_sample_limit,
            progress,
        )
    }

    pub fn prepare_turn_settlement_repair_read_only(
        path: &Path,
        plan_path: Option<&Path>,
        agent_id: Option<&str>,
        turn_id: Option<&str>,
        diagnostic_sample_limit: usize,
        progress: impl FnMut(&TurnSettlementRepairProgress),
    ) -> Result<TurnSettlementRepairReport> {
        let connection = open_existing_read_only(path)?;
        prepare_turn_settlement_repair_with_connection(
            &connection,
            path,
            plan_path,
            agent_id,
            turn_id,
            diagnostic_sample_limit,
            progress,
        )
    }

    pub fn preflight_turn_settlement_repair_plan_read_only(
        path: &Path,
        plan_path: &Path,
    ) -> Result<()> {
        let connection = open_existing_read_only(path)?;
        let plan = read_plan(plan_path)?;
        validate_plan(&connection, path, &plan)
    }

    pub fn preflight_turn_settlement_repair_plan(&self, plan_path: &Path) -> Result<()> {
        let connection = self.connection()?;
        let plan = read_plan(plan_path)?;
        validate_plan(&connection, self.path(), &plan)
    }

    pub fn apply_turn_settlement_repair_plan(
        &self,
        plan_path: &Path,
        backup_path: Option<PathBuf>,
        diagnostic_sample_limit: usize,
        progress: impl FnMut(&TurnSettlementRepairProgress),
    ) -> Result<TurnSettlementRepairReport> {
        self.apply_turn_settlement_repair_plan_inner(
            plan_path,
            backup_path,
            diagnostic_sample_limit,
            progress,
            None,
        )
    }

    pub fn apply_turn_settlement_repair_plan_with_maintenance(
        &self,
        plan_path: &Path,
        backup_path: Option<PathBuf>,
        diagnostic_sample_limit: usize,
        progress: impl FnMut(&TurnSettlementRepairProgress),
        maintenance: &crate::runtime_db::OfflineInputMaintenance<'_>,
    ) -> Result<TurnSettlementRepairReport> {
        self.apply_turn_settlement_repair_plan_inner(
            plan_path,
            backup_path,
            diagnostic_sample_limit,
            progress,
            Some(maintenance),
        )
    }

    fn apply_turn_settlement_repair_plan_inner(
        &self,
        plan_path: &Path,
        backup_path: Option<PathBuf>,
        diagnostic_sample_limit: usize,
        mut progress: impl FnMut(&TurnSettlementRepairProgress),
        maintenance: Option<&crate::runtime_db::OfflineInputMaintenance<'_>>,
    ) -> Result<TurnSettlementRepairReport> {
        let connection = self.connection()?;
        let plan = read_plan(plan_path)?;
        validate_plan(&connection, self.path(), &plan)?;
        let candidate_count = plan.candidates.len();
        let (repaired_turns, already_settled_turns, diagnostics) = self.transaction(|tx| {
            let mut repaired = 0;
            let mut already_settled = 0;
            let mut diagnostics = Vec::new();
            for candidate in &plan.candidates {
                let (agent_id, turn_id, disposition, repair_reason) = match candidate {
                    PlanCandidate::Attempt(candidate) => (
                        &candidate.agent_id,
                        &candidate.turn_id,
                        apply_candidate(tx, self, candidate, maintenance)?,
                        "turn, queue, and execution attempt interrupted",
                    ),
                    PlanCandidate::OfflineDispatch { offline_dispatch } => {
                        let maintenance = maintenance.context(
                            "zero-attempt repair requires exclusive offline maintenance",
                        )?;
                        let applied = offline_dispatch_repair::apply_tx(
                            tx,
                            self,
                            maintenance,
                            offline_dispatch,
                        )?;
                        (
                            &offline_dispatch.agent_id,
                            &offline_dispatch.turn_id,
                            if applied {
                                ApplyDisposition::Applied
                            } else {
                                ApplyDisposition::AlreadySettled
                            },
                            "zero-attempt dispatch interrupted and original checkpoint finalized",
                        )
                    }
                };
                match disposition {
                    ApplyDisposition::Applied => {
                        repaired += 1;
                        push_diagnostic(
                            &mut diagnostics,
                            diagnostic_sample_limit,
                            TurnSettlementRepairDiagnostic {
                                agent_id: agent_id.clone(),
                                turn_id: turn_id.clone(),
                                status: "repaired".into(),
                                reason: repair_reason.into(),
                            },
                        );
                    }
                    ApplyDisposition::AlreadySettled => {
                        already_settled += 1;
                        push_diagnostic(
                            &mut diagnostics,
                            diagnostic_sample_limit,
                            TurnSettlementRepairDiagnostic {
                                agent_id: agent_id.clone(),
                                turn_id: turn_id.clone(),
                                status: "already_settled".into(),
                                reason: "repair was already applied".into(),
                            },
                        );
                    }
                }
                progress(&TurnSettlementRepairProgress {
                    phase: TurnSettlementRepairPhase::Applying,
                    scanned_turns: repaired + already_settled,
                    repairable_turns: candidate_count,
                    skipped_turns: 0,
                });
            }
            Ok((repaired, already_settled, diagnostics))
        })?;

        progress(&TurnSettlementRepairProgress {
            phase: TurnSettlementRepairPhase::Complete,
            scanned_turns: candidate_count,
            repairable_turns: candidate_count,
            skipped_turns: 0,
        });
        Ok(TurnSettlementRepairReport {
            apply: true,
            agent_id: plan.agent_id,
            turn_id: plan.turn_id,
            plan_path: Some(plan_path.to_path_buf()),
            scanned_turns: candidate_count,
            repairable_turns: candidate_count,
            repaired_turns,
            already_settled_turns,
            skipped_turns: 0,
            backup_path,
            diagnostics,
        })
    }
}

fn prepare_turn_settlement_repair_with_connection(
    connection: &Connection,
    source_path: &Path,
    plan_path: Option<&Path>,
    agent_id: Option<&str>,
    turn_id: Option<&str>,
    diagnostic_sample_limit: usize,
    mut progress: impl FnMut(&TurnSettlementRepairProgress),
) -> Result<TurnSettlementRepairReport> {
    let schema_version = read_current_schema_version(connection)?;
    let effective_agent_id = resolve_agent_filter(connection, agent_id, turn_id)?;
    let mut report = TurnSettlementRepairReport {
        apply: false,
        agent_id: effective_agent_id.clone(),
        turn_id: turn_id.map(str::to_owned),
        plan_path: plan_path.map(Path::to_path_buf),
        scanned_turns: 0,
        repairable_turns: 0,
        repaired_turns: 0,
        already_settled_turns: 0,
        skipped_turns: 0,
        backup_path: None,
        diagnostics: Vec::new(),
    };
    let mut candidates = Vec::new();
    let mut checkpoint = 0_i64;

    loop {
        let page = load_turn_page(
            connection,
            effective_agent_id.as_deref(),
            turn_id,
            checkpoint,
        )?;
        if page.is_empty() {
            break;
        }
        for (rowid, agent_id, turn_id) in page {
            checkpoint = rowid;
            report.scanned_turns += 1;
            match inspect_candidate(connection, &agent_id, &turn_id)? {
                CandidateInspection::Repairable { candidate, .. } => {
                    report.repairable_turns += 1;
                    push_diagnostic(
                        &mut report.diagnostics,
                        diagnostic_sample_limit,
                        TurnSettlementRepairDiagnostic {
                            agent_id,
                            turn_id,
                            status: "repairable".into(),
                            reason: "unique orphaned terminal settlement evidence".into(),
                        },
                    );
                    candidates.push(PlanCandidate::Attempt(candidate));
                }
                CandidateInspection::OfflineDispatch(offline_dispatch) => {
                    report.repairable_turns += 1;
                    push_diagnostic(
                        &mut report.diagnostics,
                        diagnostic_sample_limit,
                        TurnSettlementRepairDiagnostic {
                            agent_id,
                            turn_id,
                            status: "repairable".into(),
                            reason: "zero-attempt orphan with a started dispatch checkpoint".into(),
                        },
                    );
                    candidates.push(PlanCandidate::OfflineDispatch { offline_dispatch });
                }
                CandidateInspection::Skipped(diagnostic) => {
                    report.skipped_turns += 1;
                    push_diagnostic(&mut report.diagnostics, diagnostic_sample_limit, diagnostic);
                }
            }
        }
        progress(&TurnSettlementRepairProgress {
            phase: TurnSettlementRepairPhase::Scanning,
            scanned_turns: report.scanned_turns,
            repairable_turns: report.repairable_turns,
            skipped_turns: report.skipped_turns,
        });
    }

    if let Some(plan_path) = plan_path {
        write_plan(
            plan_path,
            &TurnSettlementRepairPlan {
                format: PLAN_FORMAT.into(),
                source_path: canonical_path(source_path),
                schema_version,
                created_at: Utc::now().to_rfc3339(),
                agent_id: effective_agent_id,
                turn_id: turn_id.map(str::to_owned),
                candidates,
            },
        )?;
    }
    progress(&TurnSettlementRepairProgress {
        phase: TurnSettlementRepairPhase::Complete,
        scanned_turns: report.scanned_turns,
        repairable_turns: report.repairable_turns,
        skipped_turns: report.skipped_turns,
    });
    Ok(report)
}

fn open_existing_read_only(path: &Path) -> Result<Connection> {
    if !path.is_file() {
        bail!(
            "turn settlement reconciliation requires an existing runtime database: {}",
            path.display()
        );
    }
    ensure_runtime_db_sidecars_are_consistent(path)?;
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening runtime db read-only {}", path.display()))?;
    connection.busy_timeout(RUNTIME_DB_BUSY_TIMEOUT)?;
    connection.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA query_only = ON;",
    )?;
    ensure_runtime_db_sidecars_are_consistent(path)?;
    Ok(connection)
}

fn read_current_schema_version(connection: &Connection) -> Result<i64> {
    connection
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .context("reading runtime database schema version")
}

fn resolve_agent_filter(
    connection: &Connection,
    agent_id: Option<&str>,
    turn_id: Option<&str>,
) -> Result<Option<String>> {
    if let Some(agent_id) = agent_id {
        return Ok(Some(agent_id.to_string()));
    }
    let Some(turn_id) = turn_id else {
        return Ok(None);
    };
    let mut statement = connection.prepare(
        "SELECT DISTINCT agent_id
         FROM turn_records
         WHERE turn_id = ?1
         ORDER BY agent_id",
    )?;
    let agents = statement
        .query_map([turn_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match agents.as_slice() {
        [] => Ok(None),
        [agent_id] => Ok(Some(agent_id.clone())),
        _ => bail!("turn_id {turn_id} is ambiguous across multiple agents; pass --agent"),
    }
}

fn load_turn_page(
    connection: &Connection,
    agent_id: Option<&str>,
    turn_id: Option<&str>,
    checkpoint: i64,
) -> Result<Vec<(i64, String, String)>> {
    let sql = match (agent_id, turn_id) {
        (Some(_), Some(_)) => {
            "SELECT rowid, agent_id, turn_id
             FROM turn_records
             WHERE rowid > ?1 AND agent_id = ?2 AND turn_id = ?3
               AND json_extract(payload_json, '$.terminal') IS NULL
             ORDER BY rowid
             LIMIT ?4"
        }
        (Some(_), None) => {
            "SELECT rowid, agent_id, turn_id
             FROM turn_records
             WHERE rowid > ?1 AND agent_id = ?2
               AND json_extract(payload_json, '$.terminal') IS NULL
             ORDER BY rowid
             LIMIT ?3"
        }
        (None, Some(_)) => {
            "SELECT rowid, agent_id, turn_id
             FROM turn_records
             WHERE rowid > ?1 AND turn_id = ?2
               AND json_extract(payload_json, '$.terminal') IS NULL
             ORDER BY rowid
             LIMIT ?3"
        }
        (None, None) => {
            "SELECT rowid, agent_id, turn_id
             FROM turn_records
             WHERE rowid > ?1
               AND json_extract(payload_json, '$.terminal') IS NULL
             ORDER BY rowid
             LIMIT ?2"
        }
    };
    let mut statement = connection.prepare(sql)?;
    let map_row = |row: &rusqlite::Row<'_>| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    };
    let rows = match (agent_id, turn_id) {
        (Some(agent_id), Some(turn_id)) => statement
            .query_map(params![checkpoint, agent_id, turn_id, PAGE_SIZE], map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        (Some(agent_id), None) => statement
            .query_map(params![checkpoint, agent_id, PAGE_SIZE], map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        (None, Some(turn_id)) => statement
            .query_map(params![checkpoint, turn_id, PAGE_SIZE], map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        (None, None) => statement
            .query_map(params![checkpoint, PAGE_SIZE], map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
    };
    Ok(rows)
}

fn inspect_candidate(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
) -> Result<CandidateInspection> {
    let identity_status: Option<String> = connection
        .query_row(
            "SELECT status FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    if identity_status
        .as_deref()
        .is_some_and(|status| status != "active")
    {
        return Ok(skipped_inspection(
            agent_id,
            turn_id,
            "agent identity is not active",
        ));
    }
    // Route by the same Turn binding as load_snapshot, before evaluating
    // any predicates specific to a zero-attempt dispatch.
    let has_attempt: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM execution_protocol_attempts
         WHERE agent_id = ?1 AND json_extract(payload_json, '$.turn_id') = ?2)",
        params![agent_id, turn_id],
        |row| row.get(0),
    )?;
    if !has_attempt {
        match offline_dispatch_repair::inspect_on(connection, agent_id, turn_id) {
            Ok(Some(candidate)) => return Ok(CandidateInspection::OfflineDispatch(candidate)),
            Ok(None) => {}
            Err(error) => return Ok(skipped_inspection(agent_id, turn_id, error.to_string())),
        }
    }
    let snapshot = match load_snapshot(connection, agent_id, turn_id) {
        Ok(snapshot) => snapshot,
        Err(error) => return Ok(skipped_inspection(agent_id, turn_id, error.to_string())),
    };
    let Some(snapshot) = snapshot else {
        return Ok(skipped_inspection(
            agent_id,
            turn_id,
            "turn record disappeared during audit",
        ));
    };
    if snapshot.turn.terminal.is_some() {
        return Ok(skipped_inspection(
            agent_id,
            turn_id,
            "turn is already terminal",
        ));
    }
    if snapshot.attempt.state != ExecutionAttemptState::Open {
        return Ok(skipped_inspection(
            agent_id,
            turn_id,
            "execution attempt is not open",
        ));
    }
    if snapshot.attempt.recovery_of_attempt_id.is_some() {
        return Ok(skipped_inspection(
            agent_id,
            turn_id,
            "execution attempt belongs to a recovery chain",
        ));
    }
    if snapshot.queue.status != QueueEntryStatus::Dequeued {
        return Ok(skipped_inspection(
            agent_id,
            turn_id,
            format!(
                "queue entry is {:?}, expected dequeued",
                snapshot.queue.status
            ),
        ));
    }
    if let Some(agent_state) = snapshot.agent_state.as_ref() {
        let current_turn_conflicts = agent_state
            .current_turn_id
            .as_deref()
            .is_some_and(|current_turn_id| current_turn_id != turn_id);
        let execution_binding_conflicts = agent_state
            .current_execution_binding
            .as_ref()
            .is_some_and(|binding| binding.turn_id != turn_id);
        if current_turn_conflicts || execution_binding_conflicts {
            return Ok(skipped_inspection(
                agent_id,
                turn_id,
                "agent state belongs to a different turn; manual review is required",
            ));
        }
    }
    if snapshot.terminal_tool_ids.len() != 1 {
        return Ok(skipped_inspection(
            agent_id,
            turn_id,
            format!(
                "found {} successful terminal intent tools; exact repair requires one",
                snapshot.terminal_tool_ids.len()
            ),
        ));
    }
    if !snapshot.waits.is_empty() {
        return Ok(skipped_inspection(
            agent_id,
            turn_id,
            "turn already has durable wait evidence; settlement is ambiguous",
        ));
    }
    let attempt_id = snapshot.attempt.attempt_id.clone();
    let message_id = snapshot.queue.message_id.clone();
    let brief_ids = snapshot
        .briefs
        .iter()
        .map(|brief| brief.id.clone())
        .collect();
    let wait_ids = snapshot
        .waits
        .iter()
        .map(|wait| wait.wait_id.clone())
        .collect();
    let candidate = TurnSettlementRepairCandidate {
        agent_id: agent_id.to_string(),
        turn_id: turn_id.to_string(),
        message_id,
        attempt_id,
        terminal_tool_ids: snapshot.terminal_tool_ids.clone(),
        brief_ids,
        wait_ids,
        source_fingerprint: snapshot.source_fingerprint.clone(),
    };
    Ok(CandidateInspection::Repairable {
        candidate,
        snapshot,
    })
}

fn skipped_inspection(
    agent_id: &str,
    turn_id: &str,
    reason: impl Into<String>,
) -> CandidateInspection {
    CandidateInspection::Skipped(TurnSettlementRepairDiagnostic {
        agent_id: agent_id.to_string(),
        turn_id: turn_id.to_string(),
        status: "manual_review_required".into(),
        reason: reason.into(),
    })
}

fn load_snapshot(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<CandidateSnapshot>> {
    let turn_payload = connection
        .query_row(
            "SELECT payload_json
             FROM turn_records
             WHERE agent_id = ?1 AND turn_id = ?2",
            params![agent_id, turn_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(turn_payload) = turn_payload else {
        return Ok(None);
    };
    let turn: TurnRecord = serde_json::from_str(&turn_payload)?;

    let mut attempt_statement = connection.prepare(
        "SELECT payload_json
         FROM execution_protocol_attempts
         WHERE agent_id = ?1
           AND json_extract(payload_json, '$.turn_id') = ?2
         ORDER BY attempt_id",
    )?;
    let attempts = attempt_statement
        .query_map(params![agent_id, turn_id], |row| row.get::<_, String>(0))?
        .map(|payload| serde_json::from_str::<ExecutionAttempt>(&payload?).map_err(Into::into))
        .collect::<Result<Vec<_>>>()?;
    if attempts.len() != 1 {
        bail!(
            "turn {agent_id}/{turn_id} has {} execution attempts; exact repair requires one",
            attempts.len()
        );
    }
    let attempt = attempts.into_iter().next().expect("one attempt");
    let message_id = attempt
        .source_message_id
        .as_deref()
        .context("execution attempt has no source message")?;
    let message_payload = connection
        .query_row(
            "SELECT payload_json
             FROM messages
             WHERE agent_id = ?1 AND message_id = ?2",
            params![agent_id, message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .context("source message is missing")?;
    let message: MessageEnvelope = serde_json::from_str(&message_payload)?;
    if message.turn_id.as_deref() != Some(turn_id)
        && !turn.input_message_ids.iter().any(|id| id == message_id)
    {
        bail!("source message is not linked to the turn");
    }
    let queue_payload = connection
        .query_row(
            "SELECT payload_json
             FROM queue_entries
             WHERE agent_id = ?1 AND message_id = ?2",
            params![agent_id, message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .context("source queue entry is missing")?;
    let queue: QueueEntryRecord = serde_json::from_str(&queue_payload)?;

    let briefs = load_evidence::<BriefRecord>(connection, "briefs", agent_id, turn_id)?;
    let tools =
        load_evidence::<ToolExecutionRecord>(connection, "tool_executions", agent_id, turn_id)?;
    let waits = {
        let mut statement = connection.prepare(
            "SELECT wait_condition_id, status
             FROM wait_conditions
             WHERE agent_id = ?1 AND last_turn_id = ?2
             ORDER BY wait_condition_id",
        )?;
        let waits = statement
            .query_map(params![agent_id, turn_id], |row| {
                Ok(WaitEvidence {
                    wait_id: row.get(0)?,
                    status: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        waits
    };
    let agent_state = connection
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<AgentState>(&payload))
        .transpose()?;
    let terminal_tool_ids = tools
        .iter()
        .filter(|tool| is_terminal_intent_tool(tool))
        .map(|tool| tool.id.clone())
        .collect::<Vec<_>>();
    let source_fingerprint = fingerprint(&serde_json::json!({
        "turn": turn,
        "queue": queue,
        "attempt": attempt,
        "agent_state": agent_state,
        "message": message,
        "briefs": briefs,
        "tools": tools,
        "waits": waits,
    }))?;
    Ok(Some(CandidateSnapshot {
        turn,
        queue,
        attempt,
        agent_state,
        briefs,
        tools,
        waits,
        terminal_tool_ids,
        source_fingerprint,
    }))
}

fn is_terminal_intent_tool(tool: &ToolExecutionRecord) -> bool {
    tool.status == ToolExecutionStatus::Success
        && tool
            .output
            .get("should_sleep")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        && matches!(
            tool.tool_name.as_str(),
            "WaitFor" | "CompleteWorkItem" | "PickWorkItem"
        )
}

fn load_evidence<T: for<'de> Deserialize<'de>>(
    connection: &Connection,
    table: &str,
    agent_id: &str,
    turn_id: &str,
) -> Result<Vec<T>> {
    let sql = format!(
        "SELECT payload_json
         FROM {table}
         WHERE agent_id = ?1 AND turn_id = ?2
         ORDER BY created_at, evidence_id"
    );
    let mut statement = connection.prepare(&sql)?;
    let records = statement
        .query_map(params![agent_id, turn_id], |row| row.get::<_, String>(0))?
        .map(|payload| serde_json::from_str::<T>(&payload?).map_err(Into::into))
        .collect();
    records
}

fn apply_candidate(
    tx: &Transaction<'_>,
    db: &RuntimeDb,
    candidate: &TurnSettlementRepairCandidate,
    maintenance: Option<&crate::runtime_db::OfflineInputMaintenance<'_>>,
) -> Result<ApplyDisposition> {
    let current_turn = tx
        .query_row(
            "SELECT payload_json
             FROM turn_records
             WHERE agent_id = ?1 AND turn_id = ?2",
            params![candidate.agent_id, candidate.turn_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<TurnRecord>(&payload))
        .transpose()?
        .context("repair candidate turn no longer exists")?;
    if current_turn.terminal.as_ref().is_some_and(|terminal| {
        terminal.kind == TurnTerminalKind::Interrupted
            && terminal.reason.as_deref() == Some(REPAIR_REASON)
    }) {
        return Ok(ApplyDisposition::AlreadySettled);
    }

    let CandidateInspection::Repairable {
        candidate: current_candidate,
        snapshot,
    } = inspect_candidate(tx, &candidate.agent_id, &candidate.turn_id)?
    else {
        bail!(
            "turn settlement repair source changed for {}/{}",
            candidate.agent_id,
            candidate.turn_id
        );
    };
    if &current_candidate != candidate {
        bail!(
            "turn settlement repair fingerprint changed for {}/{}",
            candidate.agent_id,
            candidate.turn_id
        );
    }

    let now = Utc::now();
    let outcome_id = stable_id(
        "turn-settlement-outcome",
        &candidate.agent_id,
        &candidate.turn_id,
        &candidate.attempt_id,
    );
    let command = crate::domain::execution_protocol::ExecutionProtocolCommand::Interrupt(
        InterruptExecution {
            attempt_id: candidate.attempt_id.clone(),
            outcome_id: outcome_id.clone(),
            reason: REPAIR_REASON.into(),
            interrupted_at: now.to_rfc3339(),
        },
    );
    use crate::runtime_db::transitions::execution_protocol_repository as protocol_repository;
    let existing = protocol_repository::load_state_unchecked_tx(tx, &candidate.agent_id)?;
    let prepared = protocol_repository::validate_execution_commands_tx(
        tx,
        &candidate.agent_id,
        Some(&existing),
        &[command.clone()],
        &[],
        &[],
        &[],
    )?;
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key,
    };
    let mut keys = prepared
        .as_ref()
        .map(|x| x.input_keys())
        .unwrap_or_default();
    keys.extend([
        Key::new(Family::Message, &candidate.message_id),
        Key::new(Family::Turn, &candidate.turn_id),
    ]);
    let input =
        crate::runtime_db::input_evidence_snapshot::maintenance::prepare_offline_input_repair_tx(
            tx,
            db,
            &candidate.agent_id,
            &keys,
            &[command],
            maintenance,
        )?;
    // The canonical command result proves any new Outcome for an unbound seed.
    protocol_repository::persist_execution_commands_with_touched_facts_tx(tx, prepared)?;

    let mut queue = snapshot.queue.clone();
    queue.status = QueueEntryStatus::Interrupted;
    queue.updated_at = now;
    upsert_queue_entry_tx(tx, &queue)?;

    let terminal = TurnTerminalRecord {
        turn_id: candidate.turn_id.clone(),
        turn_index: snapshot.turn.turn_index,
        kind: TurnTerminalKind::Interrupted,
        reason: Some(REPAIR_REASON.into()),
        last_assistant_message: None,
        no_brief_reason: snapshot
            .briefs
            .is_empty()
            .then_some(TurnNoBriefReason::Interrupted),
        checkpoint: None,
        completed_at: now,
        duration_ms: 0,
    };
    let mut turn = snapshot.turn.clone();
    if !turn.input_message_ids.contains(&candidate.message_id) {
        turn.input_message_ids.push(candidate.message_id.clone());
    }
    turn.tool_execution_ids = snapshot.tools.iter().map(|tool| tool.id.clone()).collect();
    turn.produced_brief_ids = snapshot
        .briefs
        .iter()
        .map(|brief| brief.id.clone())
        .collect();
    turn.completed_work_item_ids = snapshot
        .briefs
        .iter()
        .filter(|brief| brief.kind == BriefKind::Result)
        .filter_map(|brief| brief.work_item_id.clone())
        .collect();
    turn.waiting_condition_ids = snapshot
        .waits
        .iter()
        .map(|wait| wait.wait_id.clone())
        .collect();
    turn.terminal = Some(TurnTerminalSummary::from_terminal(&terminal));
    upsert_turn_record_tx(tx, &turn)?;

    if let Some(mut agent_state) = snapshot.agent_state {
        let current_turn_matches =
            agent_state.current_turn_id.as_deref() == Some(candidate.turn_id.as_str());
        let binding_turn_id = agent_state
            .current_execution_binding
            .as_ref()
            .map(|binding| binding.turn_id.as_str());
        let binding_matches = binding_turn_id == Some(candidate.turn_id.as_str());
        if current_turn_matches || binding_matches {
            agent_state.current_run_id = None;
            agent_state.current_turn_id = None;
            agent_state.current_turn_work_item_id = None;
            agent_state.current_execution_binding = None;
            agent_state.current_turn_operator_binding_id = None;
            agent_state.current_turn_operator_reply_route_id = None;
            if matches!(
                agent_state.status,
                AgentStatus::Booting | AgentStatus::AwakeRunning | AgentStatus::AwaitingTask
            ) {
                agent_state.status = AgentStatus::AwakeIdle;
            }
            agent_state.last_turn_terminal = Some(terminal.clone());
            agent_state.last_runtime_failure = Some(RuntimeFailureSummary {
                occurred_at: now,
                summary: "Historical terminal settlement was interrupted by offline reconciliation"
                    .into(),
                phase: RuntimeFailurePhase::RuntimeTurn,
                detail_hint: Some(REPAIR_REASON.into()),
                failure_artifact: None,
                daemon_pid: Some(std::process::id()),
            });
            upsert_agent_state_tx(tx, &agent_state)?;
        }
    }

    let mut audit = AuditEvent::legacy(
        "turn_settlement_reconciliation_applied",
        serde_json::json!({
            "agent_id": candidate.agent_id,
            "turn_id": candidate.turn_id,
            "message_id": candidate.message_id,
            "attempt_id": candidate.attempt_id,
            "outcome_id": outcome_id,
            "terminal_tool_ids": candidate.terminal_tool_ids,
            "preserved_brief_ids": candidate.brief_ids,
            "preserved_wait_ids": candidate.wait_ids,
            "reason": REPAIR_REASON,
        }),
    );
    audit.id = stable_id(
        "turn-settlement-audit",
        &candidate.agent_id,
        &candidate.turn_id,
        &candidate.attempt_id,
    );
    audit.created_at = now;
    append_audit_event_tx(tx, Some(&candidate.agent_id), &audit)?;
    input.finish_tx(tx)?;
    Ok(ApplyDisposition::Applied)
}

fn fingerprint(value: &serde_json::Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

fn stable_id(prefix: &str, agent_id: &str, turn_id: &str, attempt_id: &str) -> String {
    let digest = Sha256::digest(format!("{agent_id}\0{turn_id}\0{attempt_id}"));
    format!("{prefix}-{:x}", digest)
}

fn canonical_path(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn write_plan(path: &Path, plan: &TurnSettlementRepairPlan) -> Result<()> {
    if path.exists() {
        bail!("repair plan already exists: {}", path.display());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!(
        "{}.tmp",
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("json")
    ));
    fs::write(&temporary, serde_json::to_vec_pretty(plan)?)
        .with_context(|| format!("writing repair plan {}", temporary.display()))?;
    fs::rename(&temporary, path)
        .with_context(|| format!("publishing repair plan {}", path.display()))?;
    Ok(())
}

fn read_plan(path: &Path) -> Result<TurnSettlementRepairPlan> {
    serde_json::from_slice(
        &fs::read(path).with_context(|| format!("reading repair plan {}", path.display()))?,
    )
    .with_context(|| format!("decoding repair plan {}", path.display()))
}

fn validate_plan(
    connection: &Connection,
    source_path: &Path,
    plan: &TurnSettlementRepairPlan,
) -> Result<()> {
    if plan.format != PLAN_FORMAT {
        bail!("unsupported turn settlement repair plan format");
    }
    if plan.source_path != canonical_path(source_path) {
        bail!("turn settlement repair plan belongs to a different runtime database");
    }
    if plan.schema_version != read_current_schema_version(connection)? {
        bail!("turn settlement repair plan schema version is stale");
    }
    Ok(())
}

fn push_diagnostic(
    diagnostics: &mut Vec<TurnSettlementRepairDiagnostic>,
    limit: usize,
    diagnostic: TurnSettlementRepairDiagnostic,
) {
    if diagnostics.len() < limit {
        diagnostics.push(diagnostic);
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
