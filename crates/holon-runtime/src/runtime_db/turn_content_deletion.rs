//! Turn-scoped conversation content deletion.
//!
//! Deletes one settled turn's conversation content in a single transaction:
//! physically removes turn-exclusive evidence rows, erases body copies held in
//! retained rows, invalidates derived context artifacts, and records the
//! authoritative `content_deleted_at` marker. Fail-closed: any unmet safety
//! check aborts with a typed conflict before any row changes. See
//! docs/rfcs/conversation-turn-deletion.md.

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use holon_domain::conversation::ConversationSourceKind;
use holon_domain::TurnRecord;
use holon_storage::index_outbox::{
    insert_runtime_index_changes_tx, RuntimeIndexChange, RuntimeIndexOperation,
};

use crate::runtime_db::conversation::bump_turn_revision_tx;
use crate::runtime_db::RuntimeDb;

/// Evidence tables whose rows carry conversation bodies and are keyed by
/// `(agent_id, turn_id)`. Turn-exclusive rows are removed physically.
const EVIDENCE_TABLES: [&str; 8] = [
    "messages",
    "transcript_entries",
    "tool_executions",
    "model_requests",
    "model_responses",
    "briefs",
    "delivery_summaries",
    "artifact_metadata",
];

/// `conversation_source_revisions.source_kind` values joined against their own
/// turn-content bearing evidence tables for shared-content checks. Derived from
/// the single source-kind registry so a new kind cannot silently skip the check.
fn source_kind_tables() -> Vec<(&'static str, &'static str)> {
    ConversationSourceKind::ALL
        .iter()
        .filter(|kind| kind.shares_exclusive_content_table())
        .map(|kind| (kind.as_str(), kind.evidence_table()))
        .collect()
}

/// Canonical InputEvidence families physically removed with turn content.
const INPUT_EVIDENCE_FAMILIES: [(&str, &str); 4] = [
    ("message", "messages"),
    ("tool_execution", "tool_executions"),
    ("brief", "briefs"),
    ("transcript", "transcript_entries"),
];

/// Managed artifact path prefixes eligible for post-commit asynchronous
/// unlink. Paths are evidence, never authority to touch arbitrary files.
const ARTIFACT_PATH_PREFIXES: [&str; 3] = ["tool-artifacts/", "media/inbox/", "media/generated/"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnContentDeletionError {
    NotFound,
    Conflict(TurnContentDeletionConflict),
}

impl std::fmt::Display for TurnContentDeletionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "turn not found for this agent"),
            Self::Conflict(conflict) => write!(f, "{conflict}"),
        }
    }
}

impl std::error::Error for TurnContentDeletionError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum TurnContentDeletionConflict {
    /// The turn is still executing or holds uncommitted results.
    ActiveExecution,
    /// A nonterminal whole-agent deletion owns the explicit archive snapshot.
    AgentArchiveInProgress,
    /// The confirmed scope changed before submission.
    RevisionConflict,
    /// Turn content is shared with another turn or a replay chain.
    SharedContent,
    /// Retained for compatibility with callers of the legacy eligibility check.
    SealedReference,
}

impl std::fmt::Display for TurnContentDeletionConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ActiveExecution => write!(
                f,
                "turn is still executing or holds unsettled results; stop execution and retry after settlement"
            ),
            Self::AgentArchiveInProgress => {
                write!(f, "whole-agent deletion with archival already owns this agent's content")
            }
            Self::RevisionConflict => {
                write!(f, "turn revision changed; re-confirm the deletion scope")
            }
            Self::SharedContent => write!(
                f,
                "turn content is shared with another turn; refusing partial deletion"
            ),
            Self::SealedReference => {
                write!(f, "sealed input-evidence eligibility still requires this content")
            }
        }
    }
}

/// Confirmation impact scope for a turn deletion. Never carries bodies.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct TurnContentDeletionPreview {
    pub agent_id: String,
    pub turn_id: String,
    pub turn_index: u64,
    pub revision: u64,
    pub input_count: usize,
    pub brief_count: usize,
    pub tool_execution_count: usize,
    pub transcript_count: usize,
    pub already_deleted: bool,
    pub content_deleted_at: Option<String>,
    /// Human-readable handling notes for derived content (episodes,
    /// compression, search index, artifacts). No bodies.
    pub derived_handling: Vec<&'static str>,
}

/// Successful deletion outcome. `already_deleted` retries keep the first
/// timestamp and bump no revision.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct TurnContentDeletion {
    pub agent_id: String,
    pub turn_id: String,
    pub turn_index: u64,
    pub content_deleted_at: String,
    pub revision: u64,
    pub already_deleted: bool,
    pub removed_evidence: usize,
    pub invalidated_episodes: usize,
}

struct TargetTurn {
    turn_id: String,
    turn_index: u64,
    record: TurnRecord,
    content_deleted_at: Option<String>,
    revision: u64,
}

/// Turn-exclusive evidence discovered through canonical associations.
#[derive(Default)]
struct TurnEvidence {
    /// `(table, evidence_id)` pairs.
    rows: Vec<(&'static str, String)>,
}

impl TurnEvidence {
    fn ids_for(&self, table: &str) -> Vec<String> {
        self.rows
            .iter()
            .filter(|(row_table, _)| *row_table == table)
            .map(|(_, id)| id.clone())
            .collect()
    }

    fn all_ids(&self) -> Vec<String> {
        self.rows.iter().map(|(_, id)| id.clone()).collect()
    }
}

pub fn preview_turn_content_deletion(
    db: &RuntimeDb,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<TurnContentDeletionPreview>> {
    db.with_read(|connection| {
        let transaction = connection.unchecked_transaction()?;
        let Some(target) = load_target_turn(&transaction, agent_id, turn_id)? else {
            return Ok(None);
        };
        let evidence = collect_turn_evidence(&transaction, agent_id, &target)?;
        Ok(Some(TurnContentDeletionPreview {
            agent_id: agent_id.to_owned(),
            turn_id: target.turn_id.clone(),
            turn_index: target.turn_index,
            revision: target.revision,
            input_count: evidence.ids_for("messages").len(),
            brief_count: evidence.ids_for("briefs").len(),
            tool_execution_count: evidence.ids_for("tool_executions").len(),
            transcript_count: evidence.ids_for("transcript_entries").len(),
            already_deleted: target.content_deleted_at.is_some(),
            content_deleted_at: target.content_deleted_at.clone(),
            derived_handling: vec![
                "episode summaries covering this turn are invalidated and rebuilt from surviving history",
                "search index entries are removed asynchronously; reads verify main-database state",
                "turn-exclusive artifact files are unlinked asynchronously; downloads stop at commit",
            ],
        }))
    })
}

pub fn delete_turn_content(
    db: &RuntimeDb,
    agent_id: &str,
    turn_id: &str,
    expected_revision: Option<u64>,
    now: DateTime<Utc>,
) -> Result<Result<TurnContentDeletion, TurnContentDeletionError>> {
    let agent_home = agent_home_dir_for_db(db, agent_id);
    let canonical_agent_home = agent_home
        .as_deref()
        .and_then(|dir| std::fs::canonicalize(dir).ok());
    let result = db.transaction(|tx| {
        let Some(target) = load_target_turn(tx, agent_id, turn_id)? else {
            return Ok(Err(TurnContentDeletionError::NotFound));
        };
        if let Some(deleted_at) = target.content_deleted_at.as_deref() {
            // Idempotent retry: the first deletion timestamp is authoritative
            // and never rewritten.
            return Ok(Ok(TurnContentDeletion {
                agent_id: agent_id.to_owned(),
                turn_id: target.turn_id,
                turn_index: target.turn_index,
                content_deleted_at: deleted_at.to_owned(),
                revision: target.revision,
                already_deleted: true,
                removed_evidence: 0,
                invalidated_episodes: 0,
            }));
        }
        // Archive admission records the job and archive path in one write
        // transaction. Check here so a new deletion either commits before
        // admission (and is excluded) or cannot change the archive inputs.
        if exists(
            tx,
            "SELECT 1 FROM agent_deletion_jobs
              WHERE agent_id = ?1
                AND status NOT IN ('completed', 'abandoned')
                AND json_extract(payload_json, '$.archive_path') IS NOT NULL",
            &[agent_id],
        )? {
            return Ok(Err(TurnContentDeletionError::Conflict(
                TurnContentDeletionConflict::AgentArchiveInProgress,
            )));
        }
        if let Some(expected) = expected_revision {
            if expected != target.revision {
                return Ok(Err(TurnContentDeletionError::Conflict(
                    TurnContentDeletionConflict::RevisionConflict,
                )));
            }
        }
        let evidence = collect_turn_evidence(tx, agent_id, &target)?;
        if let Some(conflict) = audit_deletion_conflicts(tx, agent_id, &target, &evidence)? {
            return Ok(Err(TurnContentDeletionError::Conflict(conflict)));
        }

        // Collect derived inputs before removing the source rows.
        let tool_payloads = tool_execution_payloads(tx, agent_id, &target)?;
        let shared_paths = shared_artifact_paths(
            tx,
            agent_id,
            &target,
            agent_home.as_deref(),
            canonical_agent_home.as_deref(),
        )?;
        let artifact_paths: Vec<String> = managed_artifact_paths(
            &tool_payloads,
            agent_home.as_deref(),
            canonical_agent_home.as_deref(),
        )
        .into_iter()
        .filter(|path| !shared_paths.contains(path))
        .collect();

        mark_input_evidence_pruned(tx, agent_id, &target)?;
        let _ = super::input_evidence_snapshot::bump_input_evidence_mutation_tx(tx, agent_id, 1)?;
        let removed_evidence = remove_exclusive_evidence(tx, agent_id, &target, &evidence, now)?;
        scrub_retained_payloads(tx, agent_id, &target)?;
        let invalidated_episodes = invalidate_episodes(tx, agent_id, &target, now)?;
        update_agent_working_memory(tx, agent_id, &target, &evidence)?;
        enqueue_artifact_deletions(tx, agent_id, &artifact_paths, now)?;

        let deleted_at = holon_storage::codec::timestamp(now);
        let revision =
            bump_turn_revision_tx(tx, agent_id, &target.turn_id, true, true, now)?.summary;
        let _ = holon_storage::sequences::allocate_runtime_sequence_tx(
            tx,
            super::cached_scoped_evidence_reader::TURN_CONTENT_DELETION_SEQUENCE_DOMAIN,
            &holon_storage::sequences::agent_sequence_scope(agent_id),
        )?;
        tx.execute(
            "UPDATE turn_records
                SET content_deleted_at = ?3,
                    payload_json = ?4
              WHERE agent_id = ?1 AND turn_id = ?2 AND content_deleted_at IS NULL",
            params![
                agent_id,
                turn_id,
                deleted_at,
                erased_payload_json(&target.record)?
            ],
        )?;
        append_deletion_audit_event(tx, agent_id, turn_id, &deleted_at)?;
        Ok(Ok(TurnContentDeletion {
            agent_id: agent_id.to_owned(),
            turn_id: target.turn_id,
            turn_index: target.turn_index,
            content_deleted_at: deleted_at,
            revision,
            already_deleted: false,
            removed_evidence,
            invalidated_episodes,
        }))
    })?;
    if result.is_ok() {
        db.evidence_cache().evict_agent(agent_id);
    }
    Ok(result)
}

fn load_target_turn(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<TargetTurn>> {
    validate_turn_id(turn_id)?;
    let row = connection
        .query_row(
            "SELECT turns.payload_json,
                    turns.turn_index,
                    turns.content_deleted_at,
                    COALESCE(revisions.summary_revision, 1)
             FROM turn_records AS turns
             LEFT JOIN conversation_turn_revisions AS revisions
               ON revisions.agent_id = turns.agent_id
              AND revisions.turn_id = turns.turn_id
             WHERE turns.agent_id = ?1 AND turns.turn_id = ?2",
            params![agent_id, turn_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((payload_json, turn_index, content_deleted_at, revision)) = row else {
        return Ok(None);
    };
    let record: TurnRecord = serde_json::from_str(&payload_json)?;
    Ok(Some(TargetTurn {
        turn_id: turn_id.to_owned(),
        turn_index: u64::try_from(turn_index).unwrap_or(0),
        record,
        content_deleted_at,
        revision: u64::try_from(revision).unwrap_or(1),
    }))
}

fn validate_turn_id(turn_id: &str) -> Result<()> {
    ensure!(
        !turn_id.is_empty() && turn_id.len() <= 128 && turn_id.chars().all(is_turn_id_char),
        "invalid turn id"
    );
    Ok(())
}

fn is_turn_id_char(candidate: char) -> bool {
    candidate.is_ascii_alphanumeric() || matches!(candidate, '_' | '-' | ':')
}

fn collect_turn_evidence(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
) -> Result<TurnEvidence> {
    let mut rows = Vec::new();
    for table in EVIDENCE_TABLES {
        let mut statement = tx.prepare(&format!(
            "SELECT evidence_id FROM {table} WHERE agent_id = ?1 AND turn_id = ?2"
        ))?;
        let ids = statement
            .query_map(params![agent_id, target.turn_id], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.extend(ids.into_iter().map(|id| (table, id)));
    }
    Ok(TurnEvidence { rows })
}

fn placeholders(count: usize) -> String {
    std::iter::repeat("?")
        .take(count)
        .collect::<Vec<_>>()
        .join(",")
}

/// Safety checks that reject the whole deletion. Runs before any mutation.
fn audit_deletion_conflicts(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
    evidence: &TurnEvidence,
) -> Result<Option<TurnContentDeletionConflict>> {
    // The turn itself must be terminal.
    let terminal = tx.query_row(
        "SELECT terminal_kind IS NOT NULL FROM turn_records
          WHERE agent_id = ?1 AND turn_id = ?2",
        params![agent_id, target.turn_id],
        |row| row.get::<_, bool>(0),
    )?;
    // Unsettled results that reference this turn.
    let unsettled = exists(
        tx,
        "SELECT 1 FROM task_result_settlements
          WHERE agent_id = ?1 AND parent_turn_id = ?2 AND state <> 'settled'",
        &[agent_id, &target.turn_id],
    )?;
    let queue_claimed = exists(
        tx,
        "SELECT 1 FROM queue_entries
          WHERE agent_id = ?1
            AND status IN ('queued','dequeued','interrupted','interjected')
            AND message_id IN (
              SELECT message_id FROM conversation_input_assignments
               WHERE agent_id = ?1 AND turn_id = ?2
            )",
        &[agent_id, &target.turn_id],
    )?;
    let open_attempt = exists(
        tx,
        "SELECT 1 FROM execution_protocol_attempts
          WHERE agent_id = ?1 AND lifecycle_state = 'open'
            AND json_extract(payload_json, '$.turn_id') = ?2",
        &[agent_id, &target.turn_id],
    )?;
    let unfinished_dispatch_memory = exists(
        tx,
        "SELECT 1 FROM dispatch_memory_checkpoints
          WHERE agent_id = ?1 AND turn_id = ?2 AND state <> 'done'",
        &[agent_id, &target.turn_id],
    )?;
    let active_execution_binding = exists(
        tx,
        "SELECT 1 FROM agent_states
          WHERE agent_id = ?1
            AND json_extract(payload_json, '$.current_run_id') IS NOT NULL
            AND json_extract(payload_json, '$.current_execution_binding.turn_id') = ?2",
        &[agent_id, &target.turn_id],
    )?;
    if !terminal
        || unsettled
        || queue_claimed
        || open_attempt
        || unfinished_dispatch_memory
        || active_execution_binding
    {
        return Ok(Some(TurnContentDeletionConflict::ActiveExecution));
    }

    // Evidence shared through the activity spine of another turn.
    for (source_kind, table) in source_kind_tables() {
        let ids = evidence.ids_for(table);
        if ids.is_empty() {
            continue;
        }
        let mut bindings = vec![agent_id.to_owned(), source_kind.to_owned()];
        bindings.extend(ids);
        bindings.push(target.turn_id.clone());
        let sql = format!(
            "SELECT 1 FROM conversation_source_revisions
              WHERE agent_id = ? AND source_kind = ?
                AND source_id IN ({})
                AND turn_id IS NOT ?",
            placeholders(bindings.len() - 3)
        );
        let shared = {
            let mut statement = tx.prepare(&sql)?;
            statement.exists(rusqlite::params_from_iter(bindings.iter()))?
        };
        if shared {
            return Ok(Some(TurnContentDeletionConflict::SharedContent));
        }
    }

    // Another turn's payload claims the same evidence ids.
    let all_ids = evidence.all_ids();
    if !all_ids.is_empty() {
        for json_path in [
            "$.input_message_ids",
            "$.tool_execution_ids",
            "$.produced_brief_ids",
            "$.delivery_summary_ids",
        ] {
            let mut bindings = vec![json_path.to_owned(), agent_id.to_owned()];
            bindings.push(target.turn_id.clone());
            bindings.extend(all_ids.clone());
            let sql = format!(
                "SELECT 1 FROM turn_records AS t, json_each(t.payload_json, ?1) AS j
                  WHERE t.agent_id = ?2 AND t.turn_id <> ?3 AND j.value IN ({})",
                placeholders(bindings.len() - 3)
            );
            let shared = {
                let mut statement = tx.prepare(&sql)?;
                statement.exists(rusqlite::params_from_iter(bindings.iter()))?
            };
            if shared {
                return Ok(Some(TurnContentDeletionConflict::SharedContent));
            }
        }
    }

    // Replay chains through this turn must not be rewritten.
    if exists(
        tx,
        "SELECT 1 FROM turn_records WHERE agent_id = ?1 AND replay_source_turn_id = ?2",
        &[agent_id, &target.turn_id],
    )? {
        return Ok(Some(TurnContentDeletionConflict::SharedContent));
    }

    // Historical eligibility is not a live reference. The canonical checks
    // above protect actual consumers; the deletion transaction records prunes.
    Ok(None)
}

fn exists(tx: &Transaction<'_>, sql: &str, bindings: &[&str]) -> Result<bool> {
    let mut statement = tx.prepare(sql)?;
    Ok(statement.exists(rusqlite::params_from_iter(bindings.iter()))?)
}

fn tool_execution_payloads(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
) -> Result<Vec<Value>> {
    let mut statement = tx
        .prepare("SELECT payload_json FROM tool_executions WHERE agent_id = ?1 AND turn_id = ?2")?;
    let payloads = statement
        .query_map(params![agent_id, target.turn_id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    Ok(payloads
        .into_iter()
        .map(|payload| serde_json::from_str(&payload).unwrap_or(Value::Null))
        .collect())
}

/// Derive `<data_dir>/agents/<agent_id>` from `<data_dir>/state/runtime.sqlite`.
/// Standalone unit-test DBs not located under `state/` return `None` so external
/// absolute paths are never guessed.
fn agent_home_dir_for_db(db: &RuntimeDb, agent_id: &str) -> Option<PathBuf> {
    if agent_id.is_empty()
        || agent_id.contains('/')
        || agent_id.contains('\\')
        || agent_id.contains("..")
    {
        return None;
    }
    let state_dir = db.path().parent()?;
    if state_dir.file_name().and_then(|name| name.to_str()) != Some("state") {
        return None;
    }
    let data_dir = state_dir.parent()?;
    Some(data_dir.join("agents").join(agent_id))
}

/// Managed artifact paths referenced by removed tool executions. Only
/// `tool-artifacts/` and `media/` prefixed paths under the agent home
/// qualify; other strings are never treated as deletable files.
fn managed_artifact_paths(
    tool_payloads: &[Value],
    agent_home: Option<&std::path::Path>,
    canonical_agent_home: Option<&std::path::Path>,
) -> Vec<String> {
    let mut paths = std::collections::BTreeSet::new();
    for payload in tool_payloads {
        collect_artifact_paths(payload, agent_home, canonical_agent_home, &mut paths);
    }
    paths.into_iter().collect()
}

/// Managed artifact paths referenced by any other turn of this agent. A
/// path shared with a surviving turn is neither unlinked nor fenced: later
/// turns may legitimately reference media or tool artifacts produced by an
/// earlier turn, so the file only becomes deletable with the last
/// referencing turn.
fn shared_artifact_paths(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
    agent_home: Option<&std::path::Path>,
    canonical_agent_home: Option<&std::path::Path>,
) -> Result<std::collections::BTreeSet<String>> {
    let mut statement = tx.prepare(
        "SELECT payload_json FROM tool_executions
          WHERE agent_id = ?1 AND turn_id <> ?2",
    )?;
    let payloads = statement
        .query_map(params![agent_id, target.turn_id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut shared = std::collections::BTreeSet::new();
    for payload in payloads {
        let value: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        collect_artifact_paths(&value, agent_home, canonical_agent_home, &mut shared);
    }
    Ok(shared)
}

fn validate_managed_relative_path(relative: &str) -> Option<String> {
    if relative.contains("..") || relative.contains('\0') || relative.contains('\\') {
        return None;
    }
    for prefix in ARTIFACT_PATH_PREFIXES {
        if let Some(rest) = relative.strip_prefix(prefix) {
            if !rest.is_empty() && !rest.starts_with('/') {
                return Some(relative.to_owned());
            }
        }
    }
    None
}

fn normalize_managed_artifact_relative_path(
    path: &str,
    agent_home: Option<&std::path::Path>,
    canonical_agent_home: Option<&std::path::Path>,
) -> Option<String> {
    if path.contains("..") || path.contains('\0') {
        return None;
    }
    if let Some(valid) = validate_managed_relative_path(path) {
        return Some(valid);
    }
    // Absolute paths qualify ONLY when anchored under this agent's home directory
    // (`<data_dir>/agents/<agent_id>`). Never fold external workspace paths or
    // another agent's artifacts into this agent's managed deletion queue.
    let raw_path = std::path::Path::new(path);
    if !raw_path.is_absolute() {
        return None;
    }
    let stripped = agent_home
        .and_then(|home| raw_path.strip_prefix(home).ok())
        .or_else(|| canonical_agent_home.and_then(|home| raw_path.strip_prefix(home).ok()))
        .and_then(|rel| rel.to_str().map(str::to_owned))
        .or_else(|| {
            let canonical_home = canonical_agent_home?;
            let canonical_file = std::fs::canonicalize(raw_path).ok()?;
            canonical_file
                .strip_prefix(canonical_home)
                .ok()
                .and_then(|rel| rel.to_str().map(str::to_owned))
        })?;
    validate_managed_relative_path(&stripped)
}

fn collect_artifact_paths(
    value: &Value,
    agent_home: Option<&std::path::Path>,
    canonical_agent_home: Option<&std::path::Path>,
    paths: &mut std::collections::BTreeSet<String>,
) {
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                if key == "path" {
                    if let Value::String(path) = item {
                        if let Some(relative) = normalize_managed_artifact_relative_path(
                            path,
                            agent_home,
                            canonical_agent_home,
                        ) {
                            paths.insert(relative);
                            continue;
                        }
                    }
                    collect_artifact_paths(item, agent_home, canonical_agent_home, paths);
                } else {
                    collect_artifact_paths(item, agent_home, canonical_agent_home, paths);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_artifact_paths(item, agent_home, canonical_agent_home, paths);
            }
        }
        _ => {}
    }
}

fn remove_exclusive_evidence(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
    evidence: &TurnEvidence,
    now: DateTime<Utc>,
) -> Result<usize> {
    let mut removed = 0usize;
    for table in EVIDENCE_TABLES {
        removed += tx.execute(
            &format!("DELETE FROM {table} WHERE agent_id = ?1 AND turn_id = ?2"),
            params![agent_id, target.turn_id],
        )?;
    }
    tx.execute(
        "DELETE FROM conversation_source_revisions WHERE agent_id = ?1 AND turn_id = ?2",
        params![agent_id, target.turn_id],
    )?;
    tx.execute(
        "DELETE FROM conversation_input_assignments WHERE agent_id = ?1 AND turn_id = ?2",
        params![agent_id, target.turn_id],
    )?;

    let mut changes = Vec::new();
    for (table, id) in &evidence.rows {
        let (source_kind, source_ref) = match *table {
            "messages" => ("message", format!("message:{id}")),
            "transcript_entries" => ("transcript", format!("transcript:{id}")),
            "briefs" => ("brief", format!("brief:{id}")),
            _ => {
                // Tool, model and delivery rows are not memory index sources.
                continue;
            }
        };
        changes.push(RuntimeIndexChange {
            agent_id: agent_id.to_owned(),
            source_kind: source_kind.to_owned(),
            source_id: id.clone(),
            source_ref,
            operation: RuntimeIndexOperation::Delete,
            source_updated_at: Some(now),
            reason: "turn_content_deleted".to_owned(),
        });
    }
    insert_runtime_index_changes_tx(tx, &changes)?;
    Ok(removed)
}

/// Erase body copies held in retained rows: settled execution attempts,
/// settled task-result settlements, and audit projections.
fn scrub_retained_payloads(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
) -> Result<()> {
    tx.execute(
        "UPDATE execution_protocol_attempts
            SET payload_json = json_set(
                  json_set(payload_json, '$.input_projection.rendered', ''),
                  '$.input_projection.rendered_bytes', 0)
          WHERE agent_id = ?1
            AND json_extract(payload_json, '$.turn_id') = ?2",
        params![agent_id, target.turn_id],
    )?;
    tx.execute(
        "UPDATE task_result_settlements
            SET payload_json = json_set(
                  json_set(payload_json, '$.source_projection.rendered', ''),
                  '$.reply_projection.rendered', '')
          WHERE agent_id = ?1 AND parent_turn_id = ?2 AND state = 'settled'",
        params![agent_id, target.turn_id],
    )?;
    // Audit projections: strip body-bearing fields for this turn's events so
    // replay cannot leak content; diagnostics keep kind, ids, and timestamps.
    // Both redactions touch only `$.data.*` body fields and preserve every
    // projection-effect classification input.
    super::observer_sync::run_trusted_audit_event_redaction(tx, |redaction| {
        redaction.redact_json_data_fields(
            "agent_id = ?1
               AND kind = 'tool_executed'
               AND (json_extract(data_json, '$.data.turn_id') = ?2
                    OR json_extract(data_json, '$.turn_id') = ?2)",
            params![agent_id, target.turn_id],
            &[
                "$.data.input",
                "$.data.text_preview",
                "$.data.last_assistant_preview",
                "$.data.exec_command_cmd",
                "$.data.exec_command_display",
                "$.data.exec_command_batch_items",
                "$.data.summary",
                "$.data.error",
            ],
        )?;
        redaction.redact_json_data_fields(
            "agent_id = ?1
               AND kind IN ('operator_interjection_admitted',
                            'text_only_round_observed',
                            'turn_local_checkpoint_recorded',
                            'lineage_retry_exhausted',
                            'provider_failed_needs_recovery',
                            'deferred_to_fallback',
                            'work_item_completion_report_candidate_promoted')
               AND (json_extract(data_json, '$.data.turn_id') = ?2
                    OR json_extract(data_json, '$.turn_id') = ?2)",
            params![agent_id, target.turn_id],
            &[
                "$.data.text_preview",
                "$.data.last_assistant_preview",
                "$.data.operator_message",
            ],
        )?;
        Ok(())
    })?;
    Ok(())
}

fn invalidate_episodes(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
    now: DateTime<Utc>,
) -> Result<usize> {
    // Match by source membership AND turn-index interval: hard-capped and
    // fallback episodes may omit source turn ids.
    let mut statement = tx.prepare(
        "SELECT episode_id FROM context_episode_anchors
          WHERE agent_id = ?1
            AND (
              EXISTS (
                SELECT 1 FROM json_each(payload_json, '$.source_turn_ids') AS s
                 WHERE s.value = ?2
              )
              OR (start_turn_index <= ?3 AND ?3 <= end_turn_index)
            )",
    )?;
    let episode_ids = statement
        .query_map(
            params![
                agent_id,
                target.turn_id,
                i64::try_from(target.turn_index).unwrap_or(0)
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut changes = Vec::new();
    for episode_id in &episode_ids {
        tx.execute(
            "DELETE FROM context_episode_anchors WHERE episode_id = ?1",
            params![episode_id],
        )?;
        changes.push(RuntimeIndexChange {
            agent_id: agent_id.to_owned(),
            source_kind: "context_episode".to_owned(),
            source_id: episode_id.clone(),
            source_ref: format!("episode:{episode_id}"),
            operation: RuntimeIndexOperation::Delete,
            source_updated_at: Some(now),
            reason: "turn_content_deleted".to_owned(),
        });
    }
    insert_runtime_index_changes_tx(tx, &changes)?;
    Ok(episode_ids.len())
}

fn update_agent_working_memory(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
    evidence: &TurnEvidence,
) -> Result<()> {
    let epoch = tx
        .query_row(
            "SELECT COALESCE(json_extract(payload_json,
                     '$.working_memory.compression_epoch'), 0)
             FROM agent_states WHERE agent_id = ?1",
            params![agent_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0);
    tx.execute(
        "UPDATE agent_states
            SET payload_json = json_set(payload_json,
                  '$.working_memory.compression_epoch', ?2)
          WHERE agent_id = ?1",
        params![agent_id, epoch + 1],
    )?;
    let builder_touches = tx
        .query_row(
            "SELECT EXISTS (
               SELECT 1 FROM json_each(payload_json,
                       '$.working_memory.active_episode_builder.source_turn_ids') AS s
                WHERE s.value = ?2)
             FROM agent_states WHERE agent_id = ?1",
            params![agent_id, target.turn_id],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    if builder_touches {
        tx.execute(
            "UPDATE agent_states
                SET payload_json = json_remove(
                      payload_json,
                      '$.working_memory.active_episode_builder',
                      '$.working_memory.active_episode_id')
              WHERE agent_id = ?1",
            params![agent_id],
        )?;
    }
    clear_deleted_turn_agent_state_references(tx, agent_id, target, evidence)?;
    Ok(())
}

/// Clear idle terminal `current_execution_binding` and `current_turn_id`
/// pointers whose turn or source message was just deleted so subsequent
/// activation/bootstrap and mandatory InputEvidence preparation do not try to
/// load the erased turn or source message.
fn clear_deleted_turn_agent_state_references(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
    evidence: &TurnEvidence,
) -> Result<()> {
    let refs: Option<(
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.current_run_id'),
                    json_extract(payload_json, '$.current_turn_id'),
                    json_extract(payload_json, '$.current_execution_binding.turn_id'),
                    json_extract(payload_json, '$.current_execution_binding.source_message_id')
             FROM agent_states WHERE agent_id = ?1",
            params![agent_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((current_run_id, current_turn_id, binding_turn_id, binding_source_message_id)) = refs
    else {
        return Ok(());
    };
    if current_run_id.is_some() {
        return Ok(());
    }
    let deleted_messages = evidence.ids_for("messages");
    let clear_binding = binding_turn_id.as_deref() == Some(target.turn_id.as_str())
        || binding_source_message_id
            .as_deref()
            .is_some_and(|message_id| deleted_messages.iter().any(|id| id == message_id));
    let clear_turn_id = current_turn_id.as_deref() == Some(target.turn_id.as_str());
    if clear_binding && clear_turn_id {
        tx.execute(
            "UPDATE agent_states
                SET payload_json = json_remove(
                      payload_json,
                      '$.current_execution_binding',
                      '$.current_turn_id'
                    )
              WHERE agent_id = ?1",
            params![agent_id],
        )?;
    } else if clear_binding {
        tx.execute(
            "UPDATE agent_states
                SET payload_json = json_remove(payload_json, '$.current_execution_binding')
              WHERE agent_id = ?1",
            params![agent_id],
        )?;
    } else if clear_turn_id {
        tx.execute(
            "UPDATE agent_states
                SET payload_json = json_remove(payload_json, '$.current_turn_id')
              WHERE agent_id = ?1",
            params![agent_id],
        )?;
    }
    Ok(())
}

/// One queued asynchronous artifact unlink. Paths are agent-home-relative and
/// confined to managed prefixes by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingArtifactDeletion {
    pub agent_id: String,
    pub relative_path: String,
    incarnation: Option<u64>,
}

// A legacy pending row can lack an identity; legacy identities without an
// explicit incarnation are generation 1 (the identity decoder's default).
const PENDING_ARTIFACT_INCARNATION: &str =
    "CASE WHEN i.agent_id IS NOT NULL THEN COALESCE(json_extract(i.payload_json, '$.incarnation'), 1) END";

/// Lists queued artifact deletions for the async unlink worker. Crashes and
/// restarts resume from this queue.
pub fn pending_artifact_deletions(db: &RuntimeDb) -> Result<Vec<PendingArtifactDeletion>> {
    db.with_read(|connection| {
        let mut statement = connection.prepare(&format!(
            "SELECT p.agent_id, p.relative_path, {PENDING_ARTIFACT_INCARNATION}
               FROM pending_artifact_deletions p
               LEFT JOIN agent_identities i ON i.agent_id = p.agent_id"
        ))?;
        let rows = statement
            .query_map([], |row| {
                Ok(PendingArtifactDeletion {
                    agent_id: row.get(0)?,
                    relative_path: row.get(1)?,
                    incarnation: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// Recheck a listed row under the agent-home cleanup lock before touching disk.
/// A durable whole-agent deletion owns the row until Finalize (or abandonment).
pub(crate) fn pending_artifact_unlink_is_current(
    db: &RuntimeDb,
    item: &PendingArtifactDeletion,
) -> Result<bool> {
    db.with_read(|connection| {
        Ok(connection.query_row(
            &format!(
                "SELECT EXISTS(
                   SELECT 1 FROM pending_artifact_deletions p
                   LEFT JOIN agent_identities i ON i.agent_id = p.agent_id
                   WHERE p.agent_id = ?1 AND p.relative_path = ?2
                     AND ({PENDING_ARTIFACT_INCARNATION}) IS ?3
                     AND NOT EXISTS (
                       SELECT 1 FROM agent_deletion_jobs j WHERE j.agent_id = p.agent_id
                         AND j.status NOT IN ('completed', 'abandoned')
                     )
                 )"
            ),
            params![item.agent_id, item.relative_path, item.incarnation],
            |row| row.get(0),
        )?)
    })
}

pub(crate) fn pending_artifact_archive_exclusions(
    db: &RuntimeDb,
    agent_id: &str,
) -> Result<HashSet<PathBuf>> {
    db.with_read(|connection| {
        let mut stmt = connection
            .prepare("SELECT relative_path FROM pending_artifact_deletions WHERE agent_id = ?1")?;
        let paths = stmt
            .query_map([agent_id], |row| row.get::<_, String>(0).map(PathBuf::from))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(paths)
    })
}

/// Removes one queue row after the unlink succeeded (or the file is already
/// gone); failed unlinks keep their row and retry on the next pass.
pub fn remove_pending_artifact_deletion(
    db: &RuntimeDb,
    agent_id: &str,
    relative_path: &str,
) -> Result<()> {
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM pending_artifact_deletions
              WHERE agent_id = ?1 AND relative_path = ?2",
            params![agent_id, relative_path],
        )?;
        Ok(())
    })
}

/// True when the pending queue currently fences this agent-home-relative
/// path. Reads block from deletion-commit time, not from unlink time.
///
/// Agent-scoped: the queue's primary key is `(agent_id, relative_path)`, so
/// another agent's pending deletion of the same relative path must not fence
/// this agent's file. `None` keeps the fail-closed cross-agent check for
/// callers that cannot attribute a legacy alias to one agent.
pub fn pending_artifact_deletion_exists(
    db: &RuntimeDb,
    agent_id: Option<&str>,
    relative_path: &str,
) -> Result<bool> {
    db.with_read(|connection| {
        let exists: bool = match agent_id {
            Some(agent_id) => connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM pending_artifact_deletions
                  WHERE agent_id = ?1 AND relative_path = ?2)",
                params![agent_id, relative_path],
                |row| row.get(0),
            )?,
            None => connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM pending_artifact_deletions
                  WHERE relative_path = ?1)",
                params![relative_path],
                |row| row.get(0),
            )?,
        };
        Ok(exists)
    })
}

fn mark_input_evidence_pruned(
    tx: &Transaction<'_>,
    agent_id: &str,
    target: &TargetTurn,
) -> Result<()> {
    // Retention leaves a parent relation so Output can find missing children;
    // privacy deletion erases that relation even when the child body is gone.
    tx.execute(
        "UPDATE input_evidence_prune_tombstones SET related_turn_id=NULL
         WHERE agent_id=?1 AND family='transcript' AND related_turn_id=?2",
        params![agent_id, target.turn_id],
    )?;
    for (family, table) in INPUT_EVIDENCE_FAMILIES {
        let sql = format!(
            "INSERT INTO input_evidence_prune_tombstones
                (agent_id,identity_incarnation,family,record_id,prune_revision)
             SELECT agent_id,identity_incarnation,?3,evidence_id,input_evidence_revision+1
             FROM {table}
             WHERE agent_id=?1 AND turn_id=?2 AND identity_incarnation IS NOT NULL
             ON CONFLICT DO NOTHING"
        );
        tx.execute(&sql, params![agent_id, target.turn_id, family])?;
    }
    tx.execute(
        "INSERT INTO input_evidence_prune_tombstones
            (agent_id,identity_incarnation,family,record_id,prune_revision)
         SELECT agent_id,identity_incarnation,'turn',turn_id,input_evidence_revision+1
         FROM turn_records
         WHERE agent_id=?1 AND turn_id=?2 AND identity_incarnation IS NOT NULL
         ON CONFLICT DO NOTHING",
        params![agent_id, target.turn_id],
    )?;
    // The erased Turn remains a conversation address, not readable InputEvidence.
    tx.execute(
        "UPDATE turn_records SET identity_incarnation=NULL,input_evidence_revision=NULL,
            input_evidence_birth_seq=NULL WHERE agent_id=?1 AND turn_id=?2",
        params![agent_id, target.turn_id],
    )?;
    Ok(())
}

fn enqueue_artifact_deletions(
    tx: &Transaction<'_>,
    agent_id: &str,
    artifact_paths: &[String],
    now: DateTime<Utc>,
) -> Result<()> {
    if artifact_paths.is_empty() {
        return Ok(());
    }
    let deleted_at = holon_storage::codec::timestamp(now);
    for path in artifact_paths {
        tx.execute(
            "INSERT INTO pending_artifact_deletions (agent_id, relative_path, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(agent_id, relative_path) DO NOTHING",
            params![agent_id, path, deleted_at],
        )?;
    }
    Ok(())
}

fn erased_payload_json(record: &TurnRecord) -> Result<String> {
    let mut erased = record.clone();
    erased.erase_conversation_content();
    Ok(serde_json::to_string(&erased)?)
}

fn append_deletion_audit_event(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_id: &str,
    deleted_at: &str,
) -> Result<()> {
    let event = holon_domain::AuditEvent::legacy(
        "turn_content_deleted",
        serde_json::json!({
            "agent_id": agent_id,
            "turn_id": turn_id,
            "content_deleted_at": deleted_at,
        }),
    );
    // Canonical append path: allocates `event_seq` and the audit write-queue
    // notification so the conversation change stream delivers the deletion
    // to every client, not just the caller of this transaction.
    super::evidence::append_audit_event_tx(tx, Some(agent_id), &event)?;
    Ok(())
}
