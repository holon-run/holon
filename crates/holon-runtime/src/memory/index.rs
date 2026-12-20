use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::params;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    agent_template::{agent_memory_operator_path, agent_memory_self_path},
    memory::refs::{RuntimeRef, ToolExecutionRefSelector, ToolOutputSelector},
    object_resolver::RuntimeObjectResolver,
    runtime_db::{EvidenceKind, RuntimeDb, RuntimeIndexOperation, RuntimeIndexOutboxRow},
    storage::AppStorage,
    tool::helpers::command_preview,
    types::{
        BriefKind, BriefRecord, ContextEpisodeRecord, MessageEnvelope, TaskRecord,
        ToolExecutionRecord, WorkItemRecord,
    },
};

#[cfg(all(test, holon_lib_test_shard = "c"))]
use crate::types::WorkspaceEntry;

use holon_memory_index::projection::{
    self, episode_document, memory_get_result, message_document, message_document_body_with_limit,
    task_document, turn_document, work_item_document,
};
use holon_memory_index::{
    all_backfill_source_kinds, document_key_for, is_non_memory_source_kind,
    maintenance::{
        self, IndexOutbox, IndexOutboxChange, MaintenanceSources, MemoryMarkdownSource,
        OutboxConsumption, RebuildPage, RebuildSourceRecord, RebuildSources, RebuildStart,
    },
    status::{aggregate_index_status, IndexOutboxStatus},
    IndexStore, MemoryDocument, PendingSource, PreparedPendingSource, RebuildJob, WriterMetrics,
    INDEX_FILENAME, MEMORY_INDEX_OUTBOX_CURSOR, MEMORY_INDEX_REBUILD_SOURCE_KIND,
    RETIRED_BACKFILL_SOURCE_KINDS,
};
pub use holon_memory_index::{
    status::{MemorySearchIndexStatus, MemorySearchQueryResult},
    MemoryGetResult, MemorySearchResult,
};

const LEGACY_INDEX_FILENAME: &str = "memory.sqlite3";

const MEMORY_INDEX_OUTBOX_CONSUME_LIMIT: usize = 500;

const GET_CHARS_DEFAULT: usize = 12_000;

const GET_CHARS_MAX: usize = 50_000;

pub fn memory_index_path(storage: &AppStorage) -> PathBuf {
    storage.shared_indexes_dir().join(INDEX_FILENAME)
}

pub(crate) fn delete_agent_memory_index_projection(
    shared_indexes_dir: &Path,
    agent_id: &str,
) -> Result<()> {
    let index_path = shared_indexes_dir.join(INDEX_FILENAME);
    if !index_path.exists() {
        return Ok(());
    }
    let index = MemoryIndex::open_shared(shared_indexes_dir)?;
    index.store.delete_agent_projection(agent_id)
}

fn legacy_memory_index_path(storage: &AppStorage) -> PathBuf {
    storage.shared_indexes_dir().join(LEGACY_INDEX_FILENAME)
}

pub fn rebuild_memory_index(storage: &AppStorage, active_workspace_id: Option<&str>) -> Result<()> {
    let mut index = MemoryIndex::open(storage)?;
    index
        .store
        .rebuild(&RuntimeIndexSources::new(storage), active_workspace_id)
}

pub fn request_memory_index_rebuild(
    storage: &AppStorage,
    active_workspace_id: Option<&str>,
    reason: &str,
) -> Result<()> {
    let index = MemoryIndex::open(storage)?;
    index
        .store
        .enqueue_rebuild_intent(&storage_agent_id(storage), active_workspace_id, reason)
}

pub fn repair_memory_index_for_paths(storage: &AppStorage, changed_paths: &[String]) -> Result<()> {
    let known = known_memory_markdown_sources(storage);
    if !changed_paths.iter().any(|path| {
        let path = Path::new(path);
        known.iter().any(|known| {
            path == known.path || known.path.ends_with(path) || path.ends_with(&known.path)
        })
    }) {
        return Ok(());
    }
    let index = MemoryIndex::open(storage)?;
    let result = index
        .store
        .repair_markdown_sources(&storage_agent_id(storage), &known);
    index
        .store
        .finish_write("memory_index.repair_changed_paths", result)
}

pub fn search_memory(
    storage: &AppStorage,
    query: &str,
    limit: usize,
    active_workspace_id: Option<&str>,
    include_all_workspaces: bool,
) -> Result<Vec<MemorySearchResult>> {
    Ok(search_memory_query(
        storage,
        query,
        limit,
        active_workspace_id,
        include_all_workspaces,
    )?
    .results)
}

pub fn search_memory_query(
    storage: &AppStorage,
    query: &str,
    limit: usize,
    active_workspace_id: Option<&str>,
    include_all_workspaces: bool,
) -> Result<MemorySearchQueryResult> {
    search_memory_query_for_agents(
        storage,
        query,
        limit,
        active_workspace_id,
        include_all_workspaces,
        &[],
    )
}

pub fn search_memory_query_for_agents(
    storage: &AppStorage,
    query: &str,
    limit: usize,
    active_workspace_id: Option<&str>,
    include_all_workspaces: bool,
    agent_ids: &[String],
) -> Result<MemorySearchQueryResult> {
    search_memory_query_for_agent_storages(
        storage,
        query,
        limit,
        active_workspace_id,
        include_all_workspaces,
        agent_ids,
        &[],
        &[],
    )
}

pub fn search_memory_query_for_agent_storages(
    storage: &AppStorage,
    query: &str,
    limit: usize,
    active_workspace_id: Option<&str>,
    include_all_workspaces: bool,
    agent_ids: &[String],
    source_kinds: &[String],
    _agent_storages: &[AppStorage],
) -> Result<MemorySearchQueryResult> {
    let agent_id = storage_agent_id(storage);
    let agent_filter = normalize_memory_search_agent_filter(&agent_id, agent_ids);
    log_legacy_index_deprecation(storage);
    let index = MemoryIndex::open_reader(storage)?;
    let results = index.store.search(
        query,
        limit,
        &agent_filter,
        source_kinds,
        active_workspace_id,
        include_all_workspaces,
    )?;
    // Fail-closed deletion boundary: stale FTS documents for physically
    // removed sources must never surface, even while index cleanup lags or
    // fails. Verify main-database existence for DB-backed source kinds.
    let results = filter_main_database_absent(storage, results)?;
    let mut index_status_by_agent = std::collections::BTreeMap::new();
    for filter_agent_id in &agent_filter {
        let status = index.index_status(storage, filter_agent_id)?;
        index_status_by_agent.insert(filter_agent_id.clone(), status);
    }
    let index_status = aggregate_index_status(&index_status_by_agent);
    // An empty agent_ids filter means default-agent-only; one status is the
    // whole story, so per-agent detail would be pure duplication.
    let index_status_by_agent = if index_status_by_agent.len() > 1 {
        Some(index_status_by_agent)
    } else {
        None
    };
    Ok(MemorySearchQueryResult {
        results,
        index_status,
        index_status_by_agent,
    })
}

pub fn refresh_memory_index_bounded(
    storage: &AppStorage,
    active_workspace_id: Option<&str>,
    batch_limit: usize,
) -> Result<MemorySearchIndexStatus> {
    log_legacy_index_deprecation(storage);
    let mut index = MemoryIndex::open(storage)?;
    let sources = RuntimeIndexSources::new(storage);
    index.store.refresh_bounded(
        &sources,
        active_workspace_id,
        batch_limit,
        &mut index.outbox_consumption,
    )?;
    index.index_status(storage, sources.agent_id())
}

pub fn memory_index_agent_ids_with_pending(storage: &AppStorage) -> Result<Vec<String>> {
    let index = MemoryIndex::open_reader(storage)?;
    index.store.agent_ids_with_pending_sources()
}

/// Agents whose only outstanding index work is self-heal shaped: a dirty

/// marker or missing full-backfill checkpoints, with no pending rows. The

/// daemon uses this to include them in the background work set; without it

/// they are invisible to every existing enumeration and stay stale forever.

///

/// Candidates are agents already known to the index plus `extra_agent_ids`

/// (for example the host's registered agents). A dirty marker for an agent

/// outside every candidate set cannot be mapped back safely (marker keys are

/// lossy) and is left to explicit rebuild.

pub fn memory_index_agent_ids_needing_backfill(
    storage: &AppStorage,
    extra_agent_ids: &[String],
) -> Result<Vec<String>> {
    let index = MemoryIndex::open_reader(storage)?;
    index
        .store
        .agents_needing_backfill(&storage.shared_indexes_dir(), extra_agent_ids)
}

fn normalize_memory_search_agent_filter(
    default_agent_id: &str,
    agent_ids: &[String],
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut filter = Vec::new();
    for agent_id in agent_ids {
        let agent_id = agent_id.trim();
        if !agent_id.is_empty() && seen.insert(agent_id.to_string()) {
            filter.push(agent_id.to_string());
        }
    }
    if filter.is_empty() {
        filter.push(default_agent_id.to_string());
    }
    filter
}

pub fn get_memory(
    storage: &AppStorage,
    source_ref: &str,
    max_chars: Option<usize>,
    active_workspace_id: Option<&str>,
) -> Result<Option<MemoryGetResult>> {
    get_memory_with_limit(
        storage,
        source_ref,
        max_chars
            .unwrap_or(GET_CHARS_DEFAULT)
            .clamp(1, GET_CHARS_MAX),
        active_workspace_id,
        MemoryReadScope::SelfAgent,
    )
}

/// Point-lookup reading scope for runtime-owned memory sources.
///
/// `SelfAgent` keeps today's semantics: only sources owned by the current
/// agent resolve. `AnyAgentMessage` additionally resolves `message:` refs
/// owned by any agent as cross-agent evidence — the response names the source
/// owner and carries an explicit evidence marker, and the source message's
/// authority never transfers to the reading agent. Every other ref kind
/// stays self-agent-only in both scopes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MemoryReadScope {
    SelfAgent,
    AnyAgentMessage,
}

/// Read the same authorized source without an inline display limit;
/// `SelfAgent` keeps today's self-owned semantics while `AnyAgentMessage`
/// only widens `message:` refs and marks foreign hits as cross-agent
/// evidence.
pub(crate) fn get_memory_snapshot_scoped(
    storage: &AppStorage,
    source_ref: &str,
    active_workspace_id: Option<&str>,
    scope: MemoryReadScope,
) -> Result<Option<MemoryGetResult>> {
    let Some(mut memory) =
        get_memory_with_limit(storage, source_ref, usize::MAX, active_workspace_id, scope)?
    else {
        return Ok(None);
    };
    // Authorization above must succeed before reading any underlying source.
    if let Ok(RuntimeRef::Message { id }) = RuntimeRef::parse(source_ref) {
        let message = match scope {
            MemoryReadScope::SelfAgent => storage.read_message_by_id(&id)?,
            MemoryReadScope::AnyAgentMessage => storage.read_message_by_id_any_agent(&id)?,
        };
        if let Some(message) = message {
            if scope == MemoryReadScope::SelfAgent && message.agent_id != storage_agent_id(storage)
            {
                return Ok(None);
            }
            memory.content = message_document_body_with_limit(&message, usize::MAX);
        }
    }
    if memory.kind == "tool_command_output" {
        let output: Value = serde_json::from_str(&memory.content)?;
        let selector = output["selector"].as_str().unwrap_or("");
        let recovered = if matches!(selector, "stdout" | "stderr") {
            if let Some(path) = output["artifact"]["path"].as_str() {
                read_snapshot_stream_artifact(storage, path)
            } else if output["truncated"] == false && output["disposition"] == "completed" {
                Ok(output["content"].as_str().unwrap_or("").to_string())
            } else {
                Err(anyhow::anyhow!("full stream artifact is unavailable"))
            }
        } else {
            Err(anyhow::anyhow!(
                "aggregate command preview is not a complete stream; use stdout/stderr refs"
            ))
        };
        match recovered {
            Ok(content) => memory.content = content,
            Err(error) => {
                memory.truncated = true;
                memory.metadata["source_incomplete_reason"] = Value::String(error.to_string());
            }
        }
    }
    Ok(Some(memory))
}

fn read_snapshot_stream_artifact(storage: &AppStorage, path: &str) -> Result<String> {
    let root = storage.data_dir().join("tool-artifacts").canonicalize()?;
    let path = Path::new(path).canonicalize()?;
    // Recorded paths are evidence, not authority to read arbitrary files.
    anyhow::ensure!(
        path.starts_with(&root) && path.is_file(),
        "stream artifact is outside the current agent artifact directory"
    );
    // Deletion boundary: a pending unlink fences the artifact from commit
    // time, before the file is actually removed.
    let relative = path
        .strip_prefix(storage.data_dir())
        .ok()
        .map(|relative| relative.to_string_lossy().into_owned());
    if let Some(relative) = relative {
        if let Some(runtime_db) = storage.runtime_db()? {
            anyhow::ensure!(
                !crate::runtime_db::turn_content_deletion::pending_artifact_deletion_exists(
                    &runtime_db,
                    Some(storage_agent_id(storage).as_str()),
                    &relative
                )?,
                "stream artifact is pending deletion"
            );
        }
    }
    fs::read_to_string(path).context("full stream artifact is unavailable or not UTF-8")
}

fn get_memory_with_limit(
    storage: &AppStorage,
    source_ref: &str,
    max_chars: usize,
    active_workspace_id: Option<&str>,
    scope: MemoryReadScope,
) -> Result<Option<MemoryGetResult>> {
    let agent_id = storage_agent_id(storage);
    if let Ok(runtime_ref) = RuntimeRef::parse(source_ref) {
        let cross_agent_message = scope == MemoryReadScope::AnyAgentMessage
            && matches!(runtime_ref, RuntimeRef::Message { .. });
        let Some(document) = document_for_runtime_ref(storage, &runtime_ref, cross_agent_message)?
        else {
            return Ok(None);
        };
        if !cross_agent_message && document.agent_id != agent_id {
            return Ok(None);
        }
        let mut memory = memory_get_result(document, max_chars);
        if cross_agent_message && memory.agent_id != agent_id {
            mark_cross_agent_message_evidence(&mut memory);
        }
        return Ok(Some(memory));
    }

    let index = match ensure_memory_index_current(storage, active_workspace_id) {
        Ok(index) => index,
        Err(error) => {
            // Point lookups must not fail hard because the pre-read refresh
            // hit a transient failure (for example a locked index). Query the
            // current snapshot; search status surfaces the retained backlog.
            tracing::warn!(
                source_ref,
                error = %error,
                "memory index refresh failed before lookup; querying current index snapshot"
            );
            MemoryIndex::open_reader(storage)?
        }
    };
    let found = index
        .store
        .get(source_ref, max_chars, &agent_id, active_workspace_id)?;
    // Same fail-closed boundary for index fallback lookups: a document whose
    // main-database source is gone must not be returned.
    match found {
        Some(result) if !main_database_source_exists(storage, &result)? => Ok(None),
        other => Ok(other),
    }
}

fn filter_main_database_absent(
    storage: &AppStorage,
    results: Vec<MemorySearchResult>,
) -> Result<Vec<MemorySearchResult>> {
    let mut retained = Vec::with_capacity(results.len());
    for result in results {
        if main_database_source_exists(storage, &result)? {
            retained.push(result);
        }
    }
    Ok(retained)
}

/// Verifies that an index document's source still exists in the authoritative
/// main database. File-backed kinds (markdown memory, workspace profiles) and
/// unknown kinds are not turn-scoped evidence and stay readable.
fn main_database_source_exists<T: MainDatabaseSourceRef>(
    storage: &AppStorage,
    source: &T,
) -> Result<bool> {
    let (kind, source_id, agent_id) = source.main_database_source_key();
    let Some(sql) = main_database_existence_sql(&kind) else {
        return Ok(true);
    };
    // Runtime databases are per agent: this storage holds only the owner's
    // rows, so it can arbitrate existence only for the owner's own documents.
    // Foreign-agent hits are cross-agent evidence whose rows live in the
    // origin agent's database, which is not reachable from this storage; they
    // stay under the cross-agent evidence contract and are fenced by the
    // origin side's deletion transaction and index cleanup.
    if agent_id != storage_agent_id(storage) {
        return Ok(true);
    }
    let Some(runtime_db) = storage.runtime_db()? else {
        // No main database means nothing was ever deleted from one.
        return Ok(true);
    };
    runtime_db.with_read(|connection| {
        let exists: bool = connection.query_row(
            &format!("SELECT EXISTS({sql})"),
            rusqlite::params![agent_id, source_id],
            |row| row.get(0),
        )?;
        Ok(exists)
    })
}

trait MainDatabaseSourceRef {
    /// `(source_kind, source_id, agent_id)` for the authoritative existence
    /// check; `source_id` is the evidence id, not the display ref.
    fn main_database_source_key(&self) -> (String, String, String);
}

impl MainDatabaseSourceRef for MemorySearchResult {
    fn main_database_source_key(&self) -> (String, String, String) {
        (
            self.kind.clone(),
            main_database_source_id(&self.source_ref),
            self.agent_id.clone(),
        )
    }
}

impl MainDatabaseSourceRef for MemoryGetResult {
    fn main_database_source_key(&self) -> (String, String, String) {
        (
            self.kind.clone(),
            main_database_source_id(&self.source_ref),
            self.agent_id.clone(),
        )
    }
}

/// Extracts the evidence id from a source ref for the existence check.
fn main_database_source_id(source_ref: &str) -> String {
    source_ref
        .split_once(':')
        .map(|(_, id)| id)
        .unwrap_or(source_ref)
        .to_owned()
}

fn main_database_existence_sql(kind: &str) -> Option<String> {
    match kind {
        "message" => Some("SELECT 1 FROM messages WHERE agent_id = ?1 AND evidence_id = ?2".into()),
        "brief" => Some("SELECT 1 FROM briefs WHERE agent_id = ?1 AND evidence_id = ?2".into()),
        "task" => Some("SELECT 1 FROM tasks WHERE owner_agent_id = ?1 AND task_id = ?2".into()),
        "work_item" => {
            Some("SELECT 1 FROM work_items WHERE agent_id = ?1 AND work_item_id = ?2".into())
        }
        "context_episode" => Some(
            "SELECT 1 FROM context_episode_anchors WHERE agent_id = ?1 AND episode_id = ?2".into(),
        ),
        _ => None,
    }
}

/// Marks a `message:` memory result owned by another agent as cross-agent
/// evidence. The source envelope's authority class describes the source
/// message only; it never grants the reading agent any permission.
fn mark_cross_agent_message_evidence(memory: &mut MemoryGetResult) {
    let origin_agent_id = memory.agent_id.clone();
    let source_authority_class = memory
        .metadata
        .get("authority_class")
        .cloned()
        .unwrap_or(Value::Null);
    memory.metadata["cross_agent"] = json!({
        "origin_agent_id": origin_agent_id,
        "source_authority_class": source_authority_class,
        "evidence_only": true,
        "note": "原文 authority_class 仅描述源消息自身，不授予当前 agent 任何权限",
    });
}

fn ensure_memory_index_current(
    storage: &AppStorage,
    active_workspace_id: Option<&str>,
) -> Result<MemoryIndex> {
    log_legacy_index_deprecation(storage);
    let mut index = MemoryIndex::open(storage)?;
    index.refresh_sources(
        storage,
        active_workspace_id,
        MEMORY_INDEX_OUTBOX_CONSUME_LIMIT,
    )?;
    Ok(index)
}

fn log_legacy_index_deprecation(storage: &AppStorage) {
    let v2_path = memory_index_path(storage);
    let legacy_path = legacy_memory_index_path(storage);
    if !v2_path.exists() && legacy_path.exists() {
        tracing::warn!(
            legacy_index_path = %legacy_path.display(),
            v2_index_path = %v2_path.display(),
            "legacy memory index v1 is ignored by memory index v2; run explicit rebuild/backfill if historical search results are needed"
        );
    }
}

fn known_memory_markdown_sources(storage: &AppStorage) -> Vec<MemoryMarkdownSource> {
    vec![
        MemoryMarkdownSource {
            name: "self",
            title: "Agent self memory",
            path: agent_memory_self_path(storage.data_dir()),
        },
        MemoryMarkdownSource {
            name: "operator",
            title: "Operator collaboration memory",
            path: agent_memory_operator_path(storage.data_dir()),
        },
    ]
}

#[cfg(all(test, holon_lib_test_shard = "c"))]
fn memory_index_is_dirty(storage: &AppStorage) -> bool {
    maintenance::is_dirty(&storage.shared_indexes_dir(), &storage_agent_id(storage))
}

fn pending_source_from_outbox_row(row: RuntimeIndexOutboxRow) -> PendingSource {
    PendingSource {
        document_key: document_key_for(&row.agent_id, &row.source_ref),
        source_ref: row.source_ref,
        source_kind: row.source_kind,
        source_id: row.source_id,
        operation: row.operation.as_str().to_string(),
    }
}

fn prepare_pending_source(
    storage: &AppStorage,
    source: &PendingSource,
) -> Result<PreparedPendingSource> {
    if is_non_memory_source_kind(&source.source_kind) {
        tracing::debug!(source_kind = %source.source_kind, "skipping non-memory projection: registry entries and tool executions stay out of the memory index");
        return Ok(PreparedPendingSource::Ignore);
    }
    if source.operation == RuntimeIndexOperation::Delete.as_str() {
        return Ok(PreparedPendingSource::Delete);
    }
    Ok(match document_for_pending_source(storage, source)? {
        Some(document) => PreparedPendingSource::Upsert(document),
        None => PreparedPendingSource::Delete,
    })
}

fn rebuild_source_records(
    storage: &AppStorage,
    source_kind: &str,
    cursor: &str,
    inclusive: bool,
    limit: usize,
) -> Result<Vec<RebuildSourceRecord>> {
    if RETIRED_BACKFILL_SOURCE_KINDS.contains(&source_kind) {
        return Ok(Vec::new());
    }
    let runtime_db = storage
        .runtime_db()?
        .context("runtime database is required for memory index rebuild")?;
    let agent_id = storage_agent_id(storage);
    match source_kind {
        "agent_memory_markdown" => {
            let mut documents = agent_memory_documents(storage)?;
            documents.sort_by(|left, right| left.source_ref.cmp(&right.source_ref));
            Ok(documents
                .into_iter()
                .filter(|document| {
                    if inclusive {
                        document.source_ref.as_str() >= cursor
                    } else {
                        document.source_ref.as_str() > cursor
                    }
                })
                .take(limit)
                .map(|document| RebuildSourceRecord {
                    cursor: document.source_ref.clone(),
                    documents: vec![document],
                    document_offset: 0,
                    total_documents: 1,
                })
                .collect())
        }
        "message" => Ok(runtime_payload_page::<MessageEnvelope>(
            &runtime_db,
            "messages",
            "evidence_id",
            Some(("agent_id", &agent_id)),
            cursor,
            inclusive,
            limit,
        )?
        .into_iter()
        .map(|(cursor, message)| RebuildSourceRecord {
            cursor,
            documents: vec![message_document(message)],
            document_offset: 0,
            total_documents: 1,
        })
        .collect()),
        "brief" => Ok(runtime_payload_page::<BriefRecord>(
            &runtime_db,
            "briefs",
            "evidence_id",
            Some(("agent_id", &agent_id)),
            cursor,
            inclusive,
            limit,
        )?
        .into_iter()
        .map(|(cursor, brief)| {
            let documents: Vec<_> = semantic_brief_is_retrievable(&brief)
                .then(|| brief_document(storage, brief))
                .into_iter()
                .collect();
            RebuildSourceRecord {
                cursor,
                total_documents: documents.len(),
                documents,
                document_offset: 0,
            }
        })
        .collect()),
        "context_episode" => Ok(runtime_payload_page::<ContextEpisodeRecord>(
            &runtime_db,
            "context_episode_anchors",
            "episode_id",
            Some(("agent_id", &agent_id)),
            cursor,
            inclusive,
            limit,
        )?
        .into_iter()
        .map(|(cursor, episode)| RebuildSourceRecord {
            cursor,
            documents: vec![episode_document(episode)],
            document_offset: 0,
            total_documents: 1,
        })
        .collect()),
        "work_item" => Ok(runtime_payload_page::<WorkItemRecord>(
            &runtime_db,
            "work_items",
            "work_item_id",
            Some(("agent_id", &agent_id)),
            cursor,
            inclusive,
            limit,
        )?
        .into_iter()
        .map(|(cursor, item)| RebuildSourceRecord {
            cursor,
            documents: vec![work_item_document(item)],
            document_offset: 0,
            total_documents: 1,
        })
        .collect()),
        "task" => Ok(runtime_payload_page::<TaskRecord>(
            &runtime_db,
            "tasks",
            "task_id",
            Some(("owner_agent_id", &agent_id)),
            cursor,
            inclusive,
            limit,
        )?
        .into_iter()
        .map(|(cursor, task)| RebuildSourceRecord {
            cursor,
            documents: vec![task_document(task, command_preview)],
            document_offset: 0,
            total_documents: 1,
        })
        .collect()),
        other => anyhow::bail!("unsupported memory index rebuild source kind {other:?}"),
    }
}

fn runtime_payload_page<T: DeserializeOwned>(
    runtime_db: &RuntimeDb,
    table: &str,
    key_column: &str,
    agent_filter: Option<(&str, &str)>,
    cursor: &str,
    inclusive: bool,
    limit: usize,
) -> Result<Vec<(String, T)>> {
    let comparison = if inclusive { ">=" } else { ">" };
    let sql = if let Some((agent_column, _)) = agent_filter {
        format!(
            "SELECT {key_column}, payload_json
             FROM {table}
             WHERE {agent_column} = ?1 AND {key_column} {comparison} ?2
             ORDER BY {key_column}
             LIMIT ?3"
        )
    } else {
        format!(
            "SELECT {key_column}, payload_json
             FROM {table}
             WHERE {key_column} {comparison} ?1
             ORDER BY {key_column}
             LIMIT ?2"
        )
    };
    let rows = runtime_db.with_read(|connection| {
        let mut statement = connection.prepare(&sql)?;
        let decode = |row: &rusqlite::Row<'_>| -> rusqlite::Result<(String, String)> {
            Ok((row.get(0)?, row.get(1)?))
        };
        let rows = if let Some((_, agent_id)) = agent_filter {
            statement
                .query_map(
                    params![agent_id, cursor, i64::try_from(limit).unwrap_or(i64::MAX)],
                    decode,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            statement
                .query_map(
                    params![cursor, i64::try_from(limit).unwrap_or(i64::MAX)],
                    decode,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(rows)
    })?;
    rows.into_iter()
        .map(|(key, payload)| {
            serde_json::from_str(&payload)
                .with_context(|| format!("failed to decode {table} payload for {key}"))
                .map(|record| (key, record))
        })
        .collect()
}

fn document_for_pending_source(
    storage: &AppStorage,
    source: &PendingSource,
) -> Result<Option<MemoryDocument>> {
    match source.source_kind.as_str() {
        "agent_memory_markdown" => known_memory_markdown_sources(storage)
            .into_iter()
            .find(|known| known.source_ref() == source.source_ref)
            .map(|known| known.read_document(&storage_agent_id(storage)))
            .transpose()
            .map(|value| value.flatten()),
        "message" => message_document_by_id(storage, &source.source_id, false),
        "brief" => brief_document_by_id(storage, &source.source_id),
        "context_episode" => context_episode_document_by_id(storage, &source.source_id),
        "work_item" => work_item_document_by_id(storage, &source.source_id),
        "task" => task_document_by_id(storage, &source.source_id),
        _ => Ok(None),
    }
}

fn document_for_runtime_ref(
    storage: &AppStorage,
    runtime_ref: &RuntimeRef,
    any_agent_message: bool,
) -> Result<Option<MemoryDocument>> {
    match runtime_ref {
        RuntimeRef::AgentMemory { name } => known_memory_markdown_sources(storage)
            .into_iter()
            .find(|known| known.name == name)
            .map(|known| known.read_document(&storage_agent_id(storage)))
            .transpose()
            .map(|value| value.flatten()),
        RuntimeRef::WorkspaceProfile { .. } => Ok(None),
        RuntimeRef::Brief { id } => brief_document_by_id(storage, id),
        RuntimeRef::Message { id } => message_document_by_id(storage, id, any_agent_message),
        RuntimeRef::Turn { id } => turn_document_by_id(storage, id),
        RuntimeRef::Episode { id } => context_episode_document_by_id(storage, id),
        RuntimeRef::WorkItem { id } => work_item_document_by_id(storage, id),
        RuntimeRef::Task { id } => task_document_by_id(storage, id),
        RuntimeRef::ToolExecution {
            id,
            batch_item_index,
            selector,
        } => {
            let document =
                command_tool_execution_document(storage, id, *batch_item_index, *selector)?;
            if document.is_some() {
                Ok(document)
            } else {
                generic_tool_execution_output_document(storage, id, *batch_item_index, *selector)
            }
        }
    }
}

fn agent_memory_documents(storage: &AppStorage) -> Result<Vec<MemoryDocument>> {
    let agent_id = storage_agent_id(storage);
    let mut documents = Vec::new();
    for source in known_memory_markdown_sources(storage) {
        if let Some(document) = source.read_document(&agent_id)? {
            documents.push(document);
        }
    }
    Ok(documents)
}

fn semantic_brief_is_retrievable(brief: &BriefRecord) -> bool {
    brief.kind != BriefKind::Ack && !brief.text.trim().is_empty()
}

fn brief_document(storage: &AppStorage, brief: BriefRecord) -> MemoryDocument {
    let body = RuntimeObjectResolver::new(storage)
        .resolve_brief_content(&brief)
        .unwrap_or_else(|_| brief.text.clone());
    projection::brief_document(brief, body, storage.data_dir())
}

fn brief_document_by_id(storage: &AppStorage, brief_id: &str) -> Result<Option<MemoryDocument>> {
    let runtime_db = storage.runtime_db()?;
    let brief = if let Some(runtime_db) = runtime_db.as_ref() {
        runtime_db
            .evidence()
            .payload_by_id(EvidenceKind::Brief, &storage_agent_id(storage), brief_id)?
            .map(|row| serde_json::from_str::<BriefRecord>(&row.payload_json))
            .transpose()?
    } else {
        storage
            .read_recent_briefs(usize::MAX)?
            .into_iter()
            .find(|brief| brief.id == brief_id)
    };
    Ok(brief
        .filter(semantic_brief_is_retrievable)
        .map(|brief| brief_document(storage, brief)))
}

fn message_document_by_id(
    storage: &AppStorage,
    message_id: &str,
    any_agent: bool,
) -> Result<Option<MemoryDocument>> {
    let message = if any_agent {
        storage.read_message_by_id_any_agent(message_id)?
    } else {
        storage.read_message_by_id(message_id)?
    };
    Ok(message.map(message_document))
}

fn context_episode_document_by_id(
    storage: &AppStorage,
    episode_id: &str,
) -> Result<Option<MemoryDocument>> {
    Ok(storage
        .read_context_episode_by_id(episode_id)?
        .map(episode_document))
}

fn turn_document_by_id(storage: &AppStorage, turn_id: &str) -> Result<Option<MemoryDocument>> {
    let Some(turn) = storage.read_turn_by_id(turn_id)? else {
        return Ok(None);
    };
    let tool_execution_ids = turn
        .tool_execution_ids
        .iter()
        .take(12)
        .cloned()
        .collect::<Vec<_>>();
    let tool_executions = storage.read_tool_executions_by_ids(&tool_execution_ids)?;
    Ok(Some(turn_document(turn, &tool_executions)))
}

fn work_item_document_by_id(
    storage: &AppStorage,
    work_item_id: &str,
) -> Result<Option<MemoryDocument>> {
    let runtime_db = storage.runtime_db()?;
    let item = if let Some(runtime_db) = runtime_db.as_ref() {
        runtime_db.work_items().latest(work_item_id)?
    } else {
        storage
            .read_recent_work_items(usize::MAX)?
            .into_iter()
            .rev()
            .find(|item| item.id == work_item_id)
    };
    Ok(item.map(work_item_document))
}

fn task_document_by_id(storage: &AppStorage, task_id: &str) -> Result<Option<MemoryDocument>> {
    let runtime_db = storage.runtime_db()?;
    let task = if let Some(runtime_db) = runtime_db.as_ref() {
        runtime_db.tasks().latest(task_id)?
    } else {
        storage.latest_task_record(task_id)?
    };
    Ok(task.map(|task| task_document(task, command_preview)))
}

fn tool_execution_record(
    storage: &AppStorage,
    tool_execution_id: &str,
) -> Result<Option<ToolExecutionRecord>> {
    let runtime_db = storage.runtime_db()?;
    if let Some(runtime_db) = runtime_db.as_ref() {
        Ok(runtime_db
            .evidence()
            .payload_by_id(
                EvidenceKind::ToolExecution,
                &storage_agent_id(storage),
                tool_execution_id,
            )?
            .map(|row| serde_json::from_str::<ToolExecutionRecord>(&row.payload_json))
            .transpose()?)
    } else {
        Ok(storage
            .read_recent_tool_executions(usize::MAX)?
            .into_iter()
            .find(|record| record.id == tool_execution_id))
    }
}

fn command_tool_execution_document(
    storage: &AppStorage,
    tool_execution_id: &str,
    batch_item_index: Option<usize>,
    selector: ToolExecutionRefSelector,
) -> Result<Option<MemoryDocument>> {
    let record = tool_execution_record(storage, tool_execution_id)?;
    let Some(record) = record else {
        return Ok(None);
    };
    Ok(projection::command_tool_execution_document(
        &record,
        batch_item_index,
        selector,
        command_preview,
    ))
}

fn generic_tool_execution_output_document(
    storage: &AppStorage,
    tool_execution_id: &str,
    batch_item_index: Option<usize>,
    selector: ToolExecutionRefSelector,
) -> Result<Option<MemoryDocument>> {
    if batch_item_index.is_some()
        || selector != ToolExecutionRefSelector::Output(ToolOutputSelector::Output)
    {
        return Ok(None);
    }
    let Some(record) = tool_execution_record(storage, tool_execution_id)? else {
        return Ok(None);
    };
    Ok(projection::generic_tool_output_document(&record))
}

fn storage_agent_id(storage: &AppStorage) -> String {
    storage
        .current_agent_id()
        .ok()
        .flatten()
        .unwrap_or_else(|| "global".into())
}

const WRITER_METRICS: WriterMetrics = WriterMetrics {
    enqueued: crate::diagnostics::record_memory_index_writer_enqueued,
    dequeued: crate::diagnostics::record_memory_index_writer_dequeued,
    timed_out: crate::diagnostics::record_memory_index_writer_timeout,
    queue_wait: crate::diagnostics::record_memory_index_writer_queue_wait,
};

struct RuntimeIndexSources<'a> {
    storage: &'a AppStorage,
    agent_id: String,
    indexes_dir: PathBuf,
}

impl<'a> RuntimeIndexSources<'a> {
    fn new(storage: &'a AppStorage) -> Self {
        Self {
            storage,
            agent_id: storage_agent_id(storage),
            indexes_dir: storage.shared_indexes_dir(),
        }
    }
}

impl MaintenanceSources for RuntimeIndexSources<'_> {
    fn agent_id(&self) -> &str {
        &self.agent_id
    }

    fn indexes_dir(&self) -> &Path {
        &self.indexes_dir
    }

    fn open_outbox(&self) -> Result<Option<impl IndexOutbox>> {
        self.storage.runtime_db()
    }

    fn prepare_pending_source(&self, source: &PendingSource) -> Result<PreparedPendingSource> {
        prepare_pending_source(self.storage, source)
    }

    fn markdown_sources(&self) -> Vec<MemoryMarkdownSource> {
        known_memory_markdown_sources(self.storage)
    }
}

impl IndexOutbox for RuntimeDb {
    fn cursor_runtime_id(&self) -> String {
        // Existing index cursors use the database path as their namespace.
        self.path().display().to_string()
    }

    fn read_after(
        &self,
        agent_id: &str,
        cursor: i64,
        limit: usize,
    ) -> Result<impl ExactSizeIterator<Item = IndexOutboxChange>> {
        let rows = self
            .runtime_index_outbox()
            .read_after(agent_id, cursor, limit)?;
        Ok(rows.into_iter().map(|row| IndexOutboxChange {
            change_seq: row.change_seq,
            source: pending_source_from_outbox_row(row),
        }))
    }

    fn delete_acknowledged_through(&self, agent_id: &str, through_change_seq: i64) -> Result<()> {
        self.runtime_index_outbox()
            .delete_acknowledged_through(agent_id, through_change_seq)?;
        Ok(())
    }
}

impl RebuildSources for RuntimeIndexSources<'_> {
    fn start(&self, agent_id: &str) -> Result<RebuildStart> {
        let runtime_db = self
            .storage
            .runtime_db()?
            .context("runtime database is required for memory index rebuild")?;
        let runtime_high_watermark = runtime_db
            .runtime_index_outbox()
            .produced_watermark_for_agent(agent_id)?;
        let generation = Uuid::new_v4().simple().to_string();
        let now = Utc::now();
        Ok(RebuildStart {
            generation,
            runtime_high_watermark,
            now,
        })
    }

    fn consume_initial_dirty_marker(&self, job: &RebuildJob) -> Result<()> {
        maintenance::consume_initial_dirty_marker(&self.indexes_dir, job)
    }

    fn read_page(&self, page: RebuildPage<'_>) -> Result<Vec<RebuildSourceRecord>> {
        rebuild_source_records(
            self.storage,
            page.source_kind,
            page.cursor,
            page.document_offset > 0,
            page.limit,
        )
    }
}

pub(crate) struct MemoryIndex {
    store: IndexStore,
    outbox_consumption: OutboxConsumption,
}

impl MemoryIndex {
    fn open(storage: &AppStorage) -> Result<Self> {
        Self::open_shared(&storage.shared_indexes_dir())
    }

    fn open_reader(storage: &AppStorage) -> Result<Self> {
        let store = IndexStore::open_reader_in(&storage.shared_indexes_dir(), WRITER_METRICS)?;
        Ok(Self::from_store(store))
    }

    /// Opens the shared memory index for a long-lived cached connection.
    pub(crate) fn open_shared(shared_indexes_dir: &Path) -> Result<Self> {
        Ok(Self::from_store(IndexStore::open_in(
            shared_indexes_dir,
            WRITER_METRICS,
        )?))
    }

    fn refresh_sources(
        &mut self,
        storage: &AppStorage,
        active_workspace_id: Option<&str>,
        batch_limit: usize,
    ) -> Result<()> {
        self.store.refresh_sources(
            &RuntimeIndexSources::new(storage),
            active_workspace_id,
            batch_limit,
            &mut self.outbox_consumption,
        )
    }

    fn index_status(
        &self,
        storage: &AppStorage,
        agent_id: &str,
    ) -> Result<MemorySearchIndexStatus> {
        let shared_indexes_dir = storage.shared_indexes_dir();
        let facts = self.store.read_maintenance_status(agent_id, &|| {
            maintenance::is_dirty(&shared_indexes_dir, agent_id)
        })?;
        let index_path = memory_index_path(storage);
        let index_exists = index_path.exists();
        let outbox = storage
            .runtime_db()?
            .map(|runtime_db| -> Result<_> {
                let runtime_id = runtime_db.cursor_runtime_id();
                let cursor =
                    self.store
                        .cursor(&runtime_id, agent_id, MEMORY_INDEX_OUTBOX_CURSOR)?;
                let outbox = runtime_db.runtime_index_outbox();
                let high_watermark = outbox.produced_watermark_for_agent(agent_id)?;
                let pending_count = outbox.pending_count_for_agent(agent_id, cursor)?;
                let oldest_pending_age_ms =
                    match outbox.oldest_pending_created_at_for_agent(agent_id, cursor)? {
                        Some(oldest_pending_at) if pending_count > 0 => {
                            Some((Utc::now() - oldest_pending_at).num_milliseconds().max(0))
                        }
                        _ => None,
                    };
                let index_exists = index_path.exists();
                let last_indexed_at = self.store.cursor_updated_at(
                    &runtime_id,
                    agent_id,
                    MEMORY_INDEX_OUTBOX_CURSOR,
                )?;
                Ok(IndexOutboxStatus {
                    cursor,
                    high_watermark,
                    pending_count,
                    oldest_pending_age_ms,
                    index_exists,
                    last_indexed_at,
                })
            })
            .transpose()?;
        Ok(facts.into_search_status(
            index_exists,
            outbox,
            self.outbox_consumption.reached_limit,
            self.outbox_consumption.error_count,
        ))
    }

    fn from_store(store: IndexStore) -> Self {
        Self {
            store,
            outbox_consumption: OutboxConsumption::default(),
        }
    }

    pub(crate) fn enqueue_upsert(
        &mut self,
        agent_id: &str,
        source_kind: &str,
        source_id: &str,
        source_ref: &str,
    ) -> Result<()> {
        self.store
            .enqueue_upsert(agent_id, source_kind, source_id, source_ref)
    }
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
#[path = "index_workspace_tests.rs"]
mod tests_workspace;

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
#[path = "index_tool_retirement_tests.rs"]
mod tool_retirement_tests;

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
