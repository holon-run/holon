//! Canonical evidence rows and transaction-scoped writes.

use anyhow::{anyhow, ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, ToSql, Transaction};
use serde::Serialize;
use sha2::{Digest, Sha256};

use holon_domain::{
    AgentDeletionJob, AuditEvent, BriefContentSource, BriefKind, BriefRecord,
    DeliverySummaryRecord, ExecutionRootEntry, MessageEnvelope, ToolExecutionRecord,
    TranscriptEntry, TranscriptEntryKind, WorkspaceEntry, WorkspaceOccupancyRecord,
};

use crate::conversation::{
    assigned_turn_id_tx, RevisionWrites, SOURCE_MODEL_REQUEST, SOURCE_MODEL_SWITCH,
    SOURCE_OPERATOR, SOURCE_TOOL,
};
use crate::sequences::{
    agent_sequence_scope, allocate_runtime_sequence_tx, observe_runtime_sequence_tx,
};

#[cfg(test)]
mod tests;

pub const EVIDENCE_PREVIEW_LIMIT: usize = 2048;
pub const MESSAGE_SEQUENCE_DOMAIN: &str = "message";
pub const TRANSCRIPT_SEQUENCE_DOMAIN: &str = "transcript";

/// Evidence kind for table routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceKind {
    Message,
    TranscriptEntry,
    ToolExecution,
    ModelRequest,
    ModelResponse,
    Brief,
    DeliverySummary,
    ArtifactMetadata,
}

impl EvidenceKind {
    pub fn table_name(self) -> &'static str {
        match self {
            Self::Message => "messages",
            Self::TranscriptEntry => "transcript_entries",
            Self::ToolExecution => "tool_executions",
            Self::ModelRequest => "model_requests",
            Self::ModelResponse => "model_responses",
            Self::Brief => "briefs",
            Self::DeliverySummary => "delivery_summaries",
            Self::ArtifactMetadata => "artifact_metadata",
        }
    }
}

pub struct EvidenceQuery<'a> {
    pub agent_id: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    pub message_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub work_item_id: Option<&'a str>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRow {
    pub evidence_id: String,
    pub agent_id: String,
    pub turn_id: Option<String>,
    pub message_id: Option<String>,
    pub task_id: Option<String>,
    pub work_item_id: Option<String>,
    pub created_at: String,
    pub preview: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EvidencePayloadRow {
    pub payload_json: String,
}

/// Canonical message-to-turn link; replay may keep the source Turn as owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedTurnInputAssignment {
    pub agent_id: String,
    pub message_id: String,
    pub turn_id: String,
    pub revision: u64,
    pub assigned_at: DateTime<Utc>,
}

/// Exact final source projection read in the canonical writer transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedConversationSourceRevision {
    pub agent_id: String,
    pub source_kind: String,
    pub source_id: String,
    pub turn_id: Option<String>,
    pub revision: u64,
    pub activity_seq: Option<u64>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedConversationTurnRevision {
    pub agent_id: String,
    pub turn_id: String,
    pub revision: crate::conversation::ConversationTurnRevision,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommittedTurnRecord {
    pub record: holon_domain::TurnRecord,
    pub input_assignments: Vec<CommittedTurnInputAssignment>,
    pub revision: crate::conversation::ConversationTurnRevision,
    /// Includes unchanged input sources so replay can install exact facts idempotently.
    pub affected_source_revisions: Vec<CommittedConversationSourceRevision>,
    /// Requested Turn plus actual input assignment targets, each once by ID.
    pub affected_turn_revisions: Vec<CommittedConversationTurnRevision>,
}

pub struct EvidenceInsert<'a> {
    table: &'static str,
    evidence_id: &'a str,
    agent_id: &'a str,
    turn_id: Option<&'a str>,
    message_id: Option<&'a str>,
    task_id: Option<&'a str>,
    work_item_id: Option<&'a str>,
    created_at: DateTime<Utc>,
    kind: String,
    preview: Option<String>,
    payload_json: String,
}

#[derive(Debug, Clone, Copy)]
pub struct EvidenceWriteScope<'a> {
    pub agent_id: &'a str,
    pub identity_incarnation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopedEvidenceConflict {
    ForeignAgent,
    UnpreparedNullIncarnation,
    DifferentIncarnation,
    PrunedTombstone,
}

impl std::fmt::Display for ScopedEvidenceConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForeignAgent => write!(f, "existing evidence ID belongs to another agent"),
            Self::UnpreparedNullIncarnation => {
                write!(f, "existing evidence ID lacks incarnation ownership")
            }
            Self::DifferentIncarnation => {
                write!(f, "existing evidence ID is not owned by this incarnation")
            }
            Self::PrunedTombstone => write!(f, "scoped writer cannot reuse a pruned evidence ID"),
        }
    }
}

impl std::error::Error for ScopedEvidenceConflict {}

pub fn read_existing_row_for_write_tx(
    tx: &Transaction<'_>,
    table: &str,
    pk_col: &str,
    id: &str,
    tombstone_family: Option<&str>,
    scope: Option<EvidenceWriteScope<'_>>,
    allow_same_tx_unassigned: bool,
) -> Result<Option<String>> {
    let Some(scope) = scope else {
        return Ok(tx
            .query_row(
                &format!("SELECT payload_json FROM {table} WHERE {pk_col} = ?1"),
                [id],
                |row| row.get::<_, String>(0),
            )
            .optional()?);
    };
    let pruned_expr = match tombstone_family {
        Some(_) => {
            "EXISTS(SELECT 1 FROM input_evidence_prune_tombstones
                    WHERE agent_id = ?2 AND identity_incarnation = ?3
                      AND family = ?4 AND record_id = ?1)"
        }
        None => "0",
    };
    let row: Option<(String, Option<u64>, String, bool)> = tx
        .query_row(
            &format!(
                "SELECT agent_id, identity_incarnation, payload_json, {pruned_expr}
                 FROM {table} WHERE {pk_col} = ?1"
            ),
            params![
                id,
                scope.agent_id,
                scope.identity_incarnation,
                tombstone_family.unwrap_or(""),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((existing_agent, existing_inc, payload, is_pruned)) = row else {
        return Ok(None);
    };
    if is_pruned {
        return Err(ScopedEvidenceConflict::PrunedTombstone.into());
    }
    if existing_agent != scope.agent_id {
        return Err(ScopedEvidenceConflict::ForeignAgent.into());
    }
    match existing_inc {
        Some(inc) if inc == scope.identity_incarnation => Ok(Some(payload)),
        None if allow_same_tx_unassigned => Ok(Some(payload)),
        None => Err(ScopedEvidenceConflict::UnpreparedNullIncarnation.into()),
        Some(_) => Err(ScopedEvidenceConflict::DifferentIncarnation.into()),
    }
}

pub fn committed_evidence_record_tx<T: serde::de::DeserializeOwned>(
    tx: &Transaction<'_>,
    kind: EvidenceKind,
    agent_id: &str,
    id: &str,
) -> Result<T> {
    let payload: String = tx
        .query_row(
            &format!(
                "SELECT payload_json FROM {} WHERE agent_id = ?1 AND evidence_id = ?2",
                kind.table_name()
            ),
            params![agent_id, id],
            |row| row.get(0),
        )
        .with_context(|| {
            format!(
                "reading committed {} {id} for agent {agent_id}",
                kind.table_name()
            )
        })?;
    serde_json::from_str(&payload).context("decoding committed evidence")
}
pub fn committed_message_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    id: &str,
) -> Result<MessageEnvelope> {
    let record: MessageEnvelope =
        committed_evidence_record_tx(tx, EvidenceKind::Message, agent_id, id)?;
    let sequence: Option<i64> = tx.query_row(
        "SELECT message_seq FROM messages WHERE agent_id = ?1 AND evidence_id = ?2",
        params![agent_id, id],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        record.id == id
            && record.agent_id == agent_id
            && record.message_seq == sequence.map(u64::try_from).transpose()?,
        "committed message payload/sequence projection mismatch for {id}"
    );
    Ok(record)
}
pub fn committed_transcript_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    id: &str,
) -> Result<TranscriptEntry> {
    let record: TranscriptEntry =
        committed_evidence_record_tx(tx, EvidenceKind::TranscriptEntry, agent_id, id)?;
    let sequence: Option<i64> = tx.query_row(
        "SELECT transcript_seq FROM transcript_entries WHERE agent_id = ?1 AND evidence_id = ?2",
        params![agent_id, id],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        record.id == id
            && record.agent_id == agent_id
            && record.transcript_seq == sequence.map(u64::try_from).transpose()?,
        "committed transcript payload/sequence projection mismatch for {id}"
    );
    Ok(record)
}
pub fn committed_tool_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    id: &str,
) -> Result<ToolExecutionRecord> {
    let record: ToolExecutionRecord =
        committed_evidence_record_tx(tx, EvidenceKind::ToolExecution, agent_id, id)?;
    anyhow::ensure!(
        record.id == id && record.agent_id == agent_id,
        "committed tool scope mismatch for {id}"
    );
    Ok(record)
}
pub fn committed_brief_tx(tx: &Transaction<'_>, agent_id: &str, id: &str) -> Result<BriefRecord> {
    let record: BriefRecord = committed_evidence_record_tx(tx, EvidenceKind::Brief, agent_id, id)?;
    let event_seq: Option<i64> = tx.query_row(
        "SELECT created_event_seq FROM briefs WHERE agent_id = ?1 AND evidence_id = ?2",
        params![agent_id, id],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        record.id == id
            && record.agent_id == agent_id
            && record.created_event_seq == event_seq.map(u64::try_from).transpose()?,
        "committed brief payload/event projection mismatch for {id}"
    );
    Ok(record)
}
fn push_optional_clause(
    clauses: &mut Vec<String>,
    params: &mut Vec<String>,
    column: &str,
    value: Option<&str>,
) {
    if let Some(value) = value {
        params.push(value.to_string());
        clauses.push(format!("{column} = ?{}", params.len()));
    }
}
pub fn full_payload_json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(Into::into)
}
pub fn content_hash(payload_json: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(payload_json.as_bytes());
    format!("sha256:{:x}", hasher.finalize())
}
pub fn evidence_preview(value: &impl Serialize) -> Option<String> {
    serde_json::to_string(value)
        .ok()
        .map(|value| truncate_evidence_string(&value))
}
pub fn truncate_evidence_string(value: &str) -> String {
    let mut truncated = value.to_string();
    if truncated.len() > EVIDENCE_PREVIEW_LIMIT {
        truncate_string_in_place(&mut truncated, EVIDENCE_PREVIEW_LIMIT);
    }
    truncated
}
pub fn truncate_string_in_place(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    let boundary = value
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= max_bytes)
        .last()
        .unwrap_or(0);
    value.truncate(boundary);
}
pub fn insert_agent_deletion_job_tx(tx: &Transaction<'_>, job: &AgentDeletionJob) -> Result<()> {
    let payload_json = serde_json::to_string(job)?;
    tx.execute(
        "INSERT INTO agent_deletion_jobs (
            deletion_id, agent_id, status, phase, created_at, updated_at,
            completed_at, next_attempt_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            job.deletion_id,
            job.agent_id,
            enum_string(&job.status)?,
            enum_string(&job.phase)?,
            timestamp(job.created_at),
            timestamp(job.updated_at),
            job.completed_at.map(timestamp),
            job.next_attempt_at.map(timestamp),
            payload_json,
        ],
    )?;
    Ok(())
}
pub fn upsert_workspace_entry_tx(tx: &Transaction<'_>, record: &WorkspaceEntry) -> Result<bool> {
    let payload_json = serde_json::to_string(record)?;
    let changed = tx.execute(
        "INSERT INTO workspace_entries (
            workspace_id, workspace_alias, workspace_kind, owner_agent_id,
            workspace_anchor, repo_name, created_at, updated_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(workspace_id) DO UPDATE SET
            workspace_alias = excluded.workspace_alias,
            workspace_kind = excluded.workspace_kind,
            owner_agent_id = excluded.owner_agent_id,
            workspace_anchor = excluded.workspace_anchor,
            repo_name = excluded.repo_name,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            payload_json = excluded.payload_json
         WHERE excluded.updated_at >= workspace_entries.updated_at",
        params![
            record.workspace_id,
            record.workspace_alias,
            record.workspace_kind,
            record.owner_agent_id,
            record.workspace_anchor.display().to_string(),
            record.repo_name,
            timestamp(record.created_at),
            timestamp(record.updated_at),
            payload_json,
        ],
    )?;
    Ok(changed != 0)
}
pub fn upsert_workspace_occupancy_tx(
    tx: &Transaction<'_>,
    record: &WorkspaceOccupancyRecord,
) -> Result<()> {
    if record.released_at.is_none() {
        crate::reclamation::ensure_work_admission_tx(tx, &record.holder_agent_id)?;
        crate::reclamation::ensure_root_admission_tx(tx, &record.execution_root_id)?;
        let retiring: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM execution_root_entries
               WHERE execution_root_id = ?1
                 AND (removed_at IS NOT NULL
                   OR json_extract(payload_json, '$.worktree.removal_intent') IS NOT NULL
                   OR json_extract(payload_json, '$.worktree.last_cleanup.status') = 'removing'))",
            [&record.execution_root_id],
            |row| row.get(0),
        )?;
        ensure!(
            !retiring,
            "execution root is removed or has a pending removal"
        );
    }
    let payload_json = serde_json::to_string(record)?;
    let access_mode = enum_string(&record.access_mode)?;
    tx.execute(
        "INSERT INTO workspace_occupancies (
            occupancy_id, execution_root_id, workspace_id, holder_agent_id,
            access_mode, acquired_at, released_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(occupancy_id) DO UPDATE SET
            execution_root_id = excluded.execution_root_id,
            workspace_id = excluded.workspace_id,
            holder_agent_id = excluded.holder_agent_id,
            access_mode = excluded.access_mode,
            acquired_at = excluded.acquired_at,
            released_at = excluded.released_at,
            payload_json = excluded.payload_json
         WHERE COALESCE(excluded.released_at, '') >= COALESCE(workspace_occupancies.released_at, '')",
        params![
            record.occupancy_id,
            record.execution_root_id,
            record.workspace_id,
            record.holder_agent_id,
            access_mode,
            timestamp(record.acquired_at),
            record.released_at.map(timestamp),
            payload_json,
        ],
    )?;
    Ok(())
}
pub fn upsert_execution_root_entry_tx(
    tx: &Transaction<'_>,
    record: &ExecutionRootEntry,
) -> Result<Option<String>> {
    if record.removed_at.is_none() {
        crate::reclamation::ensure_root_admission_tx(tx, &record.execution_root_id)?;
        if let Some(worktree) = &record.worktree {
            crate::reclamation::ensure_tree_admission_for_root_tx(
                tx,
                Some(&record.execution_root_id),
                worktree,
            )?;
        }
    }
    upsert_execution_root_entry_unchecked_tx(tx, record)
}

/// Authoritative writes only: pre-fence schema backfill or deletion-job
/// state (#4770 rule 4). The deletion job records the removal
/// intent before the destructive git command. Admission fences guard new
/// users and ownership changes; the running deletion job writing its own
/// removal intent must not be fenced by itself.
pub fn upsert_execution_root_entry_unchecked_tx(
    tx: &Transaction<'_>,
    record: &ExecutionRootEntry,
) -> Result<Option<String>> {
    let existing: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT workspace_id, removed_at FROM execution_root_entries
             WHERE execution_root_id = ?1",
            [&record.execution_root_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (previous_workspace, existing_removed_at) = match existing {
        Some((workspace, removed_at)) => (Some(workspace), removed_at),
        None => (None, None),
    };
    let existing_removed_at = existing_removed_at
        .map(|value| {
            DateTime::parse_from_rfc3339(&value)
                .with_context(|| format!("parsing execution root removed_at timestamp: {value}"))
                .map(|value| value.with_timezone(&Utc))
        })
        .transpose()?;

    // Tombstones are monotonic. A normal re-registration may update metadata,
    // but it must not implicitly reactivate a removed execution root.
    let mut effective_record = record.clone();
    effective_record.removed_at = existing_removed_at.or(record.removed_at);
    let payload_json = serde_json::to_string(&effective_record)?;
    let root_kind = enum_string(&effective_record.root_kind)?;
    tx.execute(
        "INSERT INTO execution_root_entries (
            execution_root_id, workspace_id, filesystem_path, root_kind,
            created_at, removed_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(execution_root_id) DO UPDATE SET
            workspace_id = excluded.workspace_id,
            filesystem_path = excluded.filesystem_path,
            root_kind = excluded.root_kind,
            created_at = excluded.created_at,
            removed_at = excluded.removed_at,
            payload_json = excluded.payload_json",
        params![
            effective_record.execution_root_id,
            effective_record.workspace_id,
            effective_record.filesystem_path.display().to_string(),
            root_kind,
            timestamp(effective_record.created_at),
            effective_record.removed_at.map(timestamp),
            payload_json,
        ],
    )?;
    Ok(previous_workspace)
}

pub struct EvidenceWrites {
    revisions: RevisionWrites,
}

impl EvidenceWrites {
    pub const fn new(revisions: RevisionWrites) -> Self {
        Self { revisions }
    }

    pub fn insert_evidence_tx(
        &self,
        tx: &Transaction<'_>,
        evidence: EvidenceInsert<'_>,
    ) -> Result<()> {
        self.insert_evidence_in_scope_tx(tx, evidence, None)
    }

    pub fn insert_evidence_in_scope_tx(
        &self,
        tx: &Transaction<'_>,
        evidence: EvidenceInsert<'_>,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<()> {
        if evidence.table == "artifact_metadata" {
            crate::reclamation::ensure_work_admission_tx(tx, evidence.agent_id)?;
        }
        let tombstone_family = match evidence.table {
            "tool_executions" => Some("tool_execution"),
            "briefs" => Some("brief"),
            _ => None,
        };
        let existing_payload = read_existing_row_for_write_tx(
            tx,
            evidence.table,
            "evidence_id",
            evidence.evidence_id,
            tombstone_family,
            scope,
            false,
        )?;
        let changed = existing_payload.as_deref() != Some(evidence.payload_json.as_str());
        let content_hash = content_hash(&evidence.payload_json);
        match (existing_payload.is_some(), scope, tombstone_family) {
            (false, Some(scope), Some(family)) => {
                anyhow::ensure!(
                    evidence.agent_id == scope.agent_id,
                    "scoped evidence write crossed agent boundary"
                );
                let inserted = tx.execute(
                    &format!(
                        "INSERT INTO {} (
                            evidence_id, agent_id, turn_id, message_id, task_id, work_item_id,
                            created_at, kind, content_ref, content_hash, preview, payload_json
                         )
                         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12
                         WHERE NOT EXISTS (
                             SELECT 1 FROM input_evidence_prune_tombstones
                             WHERE agent_id = ?2 AND identity_incarnation = ?13
                               AND family = ?14 AND record_id = ?1
                         )",
                        evidence.table
                    ),
                    params![
                        evidence.evidence_id,
                        evidence.agent_id,
                        evidence.turn_id,
                        evidence.message_id,
                        evidence.task_id,
                        evidence.work_item_id,
                        timestamp(evidence.created_at),
                        evidence.kind,
                        Option::<String>::None,
                        content_hash,
                        evidence.preview,
                        evidence.payload_json,
                        scope.identity_incarnation,
                        family,
                    ],
                )?;
                if inserted == 0 {
                    return Err(ScopedEvidenceConflict::PrunedTombstone.into());
                }
            }
            (false, _, _) => {
                tx.execute(
                    &format!(
                        "INSERT INTO {} (
                            evidence_id, agent_id, turn_id, message_id, task_id, work_item_id,
                            created_at, kind, content_ref, content_hash, preview, payload_json
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                        evidence.table
                    ),
                    params![
                        evidence.evidence_id,
                        evidence.agent_id,
                        evidence.turn_id,
                        evidence.message_id,
                        evidence.task_id,
                        evidence.work_item_id,
                        timestamp(evidence.created_at),
                        evidence.kind,
                        Option::<String>::None,
                        content_hash,
                        evidence.preview,
                        evidence.payload_json,
                    ],
                )?;
            }
            (true, Some(scope), _) => {
                anyhow::ensure!(
                    evidence.agent_id == scope.agent_id,
                    "scoped evidence write crossed agent boundary"
                );
                if changed {
                    let updated = tx.execute(
                        &format!(
                            "UPDATE {} SET
                                turn_id = ?3,
                                message_id = ?4,
                                task_id = ?5,
                                work_item_id = ?6,
                                created_at = ?7,
                                kind = ?8,
                                content_ref = ?9,
                                content_hash = ?10,
                                preview = ?11,
                                payload_json = ?12
                             WHERE evidence_id = ?1 AND agent_id = ?2 AND identity_incarnation = ?13",
                            evidence.table
                        ),
                        params![
                            evidence.evidence_id,
                            evidence.agent_id,
                            evidence.turn_id,
                            evidence.message_id,
                            evidence.task_id,
                            evidence.work_item_id,
                            timestamp(evidence.created_at),
                            evidence.kind,
                            Option::<String>::None,
                            content_hash,
                            evidence.preview,
                            evidence.payload_json,
                            scope.identity_incarnation,
                        ],
                    )?;
                    if updated != 1 {
                        return Err(ScopedEvidenceConflict::DifferentIncarnation.into());
                    }
                }
            }
            (true, None, _) => {
                if changed {
                    tx.execute(
                        &format!(
                            "UPDATE {} SET
                                agent_id = ?2,
                                turn_id = ?3,
                                message_id = ?4,
                                task_id = ?5,
                                work_item_id = ?6,
                                created_at = ?7,
                                kind = ?8,
                                content_ref = ?9,
                                content_hash = ?10,
                                preview = ?11,
                                payload_json = ?12
                             WHERE evidence_id = ?1",
                            evidence.table
                        ),
                        params![
                            evidence.evidence_id,
                            evidence.agent_id,
                            evidence.turn_id,
                            evidence.message_id,
                            evidence.task_id,
                            evidence.work_item_id,
                            timestamp(evidence.created_at),
                            evidence.kind,
                            Option::<String>::None,
                            content_hash,
                            evidence.preview,
                            evidence.payload_json,
                        ],
                    )?;
                }
            }
        }
        if changed {
            match evidence.table {
                "tool_executions" => {
                    let _ = self.revisions.bump_source_revision_tx(
                        tx,
                        SOURCE_TOOL,
                        evidence.evidence_id,
                        evidence.agent_id,
                        evidence.turn_id,
                        evidence.created_at,
                    )?;
                    if let Some(turn_id) = evidence.turn_id {
                        let _ = self.revisions.bump_turn_revision_tx(
                            tx,
                            evidence.agent_id,
                            turn_id,
                            false,
                            true,
                            evidence.created_at,
                        )?;
                    }
                }
                "model_requests" => {
                    let source = if evidence.kind == "provider_switch" {
                        SOURCE_MODEL_SWITCH
                    } else {
                        SOURCE_MODEL_REQUEST
                    };
                    let _ = self.revisions.bump_source_revision_tx(
                        tx,
                        source,
                        evidence.evidence_id,
                        evidence.agent_id,
                        evidence.turn_id,
                        evidence.created_at,
                    )?;
                    if let Some(turn_id) = evidence.turn_id {
                        let _ = self.revisions.bump_turn_revision_tx(
                            tx,
                            evidence.agent_id,
                            turn_id,
                            false,
                            true,
                            evidence.created_at,
                        )?;
                    }
                }
                "delivery_summaries" => {
                    if let Some(turn_id) = evidence.turn_id {
                        let _ = self.revisions.settle_turn_result_tx(
                            tx,
                            evidence.agent_id,
                            turn_id,
                            evidence.created_at,
                        )?;
                    }
                }
                "briefs" => {
                    if let Some(turn_id) = evidence.turn_id {
                        let _ = self.revisions.bump_turn_revision_tx(
                            tx,
                            evidence.agent_id,
                            turn_id,
                            true,
                            false,
                            evidence.created_at,
                        )?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn insert_message_evidence_tx(
        &self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
    ) -> Result<()> {
        self.upsert_message_tx(tx, message)
    }

    fn insert_fresh_message_row_tx(
        &self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<()> {
        let payload_json = serde_json::to_string(message)?;
        let content_hash = content_hash(&payload_json);
        let kind = enum_string(&message.kind)?;
        let message_seq = message.message_seq.map(|seq| seq as i64);
        let created_at = timestamp(message.created_at);
        let preview = evidence_preview(&message.body);
        if let Some(scope) = scope {
            anyhow::ensure!(
                message.agent_id == scope.agent_id,
                "scoped message write crossed agent boundary"
            );
            let inserted = tx.execute(
                "INSERT INTO messages (
                    evidence_id, agent_id, turn_id, message_id, message_seq, task_id, work_item_id,
                    created_at, kind, content_ref, content_hash, preview, payload_json
                 )
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13
                 WHERE NOT EXISTS (
                     SELECT 1 FROM input_evidence_prune_tombstones
                     WHERE agent_id = ?2 AND identity_incarnation = ?14
                       AND family = 'message' AND record_id = ?1
                 )",
                params![
                    message.id,
                    message.agent_id,
                    message.turn_id,
                    message.id,
                    message_seq,
                    message.task_id,
                    message.work_item_id,
                    created_at,
                    kind,
                    Option::<String>::None,
                    content_hash,
                    preview,
                    payload_json,
                    scope.identity_incarnation,
                ],
            )?;
            if inserted == 0 {
                return Err(ScopedEvidenceConflict::PrunedTombstone.into());
            }
        } else {
            tx.execute(
                "INSERT INTO messages (
                    evidence_id, agent_id, turn_id, message_id, message_seq, task_id, work_item_id,
                    created_at, kind, content_ref, content_hash, preview, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    message.id,
                    message.agent_id,
                    message.turn_id,
                    message.id,
                    message_seq,
                    message.task_id,
                    message.work_item_id,
                    created_at,
                    kind,
                    Option::<String>::None,
                    content_hash,
                    preview,
                    payload_json,
                ],
            )?;
        }
        let assigned_turn_id = assigned_turn_id_tx(tx, &message.agent_id, &message.id)?;
        let _ = self.revisions.bump_source_revision_tx(
            tx,
            SOURCE_OPERATOR,
            &message.id,
            &message.agent_id,
            assigned_turn_id.as_deref(),
            message.created_at,
        )?;
        if let Some(turn_id) = assigned_turn_id.as_deref() {
            let _ = self.revisions.bump_turn_revision_tx(
                tx,
                &message.agent_id,
                turn_id,
                true,
                true,
                message.created_at,
            )?;
        }
        Ok(())
    }

    pub fn append_message_tx(
        &self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
    ) -> Result<(MessageEnvelope, bool)> {
        self.append_message_in_scope_tx(tx, message, None)
    }

    pub fn append_message_in_scope_tx(
        &self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<(MessageEnvelope, bool)> {
        if let Some(payload) = read_existing_row_for_write_tx(
            tx,
            "messages",
            "evidence_id",
            &message.id,
            Some("message"),
            scope,
            false,
        )? {
            return Ok((serde_json::from_str(&payload)?, false));
        }
        let mut message = message.clone();
        message.message_seq = Some(allocate_runtime_sequence_tx(
            tx,
            MESSAGE_SEQUENCE_DOMAIN,
            &agent_sequence_scope(&message.agent_id),
        )?);
        self.insert_fresh_message_row_tx(tx, &message, scope)?;
        Ok((
            committed_message_tx(tx, &message.agent_id, &message.id)?,
            true,
        ))
    }

    pub fn insert_transcript_evidence_tx(
        &self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
    ) -> Result<()> {
        self.upsert_transcript_entry_tx(tx, entry)
    }

    fn insert_fresh_transcript_row_tx(
        &self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<()> {
        let turn_id = entry
            .data
            .get("turn_id")
            .and_then(serde_json::Value::as_str);
        let task_id = entry
            .data
            .get("task_id")
            .and_then(serde_json::Value::as_str);
        let work_item_id = entry
            .data
            .get("work_item_id")
            .and_then(serde_json::Value::as_str);
        let payload_json = serde_json::to_string(entry)?;
        let content_hash = content_hash(&payload_json);
        let kind = enum_string(&entry.kind)?;
        let preview = evidence_preview(&entry.data);
        if let Some(scope) = scope {
            anyhow::ensure!(
                entry.agent_id == scope.agent_id,
                "scoped transcript write crossed agent boundary"
            );
            let inserted = tx.execute(
                "INSERT INTO transcript_entries (
                    evidence_id, agent_id, turn_id, message_id, transcript_seq, task_id, work_item_id,
                    created_at, kind, content_ref, content_hash, preview, payload_json
                 )
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13
                 WHERE NOT EXISTS (
                     SELECT 1 FROM input_evidence_prune_tombstones
                     WHERE agent_id = ?2 AND identity_incarnation = ?14
                       AND family = 'transcript' AND record_id = ?1
                 )",
                params![
                    entry.id,
                    entry.agent_id,
                    turn_id,
                    entry.related_message_id,
                    entry.transcript_seq.map(|seq| seq as i64),
                    task_id,
                    work_item_id,
                    timestamp(entry.created_at),
                    kind,
                    Option::<String>::None,
                    content_hash,
                    preview,
                    payload_json,
                    scope.identity_incarnation,
                ],
            )?;
            if inserted == 0 {
                return Err(ScopedEvidenceConflict::PrunedTombstone.into());
            }
        } else {
            tx.execute(
                "INSERT INTO transcript_entries (
                    evidence_id, agent_id, turn_id, message_id, transcript_seq, task_id, work_item_id,
                    created_at, kind, content_ref, content_hash, preview, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    entry.id,
                    entry.agent_id,
                    turn_id,
                    entry.related_message_id,
                    entry.transcript_seq.map(|seq| seq as i64),
                    task_id,
                    work_item_id,
                    timestamp(entry.created_at),
                    kind,
                    Option::<String>::None,
                    content_hash,
                    preview,
                    payload_json,
                ],
            )?;
        }
        if let Some(source_kind) = crate::conversation::transcript_activity_source(&entry.kind) {
            let _ = self.revisions.bump_source_revision_tx(
                tx,
                source_kind,
                &entry.id,
                &entry.agent_id,
                turn_id,
                entry.created_at,
            )?;
        }
        if let Some(turn_id) = turn_id {
            let _ = self.revisions.bump_turn_revision_tx(
                tx,
                &entry.agent_id,
                turn_id,
                true,
                true,
                entry.created_at,
            )?;
        }
        Ok(())
    }

    pub fn append_transcript_entry_tx(
        &self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
    ) -> Result<(TranscriptEntry, bool)> {
        self.append_transcript_entry_in_scope_tx(tx, entry, None)
    }

    pub fn append_transcript_entry_in_scope_tx(
        &self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<(TranscriptEntry, bool)> {
        if let Some(payload) = read_existing_row_for_write_tx(
            tx,
            "transcript_entries",
            "evidence_id",
            &entry.id,
            Some("transcript"),
            scope,
            false,
        )? {
            return Ok((serde_json::from_str(&payload)?, false));
        }
        let mut entry = entry.clone();
        entry.transcript_seq = Some(allocate_runtime_sequence_tx(
            tx,
            TRANSCRIPT_SEQUENCE_DOMAIN,
            &agent_sequence_scope(&entry.agent_id),
        )?);
        self.insert_fresh_transcript_row_tx(tx, &entry, scope)?;
        Ok((
            committed_transcript_tx(tx, &entry.agent_id, &entry.id)?,
            true,
        ))
    }

    pub fn upsert_message_tx(&self, tx: &Transaction<'_>, message: &MessageEnvelope) -> Result<()> {
        self.upsert_message_in_scope_tx(tx, message, None)
    }

    pub fn upsert_message_in_scope_tx(
        &self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<()> {
        if let Some(scope) = scope {
            anyhow::ensure!(
                message.agent_id == scope.agent_id,
                "scoped message write crossed agent boundary"
            );
            let payload_json = serde_json::to_string(message)?;
            let content_hash = content_hash(&payload_json);
            let kind = enum_string(&message.kind)?;
            let message_seq = message.message_seq.map(|seq| seq as i64);
            let created_at = timestamp(message.created_at);
            if let Some(existing_payload) = read_existing_row_for_write_tx(
                tx,
                "messages",
                "evidence_id",
                &message.id,
                Some("message"),
                Some(scope),
                false,
            )? {
                let head_matches: bool = tx.query_row(
                    "SELECT message_id IS ?1 AND message_seq IS ?2 AND created_at IS ?3
                                AND kind IS ?4 AND content_hash IS ?5 AND agent_id IS ?6
                     FROM messages WHERE evidence_id = ?1",
                    params![
                        message.id,
                        message_seq,
                        created_at,
                        kind,
                        content_hash,
                        message.agent_id
                    ],
                    |row| row.get(0),
                )?;
                anyhow::ensure!(
                    existing_payload == payload_json && head_matches,
                    "published message is immutable"
                );
                return Ok(());
            }
            if let Some(message_seq) = message.message_seq {
                observe_runtime_sequence_tx(
                    tx,
                    MESSAGE_SEQUENCE_DOMAIN,
                    &agent_sequence_scope(&message.agent_id),
                    message_seq,
                )?;
            }
            return self.insert_fresh_message_row_tx(tx, message, Some(scope));
        }

        let payload_json = serde_json::to_string(message)?;
        let content_hash = content_hash(&payload_json);
        let kind = enum_string(&message.kind)?;
        let message_seq = message.message_seq.map(|seq| seq as i64);
        let created_at = timestamp(message.created_at);
        let existing = tx
            .query_row(
                "SELECT (input_evidence_revision > 0) IS TRUE,
                        payload_json IS ?2,
                        message_id IS ?1 AND message_seq IS ?3 AND created_at IS ?4
                            AND kind IS ?5 AND content_hash IS ?6 AND agent_id IS ?7
                 FROM messages WHERE evidence_id = ?1",
                params![
                    message.id,
                    payload_json,
                    message_seq,
                    created_at,
                    kind,
                    content_hash,
                    message.agent_id
                ],
                |row| {
                    Ok((
                        row.get::<_, bool>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional();
        let existing = match existing {
            Ok(existing) => existing,
            Err(error) => {
                // Pre-ownership databases have no published Message rows.
                // Preserve the legacy writer path only when the column is absent.
                let has_ownership_column = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('messages')
                                   WHERE name = 'input_evidence_revision')",
                    [],
                    |row| row.get::<_, bool>(0),
                )?;
                if has_ownership_column {
                    return Err(error.into());
                }
                tx.query_row(
                    "SELECT payload_json IS ?2 FROM messages WHERE evidence_id = ?1",
                    params![message.id, payload_json],
                    |row| Ok((false, row.get::<_, bool>(0)?, false)),
                )
                .optional()?
            }
        };
        if let Some((true, payload_matches, head_matches)) = existing {
            anyhow::ensure!(
                payload_matches && head_matches,
                "published message is immutable"
            );
            // An exact replay leaves both the canonical row and source clocks untouched.
            return Ok(());
        }
        let changed = !matches!(existing, Some((_, true, _)));
        if let Some(message_seq) = message.message_seq {
            observe_runtime_sequence_tx(
                tx,
                MESSAGE_SEQUENCE_DOMAIN,
                &agent_sequence_scope(&message.agent_id),
                message_seq,
            )?;
        }
        let preview = evidence_preview(&message.body);
        tx.execute(
            "INSERT INTO messages (
                evidence_id, agent_id, turn_id, message_id, message_seq, task_id, work_item_id,
                created_at, kind, content_ref, content_hash, preview, payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(evidence_id) DO UPDATE SET
                agent_id = excluded.agent_id,
                turn_id = excluded.turn_id,
                message_id = excluded.message_id,
                message_seq = excluded.message_seq,
                task_id = excluded.task_id,
                work_item_id = excluded.work_item_id,
                created_at = excluded.created_at,
                kind = excluded.kind,
                content_ref = excluded.content_ref,
                content_hash = excluded.content_hash,
                preview = excluded.preview,
                payload_json = excluded.payload_json",
            params![
                message.id,
                message.agent_id,
                message.turn_id,
                message.id,
                message_seq,
                message.task_id,
                message.work_item_id,
                created_at,
                kind,
                Option::<String>::None,
                content_hash,
                preview,
                payload_json,
            ],
        )?;
        if changed {
            let assigned_turn_id = assigned_turn_id_tx(tx, &message.agent_id, &message.id)?;
            let _ = self.revisions.bump_source_revision_tx(
                tx,
                SOURCE_OPERATOR,
                &message.id,
                &message.agent_id,
                assigned_turn_id.as_deref(),
                message.created_at,
            )?;
            if let Some(turn_id) = assigned_turn_id.as_deref() {
                let _ = self.revisions.bump_turn_revision_tx(
                    tx,
                    &message.agent_id,
                    turn_id,
                    true,
                    true,
                    message.created_at,
                )?;
            }
        }
        Ok(())
    }

    pub fn upsert_transcript_entry_tx(
        &self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
    ) -> Result<()> {
        self.upsert_transcript_entry_in_scope_tx(tx, entry, None)
    }

    pub fn upsert_transcript_entry_in_scope_tx(
        &self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<()> {
        let existing_payload = read_existing_row_for_write_tx(
            tx,
            "transcript_entries",
            "evidence_id",
            &entry.id,
            Some("transcript"),
            scope,
            false,
        )?;
        if let Some(transcript_seq) = entry.transcript_seq {
            observe_runtime_sequence_tx(
                tx,
                TRANSCRIPT_SEQUENCE_DOMAIN,
                &agent_sequence_scope(&entry.agent_id),
                transcript_seq,
            )?;
        }
        if existing_payload.is_none() {
            return self.insert_fresh_transcript_row_tx(tx, entry, scope);
        }
        let turn_id = entry
            .data
            .get("turn_id")
            .and_then(serde_json::Value::as_str);
        let task_id = entry
            .data
            .get("task_id")
            .and_then(serde_json::Value::as_str);
        let work_item_id = entry
            .data
            .get("work_item_id")
            .and_then(serde_json::Value::as_str);
        let payload_json = serde_json::to_string(entry)?;
        let changed = existing_payload.as_deref() != Some(payload_json.as_str());
        if !changed {
            return Ok(());
        }
        let content_hash = content_hash(&payload_json);
        let kind = enum_string(&entry.kind)?;
        let preview = evidence_preview(&entry.data);
        if let Some(scope) = scope {
            anyhow::ensure!(
                entry.agent_id == scope.agent_id,
                "scoped transcript write crossed agent boundary"
            );
            let updated = tx.execute(
                "UPDATE transcript_entries SET
                    turn_id = ?3,
                    message_id = ?4,
                    transcript_seq = ?5,
                    task_id = ?6,
                    work_item_id = ?7,
                    created_at = ?8,
                    kind = ?9,
                    content_ref = ?10,
                    content_hash = ?11,
                    preview = ?12,
                    payload_json = ?13
                 WHERE evidence_id = ?1 AND agent_id = ?2 AND identity_incarnation = ?14",
                params![
                    entry.id,
                    entry.agent_id,
                    turn_id,
                    entry.related_message_id,
                    entry.transcript_seq.map(|seq| seq as i64),
                    task_id,
                    work_item_id,
                    timestamp(entry.created_at),
                    kind,
                    Option::<String>::None,
                    content_hash,
                    preview,
                    payload_json,
                    scope.identity_incarnation,
                ],
            )?;
            if updated != 1 {
                return Err(ScopedEvidenceConflict::DifferentIncarnation.into());
            }
        } else {
            tx.execute(
                "UPDATE transcript_entries SET
                    agent_id = ?2,
                    turn_id = ?3,
                    message_id = ?4,
                    transcript_seq = ?5,
                    task_id = ?6,
                    work_item_id = ?7,
                    created_at = ?8,
                    kind = ?9,
                    content_ref = ?10,
                    content_hash = ?11,
                    preview = ?12,
                    payload_json = ?13
                 WHERE evidence_id = ?1",
                params![
                    entry.id,
                    entry.agent_id,
                    turn_id,
                    entry.related_message_id,
                    entry.transcript_seq.map(|seq| seq as i64),
                    task_id,
                    work_item_id,
                    timestamp(entry.created_at),
                    kind,
                    Option::<String>::None,
                    content_hash,
                    preview,
                    payload_json,
                ],
            )?;
        }
        if let Some(source_kind) = crate::conversation::transcript_activity_source(&entry.kind) {
            let _ = self.revisions.bump_source_revision_tx(
                tx,
                source_kind,
                &entry.id,
                &entry.agent_id,
                turn_id,
                entry.created_at,
            )?;
        }
        if let Some(turn_id) = turn_id {
            let _ = self.revisions.bump_turn_revision_tx(
                tx,
                &entry.agent_id,
                turn_id,
                true,
                true,
                entry.created_at,
            )?;
        }
        Ok(())
    }

    pub fn insert_tool_evidence_tx(
        &self,
        tx: &Transaction<'_>,
        record: &ToolExecutionRecord,
    ) -> Result<()> {
        self.insert_tool_evidence_in_scope_tx(tx, record, None)
    }

    pub fn insert_tool_evidence_in_scope_tx(
        &self,
        tx: &Transaction<'_>,
        record: &ToolExecutionRecord,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<()> {
        self.insert_evidence_in_scope_tx(
            tx,
            EvidenceInsert {
                table: EvidenceKind::ToolExecution.table_name(),
                evidence_id: &record.id,
                agent_id: &record.agent_id,
                turn_id: record.turn_id.as_deref(),
                message_id: None,
                task_id: None,
                work_item_id: record.work_item_id.as_deref(),
                created_at: record.created_at,
                kind: record.tool_name.clone(),
                preview: Some(truncate_evidence_string(&record.summary)),
                payload_json: full_payload_json(record)?,
            },
            scope,
        )
    }

    pub fn insert_model_request_evidence_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        work_item_id: Option<&str>,
        evidence: &holon_domain::conversation::ModelRequestEvidence,
    ) -> Result<()> {
        self.insert_evidence_tx(
            tx,
            EvidenceInsert {
                table: EvidenceKind::ModelRequest.table_name(),
                evidence_id: &evidence.request_id,
                agent_id,
                turn_id: Some(&evidence.turn_id),
                message_id: None,
                task_id: None,
                work_item_id,
                created_at: evidence.started_at,
                kind: "provider_request".to_string(),
                preview: None,
                payload_json: serde_json::to_string(evidence)?,
            },
        )
    }

    pub fn insert_model_switch_evidence_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        work_item_id: Option<&str>,
        evidence: &holon_domain::conversation::ModelSwitchEvidence,
    ) -> Result<()> {
        self.insert_evidence_tx(
            tx,
            EvidenceInsert {
                table: EvidenceKind::ModelRequest.table_name(),
                evidence_id: &evidence.switch_id,
                agent_id,
                turn_id: Some(&evidence.turn_id),
                message_id: None,
                task_id: None,
                work_item_id,
                created_at: evidence.occurred_at,
                kind: "provider_switch".to_string(),
                preview: None,
                payload_json: serde_json::to_string(evidence)?,
            },
        )
    }

    fn insert_fresh_brief_row_tx(
        &self,
        tx: &Transaction<'_>,
        brief: &BriefRecord,
        created_event_seq: Option<u64>,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<()> {
        let payload_json = full_payload_json(brief)?;
        let content_hash = content_hash(&payload_json);
        let kind = enum_string(&brief.kind)?;
        let preview = Some(truncate_evidence_string(&brief.text));
        let event_seq_i64 = created_event_seq.and_then(|seq| i64::try_from(seq).ok());
        if let Some(scope) = scope {
            anyhow::ensure!(
                brief.agent_id == scope.agent_id,
                "scoped brief write crossed agent boundary"
            );
            let inserted = tx.execute(
                "INSERT INTO briefs (
                    evidence_id, agent_id, turn_id, message_id, task_id, work_item_id,
                    created_at, kind, content_ref, content_hash, preview, payload_json,
                    created_event_seq
                 )
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13
                 WHERE NOT EXISTS (
                     SELECT 1 FROM input_evidence_prune_tombstones
                     WHERE agent_id = ?2 AND identity_incarnation = ?14
                       AND family = 'brief' AND record_id = ?1
                 )",
                params![
                    brief.id,
                    brief.agent_id,
                    brief.turn_id,
                    brief.related_message_id,
                    brief.related_task_id,
                    brief.work_item_id,
                    timestamp(brief.created_at),
                    kind,
                    Option::<String>::None,
                    content_hash,
                    preview,
                    payload_json,
                    event_seq_i64,
                    scope.identity_incarnation,
                ],
            )?;
            if inserted == 0 {
                return Err(ScopedEvidenceConflict::PrunedTombstone.into());
            }
        } else {
            tx.execute(
                "INSERT INTO briefs (
                    evidence_id, agent_id, turn_id, message_id, task_id, work_item_id,
                    created_at, kind, content_ref, content_hash, preview, payload_json,
                    created_event_seq
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    brief.id,
                    brief.agent_id,
                    brief.turn_id,
                    brief.related_message_id,
                    brief.related_task_id,
                    brief.work_item_id,
                    timestamp(brief.created_at),
                    kind,
                    Option::<String>::None,
                    content_hash,
                    preview,
                    payload_json,
                    event_seq_i64,
                ],
            )?;
        }
        if let Some(turn_id) = brief.turn_id.as_deref() {
            let _ = self.revisions.bump_turn_revision_tx(
                tx,
                &brief.agent_id,
                turn_id,
                true,
                false,
                brief.created_at,
            )?;
        }
        Ok(())
    }

    pub fn insert_brief_evidence_tx(
        &self,
        tx: &Transaction<'_>,
        brief: &BriefRecord,
    ) -> Result<()> {
        self.insert_brief_evidence_in_scope_tx(tx, brief, None)
    }

    pub fn insert_brief_evidence_in_scope_tx(
        &self,
        tx: &Transaction<'_>,
        brief: &BriefRecord,
        scope: Option<EvidenceWriteScope<'_>>,
    ) -> Result<()> {
        if let Some(payload_json) = read_existing_row_for_write_tx(
            tx,
            "briefs",
            "evidence_id",
            &brief.id,
            Some("brief"),
            scope,
            false,
        )? {
            let existing: BriefRecord = serde_json::from_str(&payload_json)?;
            anyhow::ensure!(
                existing == *brief,
                "conflicting brief content for evidence_id {}",
                brief.id
            );
            return Ok(());
        }
        self.insert_fresh_brief_row_tx(tx, brief, brief.created_event_seq, scope)
    }

    pub fn upsert_brief_with_created_event_seq_tx(
        &self,
        tx: &Transaction<'_>,
        brief: &BriefRecord,
        event_seq: u64,
    ) -> Result<BriefRecord> {
        self.upsert_brief_with_created_event_seq_in_scope_tx(tx, brief, event_seq, None, false)
    }

    pub fn upsert_brief_with_created_event_seq_in_scope_tx(
        &self,
        tx: &Transaction<'_>,
        brief: &BriefRecord,
        event_seq: u64,
        scope: Option<EvidenceWriteScope<'_>>,
        allow_same_tx_unassigned: bool,
    ) -> Result<BriefRecord> {
        if let Some(payload_json) = read_existing_row_for_write_tx(
            tx,
            "briefs",
            "evidence_id",
            &brief.id,
            Some("brief"),
            scope,
            allow_same_tx_unassigned,
        )? {
            let mut existing: BriefRecord = serde_json::from_str(&payload_json)?;
            let stored_linkage = existing.created_event_seq;
            let mut incoming = brief.clone();
            incoming.created_event_seq = None;
            existing.created_event_seq = None;
            anyhow::ensure!(
                existing == incoming,
                "conflicting brief content for evidence_id {}",
                brief.id
            );
            if stored_linkage == Some(event_seq) {
                existing.created_event_seq = stored_linkage;
                return Ok(existing);
            }
            anyhow::ensure!(
                stored_linkage.is_none(),
                "brief {} already linked to created_event_seq {}, refusing relink to {}",
                brief.id,
                stored_linkage.unwrap_or_default(),
                event_seq
            );
            existing.created_event_seq = Some(event_seq);
            let payload = full_payload_json(&existing)?;
            if let Some(scope) = scope {
                let updated = tx.execute(
                    "UPDATE briefs SET payload_json = ?1, created_event_seq = ?2, content_hash = ?4
                     WHERE evidence_id = ?3 AND agent_id = ?5
                       AND (identity_incarnation = ?6 OR (?7 AND identity_incarnation IS NULL))",
                    params![
                        payload,
                        i64::try_from(event_seq).ok(),
                        &brief.id,
                        content_hash(&payload),
                        scope.agent_id,
                        scope.identity_incarnation,
                        allow_same_tx_unassigned,
                    ],
                )?;
                if updated != 1 {
                    return Err(ScopedEvidenceConflict::DifferentIncarnation.into());
                }
            } else {
                tx.execute(
                    "UPDATE briefs SET payload_json = ?1, created_event_seq = ?2, content_hash = ?4
                     WHERE evidence_id = ?3",
                    params![
                        payload,
                        i64::try_from(event_seq).ok(),
                        &brief.id,
                        content_hash(&payload),
                    ],
                )?;
            }
            if let Some(turn_id) = existing.turn_id.as_deref() {
                let _ = self.revisions.bump_turn_revision_tx(
                    tx,
                    &existing.agent_id,
                    turn_id,
                    true,
                    false,
                    existing.created_at,
                )?;
            }
            return Ok(existing);
        }
        let mut linked = brief.clone();
        linked.created_event_seq = Some(event_seq);
        self.insert_fresh_brief_row_tx(tx, &linked, Some(event_seq), scope)?;
        Ok(linked)
    }

    pub fn insert_delivery_summary_evidence_tx(
        &self,
        tx: &Transaction<'_>,
        record: &DeliverySummaryRecord,
    ) -> Result<()> {
        self.insert_evidence_tx(
            tx,
            EvidenceInsert {
                table: EvidenceKind::DeliverySummary.table_name(),
                evidence_id: &record.id,
                agent_id: &record.agent_id,
                turn_id: record.turn_id.as_deref(),
                message_id: None,
                task_id: None,
                work_item_id: Some(&record.work_item_id),
                created_at: record.created_at,
                kind: "delivery_summary".to_string(),
                preview: Some(truncate_evidence_string(&record.text)),
                payload_json: full_payload_json(record)?,
            },
        )
    }
}

fn enum_string<T: serde::Serialize>(value: &T) -> Result<String> {
    let value = serde_json::to_value(value)?;
    value
        .as_str()
        .map(ToString::to_string)
        .ok_or_else(|| anyhow!("expected enum to serialize as string"))
}

fn timestamp(value: chrono::DateTime<chrono::Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn audit_event_by_id_tx(
    tx: &Transaction<'_>,
    agent_id: Option<&str>,
    event_id: &str,
    admit_payload: fn(&str) -> Result<()>,
) -> Result<Option<AuditEvent>> {
    let mut statement =
        tx.prepare("SELECT agent_id, data_json FROM audit_events WHERE audit_event_id = ?1")?;
    let existing = statement
        .query([event_id])?
        .next()?
        .map(|row| {
            let identity = row.get_ref(0)?;
            let existing_agent_id = match identity {
                rusqlite::types::ValueRef::Null => None,
                value => Some(value.as_str()?),
            };
            anyhow::ensure!(
                existing_agent_id == agent_id,
                "conflicting audit event agent identity for audit_event_id {}",
                event_id
            );
            let payload = row.get_ref(1)?.as_str()?;
            admit_payload(payload)?;
            serde_json::from_str(payload).map_err(Into::into)
        })
        .transpose();
    existing
}

pub fn insert_audit_event_with_sequence_tx(
    tx: &Transaction<'_>,
    agent_id: Option<&str>,
    event: &AuditEvent,
    admit_timestamp: fn(&DateTime<Utc>) -> Result<()>,
    admit_event: fn(&AuditEvent) -> Result<()>,
) -> Result<()> {
    let event_seq = i64::try_from(event.event_seq)
        .context("audit event sequence exceeds SQLite integer range")?;
    admit_timestamp(&event.created_at)?;
    let created_at = timestamp(event.created_at);
    admit_event(event)?;
    let data_json = serde_json::to_string(event)?;
    let inserted = tx.execute(
        "INSERT INTO audit_events (
            audit_event_id, event_seq, agent_id, kind, created_at, data_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![event.id, event_seq, agent_id, event.kind, created_at, data_json,],
    )?;
    anyhow::ensure!(
        inserted == 1,
        "failed to insert audit event {} at sequence {}",
        event.id,
        event.event_seq
    );
    Ok(())
}

pub fn query_in(
    connection: &Connection,
    kind: EvidenceKind,
    query: EvidenceQuery<'_>,
) -> Result<Vec<EvidenceRow>> {
    let mut clauses = Vec::new();
    let mut params = Vec::<String>::new();
    push_optional_clause(&mut clauses, &mut params, "agent_id", query.agent_id);
    push_optional_clause(&mut clauses, &mut params, "turn_id", query.turn_id);
    push_optional_clause(&mut clauses, &mut params, "message_id", query.message_id);
    push_optional_clause(&mut clauses, &mut params, "task_id", query.task_id);
    push_optional_clause(
        &mut clauses,
        &mut params,
        "work_item_id",
        query.work_item_id,
    );
    let where_clause = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let limit = i64::try_from(query.limit).unwrap_or(i64::MAX);
    let sql = format!(
            "SELECT evidence_id, agent_id, turn_id, message_id, task_id, work_item_id, created_at, preview
             FROM {}{}
             ORDER BY created_at DESC, evidence_id ASC
             LIMIT {}",
            kind.table_name(),
            where_clause,
            limit
        );
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map(rusqlite::params_from_iter(params.iter()), |row| {
        Ok(EvidenceRow {
            evidence_id: row.get(0)?,
            agent_id: row.get(1)?,
            turn_id: row.get(2)?,
            message_id: row.get(3)?,
            task_id: row.get(4)?,
            work_item_id: row.get(5)?,
            created_at: row.get(6)?,
            preview: row.get(7)?,
        })
    })?;
    rows.map(|row| row.map_err(Into::into)).collect()
}

pub fn payloads_for_turn_in(
    connection: &Connection,
    kind: EvidenceKind,
    agent_id: &str,
    turn_id: &str,
) -> Result<Vec<EvidencePayloadRow>> {
    let sql = format!(
        "SELECT payload_json
             FROM {}
             WHERE agent_id = ?1 AND turn_id = ?2
             ORDER BY created_at ASC, evidence_id ASC",
        kind.table_name()
    );
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map(params![agent_id, turn_id], |row| {
        Ok(EvidencePayloadRow {
            payload_json: row.get(0)?,
        })
    })?;
    rows.map(|row| row.map_err(Into::into)).collect()
}

pub fn payloads_by_ids_in(
    connection: &Connection,
    kind: EvidenceKind,
    agent_id: &str,
    evidence_ids: &[String],
) -> Result<Vec<EvidencePayloadRow>> {
    let placeholders = evidence_ids
        .iter()
        .enumerate()
        .map(|(i, _)| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT payload_json FROM {} WHERE agent_id = ?1 AND evidence_id IN ({})",
        kind.table_name(),
        placeholders
    );
    let mut statement = connection.prepare(&sql)?;
    let mut all_params: Vec<Box<dyn ToSql>> = Vec::with_capacity(1 + evidence_ids.len());
    all_params.push(Box::new(agent_id.to_string()));
    for id in evidence_ids {
        all_params.push(Box::new(id.clone()));
    }
    let param_refs: Vec<&dyn ToSql> = all_params.iter().map(|p| p.as_ref()).collect();
    let rows = statement.query_map(param_refs.as_slice(), |row| {
        Ok(EvidencePayloadRow {
            payload_json: row.get(0)?,
        })
    })?;
    rows.map(|row| row.map_err(Into::into)).collect()
}

pub fn decode_message_payload(payload: &str) -> Result<MessageEnvelope> {
    serde_json::from_str(payload).context("decoding message payload from runtime db")
}

pub fn decode_transcript_entry_payload(payload: &str) -> Result<TranscriptEntry> {
    serde_json::from_str(payload).context("decoding transcript entry payload from runtime db")
}

pub fn latest_trusted_operator_on(
    connection: &Connection,
    agent_id: Option<&str>,
) -> Result<Option<MessageEnvelope>> {
    let payload = if let Some(agent_id) = agent_id {
        connection
                .query_row(
                    "SELECT payload_json
                     FROM messages
                     WHERE agent_id = ?1
                       AND message_seq IS NOT NULL
                       AND (
                         json_extract(payload_json, '$.authority_class') IN ('operator_instruction', 'trusted_operator')
                         OR (
                           json_extract(payload_json, '$.authority_class') IS NULL
                           AND json_extract(payload_json, '$.trust') IN ('operator_instruction', 'trusted_operator')
                         )
                       )
                       AND json_extract(payload_json, '$.origin.kind') = 'operator'
                     ORDER BY message_seq DESC, created_at DESC, message_id DESC
                     LIMIT 1",
                    [agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
    } else {
        connection
                .query_row(
                    "SELECT payload_json
                     FROM messages
                     WHERE message_seq IS NOT NULL
                       AND (
                         json_extract(payload_json, '$.authority_class') IN ('operator_instruction', 'trusted_operator')
                         OR (
                           json_extract(payload_json, '$.authority_class') IS NULL
                           AND json_extract(payload_json, '$.trust') IN ('operator_instruction', 'trusted_operator')
                         )
                       )
                       AND json_extract(payload_json, '$.origin.kind') = 'operator'
                     ORDER BY message_seq DESC, created_at DESC, message_id DESC
                     LIMIT 1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
    };
    payload
        .map(|payload| decode_message_payload(&payload))
        .transpose()
}

pub fn context_anchor_messages_on(
    connection: &Connection,
    agent_id: Option<&str>,
) -> Result<Vec<MessageEnvelope>> {
    Ok(latest_trusted_operator_on(connection, agent_id)?
        .into_iter()
        .collect())
}

pub fn context_message_by_id_on(
    connection: &Connection,
    agent_id: Option<&str>,
    message_id: &str,
) -> Result<Option<MessageEnvelope>> {
    let payload = if let Some(agent_id) = agent_id {
        connection
            .query_row(
                "SELECT payload_json
                 FROM messages
                 WHERE agent_id = ?1 AND message_id = ?2
                 LIMIT 1",
                params![agent_id, message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
    } else {
        connection
            .query_row(
                "SELECT payload_json
                 FROM messages
                 WHERE message_id = ?1
                 LIMIT 1",
                [message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
    };
    payload
        .map(|payload| decode_message_payload(&payload))
        .transpose()
}

pub fn context_recent_transcript_on(
    connection: &Connection,
    agent_id: Option<&str>,
    limit: usize,
) -> Result<Vec<TranscriptEntry>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut records = if let Some(agent_id) = agent_id {
        let mut statement = connection.prepare(
            "SELECT payload_json
             FROM transcript_entries
             WHERE agent_id = ?1
             ORDER BY COALESCE(transcript_seq, 9223372036854775807) DESC, created_at DESC, evidence_id ASC
             LIMIT ?2",
        )?;
        let rows = statement.query_map(params![agent_id, limit], |row| row.get::<_, String>(0))?;
        rows.map(|row| decode_transcript_entry_payload(&row?))
            .collect::<Result<Vec<_>>>()?
    } else {
        let mut statement = connection.prepare(
            "SELECT payload_json
             FROM transcript_entries
             ORDER BY COALESCE(transcript_seq, 9223372036854775807) DESC, created_at DESC, evidence_id ASC
             LIMIT ?1",
        )?;
        let rows = statement.query_map([limit], |row| row.get::<_, String>(0))?;
        rows.map(|row| decode_transcript_entry_payload(&row?))
            .collect::<Result<Vec<_>>>()?
    };
    records.reverse();
    Ok(records)
}

pub fn context_transcript_for_turns_on(
    connection: &Connection,
    agent_id: &str,
    turn_ids: &[String],
) -> Result<Vec<TranscriptEntry>> {
    if turn_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = std::iter::repeat_n("?", turn_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut statement = connection.prepare(&format!(
        "SELECT payload_json
         FROM transcript_entries
         WHERE agent_id = ?
           AND turn_id IN ({placeholders})
         ORDER BY COALESCE(transcript_seq, 9223372036854775807) ASC,
                  created_at ASC,
                  evidence_id ASC"
    ))?;
    let rows = statement.query_map(
        params_from_iter(std::iter::once(agent_id).chain(turn_ids.iter().map(String::as_str))),
        |row| row.get::<_, String>(0),
    )?;
    rows.map(|row| decode_transcript_entry_payload(&row?))
        .collect()
}

pub fn context_transcript_by_id_on(
    connection: &Connection,
    agent_id: Option<&str>,
    entry_id: &str,
) -> Result<Option<TranscriptEntry>> {
    let payload: Option<String> = if let Some(agent_id) = agent_id {
        connection
            .query_row(
                "SELECT payload_json
                 FROM transcript_entries
                 WHERE agent_id = ?1 AND evidence_id = ?2
                 LIMIT 1",
                params![agent_id, entry_id],
                |row| row.get(0),
            )
            .optional()?
    } else {
        connection
            .query_row(
                "SELECT payload_json
                 FROM transcript_entries
                 WHERE evidence_id = ?1
                 LIMIT 1",
                [entry_id],
                |row| row.get(0),
            )
            .optional()?
    };
    payload
        .map(|payload| decode_transcript_entry_payload(&payload))
        .transpose()
}

pub fn context_latest_completion_brief_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    work_item_id: &str,
) -> Result<Option<BriefRecord>> {
    let mut statement = tx.prepare(
        "SELECT payload_json FROM briefs
         WHERE agent_id=?1 AND work_item_id=?2 AND kind='result'
           AND length(json_extract(payload_json,'$.text')) > 0
         ORDER BY created_at DESC,evidence_id DESC LIMIT 1",
    )?;
    let mut rows = statement.query(params![agent_id, work_item_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let payload = crate::codec::borrowed_sql_text(row, 0)?;
    let brief: BriefRecord = serde_json::from_str(payload)?;
    ensure!(
        !agent_id.is_empty() && brief.agent_id == agent_id,
        "context input agent scope mismatch"
    );
    ensure!(
        brief.work_item_id.as_deref() == Some(work_item_id)
            && brief.kind == BriefKind::Result
            && !brief.text.is_empty(),
        "completion brief projection mismatch"
    );
    Ok(Some(brief))
}

/// Read each Work item's latest nonempty summary in selector order.
pub fn context_completion_delivery_summaries_tx<'id>(
    tx: &Transaction<'_>,
    agent_id: &str,
    work_item_ids: impl Iterator<Item = &'id str>,
) -> Result<Vec<DeliverySummaryRecord>> {
    let mut selected = Vec::new();
    let mut work_item_ids = work_item_ids.peekable();
    if work_item_ids.peek().is_none() {
        return Ok(selected);
    }
    let mut statement = tx.prepare(
        "SELECT payload_json FROM delivery_summaries
         WHERE agent_id=?1 AND work_item_id=?2
         ORDER BY created_at DESC,evidence_id DESC",
    )?;
    for work_item_id in work_item_ids {
        let mut rows = statement.query(params![agent_id, work_item_id])?;
        while let Some(row) = rows.next()? {
            let payload = row.get_ref(0)?.as_str()?;
            let summary: DeliverySummaryRecord = serde_json::from_str(payload)?;
            ensure!(
                !agent_id.is_empty() && summary.agent_id == agent_id,
                "context input agent scope mismatch"
            );
            ensure!(
                summary.work_item_id == work_item_id,
                "completion delivery Work selector mismatch"
            );
            if !summary.text.is_empty() {
                selected.push(summary);
                break;
            }
        }
    }
    Ok(selected)
}

pub fn context_evidence_by_id_on(
    connection: &rusqlite::Connection,
    kind: EvidenceKind,
    agent_id: &str,
    evidence_id: &str,
) -> Result<Option<EvidencePayloadRow>> {
    let sql = format!(
        "SELECT payload_json
         FROM {}
         WHERE agent_id = ?1 AND evidence_id = ?2
         LIMIT 1",
        kind.table_name()
    );
    connection
        .query_row(&sql, params![agent_id, evidence_id], |row| {
            Ok(EvidencePayloadRow {
                payload_json: row.get(0)?,
            })
        })
        .optional()
        .map_err(Into::into)
}

pub fn context_recent_evidence_on(
    connection: &Connection,
    kind: EvidenceKind,
    agent_id: &str,
    limit: usize,
    append_payload: fn(&rusqlite::Row<'_>, &mut Vec<EvidencePayloadRow>) -> Result<()>,
) -> Result<Vec<EvidencePayloadRow>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let sql = format!(
        "SELECT payload_json
         FROM {}
         WHERE agent_id = ?1
         ORDER BY created_at DESC, evidence_id DESC
         LIMIT ?2",
        kind.table_name()
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(params![agent_id, limit])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        append_payload(row, &mut records)?;
    }
    records.reverse();
    Ok(records)
}

#[derive(Debug, Default)]
pub struct SelectedWorkCompletionEvidence {
    pub briefs_by_id: std::collections::BTreeMap<String, BriefRecord>,
    pub transcript_entries_by_id: std::collections::BTreeMap<String, TranscriptEntry>,
    pub messages_by_id: std::collections::BTreeMap<String, MessageEnvelope>,
    pub delivery_summaries_by_work_item: std::collections::BTreeMap<String, DeliverySummaryRecord>,
    pub brief_rows_read: usize,
    pub transcript_rows_read: usize,
    pub message_rows_read: usize,
    pub delivery_summary_header_rows_scanned: usize,
    pub delivery_summary_rows_read: usize,
}

/// Loads completion Briefs (including referenced transcript/message sources) and
/// fallback DeliverySummaries for a bounded slice of completed WorkItems inside
/// one deferred read transaction.
///
/// Unary `+agent_id` preserves agent-scope filtering while ensuring SQLite uses
/// the primary-key indexes on `briefs(evidence_id)`,
/// `transcript_entries(evidence_id)`, and `delivery_summaries(evidence_id)`,
/// `idx_messages_message` on `messages(message_id)`, and
/// `idx_delivery_summaries_work_item` on `delivery_summaries(work_item_id)`
/// rather than scanning the agent's full historical evidence tables.
///
/// Delivery summaries are resolved in two phases: Phase 1 reads only small
/// `(work_item_id, created_at, evidence_id)` header columns (never reading or
/// decoding `payload_json`), sorts candidates per item by
/// `(created_at DESC, evidence_id DESC)`, and Phase 2 batch-fetches
/// `payload_json` by primary key only for the current top candidate per
/// unresolved item, advancing only when a candidate decodes to empty text.
pub fn completion_evidence_for_work_items_on(
    connection: &mut Connection,
    agent_id: &str,
    completed_items: &[(String, Option<String>)],
) -> Result<SelectedWorkCompletionEvidence> {
    const CHUNK_SIZE: usize = 128;

    if completed_items.is_empty() {
        return Ok(SelectedWorkCompletionEvidence::default());
    }
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    let mut unique_brief_ids = std::collections::BTreeSet::<&str>::new();
    for (_, brief_id) in completed_items {
        if let Some(id) = brief_id.as_deref().filter(|id| !id.trim().is_empty()) {
            unique_brief_ids.insert(id);
        }
    }
    let brief_ids: Vec<&str> = unique_brief_ids.into_iter().collect();

    let mut briefs_by_id = std::collections::BTreeMap::new();
    let mut brief_rows_read = 0usize;
    for chunk in brief_ids.chunks(CHUNK_SIZE) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT payload_json
             FROM briefs
             WHERE +agent_id = ? AND evidence_id IN ({placeholders})"
        );
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(
            params_from_iter(std::iter::once(agent_id).chain(chunk.iter().copied())),
            |row| row.get::<_, String>(0),
        )?;
        for row in rows {
            let payload = row?;
            brief_rows_read += 1;
            let brief: BriefRecord = serde_json::from_str(&payload)?;
            briefs_by_id.insert(brief.id.clone(), brief);
        }
    }

    let mut unique_transcript_ids = std::collections::BTreeSet::<&str>::new();
    for brief in briefs_by_id.values() {
        if !brief.text.trim().is_empty() {
            if let BriefContentSource::TranscriptEntry { entry_id, .. } = &brief.content_source {
                if !entry_id.trim().is_empty() {
                    unique_transcript_ids.insert(entry_id.as_str());
                }
            }
        }
    }
    let transcript_ids: Vec<&str> = unique_transcript_ids.into_iter().collect();
    let mut transcript_entries_by_id = std::collections::BTreeMap::new();
    let mut transcript_rows_read = 0usize;
    for chunk in transcript_ids.chunks(CHUNK_SIZE) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT payload_json
             FROM transcript_entries
             WHERE +agent_id = ? AND evidence_id IN ({placeholders})"
        );
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(
            params_from_iter(std::iter::once(agent_id).chain(chunk.iter().copied())),
            |row| row.get::<_, String>(0),
        )?;
        for row in rows {
            let payload = row?;
            transcript_rows_read += 1;
            if let Ok(entry) = decode_transcript_entry_payload(&payload) {
                transcript_entries_by_id.insert(entry.id.clone(), entry);
            }
        }
    }

    let mut unique_message_ids = std::collections::BTreeSet::<&str>::new();
    for entry in transcript_entries_by_id.values() {
        if entry.kind == TranscriptEntryKind::IncomingMessage {
            if let Some(message_id) = entry
                .related_message_id
                .as_deref()
                .filter(|id| !id.trim().is_empty())
            {
                unique_message_ids.insert(message_id);
            }
        }
    }
    let message_ids: Vec<&str> = unique_message_ids.into_iter().collect();
    let mut messages_by_id = std::collections::BTreeMap::new();
    let mut message_rows_read = 0usize;
    for chunk in message_ids.chunks(CHUNK_SIZE) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT message_id, payload_json
             FROM messages
             WHERE +agent_id = ? AND message_id IN ({placeholders})"
        );
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(
            params_from_iter(std::iter::once(agent_id).chain(chunk.iter().copied())),
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?)),
        )?;
        for row in rows {
            let (message_id, payload) = row?;
            message_rows_read += 1;
            if let Some(message_id) = message_id {
                if !messages_by_id.contains_key(&message_id) {
                    if let Ok(message) = decode_message_payload(&payload) {
                        messages_by_id.insert(message_id, message);
                    }
                }
            }
        }
    }

    let mut needed_work_ids = std::collections::BTreeSet::<&str>::new();
    for (work_item_id, brief_id) in completed_items {
        let resolved_by_brief = brief_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .and_then(|id| briefs_by_id.get(id))
            .is_some_and(|brief| !brief.text.trim().is_empty());
        if !resolved_by_brief {
            needed_work_ids.insert(work_item_id.as_str());
        }
    }
    let summary_work_ids: Vec<&str> = needed_work_ids.into_iter().collect();

    let mut candidates_by_work_item =
        std::collections::BTreeMap::<String, Vec<(String, String)>>::new();
    let mut delivery_summary_header_rows_scanned = 0usize;
    for chunk in summary_work_ids.chunks(CHUNK_SIZE) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT work_item_id, created_at, evidence_id
             FROM delivery_summaries
             WHERE +agent_id = ? AND work_item_id IN ({placeholders})"
        );
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(
            params_from_iter(std::iter::once(agent_id).chain(chunk.iter().copied())),
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        for row in rows {
            let (work_item_id, created_at, evidence_id) = row?;
            delivery_summary_header_rows_scanned += 1;
            if let Some(work_item_id) = work_item_id {
                candidates_by_work_item
                    .entry(work_item_id)
                    .or_default()
                    .push((created_at, evidence_id));
            }
        }
    }

    let mut cursor_by_work_item = std::collections::BTreeMap::<String, (usize, Vec<String>)>::new();
    for (work_item_id, mut candidates) in candidates_by_work_item {
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        let ordered_ids: Vec<String> = candidates.into_iter().map(|(_, id)| id).collect();
        if !ordered_ids.is_empty() {
            cursor_by_work_item.insert(work_item_id, (0, ordered_ids));
        }
    }

    let mut delivery_summaries_by_work_item =
        std::collections::BTreeMap::<String, DeliverySummaryRecord>::new();
    let mut delivery_summary_rows_read = 0usize;
    while !cursor_by_work_item.is_empty() {
        let mut round_evidence_to_work = std::collections::BTreeMap::<String, String>::new();
        cursor_by_work_item.retain(|work_item_id, (cursor, ids)| {
            if let Some(evidence_id) = ids.get(*cursor).cloned() {
                *cursor += 1;
                round_evidence_to_work.insert(evidence_id, work_item_id.clone());
                true
            } else {
                false
            }
        });
        if round_evidence_to_work.is_empty() {
            break;
        }
        let round_ids: Vec<&str> = round_evidence_to_work.keys().map(String::as_str).collect();
        for chunk in round_ids.chunks(CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT evidence_id, payload_json
                 FROM delivery_summaries
                 WHERE +agent_id = ? AND evidence_id IN ({placeholders})"
            );
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(
                params_from_iter(std::iter::once(agent_id).chain(chunk.iter().copied())),
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )?;
            for row in rows {
                let (evidence_id, payload) = row?;
                delivery_summary_rows_read += 1;
                let summary: DeliverySummaryRecord = serde_json::from_str(&payload)?;
                if !summary.text.is_empty() {
                    if let Some(expected_work_id) = round_evidence_to_work.get(&evidence_id) {
                        if summary.work_item_id == *expected_work_id {
                            cursor_by_work_item.remove(expected_work_id);
                            delivery_summaries_by_work_item
                                .insert(expected_work_id.clone(), summary);
                        }
                    }
                }
            }
        }
    }
    tx.commit()?;

    Ok(SelectedWorkCompletionEvidence {
        briefs_by_id,
        transcript_entries_by_id,
        messages_by_id,
        delivery_summaries_by_work_item,
        brief_rows_read,
        transcript_rows_read,
        message_rows_read,
        delivery_summary_header_rows_scanned,
        delivery_summary_rows_read,
    })
}
