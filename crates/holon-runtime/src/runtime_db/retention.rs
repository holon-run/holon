//! Bounded runtime database retention and explicit space reclamation.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Instant,
};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use holon_domain::conversation::ConversationSourceKind;

use crate::{
    runtime::resident_input_evidence::{
        CommittedEvidenceRemoval, CommittedInputEvidenceDelta, InputEvidenceFamily,
        InputEvidenceKey, InputEvidenceScope,
    },
    runtime_db::{
        evidence::{audit_event_sequence_scope, insert_runtime_index_changes_tx},
        write_queue::RuntimeDbWriteContext,
        RuntimeDb, RuntimeDbLock, RuntimeIndexChange, RuntimeIndexOperation,
    },
    tool::helpers::{command_output_source_ref, command_receipt_source_ref},
    types::{
        AgentIdentityRecord, AgentRegistryStatus, BriefRecord, ContextEpisodeRecord, TaskRecord,
        ToolExecutionRecord, ToolResultData, TranscriptEntry, WaitConditionRecord, WorkItemRecord,
        WorkItemRefStatus,
    },
};

use holon_storage::maintenance::{
    checkpoint_wal, compact_database, database_page_stats, incremental_vacuum,
};
pub use holon_storage::maintenance::{RuntimeDbCompactReport, RuntimeDbWalCheckpointReport};
pub use holon_storage::retention_config::{
    RuntimeDbRetentionPolicy, DEFAULT_AUDIT_EVENTS_DAYS, DEFAULT_AUDIT_EVENTS_MIN_ROWS_PER_SCOPE,
    DEFAULT_INCREMENTAL_VACUUM_PAGES, DEFAULT_RETENTION_INTERVAL_HOURS,
    DEFAULT_TOOL_EXECUTIONS_DAYS, DEFAULT_TOOL_EXECUTIONS_MIN_ROWS,
    DEFAULT_TRANSCRIPT_ENTRIES_DAYS, DEFAULT_TRANSCRIPT_ENTRIES_MIN_ROWS,
};

pub const RETENTION_DELETE_BATCH_ROWS: usize = 1000;
/// Maximum candidate rows inspected per table in a single online retention pass
/// so protected prefixes cannot stall the single-writer queue.
pub const RETENTION_SCAN_BUDGET_ROWS: usize = 4000;

const RECENT_COMPLETED_TURNS_PER_AGENT: usize = 64;
const EXACT_TURNLESS_TOOL_RESULTS_SCAN_LIMIT: usize = 2048;

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RetentionScanCursors {
    pub transcript_cursor: Option<(String, String)>,
    pub tool_cursor: Option<(String, String)>,
    pub audit_scope_after: Option<Option<String>>,
    pub receipts_rowid: i64,
    pub model_requests_rowid: i64,
    pub source_revisions_rowid: i64,
    pub queue_entries_rowid: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct RuntimeDbRetentionTableReport {
    pub observed_rows: u64,
    pub candidate_rows: u64,
    pub protected_rows: u64,
    pub planned_delete_rows: u64,
    pub deleted_rows: u64,
    pub skipped_below_minimum_rows: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub scan_truncated: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub protection_reasons: BTreeMap<String, u64>,
}

impl RuntimeDbRetentionTableReport {
    fn has_more_backlog(&self) -> bool {
        self.deleted_rows >= RETENTION_DELETE_BATCH_ROWS as u64
            || (self.scan_truncated && (self.deleted_rows > 0 || self.candidate_rows > 0))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeDbRetentionReport {
    pub dry_run: bool,
    pub enabled: bool,
    pub started_at: DateTime<Utc>,
    pub elapsed_ms: u64,
    pub policy: RuntimeDbRetentionPolicy,
    pub audit_events: RuntimeDbRetentionTableReport,
    pub transcript_entries: RuntimeDbRetentionTableReport,
    pub tool_executions: RuntimeDbRetentionTableReport,
    pub usage_attempts: RuntimeDbRetentionTableReport,
    #[serde(default)]
    pub input_mutation_receipts: RuntimeDbRetentionTableReport,
    #[serde(default)]
    pub conversation_source_revisions: RuntimeDbRetentionTableReport,
    #[serde(default)]
    pub model_requests: RuntimeDbRetentionTableReport,
    #[serde(default)]
    pub queue_entries: RuntimeDbRetentionTableReport,
    pub audit_scopes_observed: u64,
    pub audit_scopes_skipped_below_minimum_rows: u64,
    pub page_size: u64,
    pub page_count_before: u64,
    pub freelist_pages_before: u64,
    pub page_count_after: u64,
    pub freelist_pages_after: u64,
    pub estimated_reclaimable_bytes_before: u64,
    pub incremental_vacuum_pages_requested: u32,
    pub incremental_vacuum_ran: bool,
}

impl RuntimeDbRetentionReport {
    pub fn total_deleted_rows(&self) -> u64 {
        self.audit_events
            .deleted_rows
            .saturating_add(self.transcript_entries.deleted_rows)
            .saturating_add(self.tool_executions.deleted_rows)
            .saturating_add(self.usage_attempts.deleted_rows)
            .saturating_add(self.input_mutation_receipts.deleted_rows)
            .saturating_add(self.conversation_source_revisions.deleted_rows)
            .saturating_add(self.model_requests.deleted_rows)
            .saturating_add(self.queue_entries.deleted_rows)
    }

    pub fn has_more_backlog(&self) -> bool {
        if !self.enabled || self.dry_run {
            return false;
        }
        [
            &self.audit_events,
            &self.transcript_entries,
            &self.tool_executions,
            &self.usage_attempts,
            &self.input_mutation_receipts,
            &self.conversation_source_revisions,
            &self.model_requests,
            &self.queue_entries,
        ]
        .into_iter()
        .any(RuntimeDbRetentionTableReport::has_more_backlog)
    }
}

/// Exact canonical removals returned before vacuum/report publication.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetainedEvidenceRemoval {
    pub agent_id: String,
    pub evidence_id: String,
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommittedAuditRetentionWatermark {
    pub scope_key: String,
    pub oldest_retained_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeDbRetentionCommit {
    pub report: RuntimeDbRetentionReport,
    pub removed_transcript_entries: Vec<RetainedEvidenceRemoval>,
    pub removed_tool_executions: Vec<RetainedEvidenceRemoval>,
    pub audit_watermarks: Vec<CommittedAuditRetentionWatermark>,
}

/// Scoped online result; old report/maintenance wrappers remain unchanged.
#[derive(Debug, Clone)]
pub(crate) struct ScopedRuntimeDbRetentionCommit {
    pub committed: RuntimeDbRetentionCommit,
    pub input_deltas: Vec<(InputEvidenceScope, CommittedInputEvidenceDelta)>,
    pub work_deltas: Vec<(
        InputEvidenceScope,
        crate::runtime::resident_work::CommittedWorkDelta,
    )>,
    pub task_deltas: Vec<(
        InputEvidenceScope,
        crate::runtime::resident_task::CommittedTaskDelta,
    )>,
}

#[derive(Default)]
struct StrongRoots {
    turn_ids: BTreeSet<String>,
    message_ids: BTreeSet<String>,
    task_ids: BTreeSet<String>,
    work_item_ids: BTreeSet<String>,
    transcript_entry_ids: BTreeSet<String>,
    tool_execution_ids: BTreeSet<String>,
}

struct EvidenceCandidate {
    id: String,
    agent_id: String,
    turn_id: Option<String>,
    message_id: Option<String>,
    task_id: Option<String>,
    work_item_id: Option<String>,
    created_at: String,
    pending_command: bool,
}

struct PlannedEvidenceTable {
    report: RuntimeDbRetentionTableReport,
    deletions: Vec<EvidenceCandidate>,
    next_cursor: Option<(String, String)>,
}

/// Lazy, indexed lookup for `TranscriptEntryKind::ToolResults` (`RefsWithWrapper`)
/// tool references so `collect_strong_roots` never full-table-scans multi-GiB
/// `transcript_entries` payloads.
#[derive(Default)]
struct ToolResultsRootLookup {
    global_exact: Option<Option<BTreeSet<String>>>,
    by_turn: BTreeMap<(String, String), BTreeSet<String>>,
    turnless_by_agent: BTreeMap<String, Option<BTreeSet<String>>>,
    turnless_by_window: BTreeMap<(String, String), BTreeSet<String>>,
}

impl RuntimeDb {
    pub fn plan_retention(
        &self,
        policy: RuntimeDbRetentionPolicy,
        now: DateTime<Utc>,
    ) -> Result<RuntimeDbRetentionReport> {
        let policy = policy.validate()?;
        self.flush_usage_attempts()?;
        let connection = self.connection()?;
        build_retention_report(&connection, &policy, now, true, None)
    }

    pub fn run_retention_pass(
        &self,
        policy: RuntimeDbRetentionPolicy,
        now: DateTime<Utc>,
    ) -> Result<RuntimeDbRetentionReport> {
        let committed = self.commit_retention_pass(policy, now)?;
        self.complete_retention_maintenance(committed.report)
    }

    /// Commit only canonical deletions and index intents. The caller must install
    /// returned removals before allowing fresh resident captures for affected scopes.
    pub fn commit_retention_pass(
        &self,
        policy: RuntimeDbRetentionPolicy,
        now: DateTime<Utc>,
    ) -> Result<RuntimeDbRetentionCommit> {
        let policy = policy.validate()?;
        self.flush_usage_attempts()?;
        if !policy.enabled {
            let connection = self.connection()?;
            return build_retention_commit(&connection, &policy, now, true, None, None);
        }
        let cursors = self.retention_cursors.lock().unwrap().clone();
        let (committed, next_cursors) = self.transaction_with_context(
            RuntimeDbWriteContext::sync("runtime_db.retention", "retained_evidence"),
            |tx| {
                build_retention_commit_with_cursors(
                    tx,
                    &policy,
                    now,
                    false,
                    Some(tx),
                    &cursors,
                    None,
                )
            },
        )?;
        *self.retention_cursors.lock().unwrap() = next_cursors;
        Ok(committed)
    }

    /// Reservation inventory only. The deleting transaction rechecks the complete
    /// active namespace set, so a concurrently created identity cannot escape it.
    pub(crate) fn retention_input_scopes(
        &self,
        policy: RuntimeDbRetentionPolicy,
        now: DateTime<Utc>,
    ) -> Result<Vec<InputEvidenceScope>> {
        let policy = policy.validate()?;
        if !policy.enabled {
            return Ok(Vec::new());
        }
        let cursors = self.retention_cursors.lock().unwrap().clone();
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        let scopes = retention_affected_input_scopes_tx(&tx, &policy, now, &cursors)?;
        tx.commit()?;
        Ok(scopes)
    }

    pub(crate) fn commit_retention_pass_in_scopes(
        &self,
        policy: RuntimeDbRetentionPolicy,
        now: DateTime<Utc>,
        scopes: &[InputEvidenceScope],
    ) -> Result<ScopedRuntimeDbRetentionCommit> {
        let policy = policy.validate()?;
        self.flush_usage_attempts()?;
        if !policy.enabled {
            return Ok(ScopedRuntimeDbRetentionCommit {
                committed: self.commit_retention_pass(policy, now)?,
                input_deltas: Vec::new(),
                work_deltas: Vec::new(),
                task_deltas: Vec::new(),
            });
        }
        self.transaction_with_context(
            RuntimeDbWriteContext::sync("runtime_db.retention.scoped", "retained_evidence"),
            |tx| self.commit_retention_pass_in_scopes_tx(tx, &policy, now, scopes),
        )
    }

    pub(super) fn commit_retention_pass_in_scopes_tx(
        &self,
        tx: &Transaction<'_>,
        policy: &RuntimeDbRetentionPolicy,
        now: DateTime<Utc>,
        scopes: &[InputEvidenceScope],
    ) -> Result<ScopedRuntimeDbRetentionCommit> {
        let supplied = scopes
            .iter()
            .map(|s| (s.agent_id.clone(), s.identity_incarnation))
            .collect::<BTreeSet<_>>();
        anyhow::ensure!(
            supplied.len() == scopes.len(),
            "duplicate retention input scope"
        );
        let cursors = self.retention_cursors.lock().unwrap().clone();
        let started = Instant::now();
        let roots = collect_strong_roots(tx)?;
        let mut tool_results_lookup = ToolResultsRootLookup::default();
        let planned_transcript = select_evidence_deletions(
            tx,
            "transcript_entries",
            now - retention_days(policy.transcript_entries_days)?,
            policy.transcript_entries_min_rows,
            &roots,
            false,
            true,
            cursors.transcript_cursor.as_ref(),
            &mut tool_results_lookup,
        )?;
        let planned_tools = select_evidence_deletions(
            tx,
            "tool_executions",
            now - retention_days(policy.tool_executions_days)?,
            policy.tool_executions_min_rows,
            &roots,
            true,
            true,
            cursors.tool_cursor.as_ref(),
            &mut tool_results_lookup,
        )?;
        let mut affected_agents = BTreeSet::new();
        affected_agents.extend(
            planned_transcript
                .deletions
                .iter()
                .map(|row| row.agent_id.clone()),
        );
        affected_agents.extend(
            planned_tools
                .deletions
                .iter()
                .map(|row| row.agent_id.clone()),
        );
        let current =
            super::input_evidence_writes::current_input_evidence_scopes_tx(tx, &affected_agents)?;
        let actual = current
            .iter()
            .map(|s| (s.agent_id.clone(), s.identity_incarnation))
            .collect::<BTreeSet<_>>();
        anyhow::ensure!(
            supplied == actual,
            "retention reservation inventory changed before SQL"
        );
        for scope in scopes {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &scope.agent_id,
            )?;
        }
        let mut removals = Vec::new();
        let (committed, next_cursors) = finish_retention_commit_with_planned_evidence(
            tx,
            policy,
            now,
            started,
            &roots,
            planned_transcript,
            planned_tools,
            false,
            Some(tx),
            &cursors,
            Some(&mut removals),
        )?;
        let mut input_deltas = Vec::new();
        for scope in scopes {
            let scoped: Vec<_> = removals
                .iter()
                .filter(|removal| &removal.scope == scope)
                .cloned()
                .collect();
            if scoped.is_empty() {
                continue;
            }
            let keys: BTreeSet<_> = scoped.iter().map(|entry| entry.key.clone()).collect();
            let mut related = BTreeSet::new();
            for (family, removals, table) in [
                (
                    InputEvidenceFamily::Transcript,
                    &committed.removed_transcript_entries,
                    "transcript_entries",
                ),
                (
                    InputEvidenceFamily::ToolExecution,
                    &committed.removed_tool_executions,
                    "tool_executions",
                ),
            ] {
                let source_kinds = source_kinds_for_evidence_table(table);
                for removed in removals.iter().filter(|r| {
                    r.agent_id == scope.agent_id
                        && keys.contains(&InputEvidenceKey::new(family, &r.evidence_id))
                }) {
                    if let Some(turn) = &removed.turn_id {
                        related.insert(InputEvidenceKey::new(InputEvidenceFamily::Turn, turn));
                    }
                    for kind in source_kinds.iter().copied() {
                        let turn:Option<String>=tx.query_row("SELECT turn_id FROM conversation_source_revisions WHERE agent_id=?1 AND source_kind=?2 AND source_id=?3",params![scope.agent_id,kind,removed.evidence_id],|row|row.get(0)).optional()?.flatten();
                        if let Some(turn) = turn {
                            related.insert(InputEvidenceKey::new(InputEvidenceFamily::Turn, turn));
                        }
                    }
                }
            }
            let mut delta = super::input_evidence_snapshot::publish_pruned_input_evidence_tx(
                tx, scope, scoped,
            )?;
            // Actual surviving projection footprint only; never grant a
            // previously unqualified historical Turn by reading it here.
            let refresh = super::input_evidence_snapshot::refresh_related_input_evidence_tx(
                tx,
                scope,
                &related.into_iter().collect::<Vec<_>>(),
            )?;
            super::input_evidence_writes::merge_input_evidence_delta(&mut delta, refresh)?;
            input_deltas.push((scope.clone(), delta));
        }
        *self.retention_cursors.lock().unwrap() = next_cursors;
        Ok(ScopedRuntimeDbRetentionCommit {
            committed,
            input_deltas,
            work_deltas: Vec::new(),
            task_deltas: Vec::new(),
        })
    }

    /// Space reclamation and diagnostics are separate from canonical retention.
    /// A failure here does not undo the already returned retention commit.
    pub fn complete_retention_maintenance(
        &self,
        mut report: RuntimeDbRetentionReport,
    ) -> Result<RuntimeDbRetentionReport> {
        if report.dry_run || !report.enabled {
            return Ok(report);
        }
        let connection = self.connection()?;
        if incremental_vacuum(&connection, report.policy.incremental_vacuum_pages)? {
            report.incremental_vacuum_ran = true;
        }
        let stats = database_page_stats(&connection)?;
        report.page_count_after = stats.page_count;
        report.freelist_pages_after = stats.freelist_pages;
        report.elapsed_ms = elapsed_ms_since(report.started_at);
        persist_last_report(self, &report)?;
        Ok(report)
    }

    pub fn compact_offline(
        db_path: &Path,
        migration_lock_path: &Path,
        maintenance_lock_path: &Path,
    ) -> Result<RuntimeDbCompactReport> {
        let started_at = Utc::now();
        let started = Instant::now();
        let _maintenance_lock = RuntimeDbLock::try_lock(maintenance_lock_path)
            .context("runtime database compact requires the daemon to be stopped")?;
        let db = RuntimeDb::open_for_cli(db_path, migration_lock_path)?;
        let connection = db.connection()?;
        compact_database(db_path, &connection, started_at, started)
    }

    pub fn run_wal_checkpoint_pass(&self) -> Result<RuntimeDbWalCheckpointReport> {
        self.flush_usage_attempts()?;
        let mut report = checkpoint_wal(self.path(), || self.connection())?;
        let reader_snapshot = self.active_reader_lease_snapshot();
        report.active_reader_leases = reader_snapshot.active_leases;
        report.oldest_active_reader_lease_ms = reader_snapshot.oldest_active_lease_ms();
        Ok(report)
    }
}

fn bounded_table_count(
    connection: &Connection,
    table: &'static str,
    bounded: bool,
    limit: usize,
) -> Result<u64> {
    if !bounded {
        connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .map_err(Into::into)
    } else {
        let cap = i64::try_from(limit).unwrap_or(i64::MAX);
        connection
            .query_row(
                &format!("SELECT COUNT(*) FROM (SELECT 1 FROM {table} LIMIT ?1)"),
                [cap],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }
}

fn retention_affected_input_scopes_tx(
    tx: &Transaction<'_>,
    policy: &RuntimeDbRetentionPolicy,
    now: DateTime<Utc>,
    cursors: &RetentionScanCursors,
) -> Result<Vec<InputEvidenceScope>> {
    let roots = collect_strong_roots(tx)?;
    let mut tool_results_lookup = ToolResultsRootLookup::default();
    let planned_transcript = select_evidence_deletions(
        tx,
        "transcript_entries",
        now - retention_days(policy.transcript_entries_days)?,
        policy.transcript_entries_min_rows,
        &roots,
        false,
        true,
        cursors.transcript_cursor.as_ref(),
        &mut tool_results_lookup,
    )?;
    let planned_tools = select_evidence_deletions(
        tx,
        "tool_executions",
        now - retention_days(policy.tool_executions_days)?,
        policy.tool_executions_min_rows,
        &roots,
        true,
        true,
        cursors.tool_cursor.as_ref(),
        &mut tool_results_lookup,
    )?;
    let mut agents = BTreeSet::new();
    agents.extend(
        planned_transcript
            .deletions
            .iter()
            .map(|row| row.agent_id.clone()),
    );
    agents.extend(
        planned_tools
            .deletions
            .iter()
            .map(|row| row.agent_id.clone()),
    );
    super::input_evidence_writes::current_input_evidence_scopes_tx(tx, &agents)
}

fn build_retention_report(
    connection: &Connection,
    policy: &RuntimeDbRetentionPolicy,
    now: DateTime<Utc>,
    dry_run: bool,
    delete_tx: Option<&Transaction<'_>>,
) -> Result<RuntimeDbRetentionReport> {
    Ok(build_retention_commit(connection, policy, now, dry_run, delete_tx, None)?.report)
}

/// Source kinds backed by the given evidence table, derived from the single
/// source-kind registry so retention coverage cannot drift from the activity
/// projection.
fn source_kinds_for_evidence_table(table: &str) -> Vec<&'static str> {
    ConversationSourceKind::ALL
        .iter()
        .filter(|kind| kind.evidence_table() == table)
        .map(|kind| kind.as_str())
        .collect()
}

fn build_retention_commit(
    connection: &Connection,
    policy: &RuntimeDbRetentionPolicy,
    now: DateTime<Utc>,
    dry_run: bool,
    delete_tx: Option<&Transaction<'_>>,
    input_removals: Option<&mut Vec<CommittedEvidenceRemoval>>,
) -> Result<RuntimeDbRetentionCommit> {
    let default_cursors = RetentionScanCursors::default();
    Ok(build_retention_commit_with_cursors(
        connection,
        policy,
        now,
        dry_run,
        delete_tx,
        &default_cursors,
        input_removals,
    )?
    .0)
}

fn build_retention_commit_with_cursors(
    connection: &Connection,
    policy: &RuntimeDbRetentionPolicy,
    now: DateTime<Utc>,
    dry_run: bool,
    delete_tx: Option<&Transaction<'_>>,
    cursors: &RetentionScanCursors,
    input_removals: Option<&mut Vec<CommittedEvidenceRemoval>>,
) -> Result<(RuntimeDbRetentionCommit, RetentionScanCursors)> {
    let started = Instant::now();
    let roots = collect_strong_roots(connection)?;
    let mut tool_results_lookup = ToolResultsRootLookup::default();
    let bounded = !dry_run;
    let planned_transcript = select_evidence_deletions(
        connection,
        "transcript_entries",
        now - retention_days(policy.transcript_entries_days)?,
        policy.transcript_entries_min_rows,
        &roots,
        false,
        bounded,
        if bounded {
            cursors.transcript_cursor.as_ref()
        } else {
            None
        },
        &mut tool_results_lookup,
    )?;
    let planned_tools = select_evidence_deletions(
        connection,
        "tool_executions",
        now - retention_days(policy.tool_executions_days)?,
        policy.tool_executions_min_rows,
        &roots,
        true,
        bounded,
        if bounded {
            cursors.tool_cursor.as_ref()
        } else {
            None
        },
        &mut tool_results_lookup,
    )?;
    finish_retention_commit_with_planned_evidence(
        connection,
        policy,
        now,
        started,
        &roots,
        planned_transcript,
        planned_tools,
        dry_run,
        delete_tx,
        cursors,
        input_removals,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_retention_commit_with_planned_evidence(
    connection: &Connection,
    policy: &RuntimeDbRetentionPolicy,
    now: DateTime<Utc>,
    started: Instant,
    roots: &StrongRoots,
    mut planned_transcript: PlannedEvidenceTable,
    mut planned_tools: PlannedEvidenceTable,
    dry_run: bool,
    delete_tx: Option<&Transaction<'_>>,
    cursors: &RetentionScanCursors,
    mut input_removals: Option<&mut Vec<CommittedEvidenceRemoval>>,
) -> Result<(RuntimeDbRetentionCommit, RetentionScanCursors)> {
    let stats = database_page_stats(connection)?;
    let mut next_cursors = cursors.clone();
    next_cursors.transcript_cursor = planned_transcript.next_cursor.take();
    next_cursors.tool_cursor = planned_tools.next_cursor.take();

    let mut audit_watermarks = Vec::new();
    let mut removed_transcript_entries = Vec::new();
    let mut removed_tool_executions = Vec::new();
    let (audit_events, audit_scopes_observed, audit_scopes_skipped, next_audit_cursor) =
        plan_audit_events(
            connection,
            delete_tx,
            now - retention_days(policy.audit_events_days)?,
            policy.audit_events_min_rows_per_scope,
            dry_run,
            cursors.audit_scope_after.as_ref(),
            &mut audit_watermarks,
        )?;
    next_cursors.audit_scope_after = next_audit_cursor;

    let transcript_entries = execute_evidence_deletions(
        delete_tx,
        "transcript_entries",
        planned_transcript,
        dry_run,
        false,
        &mut removed_transcript_entries,
        input_removals.as_deref_mut(),
    )?;
    let tool_executions = execute_evidence_deletions(
        delete_tx,
        "tool_executions",
        planned_tools,
        dry_run,
        true,
        &mut removed_tool_executions,
        input_removals,
    )?;
    let usage_attempts = plan_usage_attempts(
        connection,
        delete_tx,
        now - retention_days(policy.usage_attempts_days)?,
        policy.usage_attempts_min_rows,
        dry_run,
    )?;
    let (input_mutation_receipts, next_receipts_rowid) = plan_input_mutation_receipts(
        connection,
        delete_tx,
        now - retention_days(policy.audit_events_days)?,
        policy.audit_events_min_rows_per_scope,
        dry_run,
        cursors.receipts_rowid,
    )?;
    next_cursors.receipts_rowid = next_receipts_rowid;

    let (model_requests, deleted_model_request_ids, next_model_requests_rowid) =
        plan_model_requests(
            connection,
            delete_tx,
            now - retention_days(policy.tool_executions_days)?,
            policy.tool_executions_min_rows,
            roots,
            dry_run,
            cursors.model_requests_rowid,
        )?;
    next_cursors.model_requests_rowid = next_model_requests_rowid;

    let (conversation_source_revisions, next_source_revisions_rowid) =
        plan_conversation_source_revisions(
            connection,
            delete_tx,
            now - retention_days(policy.transcript_entries_days)?,
            policy.transcript_entries_min_rows,
            roots,
            dry_run,
            cursors.source_revisions_rowid,
            &removed_transcript_entries,
            &removed_tool_executions,
            &deleted_model_request_ids,
        )?;
    next_cursors.source_revisions_rowid = next_source_revisions_rowid;

    let (queue_entries, next_queue_entries_rowid) = plan_queue_entries(
        connection,
        delete_tx,
        now - retention_days(policy.audit_events_days)?,
        policy.audit_events_min_rows_per_scope,
        roots,
        dry_run,
        cursors.queue_entries_rowid,
    )?;
    next_cursors.queue_entries_rowid = next_queue_entries_rowid;

    let report = RuntimeDbRetentionReport {
        dry_run,
        enabled: policy.enabled,
        started_at: now,
        elapsed_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
        policy: policy.clone(),
        audit_events,
        transcript_entries,
        tool_executions,
        usage_attempts,
        input_mutation_receipts,
        conversation_source_revisions,
        model_requests,
        queue_entries,
        audit_scopes_observed,
        audit_scopes_skipped_below_minimum_rows: audit_scopes_skipped,
        page_size: stats.page_size,
        page_count_before: stats.page_count,
        freelist_pages_before: stats.freelist_pages,
        page_count_after: stats.page_count,
        freelist_pages_after: stats.freelist_pages,
        estimated_reclaimable_bytes_before: stats.page_size.saturating_mul(stats.freelist_pages),
        incremental_vacuum_pages_requested: policy.incremental_vacuum_pages,
        incremental_vacuum_ran: false,
    };
    Ok((
        RuntimeDbRetentionCommit {
            report,
            removed_transcript_entries,
            removed_tool_executions,
            audit_watermarks,
        },
        next_cursors,
    ))
}

fn discover_audit_scopes_fast(connection: &Connection) -> Result<Vec<Option<String>>> {
    let mut scopes = Vec::new();
    let has_null_scope: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id IS NULL)",
        [],
        |row| row.get(0),
    )?;
    if has_null_scope {
        scopes.push(None);
    }
    let mut stmt = connection.prepare(
        "WITH RECURSIVE non_null_scopes(agent_id) AS (
           SELECT MIN(agent_id) FROM audit_events WHERE agent_id IS NOT NULL
           UNION ALL
           SELECT (
             SELECT MIN(a.agent_id)
             FROM audit_events a
             WHERE a.agent_id > non_null_scopes.agent_id
           )
           FROM non_null_scopes
           WHERE agent_id IS NOT NULL
         )
         SELECT agent_id FROM non_null_scopes WHERE agent_id IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        scopes.push(Some(row?));
    }
    Ok(scopes)
}

/// Returns `(floor_seq, has_excess_above_minimum_rows)` in one index seek.
fn audit_floor_and_excess(
    connection: &Connection,
    agent_id: Option<&str>,
    floor_offset: i64,
) -> Result<(Option<i64>, bool)> {
    let mut seqs = Vec::with_capacity(2);
    if let Some(agent_id) = agent_id {
        let mut stmt = connection.prepare(
            "SELECT event_seq FROM audit_events
             WHERE agent_id = ?1 ORDER BY event_seq DESC LIMIT 2 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![agent_id, floor_offset], |row| row.get::<_, i64>(0))?;
        for row in rows {
            seqs.push(row?);
        }
    } else {
        let mut stmt = connection.prepare(
            "SELECT event_seq FROM audit_events
             WHERE agent_id IS NULL ORDER BY event_seq DESC LIMIT 2 OFFSET ?1",
        )?;
        let rows = stmt.query_map([floor_offset], |row| row.get::<_, i64>(0))?;
        for row in rows {
            seqs.push(row?);
        }
    }
    Ok((seqs.first().copied(), seqs.len() >= 2))
}

fn plan_audit_events(
    connection: &Connection,
    delete_tx: Option<&Transaction<'_>>,
    cutoff: DateTime<Utc>,
    minimum_rows: usize,
    dry_run: bool,
    scope_after: Option<&Option<String>>,
    watermarks: &mut Vec<CommittedAuditRetentionWatermark>,
) -> Result<(
    RuntimeDbRetentionTableReport,
    u64,
    u64,
    Option<Option<String>>,
)> {
    let mut report = RuntimeDbRetentionTableReport::default();
    if dry_run {
        let mut statement = connection.prepare(
            "SELECT agent_id, COUNT(*) FROM audit_events GROUP BY agent_id ORDER BY agent_id",
        )?;
        let scopes = statement.query_map([], |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, u64>(1)?))
        })?;
        let mut observed_scopes = 0_u64;
        let mut skipped_scopes = 0_u64;
        for scope in scopes {
            let (agent_id, observed_rows) = scope?;
            observed_scopes += 1;
            report.observed_rows = report.observed_rows.saturating_add(observed_rows);
            if observed_rows <= minimum_rows as u64 {
                skipped_scopes += 1;
                continue;
            }
            let floor_offset = i64::try_from(minimum_rows - 1).unwrap_or(i64::MAX);
            let floor_seq = audit_floor_sequence(connection, agent_id.as_deref(), floor_offset)?;
            let age_seq = audit_age_sequence(connection, agent_id.as_deref(), cutoff)?;
            let Some(first_retained_seq) = earliest_sequence(floor_seq, age_seq) else {
                continue;
            };
            let candidates =
                audit_candidate_count(connection, agent_id.as_deref(), first_retained_seq, None)?;
            report.candidate_rows = report.candidate_rows.saturating_add(candidates);
            let planned = candidates.min(RETENTION_DELETE_BATCH_ROWS as u64);
            report.planned_delete_rows = report.planned_delete_rows.saturating_add(planned);
        }
        report.skipped_below_minimum_rows =
            observed_scopes > 0 && observed_scopes == skipped_scopes;
        return Ok((report, observed_scopes, skipped_scopes, None));
    }

    let scopes = discover_audit_scopes_fast(connection)?;
    let total_scopes = scopes.len();
    if total_scopes == 0 {
        return Ok((report, 0, 0, None));
    }
    let start_idx = scope_after
        .and_then(|cursor| scopes.iter().position(|scope| scope > cursor))
        .unwrap_or(0);
    let ordered_indices = (start_idx..total_scopes).chain(0..start_idx);

    let mut observed_scopes = 0_u64;
    let mut skipped_scopes = 0_u64;
    let mut next_scope_after = None;
    let floor_offset = i64::try_from(minimum_rows - 1).unwrap_or(i64::MAX);
    let candidate_cap = (RETENTION_DELETE_BATCH_ROWS as u64).saturating_add(1);

    for (visited, idx) in ordered_indices.enumerate() {
        let agent_id = &scopes[idx];
        observed_scopes += 1;
        let (floor_seq, has_excess) =
            audit_floor_and_excess(connection, agent_id.as_deref(), floor_offset)?;
        if !has_excess {
            skipped_scopes += 1;
            report.observed_rows = report.observed_rows.saturating_add(if floor_seq.is_some() {
                minimum_rows as u64
            } else {
                1
            });
            continue;
        }
        let age_seq = audit_age_sequence(connection, agent_id.as_deref(), cutoff)?;
        let Some(first_retained_seq) = earliest_sequence(floor_seq, age_seq) else {
            report.observed_rows = report
                .observed_rows
                .saturating_add((minimum_rows as u64).saturating_add(1));
            continue;
        };
        let candidates = audit_candidate_count(
            connection,
            agent_id.as_deref(),
            first_retained_seq,
            Some(candidate_cap),
        )?;
        report.observed_rows = report
            .observed_rows
            .saturating_add((minimum_rows as u64).saturating_add(candidates.max(1)));
        if candidates == 0 {
            continue;
        }
        if candidates >= candidate_cap {
            report.scan_truncated = true;
        }
        report.candidate_rows = report.candidate_rows.saturating_add(candidates);
        let remaining_budget =
            (RETENTION_DELETE_BATCH_ROWS as u64).saturating_sub(report.deleted_rows);
        let planned = candidates.min(remaining_budget);
        report.planned_delete_rows = report.planned_delete_rows.saturating_add(planned);
        if planned > 0 {
            let tx =
                delete_tx.ok_or_else(|| anyhow!("audit retention delete requires transaction"))?;
            let deleted =
                delete_audit_prefix(tx, agent_id.as_deref(), first_retained_seq, planned)?;
            report.deleted_rows = report.deleted_rows.saturating_add(deleted as u64);
            if deleted > 0 {
                let scope_key = audit_event_sequence_scope(agent_id.as_deref());
                let oldest_retained_seq: i64 = tx.query_row(
                    "SELECT oldest_retained_seq FROM audit_event_retention_watermarks WHERE scope_key = ?1",
                    [&scope_key],
                    |row| row.get(0),
                )?;
                watermarks.push(CommittedAuditRetentionWatermark {
                    scope_key,
                    oldest_retained_seq: u64::try_from(oldest_retained_seq)?,
                });
            }
        }
        if report.deleted_rows >= RETENTION_DELETE_BATCH_ROWS as u64 {
            if visited + 1 < total_scopes || candidates > planned {
                report.scan_truncated = true;
            }
            next_scope_after = Some(agent_id.clone());
            break;
        }
    }
    report.skipped_below_minimum_rows = observed_scopes > 0 && observed_scopes == skipped_scopes;
    Ok((report, observed_scopes, skipped_scopes, next_scope_after))
}

fn audit_floor_sequence(
    connection: &Connection,
    agent_id: Option<&str>,
    floor_offset: i64,
) -> Result<Option<i64>> {
    if let Some(agent_id) = agent_id {
        connection
            .query_row(
                "SELECT event_seq FROM audit_events
                 WHERE agent_id = ?1 ORDER BY event_seq DESC LIMIT 1 OFFSET ?2",
                params![agent_id, floor_offset],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    } else {
        connection
            .query_row(
                "SELECT event_seq FROM audit_events
                 WHERE agent_id IS NULL ORDER BY event_seq DESC LIMIT 1 OFFSET ?1",
                [floor_offset],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }
}

fn audit_age_sequence(
    connection: &Connection,
    agent_id: Option<&str>,
    cutoff: DateTime<Utc>,
) -> Result<Option<i64>> {
    let cutoff = timestamp(cutoff);
    if let Some(agent_id) = agent_id {
        connection
            .query_row(
                "SELECT MIN(event_seq) FROM audit_events
                 WHERE agent_id = ?1 AND created_at >= ?2",
                params![agent_id, cutoff],
                |row| row.get(0),
            )
            .map_err(Into::into)
    } else {
        connection
            .query_row(
                "SELECT MIN(event_seq) FROM audit_events
                 WHERE agent_id IS NULL AND created_at >= ?1",
                [cutoff],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }
}

fn audit_candidate_count(
    connection: &Connection,
    agent_id: Option<&str>,
    first_retained_seq: i64,
    cap: Option<u64>,
) -> Result<u64> {
    match (agent_id, cap) {
        (Some(agent_id), None) => connection
            .query_row(
                "SELECT COUNT(*) FROM audit_events
                 WHERE agent_id = ?1 AND event_seq < ?2",
                params![agent_id, first_retained_seq],
                |row| row.get(0),
            )
            .map_err(Into::into),
        (None, None) => connection
            .query_row(
                "SELECT COUNT(*) FROM audit_events
                 WHERE agent_id IS NULL AND event_seq < ?1",
                [first_retained_seq],
                |row| row.get(0),
            )
            .map_err(Into::into),
        (Some(agent_id), Some(limit)) => connection
            .query_row(
                "SELECT COUNT(*) FROM (
                   SELECT 1 FROM audit_events
                   WHERE agent_id = ?1 AND event_seq < ?2
                   LIMIT ?3
                 )",
                params![
                    agent_id,
                    first_retained_seq,
                    i64::try_from(limit).unwrap_or(i64::MAX)
                ],
                |row| row.get(0),
            )
            .map_err(Into::into),
        (None, Some(limit)) => connection
            .query_row(
                "SELECT COUNT(*) FROM (
                   SELECT 1 FROM audit_events
                   WHERE agent_id IS NULL AND event_seq < ?1
                   LIMIT ?2
                 )",
                params![first_retained_seq, i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| row.get(0),
            )
            .map_err(Into::into),
    }
}

fn delete_audit_prefix(
    tx: &Transaction<'_>,
    agent_id: Option<&str>,
    first_retained_seq: i64,
    limit: u64,
) -> Result<usize> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let deleted_through: Option<i64> = if let Some(agent_id) = agent_id {
        tx.query_row(
            "SELECT MAX(event_seq) FROM (
               SELECT event_seq FROM audit_events
               WHERE agent_id = ?1 AND event_seq < ?2
               ORDER BY event_seq ASC LIMIT ?3
             )",
            params![agent_id, first_retained_seq, limit],
            |row| row.get(0),
        )?
    } else {
        tx.query_row(
            "SELECT MAX(event_seq) FROM (
               SELECT event_seq FROM audit_events
               WHERE agent_id IS NULL AND event_seq < ?1
               ORDER BY event_seq ASC LIMIT ?2
             )",
            params![first_retained_seq, limit],
            |row| row.get(0),
        )?
    };
    let Some(deleted_through) = deleted_through else {
        return Ok(0);
    };
    let oldest_retained_seq = deleted_through
        .checked_add(1)
        .context("audit retention watermark exceeds SQLite integer range")?;
    let deleted = if let Some(agent_id) = agent_id {
        super::current_read_writes::record_event_prefix_pruning(tx, agent_id, deleted_through)?;
        tx.execute(
            "DELETE FROM audit_events
             WHERE agent_id = ?1 AND event_seq <= ?2",
            params![agent_id, deleted_through],
        )?
    } else {
        tx.execute(
            "DELETE FROM audit_events
             WHERE agent_id IS NULL AND event_seq <= ?1",
            [deleted_through],
        )?
    };
    if deleted > 0 {
        let scope_key = audit_event_sequence_scope(agent_id);
        tx.execute(
            "INSERT INTO audit_event_retention_watermarks (scope_key, oldest_retained_seq)
             VALUES (?1, ?2)
             ON CONFLICT(scope_key) DO UPDATE SET
               oldest_retained_seq = MAX(
                 audit_event_retention_watermarks.oldest_retained_seq,
                 excluded.oldest_retained_seq
               )",
            params![scope_key, oldest_retained_seq],
        )?;
    }
    Ok(deleted)
}

/// Plan and apply age-based retention for the attempt-level usage ledger.
///
/// The ledger is append-only runtime state with no strong roots: rows are
/// protected only by `usage_attempts_min_rows`, so a configured minimum keeps
/// older billing baselines even when they are outside the age window.
fn plan_usage_attempts(
    connection: &Connection,
    delete_tx: Option<&Transaction<'_>>,
    cutoff: DateTime<Utc>,
    minimum_rows: usize,
    dry_run: bool,
) -> Result<RuntimeDbRetentionTableReport> {
    let mut report = RuntimeDbRetentionTableReport::default();
    report.observed_rows = bounded_table_count(
        connection,
        "usage_attempts",
        !dry_run,
        minimum_rows.saturating_add(RETENTION_DELETE_BATCH_ROWS),
    )?;
    if report.observed_rows <= minimum_rows as u64 {
        report.skipped_below_minimum_rows = true;
        return Ok(report);
    }
    let cutoff_day = cutoff.format("%Y-%m-%d").to_string();
    let cutoff_ts = timestamp(cutoff);
    report.candidate_rows = if dry_run {
        connection.query_row(
            "SELECT COUNT(*) FROM usage_attempts WHERE day <= ?1 AND started_at < ?2",
            params![&cutoff_day, &cutoff_ts],
            |row| row.get(0),
        )?
    } else {
        let cap = (RETENTION_DELETE_BATCH_ROWS as i64).saturating_add(1);
        let counted: u64 = connection.query_row(
            "SELECT COUNT(*) FROM (
               SELECT 1 FROM usage_attempts
               WHERE day <= ?1 AND started_at < ?2
               LIMIT ?3
             )",
            params![&cutoff_day, &cutoff_ts, cap],
            |row| row.get(0),
        )?;
        if counted > RETENTION_DELETE_BATCH_ROWS as u64 {
            report.scan_truncated = true;
        }
        counted
    };
    let removable_capacity = report.observed_rows.saturating_sub(minimum_rows as u64);
    let fetch_limit = (RETENTION_DELETE_BATCH_ROWS as u64)
        .min(removable_capacity)
        .min(report.candidate_rows);
    if fetch_limit == 0 {
        return Ok(report);
    }
    let mut statement = connection.prepare(
        "SELECT attempt_id FROM usage_attempts
          WHERE day <= ?1 AND started_at < ?2
          ORDER BY day ASC, started_at ASC, attempt_id ASC
          LIMIT ?3",
    )?;
    let deletions = statement
        .query_map(
            params![
                &cutoff_day,
                &cutoff_ts,
                i64::try_from(fetch_limit).unwrap_or(i64::MAX)
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    report.planned_delete_rows = deletions.len() as u64;
    if dry_run || deletions.is_empty() {
        return Ok(report);
    }
    let tx =
        delete_tx.ok_or_else(|| anyhow!("usage_attempts retention delete requires transaction"))?;
    let mut delete = tx.prepare("DELETE FROM usage_attempts WHERE attempt_id = ?1")?;
    for attempt_id in &deletions {
        let deleted = delete.execute(params![attempt_id])?;
        report.deleted_rows = report.deleted_rows.saturating_add(deleted as u64);
    }
    Ok(report)
}

fn collect_unfinished_dispatch_agents(connection: &Connection) -> Result<BTreeSet<String>> {
    let mut agents = BTreeSet::new();
    for sql in [
        "SELECT DISTINCT agent_id FROM dispatch_memory_checkpoints WHERE state != 'done'",
        "SELECT DISTINCT agent_id FROM dispatch_memory_retired_handoffs",
        "SELECT DISTINCT agent_id FROM turn_records WHERE terminal_kind IS NULL",
    ] {
        let mut stmt = connection.prepare(sql)?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            agents.insert(row?);
        }
    }
    Ok(agents)
}

fn collect_active_deletion_job_agents(connection: &Connection) -> Result<BTreeSet<String>> {
    let mut agents = BTreeSet::new();
    let mut stmt = connection
        .prepare("SELECT DISTINCT agent_id FROM agent_deletion_jobs WHERE status != 'completed'")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        agents.insert(row?);
    }
    Ok(agents)
}

fn collect_protected_receipt_nonces(connection: &Connection) -> Result<BTreeSet<String>> {
    let mut nonces = BTreeSet::new();
    let mut stmt = connection.prepare(
        "SELECT command_nonce, result_nonce,
                CASE WHEN json_valid(intent_json)
                     THEN json_extract(intent_json, '$.result.phase_nonce')
                END
         FROM task_stop_effects",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    for row in rows {
        let (command_nonce, result_nonce, phase_nonce) = row?;
        nonces.insert(command_nonce);
        if let Some(nonce) = result_nonce {
            nonces.insert(nonce);
        }
        if let Some(nonce) = phase_nonce {
            nonces.insert(nonce);
        }
    }
    Ok(nonces)
}

fn evaluate_receipt_protection<'a>(
    connection: &Connection,
    command_nonce: &str,
    scopes_json: &str,
    protected_nonces: &BTreeSet<String>,
    unfinished_agents: &BTreeSet<String>,
    active_deletion_agents: &BTreeSet<String>,
    deleting_identities: &mut BTreeMap<String, bool>,
) -> Result<Option<&'a str>> {
    let parsed_scopes: Option<Vec<String>> = serde_json::from_str::<Vec<Value>>(scopes_json)
        .ok()
        .and_then(|items| {
            items
                .into_iter()
                .map(|item| {
                    item.get("agent_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        });
    let Some(scope_agents) = parsed_scopes.filter(|agents| !agents.is_empty()) else {
        return Ok(Some("malformed_scopes"));
    };
    for agent_id in &scope_agents {
        if active_deletion_agents.contains(agent_id) {
            return Ok(Some("identity_deleting"));
        }
        let is_deleting = if let Some(cached) = deleting_identities.get(agent_id) {
            *cached
        } else {
            let deleting = retention_identity_is_deleting(connection, agent_id)?;
            deleting_identities.insert(agent_id.clone(), deleting);
            deleting
        };
        if is_deleting {
            return Ok(Some("identity_deleting"));
        }
    }
    if protected_nonces.contains(command_nonce) {
        Ok(Some("task_stop_effect"))
    } else if scope_agents
        .iter()
        .any(|agent_id| unfinished_agents.contains(agent_id))
    {
        Ok(Some("unfinished_dispatch"))
    } else {
        Ok(None)
    }
}

fn plan_input_mutation_receipts(
    connection: &Connection,
    delete_tx: Option<&Transaction<'_>>,
    cutoff: DateTime<Utc>,
    minimum_rows: usize,
    dry_run: bool,
    cursor_rowid: i64,
) -> Result<(RuntimeDbRetentionTableReport, i64)> {
    let mut report = RuntimeDbRetentionTableReport::default();
    report.observed_rows = bounded_table_count(
        connection,
        "input_mutation_receipts",
        !dry_run,
        minimum_rows.saturating_add(RETENTION_DELETE_BATCH_ROWS),
    )?;
    if report.observed_rows <= minimum_rows as u64 {
        report.skipped_below_minimum_rows = true;
        return Ok((report, 0));
    }
    let removable_capacity = report.observed_rows.saturating_sub(minimum_rows as u64);
    let max_deletions = RETENTION_DELETE_BATCH_ROWS.min(removable_capacity as usize);
    let protected_nonces = collect_protected_receipt_nonces(connection)?;
    let unfinished_agents = collect_unfinished_dispatch_agents(connection)?;
    let active_deletion_agents = collect_active_deletion_job_agents(connection)?;
    let mut deleting_identities = BTreeMap::new();
    let mut deletions = Vec::new();
    let mut next_rowid = 0_i64;

    if dry_run {
        let mut stmt = connection.prepare(
            "SELECT command_nonce, scopes_json
             FROM input_mutation_receipts
             WHERE committed_at < ?1
             ORDER BY committed_at ASC, command_nonce ASC",
        )?;
        let rows = stmt.query_map(params![timestamp(cutoff)], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (command_nonce, scopes_json) = row?;
            report.candidate_rows = report.candidate_rows.saturating_add(1);
            if let Some(reason) = evaluate_receipt_protection(
                connection,
                &command_nonce,
                &scopes_json,
                &protected_nonces,
                &unfinished_agents,
                &active_deletion_agents,
                &mut deleting_identities,
            )? {
                report.protected_rows = report.protected_rows.saturating_add(1);
                *report.protection_reasons.entry(reason.into()).or_default() += 1;
            } else if deletions.len() < max_deletions {
                deletions.push(command_nonce);
            }
        }
    } else {
        let cutoff_ts = timestamp(cutoff);
        let wrap_horizon_ts = timestamp(cutoff + Duration::hours(1));
        let mut stmt = connection.prepare(
            "SELECT rowid, command_nonce, scopes_json, committed_at
             FROM input_mutation_receipts
             WHERE rowid > ?1
             ORDER BY rowid ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![cursor_rowid, RETENTION_SCAN_BUDGET_ROWS as i64],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?;
        let mut fetched = 0_usize;
        let mut last_rowid = cursor_rowid;
        let mut stopped_at_batch_cap = false;
        let mut all_beyond_horizon = true;
        for row in rows {
            let (rowid, command_nonce, scopes_json, committed_at) = row?;
            fetched += 1;
            last_rowid = rowid;
            if committed_at < wrap_horizon_ts {
                all_beyond_horizon = false;
            }
            if committed_at >= cutoff_ts {
                continue;
            }
            report.candidate_rows = report.candidate_rows.saturating_add(1);
            if let Some(reason) = evaluate_receipt_protection(
                connection,
                &command_nonce,
                &scopes_json,
                &protected_nonces,
                &unfinished_agents,
                &active_deletion_agents,
                &mut deleting_identities,
            )? {
                report.protected_rows = report.protected_rows.saturating_add(1);
                *report.protection_reasons.entry(reason.into()).or_default() += 1;
            } else {
                if deletions.len() < max_deletions {
                    deletions.push(command_nonce);
                }
                if deletions.len() >= RETENTION_DELETE_BATCH_ROWS {
                    stopped_at_batch_cap = true;
                    break;
                }
            }
        }
        if stopped_at_batch_cap {
            report.scan_truncated = true;
            next_rowid = last_rowid;
        } else if fetched < RETENTION_SCAN_BUDGET_ROWS
            || (fetched > 0 && report.candidate_rows == 0 && all_beyond_horizon)
        {
            next_rowid = 0;
        } else {
            report.scan_truncated = true;
            next_rowid = last_rowid;
        }
    }

    report.planned_delete_rows = deletions.len() as u64;
    if dry_run || deletions.is_empty() {
        return Ok((report, next_rowid));
    }
    let tx = delete_tx
        .ok_or_else(|| anyhow!("input_mutation_receipts retention delete requires transaction"))?;
    let mut delete_auto =
        tx.prepare("DELETE FROM dispatch_memory_auto_commands WHERE command_nonce = ?1")?;
    let mut delete_receipt =
        tx.prepare("DELETE FROM input_mutation_receipts WHERE command_nonce = ?1")?;
    for nonce in &deletions {
        delete_auto.execute(params![nonce])?;
        let deleted = delete_receipt.execute(params![nonce])?;
        report.deleted_rows = report.deleted_rows.saturating_add(deleted as u64);
    }
    Ok((report, next_rowid))
}

fn plan_model_requests(
    connection: &Connection,
    delete_tx: Option<&Transaction<'_>>,
    cutoff: DateTime<Utc>,
    minimum_rows: usize,
    roots: &StrongRoots,
    dry_run: bool,
    cursor_rowid: i64,
) -> Result<(RuntimeDbRetentionTableReport, Vec<String>, i64)> {
    let mut report = RuntimeDbRetentionTableReport::default();
    report.observed_rows = bounded_table_count(
        connection,
        "model_requests",
        !dry_run,
        minimum_rows.saturating_add(RETENTION_DELETE_BATCH_ROWS),
    )?;
    if report.observed_rows <= minimum_rows as u64 {
        report.skipped_below_minimum_rows = true;
        return Ok((report, Vec::new(), 0));
    }
    let removable_capacity = report.observed_rows.saturating_sub(minimum_rows as u64);
    let max_deletions = RETENTION_DELETE_BATCH_ROWS.min(removable_capacity as usize);
    let mut deletions = Vec::new();
    let mut deleting_identities = BTreeMap::new();
    let mut next_rowid = 0_i64;

    if dry_run {
        let mut stmt = connection.prepare(
            "SELECT evidence_id, turn_id, message_id, task_id, work_item_id, agent_id, created_at
             FROM model_requests
             WHERE created_at < ?1
             ORDER BY created_at ASC, evidence_id ASC",
        )?;
        let rows = stmt.query_map(params![timestamp(cutoff)], |row| {
            Ok(EvidenceCandidate {
                id: row.get(0)?,
                turn_id: row.get(1)?,
                message_id: row.get(2)?,
                task_id: row.get(3)?,
                work_item_id: row.get(4)?,
                agent_id: row.get(5)?,
                created_at: row.get(6)?,
                pending_command: false,
            })
        })?;
        for row in rows {
            let candidate = row?;
            report.candidate_rows = report.candidate_rows.saturating_add(1);
            let identity_deleting =
                if let Some(cached) = deleting_identities.get(&candidate.agent_id) {
                    *cached
                } else {
                    let deleting = retention_identity_is_deleting(connection, &candidate.agent_id)?;
                    deleting_identities.insert(candidate.agent_id.clone(), deleting);
                    deleting
                };
            let protection = if identity_deleting {
                Some("identity_deleting")
            } else {
                candidate_protection_reason(&candidate, roots)
            };
            if let Some(reason) = protection {
                report.protected_rows = report.protected_rows.saturating_add(1);
                *report.protection_reasons.entry(reason.into()).or_default() += 1;
            } else if deletions.len() < max_deletions {
                deletions.push((candidate.agent_id, candidate.id));
            }
        }
    } else {
        let cutoff_ts = timestamp(cutoff);
        let wrap_horizon_ts = timestamp(cutoff + Duration::hours(1));
        let mut stmt = connection.prepare(
            "SELECT rowid, evidence_id, turn_id, message_id, task_id, work_item_id, agent_id, created_at
             FROM model_requests
             WHERE rowid > ?1
             ORDER BY rowid ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![cursor_rowid, RETENTION_SCAN_BUDGET_ROWS as i64],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    EvidenceCandidate {
                        id: row.get(1)?,
                        turn_id: row.get(2)?,
                        message_id: row.get(3)?,
                        task_id: row.get(4)?,
                        work_item_id: row.get(5)?,
                        agent_id: row.get(6)?,
                        created_at: row.get(7)?,
                        pending_command: false,
                    },
                ))
            },
        )?;
        let mut fetched = 0_usize;
        let mut last_rowid = cursor_rowid;
        let mut stopped_at_batch_cap = false;
        let mut all_beyond_horizon = true;
        for row in rows {
            let (rowid, candidate) = row?;
            fetched += 1;
            last_rowid = rowid;
            if candidate.created_at < wrap_horizon_ts {
                all_beyond_horizon = false;
            }
            if candidate.created_at >= cutoff_ts {
                continue;
            }
            report.candidate_rows = report.candidate_rows.saturating_add(1);
            let identity_deleting =
                if let Some(cached) = deleting_identities.get(&candidate.agent_id) {
                    *cached
                } else {
                    let deleting = retention_identity_is_deleting(connection, &candidate.agent_id)?;
                    deleting_identities.insert(candidate.agent_id.clone(), deleting);
                    deleting
                };
            let protection = if identity_deleting {
                Some("identity_deleting")
            } else {
                candidate_protection_reason(&candidate, roots)
            };
            if let Some(reason) = protection {
                report.protected_rows = report.protected_rows.saturating_add(1);
                *report.protection_reasons.entry(reason.into()).or_default() += 1;
            } else {
                if deletions.len() < max_deletions {
                    deletions.push((candidate.agent_id, candidate.id));
                }
                if deletions.len() >= RETENTION_DELETE_BATCH_ROWS {
                    stopped_at_batch_cap = true;
                    break;
                }
            }
        }
        if stopped_at_batch_cap {
            report.scan_truncated = true;
            next_rowid = last_rowid;
        } else if fetched < RETENTION_SCAN_BUDGET_ROWS
            || (fetched > 0 && report.candidate_rows == 0 && all_beyond_horizon)
        {
            next_rowid = 0;
        } else {
            report.scan_truncated = true;
            next_rowid = last_rowid;
        }
    }

    report.planned_delete_rows = deletions.len() as u64;
    if dry_run || deletions.is_empty() {
        return Ok((report, Vec::new(), next_rowid));
    }
    let tx =
        delete_tx.ok_or_else(|| anyhow!("model_requests retention delete requires transaction"))?;
    let mut delete =
        tx.prepare("DELETE FROM model_requests WHERE agent_id = ?1 AND evidence_id = ?2")?;
    let mut deleted_ids = Vec::with_capacity(deletions.len());
    for (agent_id, evidence_id) in &deletions {
        let deleted = delete.execute(params![agent_id, evidence_id])?;
        if deleted > 0 {
            deleted_ids.push(evidence_id.clone());
        }
        report.deleted_rows = report.deleted_rows.saturating_add(deleted as u64);
    }
    Ok((report, deleted_ids, next_rowid))
}

fn backing_source_exists(
    connection: &Connection,
    source_kind: &str,
    source_id: &str,
) -> Result<Option<bool>> {
    let sql = match source_kind {
        "operator" => "SELECT EXISTS(SELECT 1 FROM messages WHERE evidence_id = ?1)",
        "assistant" | "error" => {
            "SELECT EXISTS(SELECT 1 FROM transcript_entries WHERE evidence_id = ?1)"
        }
        "tool" => "SELECT EXISTS(SELECT 1 FROM tool_executions WHERE evidence_id = ?1)",
        "wait" => "SELECT EXISTS(SELECT 1 FROM wait_conditions WHERE wait_condition_id = ?1)",
        "model_request" | "model_switch" => {
            "SELECT EXISTS(SELECT 1 FROM model_requests WHERE evidence_id = ?1)"
        }
        _ => return Ok(None),
    };
    connection
        .query_row(sql, [source_id], |row| row.get::<_, bool>(0))
        .map(Some)
        .map_err(Into::into)
}

fn turn_retention_gap_witness<'a>(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
    cache: &'a mut BTreeMap<(String, String), Option<(String, String)>>,
) -> Result<&'a Option<(String, String)>> {
    let key = (agent_id.to_owned(), turn_id.to_owned());
    if !cache.contains_key(&key) {
        let turn_exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2)",
            params![agent_id, turn_id],
            |row| row.get(0),
        )?;
        let witness = if !turn_exists {
            None
        } else {
            let mut stmt = connection.prepare(
                "SELECT source_kind, source_id
                 FROM conversation_source_revisions
                 WHERE agent_id = ?1 AND turn_id = ?2
                   AND source_kind IN ('operator', 'assistant', 'tool', 'wait', 'error', 'model_request', 'model_switch')
                 ORDER BY COALESCE(activity_seq, -1) DESC,
                          updated_at DESC,
                          source_kind DESC,
                          source_id DESC",
            )?;
            let rows = stmt.query_map(params![agent_id, turn_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut first_missing = None;
            for row in rows {
                let (sk, sid) = row?;
                if backing_source_exists(connection, &sk, &sid)? == Some(false) {
                    first_missing = Some((sk, sid));
                    break;
                }
            }
            first_missing
        };
        cache.insert(key.clone(), witness);
    }
    Ok(cache.get(&key).expect("just inserted witness"))
}

/// Prune redundant orphaned `conversation_source_revisions` rows whose backing
/// canonical evidence row has already been deleted, while keeping one witness
/// row per surviving turn so `DetailCoverageReason::RetentionGap` remains observable.
#[allow(clippy::too_many_arguments)]
fn plan_conversation_source_revisions(
    connection: &Connection,
    delete_tx: Option<&Transaction<'_>>,
    cutoff: DateTime<Utc>,
    minimum_rows: usize,
    roots: &StrongRoots,
    dry_run: bool,
    cursor_rowid: i64,
    removed_transcript_entries: &[RetainedEvidenceRemoval],
    removed_tool_executions: &[RetainedEvidenceRemoval],
    deleted_model_request_ids: &[String],
) -> Result<(RuntimeDbRetentionTableReport, i64)> {
    let mut report = RuntimeDbRetentionTableReport::default();
    report.observed_rows = bounded_table_count(
        connection,
        "conversation_source_revisions",
        !dry_run,
        minimum_rows.saturating_add(RETENTION_DELETE_BATCH_ROWS),
    )?;
    if report.observed_rows <= minimum_rows as u64 {
        report.skipped_below_minimum_rows = true;
        return Ok((report, 0));
    }
    let removable_capacity = report.observed_rows.saturating_sub(minimum_rows as u64);
    let max_deletions = RETENTION_DELETE_BATCH_ROWS.min(removable_capacity as usize);
    let mut deletions = Vec::new();
    let mut deleting_identities = BTreeMap::new();
    let mut next_rowid = 0_i64;

    if dry_run {
        let mut stmt = connection.prepare(
            "WITH missing_sources AS (
               SELECT
                 s.source_kind,
                 s.source_id,
                 s.agent_id,
                 s.turn_id,
                 s.updated_at,
                 EXISTS(
                   SELECT 1 FROM turn_records t
                   WHERE s.turn_id IS NOT NULL
                     AND t.agent_id = s.agent_id
                     AND t.turn_id = s.turn_id
                 ) AS turn_exists,
                 ROW_NUMBER() OVER (
                   PARTITION BY s.agent_id, s.turn_id
                   ORDER BY COALESCE(s.activity_seq, -1) DESC,
                            s.updated_at DESC,
                            s.source_kind DESC,
                            s.source_id DESC
                 ) AS turn_missing_rank
               FROM conversation_source_revisions AS s
               LEFT JOIN messages AS m
                 ON s.source_kind = 'operator' AND m.evidence_id = s.source_id
               LEFT JOIN transcript_entries AS tr
                 ON s.source_kind IN ('assistant', 'error') AND tr.evidence_id = s.source_id
               LEFT JOIN tool_executions AS te
                 ON s.source_kind = 'tool' AND te.evidence_id = s.source_id
               LEFT JOIN wait_conditions AS wc
                 ON s.source_kind = 'wait' AND wc.wait_condition_id = s.source_id
               LEFT JOIN model_requests AS mr
                 ON s.source_kind IN ('model_request', 'model_switch') AND mr.evidence_id = s.source_id
               WHERE s.source_kind IN ('operator', 'assistant', 'tool', 'wait', 'error', 'model_request', 'model_switch')
                 AND CASE
                   WHEN s.source_kind = 'operator' THEN m.evidence_id
                   WHEN s.source_kind IN ('assistant', 'error') THEN tr.evidence_id
                   WHEN s.source_kind = 'tool' THEN te.evidence_id
                   WHEN s.source_kind = 'wait' THEN wc.wait_condition_id
                   WHEN s.source_kind IN ('model_request', 'model_switch') THEN mr.evidence_id
                 END IS NULL
             )
             SELECT source_kind, source_id, agent_id, turn_id, turn_exists, turn_missing_rank
             FROM missing_sources
             WHERE updated_at < ?1
             ORDER BY updated_at ASC, source_kind ASC, source_id ASC",
        )?;
        let rows = stmt.query_map(params![timestamp(cutoff)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (source_kind, source_id, agent_id, turn_id, turn_exists, turn_missing_rank) = row?;
            report.candidate_rows = report.candidate_rows.saturating_add(1);
            let identity_deleting = if let Some(cached) = deleting_identities.get(&agent_id) {
                *cached
            } else {
                let deleting = retention_identity_is_deleting(connection, &agent_id)?;
                deleting_identities.insert(agent_id.clone(), deleting);
                deleting
            };
            let protection = if identity_deleting {
                Some("identity_deleting")
            } else if turn_id
                .as_ref()
                .is_some_and(|turn| roots.turn_ids.contains(turn))
            {
                Some("turn")
            } else if turn_exists && turn_missing_rank == 1 {
                Some("retention_gap_witness")
            } else {
                None
            };
            if let Some(reason) = protection {
                report.protected_rows = report.protected_rows.saturating_add(1);
                *report.protection_reasons.entry(reason.into()).or_default() += 1;
            } else if deletions.len() < max_deletions {
                deletions.push((agent_id, source_kind, source_id));
            }
        }
    } else {
        let cutoff_ts = timestamp(cutoff);
        let mut seen_rowids = BTreeSet::new();
        let mut witness_cache = BTreeMap::new();
        let mut evaluate_missing_row = |source_kind: String,
                                        source_id: String,
                                        agent_id: String,
                                        turn_id: Option<String>|
         -> Result<bool> {
            report.candidate_rows = report.candidate_rows.saturating_add(1);
            let identity_deleting = if let Some(cached) = deleting_identities.get(&agent_id) {
                *cached
            } else {
                let deleting = retention_identity_is_deleting(connection, &agent_id)?;
                deleting_identities.insert(agent_id.clone(), deleting);
                deleting
            };
            let protection = if identity_deleting {
                Some("identity_deleting")
            } else if turn_id
                .as_ref()
                .is_some_and(|turn| roots.turn_ids.contains(turn))
            {
                Some("turn")
            } else if let Some(turn) = turn_id.as_deref() {
                let witness =
                    turn_retention_gap_witness(connection, &agent_id, turn, &mut witness_cache)?;
                if witness
                    .as_ref()
                    .is_some_and(|(w_kind, w_id)| w_kind == &source_kind && w_id == &source_id)
                {
                    Some("retention_gap_witness")
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(reason) = protection {
                report.protected_rows = report.protected_rows.saturating_add(1);
                *report.protection_reasons.entry(reason.into()).or_default() += 1;
                Ok(false)
            } else {
                if deletions.len() < max_deletions {
                    deletions.push((agent_id, source_kind, source_id));
                }
                Ok(deletions.len() >= RETENTION_DELETE_BATCH_ROWS)
            }
        };

        // 1. Direct primary-key check for canonical evidence deleted in this pass.
        let mut by_pk = connection.prepare(
            "SELECT rowid, agent_id, turn_id, updated_at
             FROM conversation_source_revisions
             WHERE source_kind = ?1 AND source_id = ?2",
        )?;
        let transcript_kinds = source_kinds_for_evidence_table("transcript_entries");
        let tool_kinds = source_kinds_for_evidence_table("tool_executions");
        let model_kinds = source_kinds_for_evidence_table("model_requests");
        let mut direct_keys = Vec::new();
        for removed in removed_transcript_entries {
            for kind in &transcript_kinds {
                direct_keys.push((*kind, removed.evidence_id.as_str()));
            }
        }
        for removed in removed_tool_executions {
            for kind in &tool_kinds {
                direct_keys.push((*kind, removed.evidence_id.as_str()));
            }
        }
        for model_id in deleted_model_request_ids {
            for kind in &model_kinds {
                direct_keys.push((*kind, model_id.as_str()));
            }
        }
        let mut stopped_at_batch_cap = false;
        for (kind, source_id) in direct_keys {
            let found = by_pk
                .query_row(params![kind, source_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .optional()?;
            let Some((rowid, agent_id, turn_id, updated_at)) = found else {
                continue;
            };
            if !seen_rowids.insert(rowid) || updated_at >= cutoff_ts {
                continue;
            }
            if backing_source_exists(connection, kind, source_id)? == Some(false)
                && evaluate_missing_row(kind.to_owned(), source_id.to_owned(), agent_id, turn_id)?
            {
                stopped_at_batch_cap = true;
                break;
            }
        }

        // 2. Bounded rotating rowid sweep for pre-existing orphaned source revisions.
        if !stopped_at_batch_cap {
            let mut sweep = connection.prepare(
                "SELECT rowid, source_kind, source_id, agent_id, turn_id, updated_at
                 FROM conversation_source_revisions
                 WHERE rowid > ?1
                 ORDER BY rowid ASC
                 LIMIT ?2",
            )?;
            let rows = sweep.query_map(
                params![cursor_rowid, RETENTION_SCAN_BUDGET_ROWS as i64],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )?;
            let mut fetched = 0_usize;
            let mut last_rowid = cursor_rowid;
            for row in rows {
                let (rowid, source_kind, source_id, agent_id, turn_id, updated_at) = row?;
                fetched += 1;
                last_rowid = rowid;
                if seen_rowids.contains(&rowid) || updated_at >= cutoff_ts {
                    continue;
                }
                if backing_source_exists(connection, &source_kind, &source_id)? == Some(false)
                    && evaluate_missing_row(source_kind, source_id, agent_id, turn_id)?
                {
                    stopped_at_batch_cap = true;
                    break;
                }
            }
            if stopped_at_batch_cap {
                report.scan_truncated = true;
                next_rowid = last_rowid;
            } else if fetched < RETENTION_SCAN_BUDGET_ROWS {
                next_rowid = 0;
            } else {
                report.scan_truncated = true;
                next_rowid = last_rowid;
            }
        } else {
            report.scan_truncated = true;
            next_rowid = cursor_rowid;
        }
    }

    report.planned_delete_rows = deletions.len() as u64;
    if dry_run || deletions.is_empty() {
        return Ok((report, next_rowid));
    }
    let tx = delete_tx.ok_or_else(|| {
        anyhow!("conversation_source_revisions retention delete requires transaction")
    })?;
    let mut delete = tx.prepare(
        "DELETE FROM conversation_source_revisions
         WHERE agent_id = ?1 AND source_kind = ?2 AND source_id = ?3",
    )?;
    for (agent_id, source_kind, source_id) in &deletions {
        let deleted = delete.execute(params![agent_id, source_kind, source_id])?;
        report.deleted_rows = report.deleted_rows.saturating_add(deleted as u64);
    }
    Ok((report, next_rowid))
}

fn collect_unsettled_settlement_protections(
    connection: &Connection,
) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    let mut agents = BTreeSet::new();
    let mut messages = BTreeSet::new();
    let mut stmt = connection.prepare(
        "SELECT s.agent_id,
                s.message_id,
                CASE WHEN json_valid(s.payload_json)
                     THEN json_extract(s.payload_json, '$.reply_message_id')
                END,
                CASE WHEN m.payload_json IS NOT NULL AND json_valid(m.payload_json)
                     THEN json_extract(m.payload_json, '$.body.reply_message_id')
                END
         FROM task_result_settlements s
         LEFT JOIN messages m ON m.evidence_id = s.message_id
         WHERE s.state != 'settled'",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?;
    for row in rows {
        let (agent_id, message_id, settlement_reply, body_reply) = row?;
        agents.insert(agent_id);
        messages.insert(message_id);
        if let Some(reply_id) = settlement_reply {
            messages.insert(reply_id);
        }
        if let Some(reply_id) = body_reply {
            messages.insert(reply_id);
        }
    }
    Ok((agents, messages))
}

fn plan_queue_entries(
    connection: &Connection,
    delete_tx: Option<&Transaction<'_>>,
    cutoff: DateTime<Utc>,
    minimum_rows: usize,
    roots: &StrongRoots,
    dry_run: bool,
    cursor_rowid: i64,
) -> Result<(RuntimeDbRetentionTableReport, i64)> {
    let mut report = RuntimeDbRetentionTableReport::default();
    report.observed_rows = bounded_table_count(
        connection,
        "queue_entries",
        !dry_run,
        minimum_rows.saturating_add(RETENTION_DELETE_BATCH_ROWS),
    )?;
    if report.observed_rows <= minimum_rows as u64 {
        report.skipped_below_minimum_rows = true;
        return Ok((report, 0));
    }
    let removable_capacity = report.observed_rows.saturating_sub(minimum_rows as u64);
    let max_deletions = RETENTION_DELETE_BATCH_ROWS.min(removable_capacity as usize);
    let unfinished_agents = collect_unfinished_dispatch_agents(connection)?;
    let active_deletion_agents = collect_active_deletion_job_agents(connection)?;
    let (unsettled_agents, unsettled_messages) =
        collect_unsettled_settlement_protections(connection)?;
    let mut deleting_identities = BTreeMap::new();
    let mut deletions = Vec::new();
    let mut next_rowid = 0_i64;

    if dry_run {
        let mut stmt = connection.prepare(
            "SELECT
               q.message_id,
               q.agent_id,
               q.identity_incarnation,
               (SELECT a.turn_id FROM conversation_input_assignments a
                WHERE a.agent_id = q.agent_id AND a.message_id = q.message_id
                LIMIT 1),
               EXISTS(
                 SELECT 1 FROM execution_protocol_attempts ep
                 WHERE ep.agent_id = q.agent_id
                   AND ((json_valid(ep.payload_json)
                         AND json_extract(ep.payload_json, '$.source_message_id') = q.message_id)
                        OR instr(ep.source_identity_json, q.message_id) > 0)
               )
             FROM queue_entries q
             WHERE q.status IN ('processed', 'aborted', 'dropped')
               AND q.updated_at < ?1
             ORDER BY q.updated_at ASC, q.message_id ASC",
        )?;
        let rows = stmt.query_map(params![timestamp(cutoff)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<u64>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })?;
        for row in rows {
            let (message_id, agent_id, incarnation, assigned_turn_id, referenced_by_attempt) = row?;
            report.candidate_rows = report.candidate_rows.saturating_add(1);
            let identity_deleting = if active_deletion_agents.contains(&agent_id) {
                true
            } else if let Some(cached) = deleting_identities.get(&agent_id) {
                *cached
            } else {
                let deleting = retention_identity_is_deleting(connection, &agent_id)?;
                deleting_identities.insert(agent_id.clone(), deleting);
                deleting
            };
            let protection = if identity_deleting {
                Some("identity_deleting")
            } else if roots.message_ids.contains(&message_id) {
                Some("message")
            } else if assigned_turn_id
                .as_ref()
                .is_some_and(|turn_id| roots.turn_ids.contains(turn_id))
            {
                Some("turn")
            } else if unfinished_agents.contains(&agent_id) {
                Some("unfinished_dispatch")
            } else if unsettled_agents.contains(&agent_id)
                || unsettled_messages.contains(&message_id)
            {
                Some("unsettled_task_result")
            } else if referenced_by_attempt {
                Some("execution_attempt")
            } else {
                None
            };
            if let Some(reason) = protection {
                report.protected_rows = report.protected_rows.saturating_add(1);
                *report.protection_reasons.entry(reason.into()).or_default() += 1;
            } else if deletions.len() < max_deletions {
                deletions.push((agent_id, incarnation, message_id));
            }
        }
    } else {
        let cutoff_ts = timestamp(cutoff);
        let mut stmt = connection.prepare(
            "SELECT q.rowid, q.message_id, q.agent_id, q.identity_incarnation, q.status, q.updated_at
             FROM queue_entries q
             WHERE q.rowid > ?1
             ORDER BY q.rowid ASC
             LIMIT ?2",
        )?;
        let mut lookup_assigned_turn = connection.prepare(
            "SELECT a.turn_id FROM conversation_input_assignments a
             WHERE a.agent_id = ?1 AND a.message_id = ?2
             LIMIT 1",
        )?;
        let mut lookup_attempt_ref = connection.prepare(
            "SELECT EXISTS(
               SELECT 1 FROM execution_protocol_attempts ep
               WHERE ep.agent_id = ?1
                 AND ((json_valid(ep.payload_json)
                       AND json_extract(ep.payload_json, '$.source_message_id') = ?2)
                      OR instr(ep.source_identity_json, ?2) > 0)
             )",
        )?;
        let rows = stmt.query_map(
            params![cursor_rowid, RETENTION_SCAN_BUDGET_ROWS as i64],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<u64>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )?;
        let mut fetched = 0_usize;
        let mut last_rowid = cursor_rowid;
        let mut stopped_at_batch_cap = false;
        for row in rows {
            let (rowid, message_id, agent_id, incarnation, status, updated_at) = row?;
            fetched += 1;
            last_rowid = rowid;
            if !matches!(status.as_str(), "processed" | "aborted" | "dropped")
                || updated_at >= cutoff_ts
            {
                continue;
            }
            report.candidate_rows = report.candidate_rows.saturating_add(1);
            let identity_deleting = if active_deletion_agents.contains(&agent_id) {
                true
            } else if let Some(cached) = deleting_identities.get(&agent_id) {
                *cached
            } else {
                let deleting = retention_identity_is_deleting(connection, &agent_id)?;
                deleting_identities.insert(agent_id.clone(), deleting);
                deleting
            };
            let protection = if identity_deleting {
                Some("identity_deleting")
            } else if roots.message_ids.contains(&message_id) {
                Some("message")
            } else if unfinished_agents.contains(&agent_id) {
                Some("unfinished_dispatch")
            } else if unsettled_agents.contains(&agent_id)
                || unsettled_messages.contains(&message_id)
            {
                Some("unsettled_task_result")
            } else {
                let assigned_turn_id: Option<String> = lookup_assigned_turn
                    .query_row(params![&agent_id, &message_id], |r| r.get(0))
                    .optional()?
                    .flatten();
                if assigned_turn_id
                    .as_ref()
                    .is_some_and(|turn_id| roots.turn_ids.contains(turn_id))
                {
                    Some("turn")
                } else {
                    let referenced_by_attempt: bool = lookup_attempt_ref
                        .query_row(params![&agent_id, &message_id], |r| r.get(0))?;
                    if referenced_by_attempt {
                        Some("execution_attempt")
                    } else {
                        None
                    }
                }
            };
            if let Some(reason) = protection {
                report.protected_rows = report.protected_rows.saturating_add(1);
                *report.protection_reasons.entry(reason.into()).or_default() += 1;
            } else {
                if deletions.len() < max_deletions {
                    deletions.push((agent_id, incarnation, message_id));
                }
                if deletions.len() >= RETENTION_DELETE_BATCH_ROWS {
                    stopped_at_batch_cap = true;
                    break;
                }
            }
        }
        if stopped_at_batch_cap {
            report.scan_truncated = true;
            next_rowid = last_rowid;
        } else if fetched < RETENTION_SCAN_BUDGET_ROWS {
            next_rowid = 0;
        } else {
            report.scan_truncated = true;
            next_rowid = last_rowid;
        }
    }

    report.planned_delete_rows = deletions.len() as u64;
    if dry_run || deletions.is_empty() {
        return Ok((report, next_rowid));
    }
    let tx =
        delete_tx.ok_or_else(|| anyhow!("queue_entries retention delete requires transaction"))?;
    let mut delete = tx.prepare(
        "DELETE FROM queue_entries
         WHERE agent_id = ?1
           AND message_id = ?2
           AND status IN ('processed', 'aborted', 'dropped')",
    )?;
    for (agent_id, incarnation, message_id) in &deletions {
        if let Some(identity_incarnation) = *incarnation {
            super::current_read_writes::record_queue_entry_pruning(
                tx,
                agent_id,
                identity_incarnation,
                message_id,
            )?;
        }
        let deleted = delete.execute(params![agent_id, message_id])?;
        report.deleted_rows = report.deleted_rows.saturating_add(deleted as u64);
    }
    Ok((report, next_rowid))
}

#[allow(clippy::too_many_arguments)]
fn select_evidence_deletions(
    connection: &Connection,
    table: &'static str,
    cutoff: DateTime<Utc>,
    minimum_rows: usize,
    roots: &StrongRoots,
    delete_index_sources: bool,
    bounded: bool,
    cursor: Option<&(String, String)>,
    tool_results_lookup: &mut ToolResultsRootLookup,
) -> Result<PlannedEvidenceTable> {
    let mut report = RuntimeDbRetentionTableReport::default();
    report.observed_rows = bounded_table_count(
        connection,
        table,
        bounded,
        minimum_rows.saturating_add(RETENTION_DELETE_BATCH_ROWS),
    )?;
    if report.observed_rows <= minimum_rows as u64 {
        report.skipped_below_minimum_rows = true;
        return Ok(PlannedEvidenceTable {
            report,
            deletions: Vec::new(),
            next_cursor: None,
        });
    }
    let removable_capacity = report.observed_rows.saturating_sub(minimum_rows as u64);
    let max_deletions = RETENTION_DELETE_BATCH_ROWS.min(removable_capacity as usize);
    let cutoff_ts = timestamp(cutoff);
    let candidates: Vec<EvidenceCandidate> = match (bounded, cursor) {
        (false, _) => {
            let sql = format!(
                "SELECT evidence_id, turn_id, message_id, task_id, work_item_id,
                        agent_id, created_at,
                        CASE WHEN ?2 THEN COALESCE(json_extract(payload_json,'$.status')='pending',0) ELSE 0 END
                 FROM {table}
                 WHERE created_at < ?1
                 ORDER BY created_at ASC, evidence_id ASC"
            );
            let mut statement = connection.prepare(&sql)?;
            let rows = statement.query_map(params![&cutoff_ts, delete_index_sources], |row| {
                Ok(EvidenceCandidate {
                    id: row.get(0)?,
                    turn_id: row.get(1)?,
                    message_id: row.get(2)?,
                    task_id: row.get(3)?,
                    work_item_id: row.get(4)?,
                    agent_id: row.get(5)?,
                    created_at: row.get(6)?,
                    pending_command: row.get(7)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        }
        (true, None) => {
            let sql = format!(
                "SELECT evidence_id, turn_id, message_id, task_id, work_item_id,
                        agent_id, created_at,
                        CASE WHEN ?2 THEN COALESCE(json_extract(payload_json,'$.status')='pending',0) ELSE 0 END
                 FROM {table}
                 WHERE created_at < ?1
                 ORDER BY created_at ASC, evidence_id ASC
                 LIMIT ?3"
            );
            let mut statement = connection.prepare(&sql)?;
            let rows = statement.query_map(
                params![
                    &cutoff_ts,
                    delete_index_sources,
                    RETENTION_SCAN_BUDGET_ROWS as i64
                ],
                |row| {
                    Ok(EvidenceCandidate {
                        id: row.get(0)?,
                        turn_id: row.get(1)?,
                        message_id: row.get(2)?,
                        task_id: row.get(3)?,
                        work_item_id: row.get(4)?,
                        agent_id: row.get(5)?,
                        created_at: row.get(6)?,
                        pending_command: row.get(7)?,
                    })
                },
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        }
        (true, Some((cursor_ts, cursor_id))) => {
            let sql = format!(
                "SELECT evidence_id, turn_id, message_id, task_id, work_item_id,
                        agent_id, created_at,
                        CASE WHEN ?2 THEN COALESCE(json_extract(payload_json,'$.status')='pending',0) ELSE 0 END
                 FROM {table}
                 WHERE (created_at, evidence_id) > (?3, ?4)
                   AND created_at < ?1
                 ORDER BY created_at ASC, evidence_id ASC
                 LIMIT ?5"
            );
            let mut statement = connection.prepare(&sql)?;
            let rows = statement.query_map(
                params![
                    &cutoff_ts,
                    delete_index_sources,
                    cursor_ts,
                    cursor_id,
                    RETENTION_SCAN_BUDGET_ROWS as i64
                ],
                |row| {
                    Ok(EvidenceCandidate {
                        id: row.get(0)?,
                        turn_id: row.get(1)?,
                        message_id: row.get(2)?,
                        task_id: row.get(3)?,
                        work_item_id: row.get(4)?,
                        agent_id: row.get(5)?,
                        created_at: row.get(6)?,
                        pending_command: row.get(7)?,
                    })
                },
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        }
    };

    let mut turn_bounds = BTreeMap::<(String, Option<String>), (String, String)>::new();
    if delete_index_sources {
        for candidate in &candidates {
            let key = (candidate.agent_id.clone(), candidate.turn_id.clone());
            turn_bounds
                .entry(key)
                .and_modify(|(lo, hi)| {
                    if candidate.created_at < *lo {
                        *lo = candidate.created_at.clone();
                    }
                    if candidate.created_at > *hi {
                        *hi = candidate.created_at.clone();
                    }
                })
                .or_insert_with(|| (candidate.created_at.clone(), candidate.created_at.clone()));
        }
    }

    let fetched = candidates.len();
    let mut deletions = Vec::new();
    let mut deleting_identities = BTreeMap::new();
    let mut last_seen = None;
    let mut stopped_at_batch_cap = false;

    for candidate in candidates {
        last_seen = Some((candidate.created_at.clone(), candidate.id.clone()));
        report.candidate_rows = report.candidate_rows.saturating_add(1);
        let identity_deleting = if let Some(deleting) = deleting_identities.get(&candidate.agent_id)
        {
            *deleting
        } else {
            let deleting = retention_identity_is_deleting(connection, &candidate.agent_id)?;
            deleting_identities.insert(candidate.agent_id.clone(), deleting);
            deleting
        };
        let protection = if identity_deleting {
            Some("identity_deleting")
        } else if candidate.pending_command {
            Some("pending_command")
        } else if let Some(reason) = candidate_protection_reason(&candidate, roots) {
            Some(reason)
        } else if delete_index_sources
            && tool_results_lookup.is_referenced(connection, &candidate, &turn_bounds)?
        {
            Some("source_ref")
        } else {
            None
        };
        if let Some(reason) = protection {
            report.protected_rows = report.protected_rows.saturating_add(1);
            *report.protection_reasons.entry(reason.into()).or_default() += 1;
        } else {
            if deletions.len() < max_deletions {
                deletions.push(candidate);
            }
            if bounded && deletions.len() >= RETENTION_DELETE_BATCH_ROWS {
                stopped_at_batch_cap = true;
                break;
            }
        }
    }
    report.planned_delete_rows = deletions.len() as u64;
    let next_cursor = if !bounded {
        None
    } else if stopped_at_batch_cap {
        report.scan_truncated = true;
        last_seen
    } else if fetched < RETENTION_SCAN_BUDGET_ROWS {
        None
    } else {
        report.scan_truncated = true;
        last_seen
    };
    Ok(PlannedEvidenceTable {
        report,
        deletions,
        next_cursor,
    })
}

fn execute_evidence_deletions(
    delete_tx: Option<&Transaction<'_>>,
    table: &'static str,
    planned: PlannedEvidenceTable,
    dry_run: bool,
    delete_index_sources: bool,
    removed: &mut Vec<RetainedEvidenceRemoval>,
    mut input_removals: Option<&mut Vec<CommittedEvidenceRemoval>>,
) -> Result<RuntimeDbRetentionTableReport> {
    let mut report = planned.report;
    let deletions = planned.deletions;
    if dry_run || deletions.is_empty() {
        return Ok(report);
    }
    let tx = delete_tx.ok_or_else(|| anyhow!("{table} retention delete requires transaction"))?;
    let family = if delete_index_sources {
        InputEvidenceFamily::ToolExecution
    } else {
        InputEvidenceFamily::Transcript
    };
    let mut delete = tx.prepare(&format!(
        "DELETE FROM {table} WHERE agent_id=?1 AND evidence_id=?2
         RETURNING identity_incarnation,input_evidence_revision,
                   CASE WHEN ?5 OR (?3 AND identity_incarnation IS NOT NULL) THEN payload_json END,
                   CASE WHEN ?4 THEN turn_id END"
    ))?;
    for candidate in &deletions {
        let deleted = delete
            .query_row(
                params![
                    candidate.agent_id,
                    candidate.id,
                    input_removals.is_some(),
                    family == InputEvidenceFamily::Transcript,
                    delete_index_sources
                ],
                |row| {
                    Ok((
                        row.get::<_, Option<u64>>(0)?,
                        row.get::<_, Option<u64>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((incarnation, revision, payload, related_turn_id)) = deleted else {
            continue;
        };
        // Do not publish tombstones or removals for a row retained by SQL.
        let retained: bool = tx.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM {table} WHERE agent_id = ?1 AND evidence_id = ?2)"
            ),
            params![candidate.agent_id, candidate.id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            !retained,
            "retention delete retained evidence {}",
            candidate.id
        );
        if let Some(identity_incarnation) = incarnation {
            let prune_revision = revision
                .and_then(|revision| revision.checked_add(1))
                .context("retained InputEvidence has invalid revision")?;
            tx.execute(
                "INSERT INTO input_evidence_prune_tombstones
                    (agent_id,identity_incarnation,family,record_id,prune_revision,related_turn_id)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    candidate.agent_id,
                    identity_incarnation,
                    family.as_str(),
                    candidate.id,
                    prune_revision,
                    related_turn_id
                ],
            )?;
            if let Some(removals) = input_removals.as_deref_mut() {
                let body = payload
                    .as_deref()
                    .context("retained InputEvidence is missing its body")?;
                removals.push(CommittedEvidenceRemoval {
                    scope: InputEvidenceScope {
                        agent_id: candidate.agent_id.clone(),
                        identity_incarnation,
                    },
                    key: InputEvidenceKey::new(family, &candidate.id),
                    revision: prune_revision,
                    previous_content_digest: Some(format!("{:x}", Sha256::digest(body.as_bytes()))),
                });
            }
        }
        if delete_index_sources {
            let record: ToolExecutionRecord =
                serde_json::from_str(payload.as_deref().ok_or_else(|| {
                    anyhow!("tool execution payload missing for {}", candidate.id)
                })?)?;
            insert_runtime_index_changes_tx(tx, &tool_index_delete_changes(&record))?;
        }
        let resolved_turn_id = match candidate.turn_id.clone() {
            Some(turn_id) => Some(turn_id),
            None => {
                let mut found = None;
                for kind in source_kinds_for_evidence_table(table) {
                    found = tx
                        .query_row(
                            "SELECT turn_id FROM conversation_source_revisions
                             WHERE agent_id = ?1 AND source_kind = ?2 AND source_id = ?3",
                            params![candidate.agent_id, kind, candidate.id],
                            |row| row.get::<_, Option<String>>(0),
                        )
                        .optional()?
                        .flatten();
                    if found.is_some() {
                        break;
                    }
                }
                found
            }
        };
        removed.push(RetainedEvidenceRemoval {
            agent_id: candidate.agent_id.clone(),
            evidence_id: candidate.id.clone(),
            turn_id: resolved_turn_id,
        });
        report.deleted_rows = report.deleted_rows.saturating_add(1);
    }
    Ok(report)
}

// Pending retirement may still consume this incarnation's evidence. Planning,
// owner inventory, and actual deletion all use this same transaction-local test.
fn retention_identity_is_deleting(connection: &Connection, agent_id: &str) -> Result<bool> {
    let row: Option<(String, String, String)> = connection
        .query_row(
            "SELECT agent_id, status, payload_json FROM agent_identities WHERE agent_id=?1",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((row_agent_id, status, payload)) = row else {
        return Ok(false);
    };
    let normalized: AgentRegistryStatus = serde_json::from_value(Value::String(status))?;
    let identity: AgentIdentityRecord = serde_json::from_str(&payload)?;
    anyhow::ensure!(
        row_agent_id == agent_id
            && identity.agent_id == row_agent_id
            && identity.incarnation > 0
            && identity.status == normalized,
        "retention identity projection mismatch for {agent_id}"
    );
    Ok(identity.status == AgentRegistryStatus::Deleting)
}

fn candidate_protection_reason(
    candidate: &EvidenceCandidate,
    roots: &StrongRoots,
) -> Option<&'static str> {
    if candidate
        .turn_id
        .as_ref()
        .is_some_and(|id| roots.turn_ids.contains(id))
    {
        Some("turn")
    } else if candidate
        .message_id
        .as_ref()
        .is_some_and(|id| roots.message_ids.contains(id))
    {
        Some("message")
    } else if candidate
        .task_id
        .as_ref()
        .is_some_and(|id| roots.task_ids.contains(id))
    {
        Some("task")
    } else if candidate
        .work_item_id
        .as_ref()
        .is_some_and(|id| roots.work_item_ids.contains(id))
    {
        Some("work_item")
    } else if roots.tool_execution_ids.contains(&candidate.id) {
        Some("source_ref")
    } else if roots.transcript_entry_ids.contains(&candidate.id) {
        Some("transcript_ref")
    } else {
        None
    }
}

fn collect_strong_roots(connection: &Connection) -> Result<StrongRoots> {
    let mut roots = StrongRoots::default();
    collect_turn_roots(connection, &mut roots)?;
    collect_work_item_roots(connection, &mut roots)?;
    collect_task_roots(connection, &mut roots)?;
    collect_wait_roots(connection, &mut roots)?;
    collect_queue_roots(connection, &mut roots)?;
    collect_episode_roots(connection, &mut roots)?;
    collect_brief_roots(connection, &mut roots)?;
    collect_outbox_roots(connection, &mut roots)?;
    for key in super::dispatch_memory::dispatch_memory_retention_roots_in(connection)? {
        use crate::runtime::resident_input_evidence::InputEvidenceFamily as Family;
        match key.family {
            Family::Message => {
                roots.message_ids.insert(key.id);
            }
            Family::Turn => {
                roots.turn_ids.insert(key.id);
            }
            Family::Transcript => {
                roots.transcript_entry_ids.insert(key.id);
            }
            Family::ToolExecution => {
                roots.tool_execution_ids.insert(key.id);
            }
            // Briefs/Episodes are canonical retained records; their concrete
            // content sources are already followed by their original root readers.
            Family::Brief | Family::WorkExecution | Family::Attempt | Family::Outcome => {}
        }
    }
    for source_ref in super::control_transition::control_cancellation_source_refs_in(connection)? {
        collect_source_ref(&source_ref, &mut roots);
    }
    Ok(roots)
}

fn collect_turn_roots(connection: &Connection, roots: &mut StrongRoots) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT turn_id, agent_id, (terminal_kind IS NOT NULL)
         FROM turn_records
         ORDER BY agent_id ASC, turn_index DESC, created_at DESC",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, bool>(2)?,
        ))
    })?;
    let mut completed_per_agent = BTreeMap::<String, usize>::new();
    for row in rows {
        let (turn_id, agent_id, is_terminal) = row?;
        let protect = if !is_terminal {
            true
        } else {
            let count = completed_per_agent.entry(agent_id).or_default();
            let protect = *count < RECENT_COMPLETED_TURNS_PER_AGENT;
            *count += 1;
            protect
        };
        if protect {
            roots.turn_ids.insert(turn_id);
        }
    }
    Ok(())
}

fn collect_work_item_roots(connection: &Connection, roots: &mut StrongRoots) -> Result<()> {
    let mut statement = connection.prepare("SELECT payload_json FROM work_items")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        let record: WorkItemRecord = serde_json::from_str(&row?)?;
        if record.state == crate::types::WorkItemState::Open {
            roots.work_item_ids.insert(record.id.clone());
        }
        for work_ref in record
            .work_refs
            .iter()
            .filter(|work_ref| work_ref.status == WorkItemRefStatus::Active)
        {
            if let Some(source_ref) = work_ref.source_ref.as_deref() {
                collect_source_ref(source_ref, roots);
            }
        }
    }
    Ok(())
}

fn collect_task_roots(connection: &Connection, roots: &mut StrongRoots) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT payload_json FROM tasks
         WHERE status IN ('queued', 'running', 'cancelling')",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        let record: TaskRecord = serde_json::from_str(&row?)?;
        roots.task_ids.insert(record.id);
        if let Some(message_id) = record.parent_message_id {
            roots.message_ids.insert(message_id);
        }
        if let Some(work_item_id) = record.work_item_id {
            roots.work_item_ids.insert(work_item_id);
        }
    }
    Ok(())
}

fn collect_wait_roots(connection: &Connection, roots: &mut StrongRoots) -> Result<()> {
    let mut statement =
        connection.prepare("SELECT payload_json FROM wait_conditions WHERE status = 'active'")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        let record: WaitConditionRecord = serde_json::from_str(&row?)?;
        if let Some(turn_id) = record.turn_id {
            roots.turn_ids.insert(turn_id);
        }
        if let Some(work_item_id) = record.work_item_id {
            roots.work_item_ids.insert(work_item_id);
        }
        if let Some(subject_ref) = record.subject_ref.as_deref() {
            collect_source_ref(subject_ref, roots);
        }
    }
    Ok(())
}

fn collect_queue_roots(connection: &Connection, roots: &mut StrongRoots) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT DISTINCT message_id FROM queue_entries
         WHERE status NOT IN ('processed', 'aborted', 'dropped', 'quarantined')
           AND status IN ('queued', 'interrupted', 'dequeued', 'interjected')",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        roots.message_ids.insert(row?);
    }
    Ok(())
}

fn collect_episode_roots(connection: &Connection, roots: &mut StrongRoots) -> Result<()> {
    let mut statement = connection.prepare("SELECT payload_json FROM context_episode_anchors")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        let record: ContextEpisodeRecord = serde_json::from_str(&row?)?;
        roots.turn_ids.extend(record.source_turn_ids);
        for source_ref in record.source_refs {
            collect_source_ref(&source_ref, roots);
        }
    }
    Ok(())
}

fn collect_brief_roots(connection: &Connection, roots: &mut StrongRoots) -> Result<()> {
    let mut statement = connection.prepare("SELECT payload_json FROM briefs")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        let record: BriefRecord = serde_json::from_str(&row?)?;
        if let Some(entry_id) = record.content_source.transcript_entry_id() {
            roots.transcript_entry_ids.insert(entry_id.to_string());
        }
        if let Some(entry_id) = record.finalizes_assistant_round_id {
            roots.transcript_entry_ids.insert(entry_id);
        }
    }
    Ok(())
}

fn extract_tool_result_refs_from_payload(
    payload_json: &str,
    out: &mut BTreeSet<String>,
) -> Result<()> {
    let record: TranscriptEntry = serde_json::from_str(payload_json)?;
    let Ok(ToolResultData::RefsWithWrapper { refs, .. }) =
        serde_json::from_value::<ToolResultData>(record.data)
    else {
        return Ok(());
    };
    for tool_execution_id in refs
        .into_iter()
        .filter_map(|reference| reference.tool_execution_id)
    {
        out.insert(tool_execution_id);
    }
    Ok(())
}

fn shift_rfc3339_timestamp(raw: &str, delta: Duration) -> Option<String> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|parsed| timestamp(parsed.with_timezone(&Utc) + delta))
}

impl ToolResultsRootLookup {
    fn is_referenced(
        &mut self,
        connection: &Connection,
        candidate: &EvidenceCandidate,
        turn_bounds: &BTreeMap<(String, Option<String>), (String, String)>,
    ) -> Result<bool> {
        if self.global_exact.is_none() {
            let cap = (EXACT_TURNLESS_TOOL_RESULTS_SCAN_LIMIT as i64).saturating_add(1);
            let total_rows: usize = connection.query_row(
                "SELECT COUNT(*) FROM (SELECT 1 FROM transcript_entries LIMIT ?1)",
                [cap],
                |row| row.get(0),
            )?;
            if total_rows <= EXACT_TURNLESS_TOOL_RESULTS_SCAN_LIMIT {
                let mut refs = BTreeSet::new();
                let mut stmt = connection.prepare(
                    "SELECT payload_json FROM transcript_entries WHERE kind = 'tool_results'",
                )?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                for row in rows {
                    extract_tool_result_refs_from_payload(&row?, &mut refs)?;
                }
                self.global_exact = Some(Some(refs));
            } else {
                self.global_exact = Some(None);
            }
        }
        if let Some(Some(global_refs)) = &self.global_exact {
            return Ok(global_refs.contains(&candidate.id));
        }

        // 1. Deterministic recovered external-command transcript entry lookup.
        let recovered_id = format!("transcript:recovered-tool-result:{}", candidate.id);
        let has_recovered: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM transcript_entries WHERE evidence_id = ?1)",
            [&recovered_id],
            |row| row.get(0),
        )?;
        if has_recovered {
            return Ok(true);
        }

        // 2. Indexed same-turn lookup (`idx_transcript_entries_agent_turn_order`).
        if let Some(turn_id) = candidate.turn_id.as_deref() {
            let key = (candidate.agent_id.clone(), turn_id.to_owned());
            if !self.by_turn.contains_key(&key) {
                let mut refs = BTreeSet::new();
                let mut stmt = connection.prepare(
                    "SELECT payload_json FROM transcript_entries
                     WHERE agent_id = ?1 AND turn_id = ?2 AND kind = 'tool_results'",
                )?;
                let rows = stmt.query_map(params![&candidate.agent_id, turn_id], |row| {
                    row.get::<_, String>(0)
                })?;
                for row in rows {
                    extract_tool_result_refs_from_payload(&row?, &mut refs)?;
                }
                self.by_turn.insert(key.clone(), refs);
            }
            if self
                .by_turn
                .get(&key)
                .is_some_and(|refs| refs.contains(&candidate.id))
            {
                return Ok(true);
            }
        }

        // 3. Legacy turnless (`turn_id IS NULL`) `tool_results` lookup.
        if !self.turnless_by_agent.contains_key(&candidate.agent_id) {
            let cap = (EXACT_TURNLESS_TOOL_RESULTS_SCAN_LIMIT as i64).saturating_add(1);
            let turnless_count: usize = connection.query_row(
                "SELECT COUNT(*) FROM (
                   SELECT 1 FROM transcript_entries
                   WHERE agent_id = ?1 AND turn_id IS NULL
                   LIMIT ?2
                 )",
                params![&candidate.agent_id, cap],
                |row| row.get(0),
            )?;
            let exact = if turnless_count <= EXACT_TURNLESS_TOOL_RESULTS_SCAN_LIMIT {
                let mut refs = BTreeSet::new();
                let mut stmt = connection.prepare(
                    "SELECT payload_json FROM transcript_entries
                     WHERE agent_id = ?1 AND turn_id IS NULL AND kind = 'tool_results'",
                )?;
                let rows =
                    stmt.query_map(params![&candidate.agent_id], |row| row.get::<_, String>(0))?;
                for row in rows {
                    extract_tool_result_refs_from_payload(&row?, &mut refs)?;
                }
                Some(refs)
            } else {
                None
            };
            self.turnless_by_agent
                .insert(candidate.agent_id.clone(), exact);
        }
        if let Some(Some(agent_refs)) = self.turnless_by_agent.get(&candidate.agent_id) {
            return Ok(agent_refs.contains(&candidate.id));
        }

        // Large legacy agent with >2048 turnless transcript rows: bound the
        // `idx_transcript_entries_agent_turn_order(agent_id, turn_id, created_at)`
        // range seek to the turn's `[start - 5m, end + 5m]` window.
        let window_bucket = candidate.turn_id.clone().unwrap_or_else(|| {
            format!(
                "ts:{}",
                candidate.created_at.chars().take(13).collect::<String>()
            )
        });
        let window_key = (candidate.agent_id.clone(), window_bucket);
        if !self.turnless_by_window.contains_key(&window_key) {
            let (min_cand_ts, max_cand_ts) = turn_bounds
                .get(&(candidate.agent_id.clone(), candidate.turn_id.clone()))
                .cloned()
                .unwrap_or_else(|| (candidate.created_at.clone(), candidate.created_at.clone()));
            let mut lo_raw = min_cand_ts;
            let mut hi_raw = shift_rfc3339_timestamp(&max_cand_ts, Duration::days(1))
                .unwrap_or_else(|| max_cand_ts.clone());
            if let Some(turn_id) = candidate.turn_id.as_deref() {
                if let Some((turn_created, turn_completed)) = connection
                    .query_row(
                        "SELECT created_at, completed_at FROM turn_records WHERE turn_id = ?1",
                        [turn_id],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                    )
                    .optional()?
                {
                    if turn_created < lo_raw {
                        lo_raw = turn_created.clone();
                    }
                    if turn_created > hi_raw {
                        hi_raw = turn_created;
                    }
                    if let Some(completed) = turn_completed {
                        if completed > hi_raw {
                            hi_raw = completed;
                        }
                    }
                }
            }
            let mut refs = BTreeSet::new();
            if let (Some(lo), Some(hi)) = (
                shift_rfc3339_timestamp(&lo_raw, Duration::minutes(-5)),
                shift_rfc3339_timestamp(&hi_raw, Duration::minutes(5)),
            ) {
                let mut stmt = connection.prepare(
                    "SELECT payload_json FROM transcript_entries
                     WHERE agent_id = ?1
                       AND turn_id IS NULL
                       AND created_at >= ?2
                       AND created_at <= ?3
                       AND kind = 'tool_results'",
                )?;
                let rows = stmt.query_map(params![&candidate.agent_id, lo, hi], |row| {
                    row.get::<_, String>(0)
                })?;
                for row in rows {
                    extract_tool_result_refs_from_payload(&row?, &mut refs)?;
                }
            } else {
                let mut stmt = connection.prepare(
                    "SELECT payload_json FROM transcript_entries
                     WHERE agent_id = ?1 AND turn_id IS NULL AND kind = 'tool_results'",
                )?;
                let rows =
                    stmt.query_map(params![&candidate.agent_id], |row| row.get::<_, String>(0))?;
                for row in rows {
                    extract_tool_result_refs_from_payload(&row?, &mut refs)?;
                }
            }
            self.turnless_by_window.insert(window_key.clone(), refs);
        }
        Ok(self
            .turnless_by_window
            .get(&window_key)
            .is_some_and(|refs| refs.contains(&candidate.id)))
    }
}

fn collect_outbox_roots(connection: &Connection, roots: &mut StrongRoots) -> Result<()> {
    let mut statement =
        connection.prepare("SELECT source_id, source_ref FROM runtime_index_outbox")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (source_id, source_ref) = row?;
        collect_source_ref(&source_id, roots);
        collect_source_ref(&source_ref, roots);
    }
    Ok(())
}

fn collect_source_ref(source_ref: &str, roots: &mut StrongRoots) {
    if let Some(id) = source_ref.strip_prefix("turn:") {
        roots.turn_ids.insert(id.to_string());
    } else if let Some(id) = source_ref.strip_prefix("message:") {
        roots.message_ids.insert(id.to_string());
    } else if let Some(id) = source_ref.strip_prefix("task:") {
        roots.task_ids.insert(id.to_string());
    } else if let Some(id) = source_ref.strip_prefix("work_item:") {
        roots.work_item_ids.insert(id.to_string());
    } else if let Some(rest) = source_ref.strip_prefix("tool_execution:") {
        if let Some(id) = rest.split(':').next().filter(|id| !id.is_empty()) {
            roots.tool_execution_ids.insert(id.to_string());
        }
    }
}

fn tool_index_delete_changes(record: &ToolExecutionRecord) -> Vec<RuntimeIndexChange> {
    let mut changes = Vec::new();
    let mut push = |source_kind: &str, source_ref: String| {
        changes.push(RuntimeIndexChange {
            agent_id: record.agent_id.clone(),
            source_kind: source_kind.into(),
            source_id: source_ref.clone(),
            source_ref,
            operation: RuntimeIndexOperation::Delete,
            source_updated_at: record.completed_at.or(Some(record.created_at)),
            reason: "tool_execution_retention_deleted".into(),
        });
    };
    match record.tool_name.as_str() {
        crate::tool::names::EXEC_COMMAND => {
            if record.input.get("cmd").and_then(Value::as_str).is_some() {
                push(
                    "tool_command_receipt",
                    command_receipt_source_ref(&record.id, None),
                );
            }
        }
        crate::tool::names::EXEC_COMMAND_BATCH => {
            if let Some(items) = record.input.get("items").and_then(Value::as_array) {
                for (offset, item) in items.iter().enumerate() {
                    if item.get("cmd").and_then(Value::as_str).is_some() {
                        push(
                            "tool_command_receipt",
                            command_receipt_source_ref(&record.id, Some(offset + 1)),
                        );
                    }
                }
            }
        }
        _ => push(
            "tool_execution_output_preview",
            command_output_source_ref(&record.id, None, "output"),
        ),
    }
    changes
}

fn persist_last_report(db: &RuntimeDb, report: &RuntimeDbRetentionReport) -> Result<()> {
    let value = serde_json::to_string(report)?;
    let now = timestamp(Utc::now());
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES ('runtime_db_retention_last_report', ?1, ?2, ?2)
             ON CONFLICT(key) DO UPDATE SET
               value = excluded.value, updated_at = excluded.updated_at",
            params![value, now],
        )?;
        Ok(())
    })
}

fn earliest_sequence(left: Option<i64>, right: Option<i64>) -> Option<i64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn retention_days(value: u64) -> Result<Duration> {
    Ok(Duration::days(
        i64::try_from(value).context("retention days exceed chrono range")?,
    ))
}

fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn elapsed_ms_since(started_at: DateTime<Utc>) -> u64 {
    Utc::now()
        .signed_duration_since(started_at)
        .num_milliseconds()
        .max(0) as u64
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "retention/expanded_retention_tests.rs"]
mod expanded_retention_tests;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AuthorityClass, ToolExecutionStatus, TranscriptEntryKind, TurnRecord};
    use tempfile::TempDir;

    fn runtime_db() -> Result<(TempDir, RuntimeDb)> {
        let directory = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            directory.path().join("state/runtime.sqlite"),
            directory.path().join("state/runtime.lock"),
        )?;
        Ok((directory, db))
    }

    fn policy() -> RuntimeDbRetentionPolicy {
        RuntimeDbRetentionPolicy {
            enabled: true,
            audit_events_days: 30,
            transcript_entries_days: 30,
            tool_executions_days: 30,
            audit_events_min_rows_per_scope: holon_domain::MAX_EVENT_STREAM_WINDOW,
            transcript_entries_min_rows: 1,
            tool_executions_min_rows: 1,
            usage_attempts_days: 30,
            usage_attempts_min_rows: 1,
            interval_hours: 1,
            incremental_vacuum_pages: 1,
        }
    }

    fn tool(id: &str, turn_id: Option<&str>, created_at: DateTime<Utc>) -> ToolExecutionRecord {
        ToolExecutionRecord {
            id: id.into(),
            agent_id: "agent-a".into(),
            work_item_id: None,
            turn_index: 1,
            turn_id: turn_id.map(ToString::to_string),
            tool_name: "test_tool".into(),
            created_at,
            completed_at: Some(created_at),
            duration_ms: 1,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({}),
            output: serde_json::json!({"ok": true}),
            summary: id.into(),
            call_binding: None,
            invocation_surface: None,
        }
    }

    fn usage_attempt(
        id: &str,
        started_at: DateTime<Utc>,
        uncached_input_tokens: Option<u64>,
    ) -> crate::runtime_db::usage::UsageAttemptRecord {
        crate::runtime_db::usage::UsageAttemptRecord {
            attempt_id: id.into(),
            agent_id: "agent-a".into(),
            turn_id: Some("turn-a".into()),
            work_item_id: None,
            task_id: None,
            round_index: Some(0),
            attempt_index: 1,
            started_at,
            provider: "opencode-go".into(),
            endpoint: "default".into(),
            model_id: "kimi-k2".into(),
            model_ref: "opencode-go@default/kimi-k2".into(),
            transport: Some("openai_chat".into()),
            service_tier: None,
            outcome: crate::runtime_db::usage::UsageAttemptOutcome::Success,
            failure_category: None,
            token_usage: uncached_input_tokens.map(|tokens| {
                crate::runtime_db::usage::UsageTokenCounts {
                    uncached_input_tokens: tokens,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    output_tokens: 1,
                    reasoning_tokens: None,
                }
            }),
            trace_id: None,
            span_id: None,
        }
    }

    #[test]
    fn usage_attempt_retention_honors_age_window_and_row_floor() -> Result<()> {
        let (_directory, db) = runtime_db()?;
        let now = Utc::now();
        db.append_usage_attempts(&[
            usage_attempt("old-a", now - Duration::days(60), Some(10)),
            usage_attempt("old-b", now - Duration::days(60), None),
            usage_attempt("new-a", now - Duration::days(1), Some(5)),
        ])?;

        let mut disabled = policy();
        disabled.enabled = false;
        let report = db.run_retention_pass(disabled, now)?;
        assert_eq!(report.usage_attempts.observed_rows, 3);
        assert_eq!(report.usage_attempts.deleted_rows, 0);
        assert_eq!(db.usage_attempt_count(None)?, 3);

        let enabled = policy();
        let report = db.run_retention_pass(enabled.clone(), now)?;
        assert_eq!(report.usage_attempts.candidate_rows, 2);
        assert_eq!(report.usage_attempts.deleted_rows, 2);
        assert_eq!(db.usage_attempt_count(None)?, 1);

        // The row floor keeps older rows even when the age window would delete
        // them, so a configured minimum cannot be eaten by one long window.
        db.append_usage_attempts(&[
            usage_attempt("old-c", now - Duration::days(60), None),
            usage_attempt("old-d", now - Duration::days(60), None),
        ])?;
        let mut floored = enabled;
        floored.usage_attempts_min_rows = 3;
        let report = db.run_retention_pass(floored, now)?;
        assert!(report.usage_attempts.skipped_below_minimum_rows);
        assert_eq!(report.usage_attempts.deleted_rows, 0);
        assert_eq!(db.usage_attempt_count(None)?, 3);
        Ok(())
    }

    #[test]
    fn disabled_retention_reports_candidates_without_deleting() -> Result<()> {
        let (_directory, db) = runtime_db()?;
        let now = Utc::now();
        for id in ["transcript-old-a", "transcript-old-b"] {
            let mut entry = TranscriptEntry::new(
                "agent-a",
                TranscriptEntryKind::IncomingMessage,
                None,
                None,
                serde_json::json!({"text": id}),
            );
            entry.id = id.into();
            entry.created_at = now - Duration::days(60);
            db.transcript_entries().append(&entry)?;
        }
        let mut disabled = policy();
        disabled.enabled = false;

        let report = db.run_retention_pass(disabled, now)?;

        assert!(report.dry_run);
        assert!(!report.enabled);
        assert_eq!(report.transcript_entries.candidate_rows, 2);
        assert_eq!(report.transcript_entries.planned_delete_rows, 1);
        assert_eq!(report.transcript_entries.deleted_rows, 0);
        assert!(db
            .transcript_entries()
            .by_id(None, "transcript-old-a")?
            .is_some());
        assert!(db
            .transcript_entries()
            .by_id(None, "transcript-old-b")?
            .is_some());
        Ok(())
    }

    #[test]
    fn transcript_retention_requires_age_and_excess_rows() -> Result<()> {
        let (_directory, db) = runtime_db()?;
        let now = Utc::now();
        let mut old = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::IncomingMessage,
            None,
            None,
            serde_json::json!({"text": "old"}),
        );
        old.id = "transcript-old".into();
        old.created_at = now - Duration::days(60);
        let mut recent = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::IncomingMessage,
            None,
            None,
            serde_json::json!({"text": "recent"}),
        );
        recent.id = "transcript-recent".into();
        recent.created_at = now;
        db.transcript_entries().append(&old)?;
        db.transcript_entries().append(&recent)?;

        let report = db.run_retention_pass(policy(), now)?;
        assert_eq!(report.transcript_entries.candidate_rows, 1);
        assert_eq!(report.transcript_entries.deleted_rows, 1);
        assert!(db
            .transcript_entries()
            .by_id(None, "transcript-old")?
            .is_none());
        assert!(db
            .transcript_entries()
            .by_id(None, "transcript-recent")?
            .is_some());

        let second = db.run_retention_pass(policy(), now)?;
        assert!(second.transcript_entries.skipped_below_minimum_rows);
        Ok(())
    }

    #[test]
    fn transcript_retention_preserves_the_original_optional_turn_relation() -> Result<()> {
        let (_directory, db) = runtime_db()?;
        let now = Utc::now();
        for (id, turn, old) in [
            ("related", Some("historical-turn"), true),
            ("unrelated", None, true),
            ("recent", None, false),
        ] {
            let mut entry = TranscriptEntry::new(
                "agent-a",
                TranscriptEntryKind::AssistantRound,
                None,
                None,
                serde_json::json!({"text":"not retained in the tombstone"}),
            );
            entry.id = id.into();
            entry.created_at = if old { now - Duration::days(60) } else { now };
            db.transcript_entries().append(&entry)?;
            db.connection()?.execute(
                "UPDATE transcript_entries SET turn_id=?2,identity_incarnation=1,
                     input_evidence_revision=3 WHERE evidence_id=?1",
                params![id, turn],
            )?;
        }

        assert_eq!(
            db.commit_retention_pass(policy(), now)?
                .report
                .transcript_entries
                .deleted_rows,
            2
        );
        db.with_read(|connection| {
            let tombstones = connection
                .prepare(
                    "SELECT record_id,prune_revision,related_turn_id
                     FROM input_evidence_prune_tombstones
                     WHERE agent_id='agent-a' AND identity_incarnation=1 AND family='transcript'
                     ORDER BY record_id",
                )?
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, u64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(
                tombstones,
                [
                    ("related".into(), 4, Some("historical-turn".into())),
                    ("unrelated".into(), 4, None),
                ]
            );
            Ok(())
        })
    }

    #[test]
    fn audit_retention_deletes_only_the_prefix_outside_floor() -> Result<()> {
        let (_directory, db) = runtime_db()?;
        let now = Utc::now();
        let old = timestamp(now - Duration::days(60));
        db.transaction(|tx| {
            tx.execute_batch(
                "DROP TABLE IF EXISTS current_read_qualification; DROP TABLE IF EXISTS current_read_revisions;",
            )?;
            for sequence in 1..=515_i64 {
                tx.execute(
                    "INSERT INTO audit_events (
                       audit_event_id, event_seq, agent_id, kind, created_at, data_json,
                       identity_incarnation, current_read_revision
                     ) VALUES (?1, ?2, 'agent-a', 'test', ?3, '{}', 1, ?2)",
                    params![format!("audit-{sequence}"), sequence, old],
                )?;
            }
            tx.execute(
                "INSERT INTO runtime_sequences (domain, scope_key, last_value)
                 VALUES ('audit_event', 'agent:agent-a', 515)",
                [],
            )?;
            Ok(())
        })?;

        let committed = db.commit_retention_pass(policy(), now)?;
        assert_eq!(
            committed.audit_watermarks,
            vec![CommittedAuditRetentionWatermark {
                scope_key: "agent:agent-a".into(),
                oldest_retained_seq: 4,
            }]
        );
        assert!(committed.removed_transcript_entries.is_empty());
        assert!(committed.removed_tool_executions.is_empty());
        let report = db.complete_retention_maintenance(committed.report)?;
        assert_eq!(report.audit_events.candidate_rows, 3);
        assert_eq!(report.audit_events.deleted_rows, 3);
        let connection = db.connection()?;
        let sequences = connection
            .prepare(
                "SELECT event_seq FROM audit_events
                 WHERE agent_id = 'agent-a' ORDER BY event_seq",
            )?
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert_eq!(sequences.len(), holon_domain::MAX_EVENT_STREAM_WINDOW);
        assert_eq!(sequences.first().copied(), Some(4));
        assert_eq!(sequences.last().copied(), Some(515));
        let window = db.agent_event_recovery_window(Some("agent-a"))?;
        assert_eq!(window.event_head_seq, 515);
        assert_eq!(window.oldest_retained_seq, 4);
        let scope = InputEvidenceScope {
            agent_id: "agent-a".into(),
            identity_incarnation: 1,
        };
        db.transaction(|tx| {
            assert_eq!(
                super::super::current_read_writes::current_revision(tx, &scope)?,
                516
            );
            assert_eq!(
                tx.query_row(
                    "SELECT COUNT(*) FROM current_read_prune_tombstones
                     WHERE agent_id='agent-a' AND identity_incarnation=1
                       AND family='event' AND prune_revision=516",
                    [],
                    |row| row.get::<_, usize>(0),
                )?,
                3
            );
            let mut replay = crate::types::AuditEvent::legacy("test", serde_json::json!({}));
            replay.id = "audit-1".into();
            let error = super::super::evidence::append_audit_event_tx(tx, Some("agent-a"), &replay)
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("Current Event address was pruned"));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn audit_retention_watermark_stays_monotonic_after_full_prefix_and_stale_row_deletion(
    ) -> Result<()> {
        let (_directory, db) = runtime_db()?;
        db.transaction(|tx| {
            for sequence in 1..=6_i64 {
                tx.execute(
                    "INSERT INTO audit_events (
                       audit_event_id, event_seq, agent_id, kind, created_at, data_json
                     ) VALUES (?1, ?2, 'agent-a', 'test', ?3, '{}')",
                    params![format!("audit-{sequence}"), sequence, timestamp(Utc::now())],
                )?;
            }
            tx.execute(
                "INSERT INTO runtime_sequences (domain, scope_key, last_value)
                 VALUES ('audit_event', 'agent:agent-a', 6)",
                [],
            )?;

            assert_eq!(delete_audit_prefix(tx, Some("agent-a"), 7, 2)?, 2);
            let first_floor: i64 = tx.query_row(
                "SELECT oldest_retained_seq FROM audit_event_retention_watermarks
                 WHERE scope_key = 'agent:agent-a'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(first_floor, 3);

            assert_eq!(delete_audit_prefix(tx, Some("agent-a"), 7, 100)?, 4);
            tx.execute(
                "INSERT INTO audit_events (
                   audit_event_id, event_seq, agent_id, kind, created_at, data_json
                 ) VALUES ('audit-old-out-of-band', 2, 'agent-a', 'test', ?1, '{}')",
                [timestamp(Utc::now())],
            )?;
            assert_eq!(delete_audit_prefix(tx, Some("agent-a"), 7, 100)?, 1);
            Ok(())
        })?;

        let connection = db.connection()?;
        let remaining: i64 = connection.query_row(
            "SELECT COUNT(*) FROM audit_events WHERE agent_id = 'agent-a'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(remaining, 0);
        let window = db.agent_event_recovery_window(Some("agent-a"))?;
        assert_eq!(window.event_head_seq, 6);
        assert_eq!(window.oldest_retained_seq, 7);
        Ok(())
    }

    #[test]
    fn active_turn_protects_tool_and_delete_writes_index_tombstone() -> Result<()> {
        let (_directory, db) = runtime_db()?;
        let now = Utc::now();
        let old = now - Duration::days(60);
        let mut active_turn = TurnRecord::new("agent-a", "turn-active", 1);
        active_turn.created_at = old;
        db.turn_records().upsert(&active_turn)?;
        db.evidence()
            .append_tool_execution(&tool("tool-protected", Some("turn-active"), old))?;
        db.evidence()
            .append_tool_execution(&tool("tool-deleted", None, old))?;

        let report = db.run_retention_pass(policy(), now)?;
        assert_eq!(report.tool_executions.protected_rows, 1);
        assert_eq!(report.tool_executions.deleted_rows, 1);
        assert!(db
            .evidence()
            .tool_execution_by_id("agent-a", "tool-protected")?
            .is_some());
        assert!(db
            .evidence()
            .tool_execution_by_id("agent-a", "tool-deleted")?
            .is_none());
        let pending = db.runtime_index_outbox().read_after("agent-a", 0, 10)?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].operation, RuntimeIndexOperation::Delete);
        assert_eq!(pending[0].source_ref, "tool_execution:tool-deleted:output");
        Ok(())
    }

    #[test]
    fn new_database_uses_incremental_auto_vacuum() -> Result<()> {
        let (_directory, db) = runtime_db()?;
        assert_eq!(
            db.connection()?
                .pragma_query_value(None, "auto_vacuum", |row| row.get::<_, u32>(0))?,
            2
        );
        Ok(())
    }

    #[test]
    fn offline_compact_fails_while_maintenance_lock_is_held() -> Result<()> {
        let (directory, _db) = runtime_db()?;
        let db_path = directory.path().join("state/runtime.sqlite");
        let migration_lock = directory.path().join("state/runtime.lock");
        let maintenance_lock = directory.path().join("state/runtime-maintenance.lock");
        let _held = RuntimeDbLock::lock(&maintenance_lock)?;
        let error = RuntimeDb::compact_offline(&db_path, &migration_lock, &maintenance_lock)
            .expect_err("compact must fail while daemon maintenance lock is held");
        assert!(error.to_string().contains("daemon to be stopped"));
        Ok(())
    }

    #[test]
    fn retention_commit_returns_scoped_removals_before_maintenance() -> Result<()> {
        let (_directory, db) = runtime_db()?;
        let now = Utc::now();
        for (id, agent_id, old) in [
            ("old-a", "agent-a", true),
            ("old-b", "agent-b", true),
            ("recent-b", "agent-b", false),
        ] {
            let mut entry = TranscriptEntry::new(
                agent_id,
                TranscriptEntryKind::IncomingMessage,
                None,
                None,
                serde_json::json!({}),
            );
            entry.id = id.into();
            entry.created_at = if old { now - Duration::days(60) } else { now };
            db.transcript_entries().append(&entry)?;
        }
        let active_turn = TurnRecord::new("agent-a", "turn-active", 1);
        db.turn_records().upsert(&active_turn)?;
        let old = now - Duration::days(60);
        db.evidence()
            .append_tool_execution(&tool("protected", Some("turn-active"), old))?;
        db.evidence()
            .append_tool_execution(&tool("removed", None, old))?;
        let committed = db.commit_retention_pass(policy(), now)?;
        assert_eq!(
            committed.removed_transcript_entries,
            vec![
                RetainedEvidenceRemoval {
                    agent_id: "agent-a".into(),
                    evidence_id: "old-a".into(),
                    turn_id: None
                },
                RetainedEvidenceRemoval {
                    agent_id: "agent-b".into(),
                    evidence_id: "old-b".into(),
                    turn_id: None
                },
            ]
        );
        assert_eq!(
            committed.removed_tool_executions,
            vec![RetainedEvidenceRemoval {
                agent_id: "agent-a".into(),
                evidence_id: "removed".into(),
                turn_id: None,
            }]
        );
        assert_eq!(committed.report.transcript_entries.deleted_rows, 2);
        assert_eq!(committed.report.tool_executions.deleted_rows, 1);
        assert!(!committed.report.incremental_vacuum_ran);
        assert!(db
            .transcript_entries()
            .by_id(Some("agent-a"), "old-a")?
            .is_none());
        assert!(db
            .evidence()
            .tool_execution_by_id("agent-a", "protected")?
            .is_some());
        // The SQL result already exists even when later diagnostic persistence fails.
        db.connection()?.execute_batch(
            "CREATE TRIGGER fail_retention_report BEFORE INSERT ON runtime_metadata
             BEGIN SELECT RAISE(ABORT, 'diagnostic failure'); END;",
        )?;
        assert!(db.complete_retention_maintenance(committed.report).is_err());
        assert!(db
            .transcript_entries()
            .by_id(Some("agent-b"), "old-b")?
            .is_none());
        Ok(())
    }

    #[test]
    fn retention_commit_reports_no_removal_or_tombstone_when_sql_retains_tool() -> Result<()> {
        let (_directory, db) = runtime_db()?;
        let now = Utc::now();
        db.evidence()
            .append_tool_execution(&tool("old", None, now - Duration::days(60)))?;
        db.evidence()
            .append_tool_execution(&tool("recent", None, now))?;
        db.connection()?.execute_batch(
            "CREATE TRIGGER retain_tool BEFORE DELETE ON tool_executions
             BEGIN SELECT RAISE(IGNORE); END;",
        )?;
        let committed = db.commit_retention_pass(policy(), now)?;
        assert_eq!(committed.report.tool_executions.planned_delete_rows, 1);
        assert_eq!(committed.report.tool_executions.deleted_rows, 0);
        assert!(committed.removed_tool_executions.is_empty());
        assert!(db
            .evidence()
            .tool_execution_by_id("agent-a", "old")?
            .is_some());
        let tombstones: u64 = db.connection()?.query_row(
            "SELECT COUNT(*) FROM runtime_index_outbox WHERE operation = 'delete'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(tombstones, 0);
        let mut disabled = policy();
        disabled.enabled = false;
        let dry = db.commit_retention_pass(disabled, now)?;
        assert!(dry.report.dry_run);
        assert!(dry.removed_tool_executions.is_empty());
        assert!(dry.audit_watermarks.is_empty());
        Ok(())
    }
}
