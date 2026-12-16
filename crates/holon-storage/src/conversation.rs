//! Canonical conversation queries over a caller-owned SQLite read snapshot.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Transaction};
use serde_json::Value;

use holon_domain::conversation::{
    map_result, message_presentation_class, presentation_class, ActivityItem, ActivityKey,
    Attention, ConversationActivity, ConversationActivityPage, ConversationChange,
    ConversationShadowDiagnostics, ConversationShadowMetadata, ConversationShadowMismatch,
    ConversationShadowMismatchKind, ConversationSummaryPage, ConversationTurnSummary,
    CursorBinding, CursorCodec, CursorDecodeError, DetailCoverage, DetailCoverageReason,
    ExecutionState, HistoryCursor, PendingInput, PendingInputState, PresentationClass,
    StreamCursor, TerminalOutcome, TurnInputSummary, TurnKey, CONVERSATION_QUERY_VERSION,
    CONVERSATION_SCHEMA_VERSION,
};
use holon_domain::{
    ContinuationTriggerKind, MessageKind, TranscriptEntryKind, TurnRecord, TurnTerminalKind,
};

use holon_domain::conversation::{
    model_request_summary, model_switch_summary, ConversationSourceKind, HistoryAfterCursor,
    ModelRequestActivity, ModelRequestEvidence, ModelRequestStatus, ModelSwitchActivity,
    ModelSwitchEvidence,
};
use holon_domain::provider_events::PUBLIC_PROVIDER_FAILURE_KINDS;
use schemars::JsonSchema;
use serde::Serialize;

const MAX_CHANGE_ID_JSON_DEPTH: usize = 32;

pub const SOURCE_OPERATOR: &str = ConversationSourceKind::Operator.as_str();
pub const SOURCE_ASSISTANT: &str = ConversationSourceKind::Assistant.as_str();
pub const SOURCE_TOOL: &str = ConversationSourceKind::Tool.as_str();
pub const SOURCE_WAIT: &str = ConversationSourceKind::Wait.as_str();
pub const SOURCE_ERROR: &str = ConversationSourceKind::Error.as_str();
pub const SOURCE_MODEL_REQUEST: &str = ConversationSourceKind::ModelRequest.as_str();
pub const SOURCE_MODEL_SWITCH: &str = ConversationSourceKind::ModelSwitch.as_str();

pub const MAX_HISTORY_PAGE_LIMIT: usize = 100;
pub const MAX_ACTIVITIES_PAGE_LIMIT: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSnapshot<T> {
    pub identity: ConversationIdentity,
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_scope_id: String,
    pub event_head_seq: u64,
    pub oldest_retained_seq: u64,
    pub snapshot_cursor: String,
    pub next_before_cursor: Option<String>,
    pub next_after_cursor: Option<String>,
    pub value: T,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationChangeBatch {
    pub identity: ConversationIdentity,
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_scope_id: String,
    pub from_seq: u64,
    pub through_seq: u64,
    pub oldest_retained_seq: u64,
    pub checkpoint: String,
    pub changes: Vec<ConversationChange>,
}

/// Captured with the projected data in one SQLite read snapshot.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct ConversationIdentity {
    pub agent_id: String,
    pub agent_incarnation: u64,
}

pub fn active_agent_identity(
    connection: &Connection,
    agent_id: &str,
) -> Result<Option<ConversationIdentity>> {
    let incarnation: Option<u64> = connection
        .query_row(
            "SELECT COALESCE(json_extract(payload_json, '$.incarnation'), 1)
             FROM agent_identities
             WHERE agent_id = ?1 AND status = 'active'",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(incarnation.map(|agent_incarnation| ConversationIdentity {
        agent_id: agent_id.to_owned(),
        agent_incarnation,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationResetReason {
    RetentionExpired,
    CursorAhead,
    ReplayLimitExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConversationReadError {
    #[error("conversation agent identity changed")]
    IdentityChanged,
    #[error("{0}")]
    InvalidRequest(String),
    #[error("conversation source not found")]
    SourceNotFound,
    #[error("{resource} limit must be between {minimum} and {maximum}, got {actual}")]
    InvalidLimit {
        resource: &'static str,
        minimum: usize,
        maximum: usize,
        actual: usize,
    },
    #[error("{resource} exceeds the bounded count limit {limit}")]
    CountLimitExceeded {
        resource: &'static str,
        limit: usize,
    },
    #[error("conversation cursor ordering is outside its fixed membership boundary")]
    CursorOutsideCoverage,
    #[error("conversation cursor rejected: {0}")]
    Cursor(#[from] CursorDecodeError),
    #[error("conversation stream reset required: {reason:?}")]
    ResetRequired {
        reason: ConversationResetReason,
        requested_seq: u64,
        oldest_retained_seq: u64,
        event_head_seq: u64,
    },
}

pub const CONVERSATION_HISTORY_FIRST_SQL: &str = "
SELECT turns.payload_json,
       COALESCE(revisions.summary_revision, 1),
       COALESCE(revisions.detail_revision, 1),
       COALESCE(revisions.result_settled, 0),
       turns.content_deleted_at IS NOT NULL
FROM turn_records AS turns
LEFT JOIN conversation_turn_revisions AS revisions
  ON revisions.agent_id = turns.agent_id
 AND revisions.turn_id = turns.turn_id
WHERE turns.agent_id = ?1
  AND (
    turns.turn_index < ?2
    OR (turns.turn_index = ?2 AND turns.turn_id <= ?3)
  )
ORDER BY turns.turn_index DESC, turns.turn_id DESC
LIMIT ?4";

pub const CONVERSATION_HISTORY_BEFORE_SQL: &str = "
SELECT turns.payload_json,
       COALESCE(revisions.summary_revision, 1),
       COALESCE(revisions.detail_revision, 1),
       COALESCE(revisions.result_settled, 0),
       turns.content_deleted_at IS NOT NULL
FROM turn_records AS turns
LEFT JOIN conversation_turn_revisions AS revisions
  ON revisions.agent_id = turns.agent_id
 AND revisions.turn_id = turns.turn_id
WHERE turns.agent_id = ?1
  AND (
    turns.turn_index < ?2
    OR (turns.turn_index = ?2 AND turns.turn_id <= ?3)
  )
  AND (
    turns.turn_index < ?4
    OR (turns.turn_index = ?4 AND turns.turn_id < ?5)
  )
ORDER BY turns.turn_index DESC, turns.turn_id DESC
LIMIT ?6";

// Extract display text before truncation. Evidence previews can contain partial
// provider JSON, reasoning signatures, and tool arguments. Never forward them.
pub const CONVERSATION_ACTIVITY_FIRST_SQL: &str = "
SELECT sources.source_kind,
       sources.source_id,
       sources.activity_seq,
       sources.revision,
       CASE sources.source_kind
         WHEN 'operator' THEN messages.preview
         WHEN 'assistant' THEN CASE WHEN transcript.evidence_id IS NULL THEN NULL ELSE
           substr(COALESCE(
             (SELECT group_concat(json_extract(block.value, '$.text'), char(10) || char(10))
                FROM json_each(transcript.payload_json, '$.data.blocks') AS block
               WHERE json_extract(block.value, '$.type') = 'text'
                 AND json_type(block.value, '$.text') = 'text'),
             CASE WHEN json_type(transcript.payload_json, '$.data.blocks') IS NULL
                    AND json_type(transcript.payload_json, '$.data.text') = 'text'
                  THEN json_extract(transcript.payload_json, '$.data.text') END,
             ''), 1, 4000) END
         WHEN 'tool' THEN substr(json_extract(tools.payload_json, '$.tool_name'), 1, 128)
           || ' · ' || COALESCE(json_extract(tools.payload_json, '$.status'), 'unknown')
         WHEN 'wait' THEN waits.waiting_for
         WHEN 'error' THEN CASE WHEN transcript.evidence_id IS NOT NULL THEN 'Execution failed' END
         WHEN 'model_request' THEN models.payload_json
         WHEN 'model_switch' THEN models.payload_json
         ELSE NULL
       END
FROM conversation_source_revisions AS sources
LEFT JOIN messages
  ON sources.source_kind = 'operator'
 AND messages.evidence_id = sources.source_id
LEFT JOIN transcript_entries AS transcript
  ON sources.source_kind IN ('assistant', 'error')
 AND transcript.evidence_id = sources.source_id
LEFT JOIN tool_executions AS tools
  ON sources.source_kind = 'tool'
 AND tools.evidence_id = sources.source_id
LEFT JOIN wait_conditions AS waits
  ON sources.source_kind = 'wait'
 AND waits.wait_condition_id = sources.source_id
LEFT JOIN model_requests AS models
  ON sources.source_kind IN ('model_request', 'model_switch')
 AND models.evidence_id = sources.source_id
WHERE sources.agent_id = ?1
  AND sources.turn_id = ?2
  AND sources.activity_seq <= ?3
ORDER BY sources.activity_seq DESC, (sources.source_kind || ':' || sources.source_id) DESC
LIMIT ?4";

pub const CONVERSATION_ACTIVITY_BEFORE_SQL: &str = "
SELECT sources.source_kind,
       sources.source_id,
       sources.activity_seq,
       sources.revision,
       CASE sources.source_kind
         WHEN 'operator' THEN messages.preview
         WHEN 'assistant' THEN CASE WHEN transcript.evidence_id IS NULL THEN NULL ELSE
           substr(COALESCE(
             (SELECT group_concat(json_extract(block.value, '$.text'), char(10) || char(10))
                FROM json_each(transcript.payload_json, '$.data.blocks') AS block
               WHERE json_extract(block.value, '$.type') = 'text'
                 AND json_type(block.value, '$.text') = 'text'),
             CASE WHEN json_type(transcript.payload_json, '$.data.blocks') IS NULL
                    AND json_type(transcript.payload_json, '$.data.text') = 'text'
                  THEN json_extract(transcript.payload_json, '$.data.text') END,
             ''), 1, 4000) END
         WHEN 'tool' THEN substr(json_extract(tools.payload_json, '$.tool_name'), 1, 128)
           || ' · ' || COALESCE(json_extract(tools.payload_json, '$.status'), 'unknown')
         WHEN 'wait' THEN waits.waiting_for
         WHEN 'error' THEN CASE WHEN transcript.evidence_id IS NOT NULL THEN 'Execution failed' END
         WHEN 'model_request' THEN models.payload_json
         WHEN 'model_switch' THEN models.payload_json
         ELSE NULL
       END
FROM conversation_source_revisions AS sources
LEFT JOIN messages
  ON sources.source_kind = 'operator'
 AND messages.evidence_id = sources.source_id
LEFT JOIN transcript_entries AS transcript
  ON sources.source_kind IN ('assistant', 'error')
 AND transcript.evidence_id = sources.source_id
LEFT JOIN tool_executions AS tools
  ON sources.source_kind = 'tool'
 AND tools.evidence_id = sources.source_id
LEFT JOIN wait_conditions AS waits
  ON sources.source_kind = 'wait'
 AND waits.wait_condition_id = sources.source_id
LEFT JOIN model_requests AS models
  ON sources.source_kind IN ('model_request', 'model_switch')
 AND models.evidence_id = sources.source_id
WHERE sources.agent_id = ?1
  AND sources.turn_id = ?2
  AND sources.activity_seq <= ?3
  AND (
    sources.activity_seq < ?4
    OR (
      sources.activity_seq = ?4
      AND (sources.source_kind || ':' || sources.source_id) < ?5
    )
  )
ORDER BY sources.activity_seq DESC, (sources.source_kind || ':' || sources.source_id) DESC
LIMIT ?6";

const MAX_ACTIVE_TURNS: usize = 32;
const MAX_PENDING_INPUTS: usize = 100;
pub const MAX_BRIEFS_PER_TURN: usize = 64;
const MAX_INPUTS_PER_TURN: usize = 128;
const MAX_CONVERSATION_SHADOW_MISMATCH_SAMPLES: usize = 32;
pub const MAX_CONVERSATION_CHANGE_EVENTS: usize = 256;
pub const MAX_CONVERSATION_CHANGE_ACTIVITIES: usize = 64;
pub const MAX_CONVERSATION_SHADOW_TURNS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversationTurnRevision {
    pub summary: u64,
    pub detail: u64,
    pub result_settled: bool,
}

pub fn assigned_turn_id_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    message_id: &str,
) -> Result<Option<String>> {
    if !table_exists_tx(tx, "conversation_input_assignments")? {
        return Ok(None);
    }
    tx.query_row(
        "SELECT turn_id
         FROM conversation_input_assignments
         WHERE agent_id = ?1
           AND message_id = ?2",
        params![agent_id, message_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// Observe assignment in the caller's snapshot, including explicit absence.
pub fn context_assigned_turn_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    message_id: &str,
) -> Result<Option<String>> {
    let assignment = tx
        .query_row(
            "SELECT agent_id,turn_id FROM conversation_input_assignments WHERE message_id=?1",
            [message_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((assigned_agent_id, turn_id)) = assignment else {
        return Ok(None);
    };
    anyhow::ensure!(
        !agent_id.is_empty() && assigned_agent_id == agent_id,
        "context input agent scope mismatch"
    );
    anyhow::ensure!(
        !turn_id.trim().is_empty(),
        "context assignment Turn ID is empty"
    );
    Ok(Some(turn_id))
}

fn assigned_turn_ids_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    message_ids: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    if message_ids.is_empty() || !table_exists_tx(tx, "conversation_input_assignments")? {
        return Ok(BTreeSet::new());
    }

    let placeholders = std::iter::repeat_n("?", message_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut statement = tx.prepare(&format!(
        "SELECT DISTINCT turn_id
         FROM conversation_input_assignments
         WHERE agent_id = ?
           AND message_id IN ({placeholders})"
    ))?;
    let rows = statement.query_map(
        params_from_iter(std::iter::once(agent_id).chain(message_ids.iter().map(String::as_str))),
        |row| row.get::<_, String>(0),
    )?;
    rows.collect::<std::result::Result<BTreeSet<_>, _>>()
        .map_err(Into::into)
}

fn audit_events_between(
    connection: &Connection,
    agent_id: &str,
    after_seq: u64,
    through_seq: u64,
    limit: usize,
) -> Result<Vec<holon_domain::AuditEvent>> {
    let mut statement = connection.prepare(
        "SELECT data_json
         FROM audit_events
         WHERE agent_id = ?1 AND event_seq > ?2 AND event_seq <= ?3
         ORDER BY event_seq
         LIMIT ?4",
    )?;
    let events = statement
        .query_map(
            params![
                agent_id,
                i64::try_from(after_seq)?,
                i64::try_from(through_seq)?,
                i64::try_from(limit)?
            ],
            |row| row.get::<_, String>(0),
        )?
        .map(|row| {
            let json = row?;
            serde_json::from_str(&json).context("invalid canonical audit event payload")
        })
        .collect();
    events
}

fn collect_change_ids(
    value: &Value,
    turn_ids: &mut BTreeSet<String>,
    message_ids: &mut BTreeSet<String>,
    depth: usize,
) {
    if depth > MAX_CHANGE_ID_JSON_DEPTH {
        return;
    }
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if let Some(value) = value.as_str() {
                    if matches!(
                        key.as_str(),
                        "turn_id" | "current_turn_id" | "source_turn_id"
                    ) {
                        turn_ids.insert(value.to_string());
                    } else if matches!(
                        key.as_str(),
                        "message_id" | "related_message_id" | "source_message_id"
                    ) {
                        message_ids.insert(value.to_string());
                    }
                }
                collect_change_ids(value, turn_ids, message_ids, depth + 1);
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_change_ids(value, turn_ids, message_ids, depth + 1);
            }
        }
        _ => {}
    }
}

fn source_revision(
    connection: &Connection,
    source_kind: &str,
    source_id: &str,
    agent_id: &str,
) -> Result<u64> {
    connection
        .query_row(
            "SELECT revision
             FROM conversation_source_revisions
             WHERE source_kind = ?1 AND source_id = ?2 AND agent_id = ?3",
            params![source_kind, source_id, agent_id],
            |row| {
                u64::try_from(row.get::<_, i64>(0)?).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Integer,
                        Box::new(error),
                    )
                })
            },
        )
        .optional()
        .map(|revision| revision.unwrap_or(1))
        .map_err(Into::into)
}

pub struct ConversationSnapshotContext {
    pub identity: ConversationIdentity,
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_scope_id: String,
    pub event_head_seq: u64,
    pub oldest_retained_seq: u64,
    pub cursor_signing_key: String,
}

impl ConversationSnapshotContext {
    pub fn binding(&self, agent_id: &str) -> CursorBinding {
        CursorBinding {
            runtime_id: self.runtime_id.clone(),
            agent_id: agent_id.to_string(),
            agent_incarnation: self.identity.agent_incarnation,
            event_log_epoch: self.event_log_epoch.clone(),
            visibility_scope_id: self.visibility_scope_id.clone(),
            schema_version: CONVERSATION_SCHEMA_VERSION,
            query_version: CONVERSATION_QUERY_VERSION,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShadowTurnMetadata {
    revision: Option<u64>,
    brief_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShadowPendingInputMetadata {
    revision: Option<u64>,
    state: PendingInputState,
}

pub struct CanonicalShadowMetadata {
    turns: BTreeMap<String, ShadowTurnMetadata>,
    active_turns: BTreeMap<String, ShadowTurnMetadata>,
    pending_inputs: BTreeMap<String, ShadowPendingInputMetadata>,
    legacy_unattributed_briefs: usize,
}

pub fn canonical_shadow_metadata(
    connection: &Connection,
    agent_id: &str,
    turn_limit: usize,
    membership_upper_bound: Option<&TurnKey>,
) -> Result<CanonicalShadowMetadata> {
    let mut turns = BTreeMap::new();
    if let Some(upper_bound) = membership_upper_bound {
        let mut statement = connection.prepare(
            "SELECT turns.turn_id, revisions.summary_revision
             FROM turn_records AS turns
             LEFT JOIN conversation_turn_revisions AS revisions
               ON revisions.agent_id = turns.agent_id
              AND revisions.turn_id = turns.turn_id
             WHERE turns.agent_id = ?1
               AND (
                 turns.turn_index < ?2
                 OR (turns.turn_index = ?2 AND turns.turn_id <= ?3)
               )
             ORDER BY turns.turn_index DESC, turns.turn_id DESC
             LIMIT ?4",
        )?;
        let rows = statement.query_map(
            params![
                agent_id,
                i64::try_from(upper_bound.turn_index)?,
                upper_bound.turn_id,
                i64::try_from(turn_limit)?,
            ],
            |row| {
                let revision = row
                    .get::<_, Option<i64>>(1)?
                    .map(u64::try_from)
                    .transpose()
                    .map_err(sql_integer_error)?;
                Ok((row.get::<_, String>(0)?, revision))
            },
        )?;
        for row in rows {
            let (turn_id, revision) = row?;
            turns.insert(
                turn_id,
                ShadowTurnMetadata {
                    revision,
                    brief_ids: Vec::new(),
                },
            );
        }
    }

    let mut statement = connection.prepare(
        "SELECT turns.turn_id, revisions.summary_revision
         FROM turn_records AS turns
         LEFT JOIN conversation_turn_revisions AS revisions
           ON revisions.agent_id = turns.agent_id
          AND revisions.turn_id = turns.turn_id
         WHERE turns.agent_id = ?1
           AND turns.terminal_kind IS NULL
         ORDER BY turns.turn_index, turns.turn_id
         LIMIT ?2",
    )?;
    let rows = statement.query_map(
        params![agent_id, i64::try_from(MAX_ACTIVE_TURNS + 1)?],
        |row| {
            let revision = row
                .get::<_, Option<i64>>(1)?
                .map(u64::try_from)
                .transpose()
                .map_err(sql_integer_error)?;
            Ok((row.get::<_, String>(0)?, revision))
        },
    )?;
    let active_rows = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    if active_rows.len() > MAX_ACTIVE_TURNS {
        return Err(ConversationReadError::CountLimitExceeded {
            resource: "active turns",
            limit: MAX_ACTIVE_TURNS,
        }
        .into());
    }
    let mut active_turns = active_rows
        .into_iter()
        .map(|(turn_id, revision)| {
            (
                turn_id,
                ShadowTurnMetadata {
                    revision,
                    brief_ids: Vec::new(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();

    let turn_ids = turns
        .keys()
        .chain(active_turns.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let brief_ids = canonical_shadow_brief_ids(connection, agent_id, &turn_ids)?;
    for (turn_id, ids) in brief_ids {
        if let Some(turn) = turns.get_mut(&turn_id) {
            turn.brief_ids = ids.clone();
        }
        if let Some(turn) = active_turns.get_mut(&turn_id) {
            turn.brief_ids = ids;
        }
    }

    let mut statement = connection.prepare(
        "SELECT queue.message_id, revisions.revision, queue.status
         FROM queue_entries AS queue
         LEFT JOIN conversation_input_assignments AS assignments
           ON assignments.message_id = queue.message_id
          AND assignments.agent_id = queue.agent_id
         LEFT JOIN conversation_source_revisions AS revisions
           ON revisions.source_kind = 'operator'
          AND revisions.source_id = queue.message_id
          AND revisions.agent_id = queue.agent_id
         WHERE queue.agent_id = ?1
           AND queue.status IN ('queued', 'dequeued')
           AND assignments.message_id IS NULL
         ORDER BY queue.created_at, queue.message_id
         LIMIT ?2",
    )?;
    let rows = statement.query_map(
        params![agent_id, i64::try_from(MAX_PENDING_INPUTS + 1)?],
        |row| {
            let revision = row
                .get::<_, Option<i64>>(1)?
                .map(u64::try_from)
                .transpose()
                .map_err(sql_integer_error)?;
            let state = if row.get::<_, String>(2)? == "queued" {
                PendingInputState::Queued
            } else {
                PendingInputState::Assigning
            };
            Ok((
                row.get::<_, String>(0)?,
                ShadowPendingInputMetadata { revision, state },
            ))
        },
    )?;
    let pending_rows = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    if pending_rows.len() > MAX_PENDING_INPUTS {
        return Err(ConversationReadError::CountLimitExceeded {
            resource: "pending inputs",
            limit: MAX_PENDING_INPUTS,
        }
        .into());
    }

    let legacy_unattributed_briefs = connection.query_row(
        "SELECT COUNT(*)
         FROM briefs
         WHERE agent_id = ?1 AND turn_id IS NULL",
        [agent_id],
        |row| row.get::<_, i64>(0),
    )?;

    Ok(CanonicalShadowMetadata {
        turns,
        active_turns,
        pending_inputs: pending_rows.into_iter().collect(),
        legacy_unattributed_briefs: usize::try_from(legacy_unattributed_briefs)
            .context("legacy unattributed Brief count is negative")?,
    })
}

fn canonical_shadow_brief_ids(
    connection: &Connection,
    agent_id: &str,
    turn_ids: &BTreeSet<String>,
) -> Result<BTreeMap<String, Vec<String>>> {
    if turn_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let placeholders = std::iter::repeat_n("?", turn_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut statement = connection.prepare(&format!(
        "SELECT turn_id, evidence_id
         FROM briefs
         WHERE agent_id = ?
           AND turn_id IN ({placeholders})
         ORDER BY turn_id, COALESCE(created_event_seq, 9223372036854775807),
                  created_at, evidence_id"
    ))?;
    let rows = statement.query_map(
        params_from_iter(std::iter::once(agent_id).chain(turn_ids.iter().map(String::as_str))),
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    let mut by_turn = BTreeMap::<String, Vec<String>>::new();
    for row in rows {
        let (turn_id, brief_id) = row?;
        let brief_ids = by_turn.entry(turn_id).or_default();
        if brief_ids.len() >= MAX_BRIEFS_PER_TURN {
            return Err(ConversationReadError::CountLimitExceeded {
                resource: "briefs per turn",
                limit: MAX_BRIEFS_PER_TURN,
            }
            .into());
        }
        brief_ids.push(brief_id);
    }
    Ok(by_turn)
}

pub fn compare_shadow_metadata(
    context: ConversationSnapshotContext,
    checked_turn_limit: usize,
    canonical: CanonicalShadowMetadata,
    projection: ConversationSummaryPage,
) -> Result<ConversationShadowDiagnostics> {
    let projection_turns = projection
        .turns
        .iter()
        .map(|turn| {
            (
                turn.turn_id.clone(),
                ShadowTurnMetadata {
                    revision: Some(turn.revision),
                    brief_ids: turn.brief_ids.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let projection_active_turns = projection
        .active_turns
        .iter()
        .map(|turn| {
            (
                turn.turn_id.clone(),
                ShadowTurnMetadata {
                    revision: Some(turn.revision),
                    brief_ids: turn.brief_ids.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let projection_pending_inputs = projection
        .pending_inputs
        .iter()
        .map(|input| {
            (
                input.message_id.clone(),
                ShadowPendingInputMetadata {
                    revision: Some(input.revision),
                    state: input.state,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();

    let canonical_briefs = unique_shadow_brief_count(&canonical.turns, &canonical.active_turns);
    let projection_briefs = unique_shadow_brief_count(&projection_turns, &projection_active_turns);
    let canonical_metadata = ConversationShadowMetadata {
        turns: canonical.turns.len(),
        active_turns: canonical.active_turns.len(),
        pending_inputs: canonical.pending_inputs.len(),
        briefs: canonical_briefs,
    };
    let projection_metadata = ConversationShadowMetadata {
        turns: projection_turns.len(),
        active_turns: projection_active_turns.len(),
        pending_inputs: projection_pending_inputs.len(),
        briefs: projection_briefs,
    };

    let mut mismatch_count = 0;
    let mut mismatches = Vec::new();
    compare_shadow_turns(
        &canonical.turns,
        &projection_turns,
        ConversationShadowMismatchKind::MissingProjectionTurn,
        ConversationShadowMismatchKind::UnexpectedProjectionTurn,
        &mut mismatch_count,
        &mut mismatches,
    );
    compare_shadow_turns(
        &canonical.active_turns,
        &projection_active_turns,
        ConversationShadowMismatchKind::ActiveMembership,
        ConversationShadowMismatchKind::ActiveMembership,
        &mut mismatch_count,
        &mut mismatches,
    );
    compare_shadow_inputs(
        &canonical.pending_inputs,
        &projection_pending_inputs,
        &mut mismatch_count,
        &mut mismatches,
    );

    Ok(ConversationShadowDiagnostics {
        schema_version: CONVERSATION_SCHEMA_VERSION,
        query_version: CONVERSATION_QUERY_VERSION,
        runtime_id: context.runtime_id,
        event_log_epoch: context.event_log_epoch,
        visibility_scope_id: context.visibility_scope_id,
        event_head_seq: context.event_head_seq,
        oldest_retained_seq: context.oldest_retained_seq,
        checked_turn_limit,
        canonical: canonical_metadata,
        projection: projection_metadata,
        legacy_unattributed_briefs: canonical.legacy_unattributed_briefs,
        mismatch_count,
        mismatch_samples_truncated: mismatch_count > mismatches.len(),
        mismatches,
    })
}

fn unique_shadow_brief_count(
    turns: &BTreeMap<String, ShadowTurnMetadata>,
    active_turns: &BTreeMap<String, ShadowTurnMetadata>,
) -> usize {
    turns
        .iter()
        .chain(active_turns)
        .map(|(turn_id, turn)| (turn_id, turn.brief_ids.len()))
        .collect::<BTreeMap<_, _>>()
        .values()
        .sum()
}

fn compare_shadow_turns(
    canonical: &BTreeMap<String, ShadowTurnMetadata>,
    projection: &BTreeMap<String, ShadowTurnMetadata>,
    missing_kind: ConversationShadowMismatchKind,
    unexpected_kind: ConversationShadowMismatchKind,
    mismatch_count: &mut usize,
    mismatches: &mut Vec<ConversationShadowMismatch>,
) {
    for (turn_id, canonical_turn) in canonical {
        let Some(projection_turn) = projection.get(turn_id) else {
            push_shadow_mismatch(
                mismatch_count,
                mismatches,
                ConversationShadowMismatch {
                    kind: missing_kind,
                    entity_id: turn_id.clone(),
                    canonical_revision: canonical_turn.revision,
                    projection_revision: None,
                    canonical_count: Some(canonical_turn.brief_ids.len()),
                    projection_count: None,
                    canonical_state: None,
                    projection_state: None,
                },
            );
            continue;
        };
        if canonical_turn.revision != projection_turn.revision {
            push_shadow_mismatch(
                mismatch_count,
                mismatches,
                ConversationShadowMismatch {
                    kind: ConversationShadowMismatchKind::TurnRevision,
                    entity_id: turn_id.clone(),
                    canonical_revision: canonical_turn.revision,
                    projection_revision: projection_turn.revision,
                    canonical_count: None,
                    projection_count: None,
                    canonical_state: None,
                    projection_state: None,
                },
            );
        }
        if canonical_turn.brief_ids != projection_turn.brief_ids {
            push_shadow_mismatch(
                mismatch_count,
                mismatches,
                ConversationShadowMismatch {
                    kind: ConversationShadowMismatchKind::BriefMembership,
                    entity_id: turn_id.clone(),
                    canonical_revision: None,
                    projection_revision: None,
                    canonical_count: Some(canonical_turn.brief_ids.len()),
                    projection_count: Some(projection_turn.brief_ids.len()),
                    canonical_state: None,
                    projection_state: None,
                },
            );
        }
    }
    for (turn_id, projection_turn) in projection {
        if canonical.contains_key(turn_id) {
            continue;
        }
        push_shadow_mismatch(
            mismatch_count,
            mismatches,
            ConversationShadowMismatch {
                kind: unexpected_kind,
                entity_id: turn_id.clone(),
                canonical_revision: None,
                projection_revision: projection_turn.revision,
                canonical_count: None,
                projection_count: Some(projection_turn.brief_ids.len()),
                canonical_state: None,
                projection_state: None,
            },
        );
    }
}

fn compare_shadow_inputs(
    canonical: &BTreeMap<String, ShadowPendingInputMetadata>,
    projection: &BTreeMap<String, ShadowPendingInputMetadata>,
    mismatch_count: &mut usize,
    mismatches: &mut Vec<ConversationShadowMismatch>,
) {
    for (message_id, canonical_input) in canonical {
        let Some(projection_input) = projection.get(message_id) else {
            push_shadow_mismatch(
                mismatch_count,
                mismatches,
                ConversationShadowMismatch {
                    kind: ConversationShadowMismatchKind::MissingProjectionInput,
                    entity_id: message_id.clone(),
                    canonical_revision: canonical_input.revision,
                    projection_revision: None,
                    canonical_count: None,
                    projection_count: None,
                    canonical_state: Some(canonical_input.state),
                    projection_state: None,
                },
            );
            continue;
        };
        if canonical_input.revision != projection_input.revision {
            push_shadow_mismatch(
                mismatch_count,
                mismatches,
                ConversationShadowMismatch {
                    kind: ConversationShadowMismatchKind::InputRevision,
                    entity_id: message_id.clone(),
                    canonical_revision: canonical_input.revision,
                    projection_revision: projection_input.revision,
                    canonical_count: None,
                    projection_count: None,
                    canonical_state: None,
                    projection_state: None,
                },
            );
        }
        if canonical_input.state != projection_input.state {
            push_shadow_mismatch(
                mismatch_count,
                mismatches,
                ConversationShadowMismatch {
                    kind: ConversationShadowMismatchKind::InputState,
                    entity_id: message_id.clone(),
                    canonical_revision: None,
                    projection_revision: None,
                    canonical_count: None,
                    projection_count: None,
                    canonical_state: Some(canonical_input.state),
                    projection_state: Some(projection_input.state),
                },
            );
        }
    }
    for (message_id, projection_input) in projection {
        if canonical.contains_key(message_id) {
            continue;
        }
        push_shadow_mismatch(
            mismatch_count,
            mismatches,
            ConversationShadowMismatch {
                kind: ConversationShadowMismatchKind::UnexpectedProjectionInput,
                entity_id: message_id.clone(),
                canonical_revision: None,
                projection_revision: projection_input.revision,
                canonical_count: None,
                projection_count: None,
                canonical_state: None,
                projection_state: Some(projection_input.state),
            },
        );
    }
}

fn push_shadow_mismatch(
    mismatch_count: &mut usize,
    mismatches: &mut Vec<ConversationShadowMismatch>,
    mismatch: ConversationShadowMismatch,
) {
    *mismatch_count += 1;
    if mismatches.len() < MAX_CONVERSATION_SHADOW_MISMATCH_SAMPLES {
        mismatches.push(mismatch);
    }
}

pub fn validate_limit(resource: &'static str, actual: usize, maximum: usize) -> Result<()> {
    if (1..=maximum).contains(&actual) {
        return Ok(());
    }
    Err(ConversationReadError::InvalidLimit {
        resource,
        minimum: 1,
        maximum,
        actual,
    }
    .into())
}

pub fn conversation_snapshot_context(
    connection: &Connection,
    agent_id: &str,
    scope_principal: &str,
    scope_entitlement: &str,
) -> Result<Option<ConversationSnapshotContext>> {
    let Some(identity) = active_agent_identity(connection, agent_id)? else {
        return Ok(None);
    };
    let metadata = |key: &str| -> Result<String> {
        connection
            .query_row(
                "SELECT value FROM runtime_metadata WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .with_context(|| format!("runtime metadata {key} is missing"))
    };
    let runtime_id = metadata("runtime_id")?;
    let event_log_epoch = metadata("event_log_epoch")?;
    let visibility_policy_generation: u64 = metadata("visibility_policy_generation")?
        .parse()
        .context("invalid visibility policy generation")?;
    let cursor_signing_key = metadata("conversation_cursor_signing_key")?;
    let scope_key = crate::sequences::audit_event_sequence_scope(Some(agent_id));
    let (oldest_retained_seq, event_head_seq): (i64, i64) = connection.query_row(
        "SELECT
           COALESCE((
             SELECT oldest_retained_seq FROM audit_event_retention_watermarks
             WHERE scope_key = ?1
           ), 0),
           COALESCE((
             SELECT last_value FROM runtime_sequences
             WHERE domain = 'audit_event' AND scope_key = ?1
           ), 0)",
        [scope_key],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(Some(ConversationSnapshotContext {
        identity,
        visibility_scope_id: holon_domain::ids::visibility_scope_id(
            &runtime_id,
            scope_principal,
            scope_entitlement,
            visibility_policy_generation,
        ),
        runtime_id,
        event_log_epoch,
        event_head_seq: u64::try_from(event_head_seq)
            .context("stored conversation event head is negative")?,
        oldest_retained_seq: u64::try_from(oldest_retained_seq)
            .context("stored conversation retention watermark is negative")?,
        cursor_signing_key,
    }))
}

pub fn summary_page_in(
    connection: &Connection,
    agent_id: &str,
    limit: usize,
    before: Option<&TurnKey>,
    membership_upper_bound: Option<&TurnKey>,
) -> Result<ConversationSummaryPage> {
    summary_page_in_with_pending_target(
        connection,
        agent_id,
        limit,
        before,
        membership_upper_bound,
        None,
    )
}

pub fn summary_page_in_with_pending_target(
    connection: &Connection,
    agent_id: &str,
    limit: usize,
    before: Option<&TurnKey>,
    membership_upper_bound: Option<&TurnKey>,
    pending_target: Option<&str>,
) -> Result<ConversationSummaryPage> {
    let membership_upper_bound = membership_upper_bound
        .cloned()
        .or(latest_turn_key(connection, agent_id)?);
    if let (Some(before), Some(upper_bound)) = (before, membership_upper_bound.as_ref()) {
        if before > upper_bound {
            return Err(ConversationReadError::CursorOutsideCoverage.into());
        }
    }
    let mut turns = match membership_upper_bound.as_ref() {
        Some(upper_bound) => history_page_rows(connection, agent_id, limit, before, upper_bound)?,
        None => Vec::new(),
    };
    let has_more = turns.len() > limit;
    if has_more {
        turns.pop();
    }
    let next_before = has_more
        .then(|| turns.last().map(|turn| turn.key.clone()))
        .flatten();
    turns.reverse();
    Ok(ConversationSummaryPage {
        turns,
        active_turns: active_turn_rows(connection, agent_id)?,
        pending_inputs: pending_input_rows_with_target(connection, agent_id, pending_target)?,
        membership_upper_bound,
        next_before,
        has_more,
    })
}

pub fn activities_in(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
    limit: usize,
    before: Option<&ActivityKey>,
    membership_upper_bound: Option<&ActivityKey>,
) -> Result<Option<ConversationActivityPage>> {
    let Some((turn, detail_revision)) = turn_summary_by_id(connection, agent_id, turn_id)? else {
        return Ok(None);
    };
    let membership_upper_bound = membership_upper_bound
        .cloned()
        .or(latest_activity_key(connection, agent_id, turn_id)?);
    if let (Some(before), Some(upper_bound)) = (before, membership_upper_bound.as_ref()) {
        if before > upper_bound {
            return Err(ConversationReadError::CursorOutsideCoverage.into());
        }
    }
    let mut raw_rows = match membership_upper_bound.as_ref() {
        Some(upper_bound) => {
            activity_page_rows(connection, agent_id, turn_id, limit, before, upper_bound)?
        }
        None => Vec::new(),
    };
    let has_more = raw_rows.len() > limit;
    if has_more {
        raw_rows.pop();
    }
    let next_before = has_more
        .then(|| raw_rows.last().map(ActivityRow::key))
        .flatten();
    let mut coverage = turn.detail_coverage.clone();
    let mut activities = Vec::with_capacity(raw_rows.len());
    let turn_terminal = matches!(&turn.execution, ExecutionState::Terminal { .. });
    for row in raw_rows.into_iter().rev() {
        // `into_activity` consumes the row, so classify the source kind first.
        let source_kind = row.source_kind.clone();
        match row.into_activity(turn_terminal) {
            Some(activity) => activities.push(activity),
            None => {
                // Mirror the turn summary: an unmodeled source kind is an
                // unknown activity type, while a known source whose canonical
                // evidence is gone is a retention gap. Never relabel an unknown
                // row as a retention gap, and never weaken an already-partial
                // reason computed for the whole turn.
                coverage = escalate_detail_coverage(coverage, source_coverage_reason(&source_kind));
            }
        }
    }
    Ok(Some(ConversationActivityPage {
        turn,
        detail_revision,
        activities,
        coverage,
        membership_upper_bound,
        next_before,
        has_more,
    }))
}

#[derive(Debug)]
struct ActivityRow {
    source_kind: String,
    source_id: String,
    activity_seq: u64,
    revision: u64,
    summary: Option<String>,
}

impl ActivityRow {
    fn key(&self) -> ActivityKey {
        ActivityKey {
            event_seq: self.activity_seq,
            activity_id: activity_id(&self.source_kind, &self.source_id),
        }
    }

    fn into_activity(self, turn_terminal: bool) -> Option<ConversationActivity> {
        let id = activity_id(&self.source_kind, &self.source_id);
        let key = ActivityKey {
            event_seq: self.activity_seq,
            activity_id: id.clone(),
        };
        let revision = self.revision;
        let raw = self.summary?;
        match self.source_kind.as_str() {
            SOURCE_OPERATOR => Some(ConversationActivity::Operator(ActivityItem {
                id,
                key,
                revision,
                summary: raw,
            })),
            SOURCE_ASSISTANT => Some(ConversationActivity::Assistant(ActivityItem {
                id,
                key,
                revision,
                summary: raw,
            })),
            SOURCE_TOOL => Some(ConversationActivity::Tool(ActivityItem {
                id,
                key,
                revision,
                summary: raw,
            })),
            SOURCE_WAIT => Some(ConversationActivity::Wait(ActivityItem {
                id,
                key,
                revision,
                summary: raw,
            })),
            SOURCE_ERROR => Some(ConversationActivity::Error(ActivityItem {
                id,
                key,
                revision,
                summary: raw,
            })),
            SOURCE_MODEL_REQUEST => {
                let evidence: ModelRequestEvidence = serde_json::from_str(&raw).ok()?;
                let status = if evidence.status == ModelRequestStatus::InFlight && turn_terminal {
                    ModelRequestStatus::Unfinished
                } else {
                    evidence.status
                };
                let failure_kind = normalize_failure_kind(evidence.failure_kind.as_deref());
                let summary = model_request_summary(
                    &evidence.provider,
                    &evidence.model_ref,
                    status,
                    evidence.duration_ms,
                    failure_kind.as_deref(),
                );
                Some(ConversationActivity::ModelRequest(ModelRequestActivity {
                    id,
                    key,
                    revision,
                    summary,
                    provider: evidence.provider,
                    model_ref: evidence.model_ref,
                    dispatch_reason: evidence.dispatch_reason,
                    status,
                    duration_ms: evidence.duration_ms,
                    failure_kind,
                }))
            }
            SOURCE_MODEL_SWITCH => {
                let evidence: ModelSwitchEvidence = serde_json::from_str(&raw).ok()?;
                let summary = model_switch_summary(
                    &evidence.from_model_ref,
                    &evidence.to_model_ref,
                    &evidence.reason_category,
                );
                Some(ConversationActivity::ModelSwitch(ModelSwitchActivity {
                    id,
                    key,
                    revision,
                    summary,
                    from_provider: evidence.from_provider,
                    from_model_ref: evidence.from_model_ref,
                    to_provider: evidence.to_provider,
                    to_model_ref: evidence.to_model_ref,
                    reason_category: evidence.reason_category,
                }))
            }
            _ => None,
        }
    }
}

/// Keeps `failure_kind` inside the public whitelist. Unknown or free-form
/// kinds collapse to `unknown`; the raw provider error text is never exposed.
fn normalize_failure_kind(kind: Option<&str>) -> Option<String> {
    kind.map(|kind| {
        if PUBLIC_PROVIDER_FAILURE_KINDS.contains(&kind) {
            kind.to_string()
        } else {
            "unknown".to_string()
        }
    })
}

pub fn latest_turn_key(connection: &Connection, agent_id: &str) -> Result<Option<TurnKey>> {
    connection
        .query_row(
            "SELECT turn_index, turn_id
             FROM turn_records
             WHERE agent_id = ?1
             ORDER BY turn_index DESC, turn_id DESC
             LIMIT 1",
            [agent_id],
            |row| {
                Ok(TurnKey {
                    turn_index: u64::try_from(row.get::<_, i64>(0)?).map_err(sql_integer_error)?,
                    turn_id: row.get(1)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

fn history_page_rows(
    connection: &Connection,
    agent_id: &str,
    limit: usize,
    before: Option<&TurnKey>,
    upper_bound: &TurnKey,
) -> Result<Vec<ConversationTurnSummary>> {
    let row_limit = i64::try_from(limit + 1)?;
    let mut rows = if let Some(before) = before {
        let mut statement = connection.prepare(CONVERSATION_HISTORY_BEFORE_SQL)?;
        let rows = statement
            .query_map(
                params![
                    agent_id,
                    i64::try_from(upper_bound.turn_index)?,
                    upper_bound.turn_id,
                    i64::try_from(before.turn_index)?,
                    before.turn_id,
                    row_limit,
                ],
                decode_turn_row,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    } else {
        let mut statement = connection.prepare(CONVERSATION_HISTORY_FIRST_SQL)?;
        let rows = statement
            .query_map(
                params![
                    agent_id,
                    i64::try_from(upper_bound.turn_index)?,
                    upper_bound.turn_id,
                    row_limit,
                ],
                decode_turn_row,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    rows.iter_mut()
        .try_for_each(|row| hydrate_turn_summary(connection, row))?;
    Ok(rows.into_iter().map(|row| row.summary).collect())
}

pub fn active_turn_rows(
    connection: &Connection,
    agent_id: &str,
) -> Result<Vec<ConversationTurnSummary>> {
    let mut statement = connection.prepare(
        "SELECT turns.payload_json,
                COALESCE(revisions.summary_revision, 1),
                COALESCE(revisions.detail_revision, 1),
                COALESCE(revisions.result_settled, 0),
                turns.content_deleted_at IS NOT NULL
         FROM turn_records AS turns
         LEFT JOIN conversation_turn_revisions AS revisions
           ON revisions.agent_id = turns.agent_id
          AND revisions.turn_id = turns.turn_id
         WHERE turns.agent_id = ?1
           AND turns.terminal_kind IS NULL
         ORDER BY turns.turn_index, turns.turn_id
         LIMIT ?2",
    )?;
    let mut rows = statement
        .query_map(
            params![agent_id, i64::try_from(MAX_ACTIVE_TURNS + 1)?],
            decode_turn_row,
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.len() > MAX_ACTIVE_TURNS {
        return Err(ConversationReadError::CountLimitExceeded {
            resource: "active turns",
            limit: MAX_ACTIVE_TURNS,
        }
        .into());
    }
    rows.iter_mut()
        .try_for_each(|row| hydrate_turn_summary(connection, row))?;
    Ok(rows.into_iter().map(|row| row.summary).collect())
}

pub fn pending_input_rows(connection: &Connection, agent_id: &str) -> Result<Vec<PendingInput>> {
    pending_input_rows_with_target(connection, agent_id, None)
}

fn pending_input_rows_with_target(
    connection: &Connection,
    agent_id: &str,
    target_message_id: Option<&str>,
) -> Result<Vec<PendingInput>> {
    let mut statement = connection.prepare(
        "SELECT queue.message_id,
                COALESCE(revisions.revision, 1),
                queue.status,
                COALESCE(messages.preview, ''),
                json_extract(messages.payload_json, '$.kind'),
                json_extract(messages.payload_json, '$.trigger_kind'),
                queue.created_at,
                CASE WHEN json_extract(messages.payload_json, '$.origin.kind') = 'operator'
                     THEN json_extract(messages.payload_json, '$.origin.actor_display_name') END,
                messages.payload_json
         FROM queue_entries AS queue
         LEFT JOIN conversation_input_assignments AS assignments
           ON assignments.message_id = queue.message_id
          AND assignments.agent_id = queue.agent_id
         LEFT JOIN messages
           ON messages.evidence_id = queue.message_id
         LEFT JOIN conversation_source_revisions AS revisions
           ON revisions.source_kind = 'operator'
          AND revisions.source_id = queue.message_id
          AND revisions.agent_id = queue.agent_id
         WHERE queue.agent_id = ?1
           AND queue.status IN ('queued', 'dequeued')
           AND assignments.message_id IS NULL
         ORDER BY CASE WHEN queue.message_id = ?3 THEN 0 ELSE 1 END,
                  queue.created_at, queue.message_id
         LIMIT ?2",
    )?;
    let limit = if target_message_id.is_some() {
        MAX_PENDING_INPUTS
    } else {
        MAX_PENDING_INPUTS + 1
    };
    let mut rows = statement
        .query_map(
            params![agent_id, i64::try_from(limit)?, target_message_id],
            |row| {
                let status = row.get::<_, String>(2)?;
                let state = if status == "queued" {
                    PendingInputState::Queued
                } else {
                    PendingInputState::Assigning
                };
                Ok(PendingInput {
                    task_result:
                        holon_domain::conversation::TaskResultPresentation::from_message_payload(
                            row.get(8)?,
                        ),
                    message_id: row.get(0)?,
                    revision: u64::try_from(row.get::<_, i64>(1)?).map_err(sql_integer_error)?,
                    state,
                    preview: row.get(3)?,
                    presentation_class: {
                        let kind = row.get::<_, Option<String>>(4)?.and_then(|value| {
                            serde_json::from_value::<MessageKind>(Value::String(value)).ok()
                        });
                        let trigger_kind = row.get::<_, Option<String>>(5)?.and_then(|value| {
                            serde_json::from_value::<ContinuationTriggerKind>(Value::String(value))
                                .ok()
                        });
                        kind.as_ref()
                            .map(|kind| message_presentation_class(kind, trigger_kind))
                            .unwrap_or(PresentationClass::Operational)
                    },
                    created_at: row.get(6)?,
                    actor_display_name: row.get(7)?,
                })
            },
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.len() > MAX_PENDING_INPUTS {
        return Err(ConversationReadError::CountLimitExceeded {
            resource: "pending inputs",
            limit: MAX_PENDING_INPUTS,
        }
        .into());
    }
    if target_message_id.is_some() {
        rows.sort_by(|left, right| {
            (&left.created_at, &left.message_id).cmp(&(&right.created_at, &right.message_id))
        });
    }
    Ok(rows)
}

fn turn_summary_by_id(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<(ConversationTurnSummary, u64)>> {
    turn_summary_by_id_with_input(connection, agent_id, turn_id, None)
}

fn turn_summary_by_id_with_input(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
    target_message_id: Option<&str>,
) -> Result<Option<(ConversationTurnSummary, u64)>> {
    let row = connection
        .query_row(
            "SELECT turns.payload_json,
                    COALESCE(revisions.summary_revision, 1),
                    COALESCE(revisions.detail_revision, 1),
                    COALESCE(revisions.result_settled, 0),
                    turns.content_deleted_at IS NOT NULL
             FROM turn_records AS turns
             LEFT JOIN conversation_turn_revisions AS revisions
               ON revisions.agent_id = turns.agent_id
              AND revisions.turn_id = turns.turn_id
             WHERE turns.agent_id = ?1 AND turns.turn_id = ?2",
            params![agent_id, turn_id],
            decode_turn_row,
        )
        .optional()?;
    row.map(|mut row| {
        hydrate_turn_summary_with_input(connection, &mut row, target_message_id)?;
        Ok((row.summary, row.detail_revision))
    })
    .transpose()
}

struct TurnSummaryRow {
    record: TurnRecord,
    summary: ConversationTurnSummary,
    detail_revision: u64,
    result_settled: bool,
}

fn decode_turn_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TurnSummaryRow> {
    let payload = row.get::<_, String>(0)?;
    let record: TurnRecord = serde_json::from_str(&payload).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let summary_revision = u64::try_from(row.get::<_, i64>(1)?).map_err(sql_integer_error)?;
    let detail_revision = u64::try_from(row.get::<_, i64>(2)?).map_err(sql_integer_error)?;
    let result_settled = row.get(3)?;
    let content_deleted = row.get(4)?;
    let presentation_class = record
        .trigger
        .as_ref()
        .map(presentation_class)
        .unwrap_or(PresentationClass::Operational);
    let execution = record
        .terminal
        .as_ref()
        .map_or(ExecutionState::Active, |terminal| {
            ExecutionState::Terminal {
                outcome: terminal.kind.into(),
            }
        });
    Ok(TurnSummaryRow {
        summary: ConversationTurnSummary {
            turn_id: record.turn_id.clone(),
            key: TurnKey {
                turn_index: record.turn_index,
                turn_id: record.turn_id.clone(),
            },
            revision: summary_revision,
            presentation_class,
            content_deleted,
            inputs: Vec::new(),
            inputs_truncated: false,
            execution,
            started_at: record.created_at,
            completed_at: record
                .terminal
                .as_ref()
                .map(|terminal| terminal.completed_at),
            duration_ms: record
                .terminal
                .as_ref()
                .map(|terminal| terminal.duration_ms),
            result: holon_domain::conversation::ResultState::Pending,
            settled: false,
            attention: None,
            detail_coverage: DetailCoverage::Unknown,
            brief_ids: Vec::new(),
        },
        record,
        detail_revision,
        result_settled,
    })
}

fn hydrate_turn_summary(connection: &Connection, row: &mut TurnSummaryRow) -> Result<()> {
    hydrate_turn_summary_with_input(connection, row, None)
}

fn hydrate_turn_summary_with_input(
    connection: &Connection,
    row: &mut TurnSummaryRow,
    target_message_id: Option<&str>,
) -> Result<()> {
    if row.summary.content_deleted {
        // Deleted turns keep identity, timing, execution outcome, and
        // settlement facts only. Inputs, brief ids, attention, previews, and
        // detail rows must never be rehydrated from any source.
        row.summary.inputs = Vec::new();
        row.summary.inputs_truncated = false;
        row.summary.brief_ids = Vec::new();
        row.summary.result = holon_domain::conversation::ResultState::Deleted;
        row.summary.settled = row.result_settled;
        row.summary.attention = None;
        row.summary.detail_coverage = DetailCoverage::Unavailable {
            reason: DetailCoverageReason::ContentDeleted,
        };
        return Ok(());
    }
    row.summary.brief_ids = brief_ids(connection, &row.record.agent_id, &row.record.turn_id)?;
    row.summary.inputs =
        turn_input_previews(connection, &row.record.agent_id, &row.record.turn_id)?;
    row.summary.inputs_truncated = row.summary.inputs.len() > MAX_INPUTS_PER_TURN;
    row.summary.inputs.truncate(MAX_INPUTS_PER_TURN);
    if let Some(target) = target_message_id.filter(|target| {
        !row.summary
            .inputs
            .iter()
            .any(|input| input.message_id == *target)
    }) {
        // Hydrate only visible identities plus the exact target, retaining the
        // canonical ordering even when activity keys are absent.
        let mut ids: Vec<&str> = row
            .summary
            .inputs
            .iter()
            .map(|input| input.message_id.as_str())
            .collect();
        ids.push(target);
        row.summary.inputs = turn_input_previews_selected(
            connection,
            &row.record.agent_id,
            &row.record.turn_id,
            Some(&serde_json::to_string(&ids)?),
        )?;
    }
    let runtime_only = row.record.terminal.as_ref().is_some_and(|terminal| {
        terminal
            .reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with("reducer_only/"))
    });
    for input in &mut row.summary.inputs {
        if let Some(task_result) = input.task_result.as_mut() {
            task_result.runtime_only = Some(runtime_only);
        }
    }
    let (result, settled) = map_result(
        row.summary.brief_ids.len(),
        row.record
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.no_brief_reason.as_ref()),
        row.result_settled,
    );
    row.summary.result = result;
    row.summary.settled = settled;
    row.summary.attention = attention(connection, &row.record)?;
    row.summary.detail_coverage = detail_coverage(connection, &row.record.agent_id, &row.record)?;
    Ok(())
}

fn brief_ids(connection: &Connection, agent_id: &str, turn_id: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare(
        "SELECT evidence_id
         FROM briefs
         WHERE agent_id = ?1 AND turn_id = ?2
         ORDER BY COALESCE(created_event_seq, 9223372036854775807), created_at, evidence_id
         LIMIT ?3",
    )?;
    let rows = statement
        .query_map(
            params![agent_id, turn_id, i64::try_from(MAX_BRIEFS_PER_TURN + 1)?],
            |row| row.get(0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.len() > MAX_BRIEFS_PER_TURN {
        return Err(ConversationReadError::CountLimitExceeded {
            resource: "briefs per turn",
            limit: MAX_BRIEFS_PER_TURN,
        }
        .into());
    }
    Ok(rows)
}

fn turn_input_previews(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
) -> Result<Vec<TurnInputSummary>> {
    turn_input_previews_selected(connection, agent_id, turn_id, None)
}

fn turn_input_previews_selected(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
    message_ids_json: Option<&str>,
) -> Result<Vec<TurnInputSummary>> {
    let mut statement = connection.prepare(
        "SELECT assignments.message_id, COALESCE(messages.preview, ''),
                json_extract(messages.payload_json, '$.kind'),
                json_extract(messages.payload_json, '$.trigger_kind'),
                sources.activity_seq, COALESCE(queue.status = 'interjected', 0),
                CASE WHEN json_extract(messages.payload_json, '$.origin.kind') = 'operator'
                     THEN json_extract(messages.payload_json, '$.origin.actor_display_name') END,
                messages.payload_json
         FROM conversation_input_assignments AS assignments
         LEFT JOIN messages
           ON messages.evidence_id = assignments.message_id
         LEFT JOIN conversation_source_revisions AS sources
           ON sources.source_kind = 'operator' AND sources.source_id = assignments.message_id
          AND sources.agent_id = assignments.agent_id AND sources.turn_id = assignments.turn_id
         LEFT JOIN queue_entries AS queue
           ON queue.message_id = assignments.message_id AND queue.agent_id = assignments.agent_id
         WHERE assignments.agent_id = ?1 AND assignments.turn_id = ?2
           AND (?4 IS NULL OR assignments.message_id IN (SELECT value FROM json_each(?4)))
         ORDER BY sources.activity_seq, assignments.assigned_at, assignments.message_id
         LIMIT ?3",
    )?;
    let rows = statement
        .query_map(
            params![
                agent_id,
                turn_id,
                i64::try_from(MAX_INPUTS_PER_TURN + 1)?,
                message_ids_json
            ],
            |row| {
                let message_id: String = row.get(0)?;
                let kind = row.get::<_, Option<String>>(2)?.and_then(|value| {
                    serde_json::from_value::<MessageKind>(Value::String(value)).ok()
                });
                let trigger = row.get::<_, Option<String>>(3)?.and_then(|value| {
                    serde_json::from_value::<ContinuationTriggerKind>(Value::String(value)).ok()
                });
                let activity_seq = row.get::<_, Option<i64>>(4)?;
                Ok(TurnInputSummary {
                    task_result:
                        holon_domain::conversation::TaskResultPresentation::from_message_payload(
                            row.get(7)?,
                        ),
                    activity_key: activity_seq
                        .map(|seq| {
                            Ok::<_, rusqlite::Error>(ActivityKey {
                                event_seq: u64::try_from(seq).map_err(sql_integer_error)?,
                                activity_id: activity_id(SOURCE_OPERATOR, &message_id),
                            })
                        })
                        .transpose()?,
                    message_id,
                    preview: row.get(1)?,
                    presentation_class: kind
                        .as_ref()
                        .map(|kind| message_presentation_class(kind, trigger)),
                    interjected: row.get(5)?,
                    actor_display_name: row.get(6)?,
                })
            },
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn attention(connection: &Connection, record: &TurnRecord) -> Result<Option<Attention>> {
    if let Some(terminal) = record.terminal.as_ref() {
        return Ok(match terminal.kind {
            TurnTerminalKind::Completed => None,
            TurnTerminalKind::BaselineOverBudget => Some(Attention::Failed {
                outcome: TerminalOutcome::BaselineOverBudget,
            }),
            TurnTerminalKind::Aborted
            | TurnTerminalKind::Interrupted
            | TurnTerminalKind::DeferredToFallback
            | TurnTerminalKind::ProviderFailedNeedsRecovery => Some(Attention::Interrupted),
        });
    }
    let waiting: bool = connection.query_row(
        "SELECT EXISTS(
           SELECT 1
           FROM wait_conditions
           WHERE agent_id = ?1
             AND last_turn_id = ?2
             AND status = 'active'
         )",
        params![record.agent_id, record.turn_id],
        |row| row.get(0),
    )?;
    Ok(waiting.then_some(Attention::Waiting))
}

fn detail_coverage(
    connection: &Connection,
    agent_id: &str,
    record: &TurnRecord,
) -> Result<DetailCoverage> {
    // Whitelist and presence CASE both derive from the single source-kind
    // registry so a newly added kind cannot silently widen coverage.
    let known_sources = ConversationSourceKind::ALL
        .iter()
        .map(|kind| format!("'{}'", kind.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let presence_case = ConversationSourceKind::ALL
        .iter()
        .map(|kind| {
            format!(
                "WHEN '{}' THEN {}",
                kind.as_str(),
                evidence_join_column(*kind)
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    // A known source whose canonical evidence row is gone is the strongest
    // signal: the activity exists but its display data was retained out.
    let missing_canonical = format!(
        "SELECT EXISTS(
           SELECT 1
           FROM conversation_source_revisions AS sources
           LEFT JOIN messages
             ON sources.source_kind = 'operator'
            AND messages.evidence_id = sources.source_id
           LEFT JOIN transcript_entries AS transcript
             ON sources.source_kind IN ('assistant', 'error')
            AND transcript.evidence_id = sources.source_id
           LEFT JOIN tool_executions AS tools
             ON sources.source_kind = 'tool'
            AND tools.evidence_id = sources.source_id
           LEFT JOIN wait_conditions AS waits
             ON sources.source_kind = 'wait'
            AND waits.wait_condition_id = sources.source_id
           LEFT JOIN model_requests AS models
             ON sources.source_kind IN ('model_request', 'model_switch')
            AND models.evidence_id = sources.source_id
           WHERE sources.agent_id = ?1
             AND sources.turn_id = ?2
             AND sources.source_kind IN ({known_sources})
             AND CASE sources.source_kind {presence_case} ELSE NULL END IS NULL
         )"
    );
    if coverage_exists(connection, &missing_canonical, agent_id, record)? {
        return Ok(DetailCoverage::Partial {
            reason: DetailCoverageReason::RetentionGap,
        });
    }

    // The source domain has its own closed vocabulary. A source kind outside the
    // registry cannot be modeled, so it surfaces as an unknown activity type
    // rather than a retention gap.
    let unknown_source = format!(
        "SELECT EXISTS(
           SELECT 1
           FROM conversation_source_revisions
           WHERE agent_id = ?1
             AND turn_id = ?2
             AND source_kind NOT IN ({known_sources})
         )"
    );
    if coverage_exists(connection, &unknown_source, agent_id, record)? {
        return Ok(DetailCoverage::Partial {
            reason: DetailCoverageReason::UnknownActivityType,
        });
    }

    // The transcript domain is decoded with the same serde contract the writer
    // uses: a stored kind the domain enum cannot represent is genuinely
    // unmodeled, so it stays conservatively unknown. Known detail kinds such as
    // `tool_results` are classified by `transcript_activity_source` and are
    // never reported as unknown. Coverage is a turn-level fact, so an unknown
    // row keeps the turn partial even when it falls outside the current page.
    if unknown_transcript_kind(connection, agent_id, record)? {
        return Ok(DetailCoverage::Partial {
            reason: DetailCoverageReason::UnknownActivityType,
        });
    }
    if record.trigger.is_none() {
        return Ok(DetailCoverage::Partial {
            reason: DetailCoverageReason::LegacyOwnership,
        });
    }
    Ok(DetailCoverage::Complete)
}

/// Whether any row matching `sql` exists for this agent/turn.
fn coverage_exists(
    connection: &Connection,
    sql: &str,
    agent_id: &str,
    record: &TurnRecord,
) -> Result<bool> {
    Ok(
        connection.query_row(sql, params![agent_id, record.turn_id], |row| {
            row.get::<_, bool>(0)
        })?,
    )
}

/// Whether this turn carries a transcript kind the domain enum cannot represent.
///
/// Decoding the stored strings with the domain's own serde contract keeps this
/// exhaustive without a second hand-maintained list of kinds: a variant added
/// to [`TranscriptEntryKind`] becomes known here automatically, while
/// [`transcript_activity_source`] still forces an explicit activity decision at
/// compile time.
fn unknown_transcript_kind(
    connection: &Connection,
    agent_id: &str,
    record: &TurnRecord,
) -> Result<bool> {
    let mut statement = connection.prepare(
        "SELECT DISTINCT kind
           FROM transcript_entries
          WHERE agent_id = ?1
            AND turn_id = ?2",
    )?;
    let mut rows = statement.query(params![agent_id, record.turn_id])?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        if serde_json::from_value::<TranscriptEntryKind>(Value::String(kind)).is_err() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The activity source kind a transcript entry registers, if any.
///
/// This is the single classification of the transcript domain: the evidence
/// writer uses it to decide which source revision to bump, and coverage uses it
/// to keep known detail kinds from being reported as unknown. The match is
/// exhaustive on purpose, so a new [`TranscriptEntryKind`] must be classified
/// instead of being silently ignored by coverage or dropped from the activity
/// list.
pub(crate) fn transcript_activity_source(kind: &TranscriptEntryKind) -> Option<&'static str> {
    match kind {
        TranscriptEntryKind::AssistantRound | TranscriptEntryKind::SubagentAssistantRound => {
            Some(SOURCE_ASSISTANT)
        }
        TranscriptEntryKind::RuntimeFailure => Some(SOURCE_ERROR),
        TranscriptEntryKind::IncomingMessage
        | TranscriptEntryKind::ToolResults
        | TranscriptEntryKind::ContinuationPrompt
        | TranscriptEntryKind::SubagentPrompt => None,
    }
}

fn is_known_source_kind(source_kind: &str) -> bool {
    ConversationSourceKind::ALL
        .iter()
        .any(|known| known.as_str() == source_kind)
}

/// Coverage reason for an activity row that could not be rendered.
fn source_coverage_reason(source_kind: &str) -> DetailCoverageReason {
    if is_known_source_kind(source_kind) {
        DetailCoverageReason::RetentionGap
    } else {
        DetailCoverageReason::UnknownActivityType
    }
}

/// Combines a page-level coverage fact with the turn-level coverage, applying
/// the documented priority: a retention gap outranks an unknown activity type,
/// which outranks the legacy-ownership fallback.
fn escalate_detail_coverage(
    coverage: DetailCoverage,
    reason: DetailCoverageReason,
) -> DetailCoverage {
    match coverage {
        DetailCoverage::Complete => DetailCoverage::Partial { reason },
        DetailCoverage::Partial { reason: current } => {
            if coverage_reason_priority(reason) > coverage_reason_priority(current) {
                DetailCoverage::Partial { reason }
            } else {
                DetailCoverage::Partial { reason: current }
            }
        }
        // `Unavailable` (content deleted) and `Unknown` describe the turn at a
        // coarser level; a single page row cannot refine them.
        other => other,
    }
}

fn coverage_reason_priority(reason: DetailCoverageReason) -> u8 {
    match reason {
        DetailCoverageReason::RetentionGap => 3,
        DetailCoverageReason::UnknownActivityType => 2,
        DetailCoverageReason::LegacyOwnership => 1,
        DetailCoverageReason::MissingCanonicalLinkage | DetailCoverageReason::ContentDeleted => 0,
    }
}

/// Joined column that proves an activity's backing evidence row is present.
/// Exhaustive over [`ConversationSourceKind`] so registry drift is a compile
/// error rather than a silent coverage gap.
fn evidence_join_column(kind: ConversationSourceKind) -> &'static str {
    match kind {
        ConversationSourceKind::Operator => "messages.evidence_id",
        ConversationSourceKind::Assistant => "transcript.evidence_id",
        ConversationSourceKind::Tool => "tools.evidence_id",
        ConversationSourceKind::Wait => "waits.wait_condition_id",
        ConversationSourceKind::Error => "transcript.evidence_id",
        ConversationSourceKind::ModelRequest | ConversationSourceKind::ModelSwitch => {
            "models.evidence_id"
        }
    }
}

fn latest_activity_key(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<ActivityKey>> {
    connection
        .query_row(
            "SELECT activity_seq, source_kind, source_id
             FROM conversation_source_revisions
             WHERE agent_id = ?1 AND turn_id = ?2
             ORDER BY activity_seq DESC, (source_kind || ':' || source_id) DESC
             LIMIT 1",
            params![agent_id, turn_id],
            |row| {
                let source_kind = row.get::<_, String>(1)?;
                let source_id = row.get::<_, String>(2)?;
                Ok(ActivityKey {
                    event_seq: u64::try_from(row.get::<_, i64>(0)?).map_err(sql_integer_error)?,
                    activity_id: activity_id(&source_kind, &source_id),
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

fn activity_page_rows(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
    limit: usize,
    before: Option<&ActivityKey>,
    upper_bound: &ActivityKey,
) -> Result<Vec<ActivityRow>> {
    let row_limit = i64::try_from(limit + 1)?;
    let rows = if let Some(before) = before {
        let mut statement = connection.prepare(CONVERSATION_ACTIVITY_BEFORE_SQL)?;
        let rows = statement
            .query_map(
                params![
                    agent_id,
                    turn_id,
                    i64::try_from(upper_bound.event_seq)?,
                    i64::try_from(before.event_seq)?,
                    before.activity_id,
                    row_limit,
                ],
                decode_activity_row,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    } else {
        let mut statement = connection.prepare(CONVERSATION_ACTIVITY_FIRST_SQL)?;
        let rows = statement
            .query_map(
                params![
                    agent_id,
                    turn_id,
                    i64::try_from(upper_bound.event_seq)?,
                    row_limit,
                ],
                decode_activity_row,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    Ok(rows)
}

fn decode_activity_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ActivityRow> {
    Ok(ActivityRow {
        source_kind: row.get(0)?,
        source_id: row.get(1)?,
        activity_seq: u64::try_from(row.get::<_, i64>(2)?).map_err(sql_integer_error)?,
        revision: u64::try_from(row.get::<_, i64>(3)?).map_err(sql_integer_error)?,
        summary: row.get(4)?,
    })
}

fn activity_id(source_kind: &str, source_id: &str) -> String {
    format!("{source_kind}:{source_id}")
}

pub fn sql_integer_error(error: std::num::TryFromIntError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Integer, Box::new(error))
}

pub fn change_batch_in(
    transaction: &Transaction<'_>,
    agent_id: &str,
    after_cursor: Option<&str>,
    event_limit: usize,
    activity_limit: usize,
    context: ConversationSnapshotContext,
) -> Result<ConversationChangeBatch> {
    let binding = context.binding(agent_id);
    let codec = CursorCodec::new(context.cursor_signing_key.as_bytes());
    let from_seq = after_cursor
        .map(|encoded| codec.decode::<StreamCursor>(encoded, &binding))
        .transpose()
        .map_err(ConversationReadError::from)?
        .map_or(context.event_head_seq, |cursor| cursor.event_seq);
    if from_seq > context.event_head_seq {
        return Err(ConversationReadError::ResetRequired {
            reason: ConversationResetReason::CursorAhead,
            requested_seq: from_seq,
            oldest_retained_seq: context.oldest_retained_seq,
            event_head_seq: context.event_head_seq,
        }
        .into());
    }
    if from_seq < context.event_head_seq && from_seq.saturating_add(1) < context.oldest_retained_seq
    {
        return Err(ConversationReadError::ResetRequired {
            reason: ConversationResetReason::RetentionExpired,
            requested_seq: from_seq,
            oldest_retained_seq: context.oldest_retained_seq,
            event_head_seq: context.event_head_seq,
        }
        .into());
    }

    let events = audit_events_between(
        transaction,
        agent_id,
        from_seq,
        context.event_head_seq,
        event_limit + 1,
    )?;
    if events.len() > event_limit {
        return Err(ConversationReadError::ResetRequired {
            reason: ConversationResetReason::ReplayLimitExceeded,
            requested_seq: from_seq,
            oldest_retained_seq: context.oldest_retained_seq,
            event_head_seq: context.event_head_seq,
        }
        .into());
    }

    let mut changes = Vec::new();
    if !events.is_empty() {
        let mut turn_ids = BTreeSet::new();
        let mut message_ids = BTreeSet::new();
        for event in &events {
            collect_change_ids(&event.data, &mut turn_ids, &mut message_ids, 0);
        }
        turn_ids.extend(assigned_turn_ids_tx(transaction, agent_id, &message_ids)?);

        let pending_inputs = pending_input_rows(transaction, agent_id)?;
        let pending_ids = pending_inputs
            .iter()
            .map(|input| input.message_id.clone())
            .collect::<BTreeSet<_>>();
        changes.extend(
            pending_inputs
                .into_iter()
                .map(|input| ConversationChange::OperatorUpsert { input }),
        );
        for message_id in message_ids {
            if !pending_ids.contains(&message_id) {
                changes.push(ConversationChange::OperatorRemove {
                    revision: source_revision(transaction, SOURCE_OPERATOR, &message_id, agent_id)?,
                    message_id,
                });
            }
        }

        for turn in active_turn_rows(transaction, agent_id)? {
            turn_ids.insert(turn.turn_id);
        }
        let mut remaining_activity_limit = activity_limit;
        for turn_id in turn_ids {
            let Some((turn, detail_revision)) =
                turn_summary_by_id(transaction, agent_id, &turn_id)?
            else {
                continue;
            };
            let active = matches!(turn.execution, ExecutionState::Active);
            changes.push(ConversationChange::TurnSummaryUpsert { turn });
            if active && remaining_activity_limit > 0 {
                if let Some(page) = activities_in(
                    transaction,
                    agent_id,
                    &turn_id,
                    remaining_activity_limit,
                    None,
                    None,
                )? {
                    if !page.has_more {
                        remaining_activity_limit =
                            remaining_activity_limit.saturating_sub(page.activities.len());
                        changes.extend(page.activities.into_iter().map(|activity| {
                            ConversationChange::ActivityUpsert {
                                turn_id: turn_id.clone(),
                                activity,
                            }
                        }));
                    }
                }
            }
            changes.push(ConversationChange::DetailInvalidated {
                turn_id,
                detail_revision,
            });
        }
    }

    let checkpoint = codec.encode(&StreamCursor {
        binding,
        event_seq: context.event_head_seq,
    });
    Ok(ConversationChangeBatch {
        identity: context.identity,
        runtime_id: context.runtime_id,
        event_log_epoch: context.event_log_epoch,
        visibility_scope_id: context.visibility_scope_id,
        from_seq,
        through_seq: context.event_head_seq,
        oldest_retained_seq: context.oldest_retained_seq,
        checkpoint,
        changes,
    })
}

pub const HISTORY_AFTER_SQL: &str =
    "SELECT turns.payload_json, COALESCE(revisions.summary_revision, 1), COALESCE(revisions.detail_revision, 1), COALESCE(revisions.result_settled, 0), turns.content_deleted_at IS NOT NULL
     FROM turn_records AS turns LEFT JOIN conversation_turn_revisions AS revisions ON revisions.agent_id = turns.agent_id AND revisions.turn_id = turns.turn_id
     WHERE turns.agent_id = ?1 AND (turns.turn_index, turns.turn_id) > (?2, ?3) AND (turns.turn_index, turns.turn_id) <= (?4, ?5)
     ORDER BY turns.turn_index ASC, turns.turn_id ASC LIMIT ?6";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConversationLocateTarget {
    InputMessage {
        message_id: String,
        turn_id: Option<String>,
        activity_id: Option<String>,
    },
    Brief {
        brief_id: String,
        turn_id: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct ConversationLocateResult {
    pub identity: ConversationIdentity,
    pub status: &'static str,
    pub source_ref: String,
    pub target: Option<ConversationLocateTarget>,
    pub reason: Option<&'static str>,
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_scope_id: String,
    pub window: Option<ConversationSnapshot<ConversationSummaryPage>>,
}

pub enum ConversationSource {
    Message(String),
    Brief(String),
    Unsupported,
    Other,
}

pub fn locate_source_in(
    tx: &Transaction<'_>,
    agent_id: &str,
    source_ref: String,
    source: ConversationSource,
    limit: usize,
    context: ConversationSnapshotContext,
) -> Result<ConversationLocateResult> {
    let mut result = ConversationLocateResult {
        identity: context.identity.clone(),
        status: "source_only",
        source_ref,
        target: None,
        reason: Some("non_conversation_source"),
        runtime_id: context.runtime_id.clone(),
        event_log_epoch: context.event_log_epoch.clone(),
        visibility_scope_id: context.visibility_scope_id.clone(),
        window: None,
    };
    let (id, brief) = match source {
        ConversationSource::Message(id) => (id, false),
        ConversationSource::Brief(id) => (id, true),
        ConversationSource::Unsupported => {
            result.reason = Some("unsupported_conversation_source");
            return Ok(result);
        }
        _ => {
            return Ok(result);
        }
    };
    // Identity lookup is agent-scoped; never infer turn ownership from event or message sequences.
    let table = if brief { "briefs" } else { "messages" };
    let source_turn: Option<Option<String>> = tx
        .query_row(
            &format!("SELECT turn_id FROM {table} WHERE agent_id = ?1 AND evidence_id = ?2"),
            params![agent_id, id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(source_turn) = source_turn else {
        return Err(ConversationReadError::SourceNotFound.into());
    };
    let owner = if brief {
        source_turn
    } else {
        assigned_turn_id_tx(tx, agent_id, &id)?
    };
    result.target = Some(if brief {
        ConversationLocateTarget::Brief {
            brief_id: id.clone(),
            turn_id: owner.clone(),
        }
    } else {
        ConversationLocateTarget::InputMessage {
            message_id: id.clone(),
            turn_id: owner.clone(),
            activity_id: None,
        }
    });
    if !brief && owner.is_none() {
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id = ?1 AND message_id = ?2 AND status IN ('queued', 'dequeued'))",
            params![agent_id, id], |row| row.get(0),
        )?;
        if pending {
            result.status = "pending";
            result.reason = None;
            let page =
                summary_page_in_with_pending_target(tx, agent_id, limit, None, None, Some(&id))?;
            result.window = Some(window_snapshot(tx, agent_id, context, page)?);
            return Ok(result);
        }
    }
    let Some(owner) = owner else {
        result.reason = Some("unattributed_source");
        return Ok(result);
    };
    let Some((target_turn, _)) =
        turn_summary_by_id_with_input(tx, agent_id, &owner, (!brief).then_some(id.as_str()))?
    else {
        result.reason = Some("owner_turn_unavailable");
        return Ok(result);
    };
    if let Some(ConversationLocateTarget::InputMessage {
        activity_id: target_activity,
        ..
    }) = result.target.as_mut()
    {
        *target_activity = tx.query_row(
            "SELECT source_id FROM conversation_source_revisions WHERE agent_id = ?1 AND turn_id = ?2 AND source_kind = 'operator' AND source_id = ?3",
            params![agent_id, owner, id], |row| row.get::<_, String>(0),
        ).optional()?.map(|id| activity_id(SOURCE_OPERATOR, &id));
    }
    let upper = latest_turn_key(tx, agent_id)?.expect("target turn exists");
    let older_limit = (limit - 1) / 2;
    let mut turns = if older_limit > 0 {
        let mut rows =
            history_page_rows(tx, agent_id, older_limit, Some(&target_turn.key), &upper)?;
        rows.truncate(older_limit);
        rows.reverse();
        rows
    } else {
        Vec::new()
    };
    let newer_limit = limit - 1 - turns.len();
    let newer = forward_rows(tx, agent_id, newer_limit, &target_turn.key, &upper)?;
    turns.push(target_turn);
    turns.extend(newer);
    let page = ConversationSummaryPage {
        turns,
        active_turns: active_turn_rows(tx, agent_id)?,
        pending_inputs: pending_input_rows(tx, agent_id)?,
        membership_upper_bound: Some(upper),
        next_before: None,
        has_more: false,
    };
    result.status = "located";
    result.reason = None;
    result.window = Some(window_snapshot(tx, agent_id, context, page)?);
    Ok(result)
}

pub fn forward_rows(
    connection: &Connection,
    agent_id: &str,
    limit: usize,
    after: &TurnKey,
    upper: &TurnKey,
) -> Result<Vec<ConversationTurnSummary>> {
    let mut statement = connection.prepare(HISTORY_AFTER_SQL)?;
    let mut rows = statement
        .query_map(
            params![
                agent_id,
                i64::try_from(after.turn_index)?,
                after.turn_id,
                i64::try_from(upper.turn_index)?,
                upper.turn_id,
                i64::try_from(limit)?
            ],
            decode_turn_row,
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    rows.iter_mut()
        .try_for_each(|row| hydrate_turn_summary(connection, row))?;
    Ok(rows.into_iter().map(|row| row.summary).collect())
}

pub fn window_snapshot(
    connection: &Connection,
    agent_id: &str,
    context: ConversationSnapshotContext,
    mut page: ConversationSummaryPage,
) -> Result<ConversationSnapshot<ConversationSummaryPage>> {
    let binding = context.binding(agent_id);
    let codec = CursorCodec::new(context.cursor_signing_key.as_bytes());
    let mut before = None;
    let mut after = None;
    if let (Some(first), Some(last), Some(upper)) = (
        page.turns.first(),
        page.turns.last(),
        page.membership_upper_bound.as_ref(),
    ) {
        let older: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM turn_records WHERE agent_id = ?1 AND (turn_index, turn_id) < (?2, ?3))",
            params![agent_id, i64::try_from(first.key.turn_index)?, first.turn_id], |row| row.get(0))?;
        let newer: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM turn_records WHERE agent_id = ?1 AND (turn_index, turn_id) > (?2, ?3) AND (turn_index, turn_id) <= (?4, ?5))",
            params![agent_id, i64::try_from(last.key.turn_index)?, last.turn_id, i64::try_from(upper.turn_index)?, upper.turn_id], |row| row.get(0))?;
        if older {
            before = Some(codec.encode(&HistoryCursor {
                binding: binding.clone(),
                before: first.key.clone(),
                membership_upper_bound: upper.clone(),
            }));
        }
        if newer {
            after = Some(codec.encode(&HistoryAfterCursor {
                binding: binding.clone(),
                after: last.key.clone(),
                membership_upper_bound: upper.clone(),
            }));
        }
        page.has_more = older;
        page.next_before = older.then(|| first.key.clone());
    }
    Ok(ConversationSnapshot {
        identity: context.identity,
        runtime_id: context.runtime_id,
        event_log_epoch: context.event_log_epoch,
        visibility_scope_id: context.visibility_scope_id,
        event_head_seq: context.event_head_seq,
        oldest_retained_seq: context.oldest_retained_seq,
        snapshot_cursor: codec.encode(&StreamCursor {
            binding,
            event_seq: context.event_head_seq,
        }),
        next_before_cursor: before,
        next_after_cursor: after,
        value: page,
    })
}

#[cfg(test)]
mod tests;

pub fn table_exists_tx(tx: &Transaction<'_>, table: &str) -> Result<bool> {
    tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1
         )",
        [table],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

const INSERT_SOURCE_REVISION_SQL: &str = "INSERT INTO conversation_source_revisions (
       source_kind, source_id, agent_id, turn_id, activity_seq, revision, updated_at
     ) VALUES (
       ?1, ?2, ?3, ?4, ?5, 1, ?6
     )";

const UPDATE_SOURCE_REVISION_KEEP_SEQ_SQL: &str = "UPDATE conversation_source_revisions
     SET turn_id = COALESCE(turn_id, ?3),
         revision = ?4,
         updated_at = ?5
     WHERE source_kind = ?1 AND source_id = ?2";

const UPDATE_SOURCE_REVISION_ASSIGN_SEQ_SQL: &str = "UPDATE conversation_source_revisions
     SET turn_id = COALESCE(turn_id, ?3),
         activity_seq = ?4,
         revision = ?5,
         updated_at = ?6
     WHERE source_kind = ?1 AND source_id = ?2";

fn is_unique_constraint_error(error: &rusqlite::Error) -> bool {
    error
        .sqlite_error()
        .is_some_and(|err| err.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
}

/// Durable conversation revisions preserve the caller's timestamp admission.
pub struct RevisionWrites {
    admit_timestamp: fn(&DateTime<Utc>) -> Result<()>,
}
impl RevisionWrites {
    pub const fn new(admit_timestamp: fn(&DateTime<Utc>) -> Result<()>) -> Self {
        Self { admit_timestamp }
    }

    pub fn ensure_turn_revision_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        turn_id: &str,
        updated_at: DateTime<Utc>,
    ) -> Result<ConversationTurnRevision> {
        if !table_exists_tx(tx, "conversation_turn_revisions")? {
            return Ok(unavailable_turn_revision(false));
        }
        if let Some(revision) = turn_revision_tx(tx, agent_id, turn_id)? {
            return Ok(revision);
        }
        tx.execute(
            "INSERT INTO conversation_turn_revisions (
               agent_id, turn_id, summary_revision, detail_revision, result_settled, updated_at
             ) VALUES (?1, ?2, 1, 1, 0, ?3)",
            params![agent_id, turn_id, self.revision_sql_timestamp(updated_at)?],
        )?;
        Ok(ConversationTurnRevision {
            summary: 1,
            detail: 1,
            result_settled: false,
        })
    }

    pub fn bump_turn_revision_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        turn_id: &str,
        summary_changed: bool,
        detail_changed: bool,
        updated_at: DateTime<Utc>,
    ) -> Result<ConversationTurnRevision> {
        if !table_exists_tx(tx, "conversation_turn_revisions")? {
            return Ok(unavailable_turn_revision(false));
        }
        let Some(existing) = turn_revision_tx(tx, agent_id, turn_id)? else {
            return self.ensure_turn_revision_tx(tx, agent_id, turn_id, updated_at);
        };
        if !summary_changed && !detail_changed {
            return Ok(existing);
        }
        tx.execute(
            "UPDATE conversation_turn_revisions
             SET summary_revision = summary_revision + ?3,
                 detail_revision = detail_revision + ?4,
                 updated_at = ?5
             WHERE agent_id = ?1 AND turn_id = ?2",
            params![
                agent_id,
                turn_id,
                i64::from(summary_changed),
                i64::from(detail_changed),
                self.revision_sql_timestamp(updated_at)?,
            ],
        )?;
        turn_revision_tx(tx, agent_id, turn_id)?
            .ok_or_else(|| anyhow::anyhow!("conversation turn revision disappeared after update"))
    }

    pub fn settle_turn_result_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        turn_id: &str,
        updated_at: DateTime<Utc>,
    ) -> Result<ConversationTurnRevision> {
        if !table_exists_tx(tx, "conversation_turn_revisions")? {
            return Ok(unavailable_turn_revision(true));
        }
        let existing = self.ensure_turn_revision_tx(tx, agent_id, turn_id, updated_at)?;
        if existing.result_settled {
            return Ok(existing);
        }
        tx.execute(
            "UPDATE conversation_turn_revisions
             SET result_settled = 1,
                 summary_revision = summary_revision + 1,
                 updated_at = ?3
             WHERE agent_id = ?1 AND turn_id = ?2",
            params![agent_id, turn_id, self.revision_sql_timestamp(updated_at)?],
        )?;
        turn_revision_tx(tx, agent_id, turn_id)?.ok_or_else(|| {
            anyhow::anyhow!("conversation turn revision disappeared after settlement")
        })
    }

    pub fn bump_source_revision_tx(
        &self,
        tx: &Transaction<'_>,
        source_kind: &str,
        source_id: &str,
        agent_id: &str,
        turn_id: Option<&str>,
        updated_at: DateTime<Utc>,
    ) -> Result<u64> {
        if !table_exists_tx(tx, "conversation_source_revisions")? {
            return Ok(0);
        }
        let existing = tx
            .query_row(
                "SELECT agent_id, turn_id, revision, activity_seq
                 FROM conversation_source_revisions
                 WHERE source_kind = ?1 AND source_id = ?2",
                params![source_kind, source_id],
                |row| {
                    Ok((
                        row.get_ref(0)?.as_str()? == agent_id,
                        row.get_ref(1)?.as_str_or_null()?.is_none_or(|existing| {
                            turn_id.is_none_or(|incoming| existing == incoming)
                        }),
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                    ))
                },
            )
            .optional()?;
        let timestamp = self.revision_sql_timestamp(updated_at)?;
        let Some((agent_matches, turn_matches, revision, existing_activity_seq)) = existing else {
            let mut next_seq = crate::write_queue::allocate_next_activity_seq_tx(tx)?;
            match tx.execute(
                INSERT_SOURCE_REVISION_SQL,
                params![
                    source_kind,
                    source_id,
                    agent_id,
                    turn_id,
                    next_seq,
                    &timestamp
                ],
            ) {
                Ok(_) => {}
                Err(error) if is_unique_constraint_error(&error) => {
                    next_seq = crate::write_queue::reseed_next_activity_seq_from_db_tx(tx)?;
                    tx.execute(
                        INSERT_SOURCE_REVISION_SQL,
                        params![
                            source_kind,
                            source_id,
                            agent_id,
                            turn_id,
                            next_seq,
                            &timestamp
                        ],
                    )?;
                }
                Err(error) => return Err(error.into()),
            }
            return Ok(1);
        };
        if !agent_matches {
            bail!("conversation source identity changed agent: kind={source_kind} id={source_id}");
        }
        if !turn_matches {
            bail!("conversation source identity changed turn: kind={source_kind} id={source_id}");
        }
        let next = u64::try_from(revision)?.saturating_add(1);
        let next_revision = i64::try_from(next)?;
        if existing_activity_seq.is_some() {
            tx.execute(
                UPDATE_SOURCE_REVISION_KEEP_SEQ_SQL,
                params![source_kind, source_id, turn_id, next_revision, &timestamp],
            )?;
        } else {
            let mut next_seq = crate::write_queue::allocate_next_activity_seq_tx(tx)?;
            match tx.execute(
                UPDATE_SOURCE_REVISION_ASSIGN_SEQ_SQL,
                params![
                    source_kind,
                    source_id,
                    turn_id,
                    next_seq,
                    next_revision,
                    &timestamp,
                ],
            ) {
                Ok(_) => {}
                Err(error) if is_unique_constraint_error(&error) => {
                    next_seq = crate::write_queue::reseed_next_activity_seq_from_db_tx(tx)?;
                    tx.execute(
                        UPDATE_SOURCE_REVISION_ASSIGN_SEQ_SQL,
                        params![
                            source_kind,
                            source_id,
                            turn_id,
                            next_seq,
                            next_revision,
                            &timestamp,
                        ],
                    )?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(next)
    }

    pub fn assign_input_to_turn_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        message_id: &str,
        turn_id: &str,
        assigned_at: DateTime<Utc>,
    ) -> Result<bool> {
        if !table_exists_tx(tx, "conversation_input_assignments")? {
            return Ok(false);
        }
        let existing = tx
            .query_row(
                "SELECT agent_id, turn_id
                 FROM conversation_input_assignments
                 WHERE message_id = ?1",
                [message_id],
                |row| {
                    Ok((
                        row.get_ref(0)?.as_str()? == agent_id,
                        row.get_ref(1)?.as_str()? == turn_id,
                    ))
                },
            )
            .optional()?;
        if let Some((agent_matches, turn_matches)) = existing {
            if !agent_matches || !turn_matches {
                bail!("conversation input assignment identity conflict for {message_id}");
            }
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO conversation_input_assignments (
               message_id, agent_id, turn_id, revision, assigned_at
             ) VALUES (?1, ?2, ?3, 1, ?4)",
            params![
                message_id,
                agent_id,
                turn_id,
                self.revision_sql_timestamp(assigned_at)?,
            ],
        )?;
        let _ = self.bump_source_revision_tx(
            tx,
            SOURCE_OPERATOR,
            message_id,
            agent_id,
            Some(turn_id),
            assigned_at,
        )?;
        let _ = self.bump_turn_revision_tx(tx, agent_id, turn_id, true, true, assigned_at)?;
        Ok(true)
    }

    fn revision_sql_timestamp(&self, value: DateTime<Utc>) -> Result<String> {
        (self.admit_timestamp)(&value)?;
        Ok(timestamp(value))
    }
}

pub fn turn_revision_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<ConversationTurnRevision>> {
    tx.query_row(
        "SELECT summary_revision, detail_revision, result_settled
         FROM conversation_turn_revisions
         WHERE agent_id = ?1 AND turn_id = ?2",
        params![agent_id, turn_id],
        |row| {
            Ok(ConversationTurnRevision {
                summary: u64::try_from(row.get::<_, i64>(0)?).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Integer,
                        Box::new(error),
                    )
                })?,
                detail: u64::try_from(row.get::<_, i64>(1)?).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        1,
                        rusqlite::types::Type::Integer,
                        Box::new(error),
                    )
                })?,
                result_settled: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn unavailable_turn_revision(result_settled: bool) -> ConversationTurnRevision {
    ConversationTurnRevision {
        summary: 0,
        detail: 0,
        result_settled,
    }
}

fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn brief_in(
    tx: &Transaction<'_>,
    agent_id: &str,
    brief_id: &str,
) -> Result<Option<holon_domain::BriefRecord>> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM briefs WHERE evidence_id = ?1 AND agent_id = ?2",
            params![brief_id, agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let brief = payload
        .map(|value| serde_json::from_str(&value))
        .transpose()?;
    Ok(brief)
}
