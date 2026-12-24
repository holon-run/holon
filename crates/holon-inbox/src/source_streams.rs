use crate::{
    bindings::{binding_by_id, scoped_binding},
    intake::{backpressure_reason, ingest_one},
    *,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const MAX_STREAM_KEY_BYTES: usize = 512;
const MAX_HOST_KEY_BYTES: usize = 512;
const MAX_PROVIDER_ID_BYTES: usize = 128;
const MAX_SCOPE_DIGEST_BYTES: usize = 256;
const MAX_CURSOR_BYTES: usize = 4096;
const MAX_SOURCE_EVENT_ID_BYTES: usize = 256;
const MAX_SOURCE_EVENT_TYPE_BYTES: usize = 128;
const MAX_CONTENT_TYPE_BYTES: usize = 256;
const MAX_TARGET_SOURCE_BYTES: usize = 128;
const MAX_EVENT_NAME_BYTES: usize = 256;
const MAX_SUBJECT_BYTES: usize = 1024;
const MAX_GROUP_KEY_BYTES: usize = 512;
const MAX_SUMMARY_BYTES: usize = 4096;
const MAX_METADATA_JSON_BYTES: usize = 64 * 1024;
const MAX_GAP_REASON_BYTES: usize = 512;

const STREAM_COLUMNS: &str = "stream_key,exclusive_host_key,trusted_provider_id,recovery_mode,\
    intake_scope_digest,stream_generation,lease_token,committed_cursor,last_committed_seq,\
    source_dedup_count,pending_delivery_count,pending_payload_bytes,gap_detected,last_gap_kind,\
    last_gap_replayable,last_gap_reason,last_gap_since_cursor,last_gap_observed_at,\
    created_at,updated_at";

const PENDING_SELECT: &str = "p.stream_key,p.source_seq,p.binding_id,p.binding_generation,\
    p.owner_agent_id,e.source_event_id,e.event_type,e.occurred_at,p.source,p.event_name,\
    p.subject,p.group_key,p.wake_class,p.summary,e.payload_bytes,e.entity_key,e.operation_key,\
    p.projected_hints_json,p.attempts,p.next_retry_at,p.last_error,p.created_at,p.updated_at";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SourceRecoveryMode {
    #[serde(rename = "offset")]
    Offset,
    #[serde(rename = "live_only")]
    LiveOnly,
}

impl SourceRecoveryMode {
    pub(crate) fn sql(self) -> &'static str {
        match self {
            Self::Offset => "offset",
            Self::LiveOnly => "live_only",
        }
    }

    pub(crate) fn read(row: &Row<'_>, index: usize) -> rusqlite::Result<Self> {
        parse_column(row, index, |s| match s {
            "offset" => Ok(Self::Offset),
            "live_only" => Ok(Self::LiveOnly),
            _ => Err("unknown persisted SourceRecoveryMode".into()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceGapKind {
    UpstreamRetentionExceeded,
    LiveDisconnect,
    BufferOverflow,
    ProcessRestart,
    CursorExpired,
    HostBackpressureOverflow,
}

impl SourceGapKind {
    pub(crate) fn sql(self) -> &'static str {
        match self {
            Self::UpstreamRetentionExceeded => "upstream_retention_exceeded",
            Self::LiveDisconnect => "live_disconnect",
            Self::BufferOverflow => "buffer_overflow",
            Self::ProcessRestart => "process_restart",
            Self::CursorExpired => "cursor_expired",
            Self::HostBackpressureOverflow => "host_backpressure_overflow",
        }
    }

    pub(crate) fn read(row: &Row<'_>, index: usize) -> rusqlite::Result<Self> {
        parse_column(row, index, |s| match s {
            "upstream_retention_exceeded" => Ok(Self::UpstreamRetentionExceeded),
            "live_disconnect" => Ok(Self::LiveDisconnect),
            "buffer_overflow" => Ok(Self::BufferOverflow),
            "process_restart" => Ok(Self::ProcessRestart),
            "cursor_expired" => Ok(Self::CursorExpired),
            "host_backpressure_overflow" => Ok(Self::HostBackpressureOverflow),
            _ => Err("unknown persisted SourceGapKind".into()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceGap {
    pub kind: SourceGapKind,
    pub replayable: bool,
    pub reason: String,
    pub since_cursor: Option<String>,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceBackpressure {
    EventPayloadBytes,
    PendingDeliveries {
        current: u64,
        needed: u64,
        limit: u64,
    },
    PendingPayloadBytes {
        current: u64,
        needed: u64,
        limit: u64,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct SourceStreamSpec<'a> {
    pub stream_key: &'a str,
    pub exclusive_host_key: &'a str,
    pub trusted_provider_id: &'a str,
    pub recovery_mode: SourceRecoveryMode,
    pub intake_scope_digest: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceStream {
    pub stream_key: String,
    pub exclusive_host_key: String,
    pub trusted_provider_id: String,
    pub recovery_mode: SourceRecoveryMode,
    pub intake_scope_digest: String,
    pub stream_generation: u64,
    pub lease_token: String,
    pub committed_cursor: Option<String>,
    pub last_committed_seq: u64,
    pub source_dedup_count: u64,
    pub pending_delivery_count: u64,
    pub pending_payload_bytes: u64,
    pub gap_detected: bool,
    pub last_gap: Option<SourceGap>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorUpdate<'a> {
    /// Wire `""`: leave existing `committed_cursor` unchanged.
    Unchanged,
    /// Wire `null` or omitted: clear `committed_cursor` to `NULL`.
    Clear,
    /// Wire non-empty string: replace `committed_cursor`.
    Set(&'a str),
}

impl<'a> CursorUpdate<'a> {
    pub fn from_wire(cursor: Option<&'a str>) -> Self {
        match cursor {
            Some("") => Self::Unchanged,
            None => Self::Clear,
            Some(value) => Self::Set(value),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SourcePendingTarget<'a> {
    pub binding: BindingScope<'a>,
    pub source: &'a str,
    pub event_name: &'a str,
    pub subject: Option<&'a str>,
    pub group_key: Option<&'a str>,
    pub wake_class: WakeClass,
    pub summary: &'a str,
    pub provenance: &'a Value,
    pub projected_hints: Option<&'a Value>,
}

#[derive(Debug, Clone, Copy)]
pub struct SourceBatchEvent<'a> {
    pub source_event_id: &'a str,
    pub event_type: &'a str,
    pub occurred_at: DateTime<Utc>,
    pub business_keys: BusinessKeys<'a>,
    pub payload: IncomingPayload<'a>,
    pub targets: &'a [SourcePendingTarget<'a>],
}

#[derive(Debug, Clone, Copy)]
pub struct SourceBatchCommit<'a> {
    pub stream_key: &'a str,
    pub stream_generation: u64,
    pub lease_token: &'a str,
    pub expected_committed_cursor: Option<&'a str>,
    pub expected_last_committed_seq: u64,
    pub participants: &'a [BindingScope<'a>],
    pub events: &'a [SourceBatchEvent<'a>],
    pub cursor: CursorUpdate<'a>,
    pub gap: Option<&'a SourceGap>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceEventCommitOutcome {
    Committed {
        source_seq: u64,
        staged_targets: usize,
    },
    Duplicate {
        source_seq: u64,
    },
    ConflictQuarantined {
        source_seq: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceBatchCommitOutcome {
    Committed {
        stream: SourceStream,
        events: Vec<SourceEventCommitOutcome>,
    },
    LiveOnlyBackpressureOverflow {
        stream: SourceStream,
        limit: SourceBackpressure,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDedupRecord {
    pub stream_key: String,
    pub source_event_id: String,
    pub payload_sha256: String,
    pub source_seq: u64,
    pub conflict_quarantined: bool,
    pub received_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy)]
pub struct PendingDeliveryKey<'a> {
    pub stream_key: &'a str,
    pub source_seq: u64,
    pub binding: BindingScope<'a>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingSourceDelivery {
    pub stream_key: String,
    pub source_seq: u64,
    pub binding_id: String,
    pub binding_generation: u64,
    pub owner_agent_id: String,
    pub source_event_id: String,
    pub event_type: String,
    pub occurred_at: DateTime<Utc>,
    pub source: String,
    pub event_name: String,
    pub subject: Option<String>,
    pub group_key: Option<String>,
    pub wake_class: WakeClass,
    pub summary: String,
    pub payload_bytes: u64,
    pub entity_key: Option<String>,
    pub operation_key: Option<String>,
    pub projected_hints: Value,
    pub attempts: u64,
    pub next_retry_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetAuthorizationCheck {
    /// Agent is alive and operator grant + installation remain authorized.
    Authorized,
    /// Binding is paused at runtime; keep pending rows intact without delivering.
    Paused,
    /// Grant revoked, installation disabled/removed, or agent stopped/deleting.
    /// Invalidates all pending rows for `(binding_id, binding_generation)`.
    Revoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingInvalidationReason {
    BindingMissing,
    BindingScopeMismatch,
    BindingGenerationStale,
    BindingRevoked,
    AuthorizationRevoked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingDeliveryOutcome {
    Delivered {
        receipt: Receipt,
        event_payload_freed: bool,
    },
    TargetBackpressure {
        limit: Backpressure,
    },
    DeferredPaused,
    DeferredBackoff {
        next_retry_at: DateTime<Utc>,
    },
    Invalidated {
        invalidated_count: usize,
        freed_events: usize,
        reason: PendingInvalidationReason,
    },
    ConflictQuarantined {
        first: EntryRef,
        event_payload_freed: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingPendingSummary {
    pub binding_id: String,
    pub binding_generation: u64,
    pub owner_agent_id: String,
    pub stream_key: String,
    pub pending_count: u64,
    pub head_attempts: u64,
    pub head_next_retry_at: Option<DateTime<Utc>>,
    pub head_last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingInvalidationResult {
    pub invalidated_count: usize,
    pub freed_events: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceStreamRebuildResult {
    pub streams_deleted: usize,
    pub dedup_deleted: usize,
    pub events_deleted: usize,
    pub pending_deliveries_deleted: usize,
}

struct LoadedPendingRow {
    owner_agent_id: String,
    source_event_id: String,
    occurred_at: DateTime<Utc>,
    content_type: String,
    payload_blob: Vec<u8>,
    entity_key: Option<String>,
    operation_key: Option<String>,
    source: String,
    event_name: String,
    subject: Option<String>,
    group_key: Option<String>,
    wake_class: WakeClass,
    summary: String,
    provenance: Value,
    next_retry_at: Option<DateTime<Utc>>,
}

impl InboxStore {
    /// Idempotently register an exclusive source stream at generation 1, or
    /// return the existing stream after verifying host/provider/recovery/scope
    /// compatibility without bumping generation.
    ///
    /// Active collectors MUST acquire a fresh writer fence via
    /// [`Self::acquire_source_stream_generation`] (or
    /// [`Self::advance_source_stream_generation`]) so superseded incarnations
    /// are rejected by both `stream_generation` and `lease_token`.
    pub fn ensure_source_stream(
        &mut self,
        spec: &SourceStreamSpec<'_>,
        now: DateTime<Utc>,
    ) -> Result<SourceStream> {
        self.open_source_stream(spec, false, now)
    }

    /// Acquire an exclusive collector lease for `spec`: creates the stream at
    /// generation 1 with a fresh random `lease_token` if absent, or verifies
    /// compatibility, bumps `stream_generation` (`g -> g + 1`), and rotates
    /// `lease_token` if present so prior incarnations are fenced immediately.
    pub fn acquire_source_stream_generation(
        &mut self,
        spec: &SourceStreamSpec<'_>,
        now: DateTime<Utc>,
    ) -> Result<SourceStream> {
        self.open_source_stream(spec, true, now)
    }

    fn open_source_stream(
        &mut self,
        spec: &SourceStreamSpec<'_>,
        bump_existing: bool,
        now: DateTime<Utc>,
    ) -> Result<SourceStream> {
        validate_stream_spec(spec)?;
        let stamped = stamp(now);
        let tx = self.write()?;
        if let Some(existing) = source_stream_by_key(&tx, spec.stream_key)? {
            check_stream_compatibility(&existing, spec)?;
            if bump_existing {
                if existing.stream_generation == i64::MAX as u64 {
                    return Err(InboxError::Invalid("stream generation exhausted"));
                }
                tx.execute(
                    "UPDATE inbox_source_streams
                     SET stream_generation = stream_generation + 1,
                         lease_token = lower(hex(randomblob(16))),
                         updated_at = ?2
                     WHERE stream_key = ?1",
                    params![spec.stream_key, stamped],
                )?;
                let updated = source_stream_by_key(&tx, spec.stream_key)?
                    .ok_or(InboxError::StreamNotFound)?;
                tx.commit()?;
                return Ok(updated);
            }
            tx.commit()?;
            return Ok(existing);
        }
        tx.execute(
            "INSERT INTO inbox_source_streams (
                stream_key,exclusive_host_key,trusted_provider_id,recovery_mode,
                intake_scope_digest,lease_token,created_at,updated_at
             ) VALUES (?1,?2,?3,?4,?5,lower(hex(randomblob(16))),?6,?6)",
            params![
                spec.stream_key,
                spec.exclusive_host_key,
                spec.trusted_provider_id,
                spec.recovery_mode.sql(),
                spec.intake_scope_digest,
                stamped
            ],
        )?;
        let created =
            source_stream_by_key(&tx, spec.stream_key)?.ok_or(InboxError::StreamNotFound)?;
        tx.commit()?;
        Ok(created)
    }

    /// Fenced generation bump (`expected_generation -> expected_generation + 1`)
    /// with `lease_token` rotation to reject late batches from a superseded
    /// collector incarnation.
    pub fn advance_source_stream_generation(
        &mut self,
        stream_key: &str,
        expected_generation: u64,
        now: DateTime<Utc>,
    ) -> Result<SourceStream> {
        let tx = self.write()?;
        let existing = source_stream_by_key(&tx, stream_key)?.ok_or(InboxError::StreamNotFound)?;
        if existing.stream_generation != expected_generation {
            return Err(InboxError::StaleStreamGeneration {
                expected: existing.stream_generation,
                supplied: expected_generation,
            });
        }
        if expected_generation == i64::MAX as u64 {
            return Err(InboxError::Invalid("stream generation exhausted"));
        }
        tx.execute(
            "UPDATE inbox_source_streams
             SET stream_generation = stream_generation + 1,
                 lease_token = lower(hex(randomblob(16))),
                 updated_at = ?2
             WHERE stream_key = ?1",
            params![stream_key, stamp(now)],
        )?;
        let updated = source_stream_by_key(&tx, stream_key)?.ok_or(InboxError::StreamNotFound)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Explicitly clear `gap_detected` after an operator/diagnostic acknowledges
    /// the discontinuity, while preserving `last_gap_*` metadata for history.
    pub fn clear_source_stream_gap(
        &mut self,
        stream_key: &str,
        stream_generation: u64,
        lease_token: &str,
        now: DateTime<Utc>,
    ) -> Result<SourceStream> {
        let tx = self.write()?;
        let existing = source_stream_by_key(&tx, stream_key)?.ok_or(InboxError::StreamNotFound)?;
        if existing.stream_generation != stream_generation {
            return Err(InboxError::StaleStreamGeneration {
                expected: existing.stream_generation,
                supplied: stream_generation,
            });
        }
        if existing.lease_token != lease_token {
            return Err(InboxError::StaleStreamLease);
        }
        tx.execute(
            "UPDATE inbox_source_streams
             SET gap_detected = 0, updated_at = ?2
             WHERE stream_key = ?1",
            params![stream_key, stamp(now)],
        )?;
        let updated = source_stream_by_key(&tx, stream_key)?.ok_or(InboxError::StreamNotFound)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn get_source_stream(&self, stream_key: &str) -> Result<Option<SourceStream>> {
        source_stream_by_key(&self.conn, stream_key)
    }

    pub fn list_source_streams(&self) -> Result<Vec<SourceStream>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {STREAM_COLUMNS} FROM inbox_source_streams ORDER BY stream_key"
        ))?;
        let rows = stmt.query_map([], read_source_stream)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_source_dedup(
        &self,
        stream_key: &str,
        source_event_id: &str,
    ) -> Result<Option<SourceDedupRecord>> {
        Ok(self
            .conn
            .query_row(
                "SELECT stream_key,source_event_id,payload_sha256,source_seq,
                        conflict_quarantined,received_at,expires_at
                 FROM inbox_source_dedup
                 WHERE stream_key = ?1 AND source_event_id = ?2",
                params![stream_key, source_event_id],
                |row| {
                    Ok(SourceDedupRecord {
                        stream_key: row.get(0)?,
                        source_event_id: row.get(1)?,
                        payload_sha256: row.get(2)?,
                        source_seq: row.get(3)?,
                        conflict_quarantined: row.get(4)?,
                        received_at: date(row, 5)?,
                        expires_at: date(row, 6)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn count_staged_source_events(&self, stream_key: &str) -> Result<u64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM inbox_source_events WHERE stream_key = ?1",
            [stream_key],
            |row| row.get(0),
        )?)
    }

    /// Tx #1: Atomically validate `(stream_generation, lease_token,
    /// expected_committed_cursor, expected_last_committed_seq)` and frozen
    /// subscription versions, then commit source deduplication, bounded staged
    /// payloads (only when targets exist), frozen pending targets,
    /// `committed_cursor`, and any structured gap.
    pub fn commit_source_batch(
        &mut self,
        batch: &SourceBatchCommit<'_>,
        now: DateTime<Utc>,
    ) -> Result<SourceBatchCommitOutcome> {
        self.commit_source_batch_inner(batch, now, || Ok(()))
    }

    #[cfg(test)]
    pub(crate) fn commit_source_batch_with_hook<F>(
        &mut self,
        batch: &SourceBatchCommit<'_>,
        now: DateTime<Utc>,
        before_commit: F,
    ) -> Result<SourceBatchCommitOutcome>
    where
        F: FnOnce() -> Result<()>,
    {
        self.commit_source_batch_inner(batch, now, before_commit)
    }

    fn commit_source_batch_inner<F>(
        &mut self,
        batch: &SourceBatchCommit<'_>,
        now: DateTime<Utc>,
        before_commit: F,
    ) -> Result<SourceBatchCommitOutcome>
    where
        F: FnOnce() -> Result<()>,
    {
        match batch.cursor {
            CursorUpdate::Set("") => {
                return Err(InboxError::Invalid(
                    "cursor update Set requires non-empty string; use Unchanged",
                ));
            }
            CursorUpdate::Set(value) if value.len() > MAX_CURSOR_BYTES => {
                return Err(InboxError::Invalid("stream cursor exceeds max length"));
            }
            _ => {}
        }
        let config = self.config.clone();
        let stamped = stamp(now);
        let expires_at = stamp(advance_time(now, config.source_dedup_tombstone_ttl)?);
        let mut tx = self.write()?;

        let stream =
            source_stream_by_key(&tx, batch.stream_key)?.ok_or(InboxError::StreamNotFound)?;
        if stream.stream_generation != batch.stream_generation {
            return Err(InboxError::StaleStreamGeneration {
                expected: stream.stream_generation,
                supplied: batch.stream_generation,
            });
        }
        if stream.lease_token != batch.lease_token {
            return Err(InboxError::StaleStreamLease);
        }
        if stream.committed_cursor.as_deref() != batch.expected_committed_cursor {
            return Err(InboxError::StaleStreamCursor);
        }
        if stream.last_committed_seq != batch.expected_last_committed_seq {
            return Err(InboxError::StaleStreamSequence {
                expected: stream.last_committed_seq,
                supplied: batch.expected_last_committed_seq,
            });
        }
        if let Some(gap) = batch.gap {
            validate_source_gap(gap, stream.recovery_mode)?;
        }

        // Validate frozen cut-point participants inside the same transaction.
        let mut participant_set = HashSet::with_capacity(batch.participants.len());
        for scope in batch.participants {
            if !participant_set.insert(scope.binding_id) {
                return Err(InboxError::Invalid(
                    "duplicate participant binding in source batch",
                ));
            }
            let binding = scoped_binding(&tx, *scope)?;
            if binding.spec.kind != BindingKind::McpSubscription {
                return Err(InboxError::ScopeMismatch);
            }
            if !matches!(
                binding.spec.status,
                BindingStatus::Active | BindingStatus::Degraded
            ) {
                return Err(InboxError::BindingInactive(binding.spec.status));
            }
        }

        // Validate event envelope metadata and ensure every target belongs to
        // the verified batch cut-point snapshot. Payload size limits are
        // enforced inside the savepoint loop so `live_only` streams treat
        // oversized payloads consistently as `host_backpressure_overflow`.
        let mut serialized_targets = Vec::with_capacity(batch.events.len());
        for event in batch.events {
            if event.source_event_id.is_empty()
                || event.source_event_id.len() > MAX_SOURCE_EVENT_ID_BYTES
            {
                return Err(InboxError::Invalid("invalid source_event_id"));
            }
            if event.event_type.is_empty() || event.event_type.len() > MAX_SOURCE_EVENT_TYPE_BYTES {
                return Err(InboxError::Invalid("invalid source event_type"));
            }
            if event.payload.content_type.is_empty()
                || event.payload.content_type.len() > MAX_CONTENT_TYPE_BYTES
            {
                return Err(InboxError::Invalid("invalid source payload content_type"));
            }
            let mut seen_targets = HashSet::with_capacity(event.targets.len());
            let mut event_target_json = Vec::with_capacity(event.targets.len());
            for target in event.targets {
                if target.source.is_empty()
                    || target.source.len() > MAX_TARGET_SOURCE_BYTES
                    || target.event_name.is_empty()
                    || target.event_name.len() > MAX_EVENT_NAME_BYTES
                {
                    return Err(InboxError::Invalid("invalid target source or event_name"));
                }
                if target
                    .subject
                    .is_some_and(|value| value.len() > MAX_SUBJECT_BYTES)
                {
                    return Err(InboxError::Invalid("target subject exceeds max length"));
                }
                if target
                    .group_key
                    .is_some_and(|value| value.len() > MAX_GROUP_KEY_BYTES)
                {
                    return Err(InboxError::Invalid("target group_key exceeds max length"));
                }
                if target.summary.len() > MAX_SUMMARY_BYTES {
                    return Err(InboxError::Invalid("target summary exceeds max length"));
                }
                let provenance_json = target.provenance.to_string();
                if provenance_json.len() > MAX_METADATA_JSON_BYTES {
                    return Err(InboxError::Invalid("target provenance exceeds max length"));
                }
                let hints_json = target
                    .projected_hints
                    .map_or_else(|| "{}".to_string(), ToString::to_string);
                if hints_json.len() > MAX_METADATA_JSON_BYTES {
                    return Err(InboxError::Invalid(
                        "target projected_hints exceeds max length",
                    ));
                }
                let matched_participant = batch.participants.iter().any(|p| {
                    p.owner_agent_id == target.binding.owner_agent_id
                        && p.binding_id == target.binding.binding_id
                        && p.generation == target.binding.generation
                });
                if !matched_participant {
                    return Err(InboxError::ScopeMismatch);
                }
                if !seen_targets.insert((target.binding.binding_id, target.binding.generation)) {
                    return Err(InboxError::Invalid("duplicate target in source event"));
                }
                event_target_json.push((provenance_json, hints_json));
            }
            serialized_targets.push(event_target_json);
        }

        let mut next_seq = stream.last_committed_seq;
        let mut source_dedup_count = stream.source_dedup_count;
        let mut pending_deliveries = stream.pending_delivery_count;
        let mut pending_payload_bytes = stream.pending_payload_bytes;
        let mut outcomes = Vec::with_capacity(batch.events.len());
        let mut page = tx.savepoint()?;
        let mut overflow: Option<SourceBackpressure> = None;

        for (event, target_json) in batch.events.iter().zip(serialized_targets.iter()) {
            if event.payload.bytes.len() as u64 > config.max_payload_bytes {
                overflow = Some(SourceBackpressure::EventPayloadBytes);
                break;
            }

            let digest = format!("{:x}", Sha256::digest(event.payload.bytes));
            let existing = page
                .query_row(
                    "SELECT d.source_seq, d.payload_sha256
                     FROM inbox_source_dedup d
                     WHERE d.stream_key = ?1 AND d.source_event_id = ?2
                       AND (
                           d.expires_at > ?3
                           OR EXISTS (
                               SELECT 1 FROM inbox_source_pending_deliveries p
                               WHERE p.stream_key = d.stream_key AND p.source_seq = d.source_seq
                           )
                       )",
                    params![batch.stream_key, event.source_event_id, stamped],
                    |row| Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;

            if let Some((source_seq, existing_digest)) = existing {
                if existing_digest == digest {
                    outcomes.push(SourceEventCommitOutcome::Duplicate { source_seq });
                } else {
                    page.execute(
                        "UPDATE inbox_source_dedup
                         SET conflict_quarantined = 1
                         WHERE stream_key = ?1 AND source_event_id = ?2",
                        params![batch.stream_key, event.source_event_id],
                    )?;
                    outcomes.push(SourceEventCommitOutcome::ConflictQuarantined { source_seq });
                }
                continue;
            }

            if !event.targets.is_empty() {
                let target_count = event.targets.len() as u64;
                let needed_deliveries = pending_deliveries
                    .checked_add(target_count)
                    .unwrap_or(u64::MAX);
                if needed_deliveries > config.max_pending_deliveries_per_stream {
                    overflow = Some(SourceBackpressure::PendingDeliveries {
                        current: pending_deliveries,
                        needed: target_count,
                        limit: config.max_pending_deliveries_per_stream,
                    });
                    break;
                }
                let payload_size = event.payload.bytes.len() as u64;
                let needed_bytes = pending_payload_bytes
                    .checked_add(payload_size)
                    .unwrap_or(u64::MAX);
                if needed_bytes > config.max_pending_payload_bytes_per_stream {
                    overflow = Some(SourceBackpressure::PendingPayloadBytes {
                        current: pending_payload_bytes,
                        needed: payload_size,
                        limit: config.max_pending_payload_bytes_per_stream,
                    });
                    break;
                }
            }

            if next_seq == i64::MAX as u64 {
                return Err(InboxError::Invalid("source sequence exhausted"));
            }
            next_seq += 1;

            let replaces_expired: bool = page.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM inbox_source_dedup
                    WHERE stream_key = ?1 AND source_event_id = ?2
                 )",
                params![batch.stream_key, event.source_event_id],
                |row| row.get(0),
            )?;

            page.execute(
                "INSERT INTO inbox_source_dedup (
                    stream_key,source_event_id,payload_sha256,source_seq,
                    conflict_quarantined,received_at,expires_at
                 ) VALUES (?1,?2,?3,?4,0,?5,?6)
                 ON CONFLICT(stream_key,source_event_id) DO UPDATE SET
                    payload_sha256 = excluded.payload_sha256,
                    source_seq = excluded.source_seq,
                    conflict_quarantined = 0,
                    received_at = excluded.received_at,
                    expires_at = excluded.expires_at",
                params![
                    batch.stream_key,
                    event.source_event_id,
                    digest,
                    next_seq,
                    stamped,
                    expires_at
                ],
            )?;
            if !replaces_expired {
                source_dedup_count += 1;
            }

            if !event.targets.is_empty() {
                let payload_size = event.payload.bytes.len() as u64;
                page.execute(
                    "INSERT INTO inbox_source_events (
                        stream_key,source_seq,source_event_id,event_type,occurred_at,
                        content_type,payload_sha256,payload_blob,payload_bytes,
                        entity_key,operation_key,created_at
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                    params![
                        batch.stream_key,
                        next_seq,
                        event.source_event_id,
                        event.event_type,
                        stamp(event.occurred_at),
                        event.payload.content_type,
                        digest,
                        event.payload.bytes,
                        payload_size,
                        event.business_keys.entity(),
                        event.business_keys.operation(),
                        stamped
                    ],
                )?;

                for (target, (provenance_json, hints_json)) in
                    event.targets.iter().zip(target_json.iter())
                {
                    page.execute(
                        "INSERT INTO inbox_source_pending_deliveries (
                            stream_key,source_seq,binding_id,binding_generation,owner_agent_id,
                            source,event_name,subject,group_key,wake_class,summary,
                            provenance_json,projected_hints_json,created_at,updated_at
                         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?14)",
                        params![
                            batch.stream_key,
                            next_seq,
                            target.binding.binding_id,
                            target.binding.generation,
                            target.binding.owner_agent_id,
                            target.source,
                            target.event_name,
                            target.subject,
                            target.group_key,
                            target.wake_class.sql(),
                            target.summary,
                            provenance_json,
                            hints_json,
                            stamped
                        ],
                    )?;
                }

                pending_deliveries += event.targets.len() as u64;
                pending_payload_bytes += payload_size;
            }

            outcomes.push(SourceEventCommitOutcome::Committed {
                source_seq: next_seq,
                staged_targets: event.targets.len(),
            });
        }

        let next_cursor: Option<&str> = match batch.cursor {
            CursorUpdate::Unchanged => stream.committed_cursor.as_deref(),
            CursorUpdate::Clear => None,
            CursorUpdate::Set(value) => Some(value),
        };

        if let Some(limit) = overflow {
            page.rollback()?;
            page.commit()?;
            return match stream.recovery_mode {
                SourceRecoveryMode::Offset => Err(InboxError::SourceBackpressure(limit)),
                SourceRecoveryMode::LiveOnly => {
                    let reason = match limit {
                        SourceBackpressure::PendingDeliveries { .. } => {
                            "max_pending_deliveries_per_stream exceeded"
                        }
                        SourceBackpressure::PendingPayloadBytes { .. } => {
                            "max_pending_payload_bytes_per_stream exceeded"
                        }
                        SourceBackpressure::EventPayloadBytes => "max_payload_bytes exceeded",
                    };
                    tx.execute(
                        "UPDATE inbox_source_streams
                         SET committed_cursor = ?2,
                             gap_detected = 1,
                             last_gap_kind = ?3,
                             last_gap_replayable = 0,
                             last_gap_reason = ?4,
                             last_gap_since_cursor = ?5,
                             last_gap_observed_at = ?6,
                             updated_at = ?6
                         WHERE stream_key = ?1",
                        params![
                            batch.stream_key,
                            next_cursor,
                            SourceGapKind::HostBackpressureOverflow.sql(),
                            reason,
                            stream.committed_cursor.as_deref(),
                            stamped
                        ],
                    )?;
                    before_commit()?;
                    let updated = source_stream_by_key(&tx, batch.stream_key)?
                        .ok_or(InboxError::StreamNotFound)?;
                    tx.commit()?;
                    Ok(SourceBatchCommitOutcome::LiveOnlyBackpressureOverflow {
                        stream: updated,
                        limit,
                    })
                }
            };
        }

        if source_dedup_count > config.max_source_dedup_entries_per_stream {
            let deleted = prune_source_dedup_cap_for_stream_tx(
                &page,
                batch.stream_key,
                source_dedup_count,
                config.max_source_dedup_entries_per_stream,
            )?;
            source_dedup_count = source_dedup_count.saturating_sub(deleted as u64);
        }

        if let Some(gap) = batch.gap {
            page.execute(
                "UPDATE inbox_source_streams
                 SET committed_cursor = ?2,
                     last_committed_seq = ?3,
                     source_dedup_count = ?4,
                     pending_delivery_count = ?5,
                     pending_payload_bytes = ?6,
                     gap_detected = 1,
                     last_gap_kind = ?7,
                     last_gap_replayable = 0,
                     last_gap_reason = ?8,
                     last_gap_since_cursor = ?9,
                     last_gap_observed_at = ?10,
                     updated_at = ?11
                 WHERE stream_key = ?1",
                params![
                    batch.stream_key,
                    next_cursor,
                    next_seq,
                    source_dedup_count,
                    pending_deliveries,
                    pending_payload_bytes,
                    gap.kind.sql(),
                    gap.reason,
                    gap.since_cursor.as_deref(),
                    stamp(gap.observed_at),
                    stamped
                ],
            )?;
        } else {
            page.execute(
                "UPDATE inbox_source_streams
                 SET committed_cursor = ?2,
                     last_committed_seq = ?3,
                     source_dedup_count = ?4,
                     pending_delivery_count = ?5,
                     pending_payload_bytes = ?6,
                     updated_at = ?7
                 WHERE stream_key = ?1",
                params![
                    batch.stream_key,
                    next_cursor,
                    next_seq,
                    source_dedup_count,
                    pending_deliveries,
                    pending_payload_bytes,
                    stamped
                ],
            )?;
        }

        page.commit()?;
        before_commit()?;
        let updated =
            source_stream_by_key(&tx, batch.stream_key)?.ok_or(InboxError::StreamNotFound)?;
        tx.commit()?;
        Ok(SourceBatchCommitOutcome::Committed {
            stream: updated,
            events: outcomes,
        })
    }

    /// List pending source deliveries for one binding generation in strict
    /// ascending `(stream_key, source_seq)` order without loading payload blobs.
    pub fn list_pending_source_deliveries_for_binding(
        &self,
        scope: BindingScope<'_>,
        limit: u64,
    ) -> Result<Vec<PendingSourceDelivery>> {
        if limit == 0 || limit >= i64::MAX as u64 {
            return Err(InboxError::Invalid("invalid pending delivery limit"));
        }
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {PENDING_SELECT}
             FROM inbox_source_pending_deliveries p
             JOIN inbox_source_events e
               ON e.stream_key = p.stream_key AND e.source_seq = p.source_seq
             WHERE p.owner_agent_id = ?1
               AND p.binding_id = ?2
               AND p.binding_generation = ?3
             ORDER BY p.stream_key, p.source_seq
             LIMIT ?4"
        ))?;
        let rows = stmt.query_map(
            params![
                scope.owner_agent_id,
                scope.binding_id,
                scope.generation,
                limit
            ],
            read_pending_delivery,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Summarize pending source deliveries per `(stream_key, binding_id, binding_generation)`
    /// without loading payload blobs or raw event contents.
    pub fn summarize_pending_source_deliveries(
        &self,
        owner_agent_id: Option<&str>,
        binding_id: Option<&str>,
    ) -> Result<Vec<BindingPendingSummary>> {
        let mut stmt = self.conn.prepare(
            "WITH agg AS (
                 SELECT stream_key, binding_id, binding_generation, owner_agent_id,
                        COUNT(*) AS pending_count, MIN(source_seq) AS min_seq
                 FROM inbox_source_pending_deliveries
                 WHERE (?1 IS NULL OR owner_agent_id = ?1)
                   AND (?2 IS NULL OR binding_id = ?2)
                 GROUP BY stream_key, binding_id, binding_generation, owner_agent_id
             )
             SELECT a.binding_id, a.binding_generation, a.owner_agent_id, a.stream_key,
                    a.pending_count, p.attempts, p.next_retry_at, p.last_error
             FROM agg a
             JOIN inbox_source_pending_deliveries p
               ON p.stream_key = a.stream_key
              AND p.binding_id = a.binding_id
              AND p.binding_generation = a.binding_generation
              AND p.source_seq = a.min_seq
             ORDER BY a.stream_key, a.binding_id, a.binding_generation",
        )?;
        let rows = stmt.query_map(params![owner_agent_id, binding_id], |row| {
            Ok(BindingPendingSummary {
                binding_id: row.get(0)?,
                binding_generation: row.get(1)?,
                owner_agent_id: row.get(2)?,
                stream_key: row.get(3)?,
                pending_count: row.get(4)?,
                head_attempts: row.get(5)?,
                head_next_retry_at: opt_date(row, 6)?,
                head_last_error: row.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Return due head-of-line pending deliveries (`MIN(source_seq)` per
    /// `(stream_key, binding_id, binding_generation)`) so later sequence numbers
    /// never bypass a backed-off earlier item for the same subscription.
    pub fn list_due_pending_source_deliveries(
        &self,
        stream_key: Option<&str>,
        now: DateTime<Utc>,
        limit: u64,
    ) -> Result<Vec<PendingSourceDelivery>> {
        if limit == 0 || limit >= i64::MAX as u64 {
            return Err(InboxError::Invalid("invalid pending delivery limit"));
        }
        let mut stmt = self.conn.prepare(&format!(
            "WITH head AS (
                 SELECT stream_key, binding_id, binding_generation, MIN(source_seq) AS min_seq
                 FROM inbox_source_pending_deliveries
                 WHERE (?1 IS NULL OR stream_key = ?1)
                 GROUP BY stream_key, binding_id, binding_generation
             )
             SELECT {PENDING_SELECT}
             FROM head h
             JOIN inbox_source_pending_deliveries p
               ON p.stream_key = h.stream_key
              AND p.binding_id = h.binding_id
              AND p.binding_generation = h.binding_generation
              AND p.source_seq = h.min_seq
             JOIN inbox_source_events e
               ON e.stream_key = p.stream_key AND e.source_seq = p.source_seq
             LEFT JOIN inbox_bindings b
               ON b.binding_id = p.binding_id
             WHERE (b.binding_id IS NULL OR b.generation != p.binding_generation OR b.status != 'paused')
               AND (p.next_retry_at IS NULL OR p.next_retry_at <= ?2)
             ORDER BY p.stream_key, p.source_seq, p.binding_id, p.binding_generation
             LIMIT ?3"
        ))?;
        let rows = stmt.query_map(
            params![stream_key, stamp(now), limit],
            read_pending_delivery,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Tx #2: Conditionally deliver one head-of-line pending target into
    /// `inbox_entries`, recording `(binding_id, binding_generation, external_event_id)`
    /// idempotency, advancing per-agent inbox progress, settling the pending row,
    /// and releasing the staged payload once all targets for `source_seq` settle.
    pub fn deliver_pending_source_delivery(
        &mut self,
        key: PendingDeliveryKey<'_>,
        auth: TargetAuthorizationCheck,
        retry_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<PendingDeliveryOutcome> {
        self.deliver_pending_source_delivery_inner(key, auth, retry_at, now, || Ok(()))
    }

    #[cfg(test)]
    pub(crate) fn deliver_pending_source_delivery_with_hook<F>(
        &mut self,
        key: PendingDeliveryKey<'_>,
        auth: TargetAuthorizationCheck,
        retry_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        before_commit: F,
    ) -> Result<PendingDeliveryOutcome>
    where
        F: FnOnce() -> Result<()>,
    {
        self.deliver_pending_source_delivery_inner(key, auth, retry_at, now, before_commit)
    }

    fn deliver_pending_source_delivery_inner<F>(
        &mut self,
        key: PendingDeliveryKey<'_>,
        auth: TargetAuthorizationCheck,
        retry_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        before_commit: F,
    ) -> Result<PendingDeliveryOutcome>
    where
        F: FnOnce() -> Result<()>,
    {
        let config = self.config.clone();
        let stamped = stamp(now);
        let mut tx = self.write()?;

        let loaded = load_pending_row(&tx, key)?.ok_or(InboxError::PendingDeliveryNotFound)?;
        if loaded.owner_agent_id != key.binding.owner_agent_id {
            return Err(InboxError::ScopeMismatch);
        }

        let binding = binding_by_id(&tx, key.binding.binding_id)?;
        let invalidation_reason = match (&binding, auth) {
            (None, _) => Some(PendingInvalidationReason::BindingMissing),
            (Some(b), _)
                if b.spec.owner_agent_id != key.binding.owner_agent_id
                    || b.spec.kind != BindingKind::McpSubscription =>
            {
                Some(PendingInvalidationReason::BindingScopeMismatch)
            }
            (Some(b), _) if b.generation != key.binding.generation => {
                Some(PendingInvalidationReason::BindingGenerationStale)
            }
            (Some(b), _) if b.spec.status == BindingStatus::Revoked => {
                Some(PendingInvalidationReason::BindingRevoked)
            }
            (Some(_), TargetAuthorizationCheck::Revoked) => {
                Some(PendingInvalidationReason::AuthorizationRevoked)
            }
            _ => None,
        };

        if let Some(reason) = invalidation_reason {
            let invalidated = invalidate_binding_generation_pending_tx(
                &tx,
                key.binding.binding_id,
                key.binding.generation,
                Some(&stamped),
            )?;
            before_commit()?;
            tx.commit()?;
            return Ok(PendingDeliveryOutcome::Invalidated {
                invalidated_count: invalidated.invalidated_count,
                freed_events: invalidated.freed_events,
                reason,
            });
        }

        let binding = binding.expect("binding verified present above");
        if binding.spec.status == BindingStatus::Paused || auth == TargetAuthorizationCheck::Paused
        {
            return Ok(PendingDeliveryOutcome::DeferredPaused);
        }
        if binding.spec.status == BindingStatus::Opening {
            return Err(InboxError::BindingInactive(BindingStatus::Opening));
        }

        // Enforce strict per-subscription head-of-line order within the stream.
        let min_seq: u64 = tx.query_row(
            "SELECT MIN(source_seq) FROM inbox_source_pending_deliveries
             WHERE stream_key = ?1 AND binding_id = ?2 AND binding_generation = ?3",
            params![
                key.stream_key,
                key.binding.binding_id,
                key.binding.generation
            ],
            |row| row.get(0),
        )?;
        if min_seq < key.source_seq {
            return Err(InboxError::OutOfOrderPendingDelivery {
                expected_source_seq: min_seq,
                supplied_source_seq: key.source_seq,
            });
        }

        // Enforce recorded retry backoff even if the caller did not filter via
        // `list_due_pending_source_deliveries`.
        if let Some(next_retry_at) = loaded.next_retry_at {
            if next_retry_at > now {
                return Ok(PendingDeliveryOutcome::DeferredBackoff { next_retry_at });
            }
        }

        let filters = BindingFilters::from_config(&binding.spec.config)?;
        let business_keys = BusinessKeys::from_plugin(
            loaded.entity_key.as_deref(),
            loaded.operation_key.as_deref(),
        );
        let incoming = IncomingEvent {
            external_event_id: Some(loaded.source_event_id.as_str()),
            business_keys,
            source: loaded.source.as_str(),
            event_name: loaded.event_name.as_str(),
            subject: loaded.subject.as_deref(),
            group_key: loaded.group_key.as_deref(),
            wake_class: loaded.wake_class,
            summary: loaded.summary.as_str(),
            provenance: &loaded.provenance,
            occurred_at: loaded.occurred_at,
            payload: Some(IncomingPayload {
                content_type: loaded.content_type.as_str(),
                bytes: loaded.payload_blob.as_slice(),
            }),
        };

        let mut page = tx.savepoint()?;
        let delivery = if !filters.receives(incoming) {
            Ok(Receipt::Filtered)
        } else {
            ingest_one(
                &page,
                &config,
                &binding,
                incoming,
                !filters.wakes(incoming),
                now,
            )
        };

        match delivery {
            Ok(receipt) => {
                let event_payload_freed = settle_pending_row_tx(&page, key, &stamped)?;
                if binding.spec.status == BindingStatus::Degraded {
                    page.execute(
                        "UPDATE inbox_bindings
                         SET status = 'active', last_error = NULL,
                             mcp_failure_kind = NULL, stop_reason = NULL, updated_at = ?2
                         WHERE binding_id = ?1 AND mcp_failure_kind IS NULL",
                        params![key.binding.binding_id, stamped],
                    )?;
                }
                page.commit()?;
                before_commit()?;
                tx.commit()?;
                Ok(PendingDeliveryOutcome::Delivered {
                    receipt,
                    event_payload_freed,
                })
            }
            Err(InboxError::Backpressure(limit)) => {
                page.rollback()?;
                page.commit()?;
                let reason = backpressure_reason(limit);
                tx.execute(
                    "UPDATE inbox_bindings
                     SET status = 'degraded', last_error = ?2,
                         mcp_failure_kind = NULL, stop_reason = NULL, updated_at = ?3
                     WHERE binding_id = ?1",
                    params![key.binding.binding_id, reason, stamped],
                )?;
                tx.execute(
                    "UPDATE inbox_source_pending_deliveries
                     SET attempts = attempts + 1,
                         next_retry_at = ?5,
                         last_error = ?6,
                         updated_at = ?7
                     WHERE stream_key = ?1 AND source_seq = ?2
                       AND binding_id = ?3 AND binding_generation = ?4",
                    params![
                        key.stream_key,
                        key.source_seq,
                        key.binding.binding_id,
                        key.binding.generation,
                        retry_at.map(stamp),
                        reason,
                        stamped
                    ],
                )?;
                before_commit()?;
                tx.commit()?;
                Ok(PendingDeliveryOutcome::TargetBackpressure { limit })
            }
            Err(InboxError::ExternalIdConflict { first }) => {
                page.rollback()?;
                page.commit()?;
                tx.execute(
                    "UPDATE inbox_dedup_tombstones SET conflict_quarantined = 1
                     WHERE binding_id = ?1 AND binding_generation = ?2
                       AND external_event_id = ?3 AND first_entry_id = ?4
                       AND expires_at > ?5",
                    params![
                        key.binding.binding_id,
                        key.binding.generation,
                        loaded.source_event_id,
                        first.entry_id,
                        stamped
                    ],
                )?;
                tx.execute(
                    "UPDATE inbox_bindings
                     SET last_error = 'external_event_id payload conflict',
                         mcp_failure_kind = NULL, updated_at = ?2
                     WHERE binding_id = ?1",
                    params![key.binding.binding_id, stamped],
                )?;
                let event_payload_freed = settle_pending_row_tx(&tx, key, &stamped)?;
                before_commit()?;
                tx.commit()?;
                Ok(PendingDeliveryOutcome::ConflictQuarantined {
                    first,
                    event_payload_freed,
                })
            }
            Err(error) => Err(error),
        }
    }

    /// Explicitly invalidate all pending source deliveries for one
    /// `(binding_id, generation)` and free any newly orphaned staged payloads.
    pub fn invalidate_binding_pending_source_deliveries(
        &mut self,
        scope: BindingScope<'_>,
        now: DateTime<Utc>,
    ) -> Result<PendingInvalidationResult> {
        let stamped = stamp(now);
        let tx = self.write()?;
        if let Some(binding) = binding_by_id(&tx, scope.binding_id)? {
            if binding.spec.owner_agent_id != scope.owner_agent_id {
                return Err(InboxError::ScopeMismatch);
            }
        } else {
            let wrong_owner: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM inbox_source_pending_deliveries
                    WHERE binding_id = ?1 AND binding_generation = ?2 AND owner_agent_id != ?3
                 )",
                params![scope.binding_id, scope.generation, scope.owner_agent_id],
                |row| row.get(0),
            )?;
            if wrong_owner {
                return Err(InboxError::ScopeMismatch);
            }
        }
        let result = invalidate_binding_generation_pending_tx(
            &tx,
            scope.binding_id,
            scope.generation,
            Some(&stamped),
        )?;
        tx.commit()?;
        Ok(result)
    }

    /// Prune settled `inbox_source_dedup` rows that have expired or exceed
    /// `max_source_dedup_entries_per_stream` (oldest first). Never evicts a
    /// dedup row whose `source_seq` still has unsettled pending deliveries.
    pub fn prune_source_dedup(&mut self, now: DateTime<Utc>) -> Result<usize> {
        let stamped = stamp(now);
        let max_entries = self.config.max_source_dedup_entries_per_stream;
        let tx = self.write()?;
        let deleted = prune_source_dedup_tx(&tx, max_entries, &stamped)?;
        tx.commit()?;
        Ok(deleted)
    }

    /// Explicit isolated test/operator rebuild helper for one exclusive stream.
    ///
    /// Never runs automatically on open/migration, never migrates legacy
    /// cursors, and never modifies unrelated inbox bindings, entries, payloads,
    /// or ACKs. Recreating the stream later mints a new random `lease_token`,
    /// so stale collectors from before the reset remain fenced.
    pub fn reset_exclusive_source_stream(
        &mut self,
        stream_key: &str,
    ) -> Result<SourceStreamRebuildResult> {
        if stream_key.is_empty() || stream_key.len() > MAX_STREAM_KEY_BYTES {
            return Err(InboxError::Invalid("invalid stream_key"));
        }
        let tx = self.write()?;
        let pending_deliveries_deleted = tx.execute(
            "DELETE FROM inbox_source_pending_deliveries WHERE stream_key = ?1",
            [stream_key],
        )?;
        let events_deleted = tx.execute(
            "DELETE FROM inbox_source_events WHERE stream_key = ?1",
            [stream_key],
        )?;
        let dedup_deleted = tx.execute(
            "DELETE FROM inbox_source_dedup WHERE stream_key = ?1",
            [stream_key],
        )?;
        let streams_deleted = tx.execute(
            "DELETE FROM inbox_source_streams WHERE stream_key = ?1",
            [stream_key],
        )?;
        tx.commit()?;
        Ok(SourceStreamRebuildResult {
            streams_deleted,
            dedup_deleted,
            events_deleted,
            pending_deliveries_deleted,
        })
    }

    /// Explicit isolated test/operator rebuild helper clearing all exclusive
    /// stream staging tables without touching unrelated inbox data.
    pub fn reset_all_exclusive_source_streams(&mut self) -> Result<SourceStreamRebuildResult> {
        let tx = self.write()?;
        let pending_deliveries_deleted =
            tx.execute("DELETE FROM inbox_source_pending_deliveries", [])?;
        let events_deleted = tx.execute("DELETE FROM inbox_source_events", [])?;
        let dedup_deleted = tx.execute("DELETE FROM inbox_source_dedup", [])?;
        let streams_deleted = tx.execute("DELETE FROM inbox_source_streams", [])?;
        tx.commit()?;
        Ok(SourceStreamRebuildResult {
            streams_deleted,
            dedup_deleted,
            events_deleted,
            pending_deliveries_deleted,
        })
    }
}

pub(crate) fn invalidate_binding_generation_pending_tx(
    conn: &Connection,
    binding_id: &str,
    binding_generation: u64,
    updated_at: Option<&str>,
) -> Result<PendingInvalidationResult> {
    let affected_streams = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT stream_key FROM inbox_source_pending_deliveries
             WHERE binding_id = ?1 AND binding_generation = ?2",
        )?;
        let rows = stmt.query_map(params![binding_id, binding_generation], |row| {
            row.get::<_, String>(0)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if affected_streams.is_empty() {
        return Ok(PendingInvalidationResult::default());
    }
    let invalidated_count = conn.execute(
        "DELETE FROM inbox_source_pending_deliveries
         WHERE binding_id = ?1 AND binding_generation = ?2",
        params![binding_id, binding_generation],
    )?;
    let mut freed_events = 0;
    for stream_key in &affected_streams {
        freed_events += gc_settled_events_and_sync_stream_tx(conn, stream_key, updated_at)?;
    }
    Ok(PendingInvalidationResult {
        invalidated_count,
        freed_events,
    })
}

pub(crate) fn invalidate_owner_pending_tx(
    conn: &Connection,
    owner_agent_id: &str,
    updated_at: Option<&str>,
) -> Result<PendingInvalidationResult> {
    let affected_streams = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT stream_key FROM inbox_source_pending_deliveries
             WHERE owner_agent_id = ?1",
        )?;
        let rows = stmt.query_map([owner_agent_id], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if affected_streams.is_empty() {
        return Ok(PendingInvalidationResult::default());
    }
    let invalidated_count = conn.execute(
        "DELETE FROM inbox_source_pending_deliveries WHERE owner_agent_id = ?1",
        [owner_agent_id],
    )?;
    let mut freed_events = 0;
    for stream_key in &affected_streams {
        freed_events += gc_settled_events_and_sync_stream_tx(conn, stream_key, updated_at)?;
    }
    Ok(PendingInvalidationResult {
        invalidated_count,
        freed_events,
    })
}

pub(crate) fn prune_source_dedup_tx(
    conn: &Connection,
    max_entries_per_stream: u64,
    now: &str,
) -> Result<usize> {
    let mut deleted = conn.execute(
        "DELETE FROM inbox_source_dedup
         WHERE expires_at <= ?1
           AND NOT EXISTS (
               SELECT 1 FROM inbox_source_pending_deliveries p
               WHERE p.stream_key = inbox_source_dedup.stream_key
                 AND p.source_seq = inbox_source_dedup.source_seq
           )",
        [now],
    )?;

    if deleted > 0 {
        conn.execute(
            "UPDATE inbox_source_streams
             SET source_dedup_count = (
                 SELECT COUNT(*) FROM inbox_source_dedup d
                 WHERE d.stream_key = inbox_source_streams.stream_key
             )",
            [],
        )?;
    }

    let over_cap = {
        let mut stmt = conn.prepare(
            "SELECT stream_key, source_dedup_count
             FROM inbox_source_streams
             WHERE source_dedup_count > ?1",
        )?;
        let rows = stmt.query_map([max_entries_per_stream], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (stream_key, total) in over_cap {
        let removed =
            prune_source_dedup_cap_for_stream_tx(conn, &stream_key, total, max_entries_per_stream)?;
        if removed > 0 {
            conn.execute(
                "UPDATE inbox_source_streams
                 SET source_dedup_count = source_dedup_count - ?2
                 WHERE stream_key = ?1",
                params![stream_key, removed as u64],
            )?;
            deleted += removed;
        }
    }
    Ok(deleted)
}

fn prune_source_dedup_cap_for_stream_tx(
    conn: &Connection,
    stream_key: &str,
    current_total: u64,
    max_entries_per_stream: u64,
) -> Result<usize> {
    if current_total <= max_entries_per_stream {
        return Ok(0);
    }
    let excess = current_total - max_entries_per_stream;
    let deleted = conn.execute(
        "DELETE FROM inbox_source_dedup
         WHERE stream_key = ?1 AND source_event_id IN (
             SELECT d.source_event_id
             FROM inbox_source_dedup d
             WHERE d.stream_key = ?1
               AND NOT EXISTS (
                   SELECT 1 FROM inbox_source_pending_deliveries p
                   WHERE p.stream_key = d.stream_key AND p.source_seq = d.source_seq
               )
             ORDER BY d.source_seq ASC, d.source_event_id ASC
             LIMIT ?2
         )",
        params![stream_key, excess],
    )?;
    Ok(deleted)
}

fn settle_pending_row_tx(
    conn: &Connection,
    key: PendingDeliveryKey<'_>,
    updated_at: &str,
) -> Result<bool> {
    conn.execute(
        "DELETE FROM inbox_source_pending_deliveries
         WHERE stream_key = ?1 AND source_seq = ?2
           AND binding_id = ?3 AND binding_generation = ?4",
        params![
            key.stream_key,
            key.source_seq,
            key.binding.binding_id,
            key.binding.generation
        ],
    )?;
    let remaining: u64 = conn.query_row(
        "SELECT COUNT(*) FROM inbox_source_pending_deliveries
         WHERE stream_key = ?1 AND source_seq = ?2",
        params![key.stream_key, key.source_seq],
        |row| row.get(0),
    )?;
    let freed = if remaining == 0 {
        conn.execute(
            "DELETE FROM inbox_source_events WHERE stream_key = ?1 AND source_seq = ?2",
            params![key.stream_key, key.source_seq],
        )? > 0
    } else {
        false
    };
    sync_stream_staging_counters_tx(conn, key.stream_key, Some(updated_at))?;
    Ok(freed)
}

fn gc_settled_events_and_sync_stream_tx(
    conn: &Connection,
    stream_key: &str,
    updated_at: Option<&str>,
) -> Result<usize> {
    let freed = conn.execute(
        "DELETE FROM inbox_source_events
         WHERE stream_key = ?1
           AND NOT EXISTS (
               SELECT 1 FROM inbox_source_pending_deliveries p
               WHERE p.stream_key = inbox_source_events.stream_key
                 AND p.source_seq = inbox_source_events.source_seq
           )",
        [stream_key],
    )?;
    sync_stream_staging_counters_tx(conn, stream_key, updated_at)?;
    Ok(freed)
}

fn sync_stream_staging_counters_tx(
    conn: &Connection,
    stream_key: &str,
    updated_at: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE inbox_source_streams
         SET pending_delivery_count = (
                 SELECT COUNT(*) FROM inbox_source_pending_deliveries WHERE stream_key = ?1
             ),
             pending_payload_bytes = (
                 SELECT COALESCE(SUM(payload_bytes), 0) FROM inbox_source_events WHERE stream_key = ?1
             ),
             updated_at = COALESCE(?2, updated_at)
         WHERE stream_key = ?1",
        params![stream_key, updated_at],
    )?;
    Ok(())
}

fn validate_stream_spec(spec: &SourceStreamSpec<'_>) -> Result<()> {
    if spec.stream_key.is_empty() || spec.stream_key.len() > MAX_STREAM_KEY_BYTES {
        return Err(InboxError::Invalid("invalid stream_key"));
    }
    if spec.exclusive_host_key.is_empty() || spec.exclusive_host_key.len() > MAX_HOST_KEY_BYTES {
        return Err(InboxError::Invalid("invalid exclusive_host_key"));
    }
    if spec.trusted_provider_id.is_empty() || spec.trusted_provider_id.len() > MAX_PROVIDER_ID_BYTES
    {
        return Err(InboxError::Invalid("invalid trusted_provider_id"));
    }
    if spec.intake_scope_digest.is_empty()
        || spec.intake_scope_digest.len() > MAX_SCOPE_DIGEST_BYTES
    {
        return Err(InboxError::Invalid("invalid intake_scope_digest"));
    }
    Ok(())
}

fn check_stream_compatibility(existing: &SourceStream, spec: &SourceStreamSpec<'_>) -> Result<()> {
    if existing.exclusive_host_key != spec.exclusive_host_key {
        return Err(InboxError::SourceStreamConflict(
            "exclusive_host_key mismatch",
        ));
    }
    if existing.trusted_provider_id != spec.trusted_provider_id {
        return Err(InboxError::SourceStreamConflict(
            "trusted_provider_id mismatch",
        ));
    }
    if existing.recovery_mode != spec.recovery_mode {
        return Err(InboxError::SourceStreamConflict("recovery_mode mismatch"));
    }
    if existing.intake_scope_digest != spec.intake_scope_digest {
        return Err(InboxError::SourceStreamConflict(
            "intake_scope_digest mismatch",
        ));
    }
    Ok(())
}

fn validate_source_gap(gap: &SourceGap, recovery_mode: SourceRecoveryMode) -> Result<()> {
    if gap.replayable {
        return Err(InboxError::Invalid("v1 source gap must not be replayable"));
    }
    if gap.reason.is_empty() || gap.reason.len() > MAX_GAP_REASON_BYTES {
        return Err(InboxError::Invalid("invalid source gap reason"));
    }
    if gap
        .since_cursor
        .as_ref()
        .is_some_and(|cursor| cursor.len() > MAX_CURSOR_BYTES)
    {
        return Err(InboxError::Invalid(
            "source gap since_cursor exceeds max length",
        ));
    }
    if recovery_mode == SourceRecoveryMode::Offset
        && gap.kind == SourceGapKind::HostBackpressureOverflow
    {
        return Err(InboxError::Invalid(
            "host_backpressure_overflow is forbidden on offset streams",
        ));
    }
    Ok(())
}

fn source_stream_by_key(conn: &Connection, stream_key: &str) -> Result<Option<SourceStream>> {
    Ok(conn
        .query_row(
            &format!("SELECT {STREAM_COLUMNS} FROM inbox_source_streams WHERE stream_key = ?1"),
            [stream_key],
            read_source_stream,
        )
        .optional()?)
}

fn read_source_stream(row: &Row<'_>) -> rusqlite::Result<SourceStream> {
    let last_gap = if matches!(row.get_ref(13)?, rusqlite::types::ValueRef::Null) {
        None
    } else {
        Some(SourceGap {
            kind: SourceGapKind::read(row, 13)?,
            replayable: row.get(14)?,
            reason: row.get(15)?,
            since_cursor: row.get(16)?,
            observed_at: date(row, 17)?,
        })
    };
    Ok(SourceStream {
        stream_key: row.get(0)?,
        exclusive_host_key: row.get(1)?,
        trusted_provider_id: row.get(2)?,
        recovery_mode: SourceRecoveryMode::read(row, 3)?,
        intake_scope_digest: row.get(4)?,
        stream_generation: row.get(5)?,
        lease_token: row.get(6)?,
        committed_cursor: row.get(7)?,
        last_committed_seq: row.get(8)?,
        source_dedup_count: row.get(9)?,
        pending_delivery_count: row.get(10)?,
        pending_payload_bytes: row.get(11)?,
        gap_detected: row.get(12)?,
        last_gap,
        created_at: date(row, 18)?,
        updated_at: date(row, 19)?,
    })
}

fn read_pending_delivery(row: &Row<'_>) -> rusqlite::Result<PendingSourceDelivery> {
    Ok(PendingSourceDelivery {
        stream_key: row.get(0)?,
        source_seq: row.get(1)?,
        binding_id: row.get(2)?,
        binding_generation: row.get(3)?,
        owner_agent_id: row.get(4)?,
        source_event_id: row.get(5)?,
        event_type: row.get(6)?,
        occurred_at: date(row, 7)?,
        source: row.get(8)?,
        event_name: row.get(9)?,
        subject: row.get(10)?,
        group_key: row.get(11)?,
        wake_class: WakeClass::read(row, 12)?,
        summary: row.get(13)?,
        payload_bytes: row.get(14)?,
        entity_key: row.get(15)?,
        operation_key: row.get(16)?,
        projected_hints: parse_column(row, 17, |s| Ok(serde_json::from_str(s)?))?,
        attempts: row.get(18)?,
        next_retry_at: opt_date(row, 19)?,
        last_error: row.get(20)?,
        created_at: date(row, 21)?,
        updated_at: date(row, 22)?,
    })
}

fn load_pending_row(
    conn: &Connection,
    key: PendingDeliveryKey<'_>,
) -> Result<Option<LoadedPendingRow>> {
    Ok(conn
        .query_row(
            "SELECT p.owner_agent_id, e.source_event_id, e.occurred_at, e.content_type,
                    e.payload_blob, e.entity_key, e.operation_key, p.source, p.event_name,
                    p.subject, p.group_key, p.wake_class, p.summary, p.provenance_json,
                    p.next_retry_at
             FROM inbox_source_pending_deliveries p
             JOIN inbox_source_events e
               ON e.stream_key = p.stream_key AND e.source_seq = p.source_seq
             WHERE p.stream_key = ?1 AND p.source_seq = ?2
               AND p.binding_id = ?3 AND p.binding_generation = ?4",
            params![
                key.stream_key,
                key.source_seq,
                key.binding.binding_id,
                key.binding.generation
            ],
            |row| {
                Ok(LoadedPendingRow {
                    owner_agent_id: row.get(0)?,
                    source_event_id: row.get(1)?,
                    occurred_at: date(row, 2)?,
                    content_type: row.get(3)?,
                    payload_blob: row.get(4)?,
                    entity_key: row.get(5)?,
                    operation_key: row.get(6)?,
                    source: row.get(7)?,
                    event_name: row.get(8)?,
                    subject: row.get(9)?,
                    group_key: row.get(10)?,
                    wake_class: WakeClass::read(row, 11)?,
                    summary: row.get(12)?,
                    provenance: parse_column(row, 13, |s| Ok(serde_json::from_str(s)?))?,
                    next_retry_at: opt_date(row, 14)?,
                })
            },
        )
        .optional()?)
}
