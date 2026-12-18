//! Durable observer-sync capability verification.
//!
//! S1 of the observer-sync plan introduces the verification source the S0
//! capability evaluator requires: a capability may be advertised only while
//! its storage and consistency invariants hold for the current database.
//! Verification runs after migrations. Projection-effect inventory results
//! carry a durable verifier/epoch/mutation proof so an unchanged database can
//! reuse them instead of scanning the complete event log on every open.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Transaction};
use std::collections::HashMap;

use crate::agent_registry::relations::AgentRelations;
use crate::diagnostics::{StorageDiagnostics, StorageStage};
use holon_domain::conversation::ConversationSourceKind;
use holon_domain::{
    AgentCanonicalRelationsProjection, AgentIdentityRecord, AgentKind, AgentOwnership,
    AgentProfilePreset, AgentRegistryStatus, AgentVisibility, AuditEvent,
};

pub const RUNTIME_IDENTITY_STABLE: &str = "runtime_identity_stable";
pub const AGENT_IDENTITY_RESERVED: &str = "agent_identity_reserved";
pub const EVENT_PROJECTION_EFFECT_COMPLETE: &str = "event_projection_effect_complete";
pub const PROJECTION_EFFECT_CAPABILITY: &str = "events.projection-effect.v1";
pub const BRIEF_ATOMIC_LINKAGE_VERIFIED: &str = "brief_atomic_linkage_verified";
pub const CONVERSATION_READ_VERIFIED: &str = "conversation_read_verified";
pub const ROSTER_SNAPSHOT_VERIFIED: &str = "roster_snapshot_verified";
pub const PROJECTION_SNAPSHOT_VERIFIED: &str = "projection_snapshot_verified";
pub const EVENT_PROJECTION_EFFECT_VERIFIER_VERSION: i64 = 1;
const AGENT_ROSTER_IDENTITIES_SQL: &str = concat!(
    "SELECT i.agent_id,
            i.payload_json,
            COALESCE(sequences.last_value, 0),
            COALESCE(watermarks.oldest_retained_seq, 0)
     FROM agent_identities i
     LEFT JOIN runtime_sequences sequences
       ON sequences.domain = 'audit_event'
      AND sequences.scope_key = 'agent:' || i.agent_id
     LEFT JOIN audit_event_retention_watermarks watermarks
       ON watermarks.scope_key = 'agent:' || i.agent_id
     WHERE i.status = 'active'
       AND ",
    crate::persistent_independent_agent_sql!(),
    "
     ORDER BY i.agent_id"
);
mod roster;
pub use roster::{AgentListRelationRow, AgentRosterAnchors, AgentRosterCandidate};

const AGENT_ROSTER_STATES_SQL: &str = concat!(
    "SELECT s.agent_id, s.payload_json,
       (SELECT COUNT(*) FROM queue_entries q
        WHERE q.agent_id = s.agent_id AND q.status IN ('queued', 'interrupted'))
     FROM agent_states s
     JOIN agent_identities i ON i.agent_id = s.agent_id
     WHERE i.status = 'active'
       AND ",
    crate::persistent_independent_agent_sql!()
);
pub const AGENT_ROSTER_LATEST_BRIEFS_SQL: &str = concat!(
    "SELECT b.agent_id, b.evidence_id, b.created_event_seq, b.created_at, b.preview
     FROM agent_identities i
     JOIN briefs b ON b.evidence_id = (
         SELECT b2.evidence_id FROM briefs b2
         WHERE b2.agent_id = i.agent_id
         ORDER BY b2.created_at DESC, b2.evidence_id DESC
         LIMIT 1
     )
     WHERE i.status = 'active'
       AND ",
    crate::persistent_independent_agent_sql!()
);
pub const AGENT_LATEST_BRIEF_SQL: &str =
    "SELECT evidence_id, created_event_seq, created_at, preview FROM briefs
     WHERE agent_id = ?1
     ORDER BY created_at DESC, evidence_id DESC LIMIT 1";

/// Principal and entitlement used to derive the runtime-local public scope
/// for unauthenticated local mode.
pub const PUBLIC_SCOPE_PRINCIPAL: &str = "public";
pub const PUBLIC_SCOPE_ENTITLEMENT: &str = "public";

/// Roster anchor rows captured inside one committed database read view.
/// `runtime_id`, `event_log_epoch`, and `visibility_policy_generation`
/// come from the same view as every per-Agent row, so a response built
/// from this struct never mixes facts from different commits.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRosterSnapshotRows {
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_policy_generation: u64,
    pub rows: Vec<AgentRosterRow>,
}

/// One roster member's anchors from the shared read view: the serialized
/// identity payload, the committed AgentState payload (`None` while the
/// identity has no persisted state yet), the committed event window, and
/// the latest canonical Brief row.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRosterRow {
    pub agent_id: String,
    pub identity_json: String,
    pub agent_state_json: Option<String>,
    pub pending_input_count: usize,
    pub event_head_seq: u64,
    pub oldest_retained_seq: u64,
    pub latest_brief: Option<AgentRosterLatestBriefRow>,
}

/// Latest canonical Brief anchor for one roster member. `created_at` stays
/// as the stored RFC 3339 text so an unparsable timestamp fails assembly
/// (all-or-nothing) instead of being silently replaced.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRosterLatestBriefRow {
    pub brief_id: String,
    /// Raw stored linkage sequence; conversion to `u64` happens at
    /// assembly so a corrupt value fails the whole snapshot.
    pub created_event_seq: Option<i64>,
    pub created_at: String,
    pub preview: Option<String>,
}

/// Per-Agent canonical projection anchors captured inside one committed
/// database read view. Every field comes from the same view, so a response
/// built from this struct never mixes facts from different commits.
/// Runtime identity metadata is read by the caller inside the same
/// transaction and returned alongside.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentProjectionSnapshotRows {
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_policy_generation: u64,
    /// `None` for unknown or non-active identities, regardless of visibility.
    pub row: Option<AgentProjectionSnapshotRow>,
}

/// Per-Agent projection anchor row. `event_head_seq` doubles as the
/// snapshot boundary because every display-affecting event family commits
/// its canonical record no later than its event, so a committed view that
/// contains the event also contains the record it describes.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentProjectionSnapshotRow {
    pub agent_id: String,
    pub identity_json: String,
    pub canonical_relations: AgentCanonicalRelationsProjection,
    /// Committed AgentState payload; `None` while the identity has no
    /// persisted state yet (stopped placeholder semantics).
    pub agent_state_json: Option<String>,
    pub pending_input_count: usize,
    /// Greatest committed `event_seq` for the Agent in this view.
    pub event_head_seq: u64,
    pub oldest_retained_seq: u64,
    /// Current focused WorkItem, or the most recently updated open one.
    pub current_work_item: Option<AgentProjectionWorkItemRow>,
    /// Latest message record id resolvable through the batch API.
    pub latest_message_id: Option<String>,
    /// Latest transcript entry id resolvable through the batch API.
    pub latest_transcript_entry_id: Option<String>,
    pub latest_brief: Option<AgentRosterLatestBriefRow>,
}

/// Current WorkItem anchor row kept in wire-neutral form: `state`,
/// `plan_status`, `revision`, and `updated_at` stay as stored text so an
/// unparsable value fails assembly (all-or-nothing) instead of being
/// silently replaced.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentProjectionWorkItemRow {
    pub work_item_id: String,
    pub state: String,
    pub plan_status: Option<String>,
    /// Raw stored revision; conversion to `u64` happens at assembly so a
    /// corrupt value fails the whole snapshot.
    pub revision: i64,
    pub updated_at: String,
}

/// Verification rows for the two S1 foundations. The S2-S5 verification
/// families stay absent (and therefore false) until their slices land.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ObserverSyncFoundationVerification {
    pub runtime_identity_stable: bool,
    pub agent_identity_reserved: bool,
    /// The roster snapshot read view assembles for this database: every
    /// membership row's identity, committed state, event window, and latest
    /// Brief anchor parse and satisfy their structural invariants.
    pub roster_snapshot_verified: bool,
    /// The per-Agent projection snapshot read boundary assembles for this
    /// database: membership, committed state, event window, current
    /// WorkItem anchor, conversation anchors, and latest Brief all parse
    /// and satisfy their structural invariants inside one read view.
    pub projection_snapshot_verified: bool,
    /// Every stored audit event classifies soundly for the additive
    /// `projection_effect` envelope field: registry-known kinds match their
    /// declared payload schema, and unknown kinds carry legacy markers.
    pub event_projection_effect_complete: bool,
    /// Every Brief publication path commits the Brief record and its unique
    /// `brief_created` event in one runtime DB transition, every surviving
    /// linkage event resolves uniquely with matching identity, no two Briefs
    /// share an Agent-scoped sequence, and any missing event is strictly below
    /// that Agent's explicit retention watermark (`0 < seq < oldest_retained_seq`).
    /// Unlinked (`NULL`) historical Briefs remain acceptable.
    pub brief_atomic_linkage_verified: bool,
    /// Every source required by the conversation read model has canonical
    /// ownership, a durable monotonic revision, and atomic source-event
    /// coverage. This remains false until all inventory blockers are fixed.
    pub conversation_read_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventProjectionEffectProof {
    pub verified: bool,
    pub verification_version: i64,
    pub event_log_epoch_matches: bool,
    pub event_generation: i64,
    pub verified_event_generation: i64,
}

/// Structured evaluation of the durable `events.projection-effect.v1` proof
/// for capability gating and transition diagnostics. Carries only proof
/// metadata and static reason/recovery text, never event bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventProjectionEffectStatus {
    pub complete: bool,
    pub reason_code: &'static str,
    pub verification_version: Option<i64>,
    pub event_log_epoch_matches: bool,
    pub event_generation: Option<i64>,
    pub verified_event_generation: Option<i64>,
    pub recovery_hint: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
struct AuditEventClassificationInputs {
    kind: String,
    contract_version: rusqlite::types::Value,
    payload_schema: rusqlite::types::Value,
    payload_schema_version: rusqlite::types::Value,
}

struct TrustedAuditEventRewriteProof {
    event_log_epoch: String,
    verified_event_generation: i64,
}

/// Scoped write helper for trusted `audit_events` body redactions that preserve
/// projection-effect classification inputs (`kind`, `contract_version`,
/// `payload_schema`, `payload_schema_version`). Arbitrary `data_json` mutations
/// are rejected.
pub struct TrustedAuditEventRedactionTx<'a, 'tx> {
    tx: &'a Transaction<'tx>,
    updated_rows: usize,
    classification_preserved: bool,
    track_classification: bool,
}

fn is_safe_audit_data_field_path(path: &str) -> bool {
    let Some(suffix) = path.strip_prefix("$.data.") else {
        return false;
    };
    !suffix.is_empty()
        && suffix.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

impl TrustedAuditEventRedactionTx<'_, '_> {
    /// Removes the listed `$.data.*` body fields from `audit_events` rows
    /// matching `where_clause` and counts every updated row (trigger execution).
    pub fn redact_json_data_fields<P: rusqlite::Params>(
        &mut self,
        where_clause: &str,
        params: P,
        data_fields: &[&'static str],
    ) -> Result<usize> {
        anyhow::ensure!(
            !data_fields.is_empty(),
            "trusted audit event redaction requires at least one $.data.* field path"
        );
        for field in data_fields {
            anyhow::ensure!(
                is_safe_audit_data_field_path(field),
                "trusted audit event redaction only permits $.data.* field paths, got {field:?}"
            );
        }
        let remove_args = data_fields
            .iter()
            .map(|field| format!("'{field}'"))
            .collect::<Vec<_>>()
            .join(", ");

        if !self.track_classification {
            let sql = format!(
                "UPDATE audit_events
                    SET data_json = json_remove(data_json, {remove_args})
                  WHERE {where_clause}"
            );
            let updated = self.tx.execute(&sql, params)?;
            self.updated_rows = self.updated_rows.saturating_add(updated);
            return Ok(updated);
        }

        let select_sql = format!(
            "SELECT rowid,
                    kind,
                    json_extract(data_json, '$.contract_version'),
                    json_extract(data_json, '$.payload_schema'),
                    json_extract(data_json, '$.payload_schema_version')
               FROM audit_events
              WHERE {where_clause}"
        );
        let matched: Vec<(i64, AuditEventClassificationInputs)> = {
            let mut statement = self.tx.prepare(&select_sql)?;
            let rows = statement.query_map(params, |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    AuditEventClassificationInputs {
                        kind: row.get(1)?,
                        contract_version: row.get(2)?,
                        payload_schema: row.get(3)?,
                        payload_schema_version: row.get(4)?,
                    },
                ))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        if matched.is_empty() {
            return Ok(0);
        }

        let update_sql = format!(
            "UPDATE audit_events
                SET data_json = json_remove(data_json, {remove_args})
              WHERE rowid = ?1"
        );
        let verify_sql = "SELECT kind,
                                 json_extract(data_json, '$.contract_version'),
                                 json_extract(data_json, '$.payload_schema'),
                                 json_extract(data_json, '$.payload_schema_version')
                            FROM audit_events
                           WHERE rowid = ?1";
        let mut update_stmt = self.tx.prepare(&update_sql)?;
        let mut verify_stmt = self.tx.prepare(verify_sql)?;
        let mut updated_total = 0usize;

        for (rowid, before) in matched {
            let changed = update_stmt.execute([rowid])?;
            updated_total = updated_total.saturating_add(changed);
            self.updated_rows = self.updated_rows.saturating_add(changed);
            let after = verify_stmt
                .query_row([rowid], |row| {
                    Ok(AuditEventClassificationInputs {
                        kind: row.get(0)?,
                        contract_version: row.get(1)?,
                        payload_schema: row.get(2)?,
                        payload_schema_version: row.get(3)?,
                    })
                })
                .optional()?;
            if changed != 1 || after.as_ref() != Some(&before) {
                self.classification_preserved = false;
            }
        }
        Ok(updated_total)
    }
}

/// Per-Agent committed event recovery window used by the rich
/// `cursor_not_found` error. All three values come from one SQL statement
/// and therefore one committed read view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentEventRecoveryWindow {
    pub event_log_epoch: String,
    /// Retention floor; `0` means no retained prefix has ever been deleted.
    pub oldest_retained_seq: u64,
    /// Greatest committed `event_seq` in the same read view.
    pub event_head_seq: u64,
}

// Field order preserves the former JSON map's sorted wire representation.
#[derive(serde::Serialize)]
#[serde(untagged)]
pub enum VerificationSuccessDetail<'a> {
    RuntimeIdentity {
        event_log_epoch: &'a str,
        public_scope_id_fingerprint: &'a str,
        runtime_id: &'a str,
        visibility_policy_generation: u64,
    },
    IdentityReservations {
        active_reservations_without_registry: u64,
        agent_state_identity_mismatch: u64,
        completed_deletion_with_available_registry: u64,
        enforcement_probe: &'a str,
        missing_reservations: u64,
        missing_source_tables: &'a [&'a str],
        tombstone_state_drift: u64,
    },
    Inventory {
        complete: bool,
        registry_kinds: usize,
        source: &'a str,
    },
    BriefLinkage {
        mismatched_linkages: u64,
        missing_linkages: u64,
        pruned_exempt_linkages: u64,
        shared_sequences: u64,
        unmatched_linkages: u64,
        verified: bool,
    },
    Roster {
        verified: bool,
    },
    Projection {
        boundary_rule: &'a str,
        verified: bool,
    },
    Conversation {
        boundary_rule: &'a str,
        cursor_key: &'a str,
        legacy_unattributed_briefs: &'a str,
        verified: bool,
    },
}

fn verify_conversation_read_view(connection: &Connection) -> Result<bool> {
    for table in [
        "agent_identities",
        "turn_records",
        "messages",
        "queue_entries",
        "briefs",
        "transcript_entries",
        "tool_executions",
        "wait_conditions",
        "conversation_turn_revisions",
        "conversation_source_revisions",
        "conversation_input_assignments",
        "runtime_metadata",
        "runtime_sequences",
        "audit_event_retention_watermarks",
    ] {
        if !table_exists(connection, table)? {
            return Ok(false);
        }
    }
    let cursor_key: Option<String> = connection
        .query_row(
            "SELECT value FROM runtime_metadata
             WHERE key = 'conversation_cursor_signing_key'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if cursor_key.as_deref().is_none_or(str::is_empty) {
        return Ok(false);
    }
    let missing_turn_revisions: i64 = connection.query_row(
        "SELECT COUNT(*)
         FROM turn_records AS turns
         LEFT JOIN conversation_turn_revisions AS revisions
           ON revisions.agent_id = turns.agent_id
          AND revisions.turn_id = turns.turn_id
         WHERE revisions.turn_id IS NULL",
        [],
        |row| row.get(0),
    )?;
    let invalid_assignments: i64 = connection.query_row(
        "SELECT COUNT(*)
         FROM conversation_input_assignments AS assignments
         LEFT JOIN turn_records AS turns
           ON turns.agent_id = assignments.agent_id
          AND turns.turn_id = assignments.turn_id
         WHERE turns.turn_id IS NULL",
        [],
        |row| row.get(0),
    )?;
    let known_sources = ConversationSourceKind::ALL
        .iter()
        .map(|kind| format!("'{}'", kind.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let invalid_sources_sql = format!(
        "SELECT COUNT(*)
         FROM conversation_source_revisions
         WHERE source_kind NOT IN ({known_sources})
            OR revision <= 0
            OR (turn_id IS NOT NULL AND activity_seq IS NULL)"
    );
    let invalid_sources: i64 = connection.query_row(&invalid_sources_sql, [], |row| row.get(0))?;
    Ok(missing_turn_revisions == 0 && invalid_assignments == 0 && invalid_sources == 0)
}

pub fn parse_work_item_state(value: &str) -> Result<holon_domain::WorkItemState> {
    serde_json::from_value(serde_json::Value::String(value.to_string()))
        .map_err(|error| anyhow::anyhow!("invalid work item state {value}: {error}"))
}

pub fn parse_work_item_plan_status(value: &str) -> Result<holon_domain::WorkItemPlanStatus> {
    serde_json::from_value(serde_json::Value::String(value.to_string()))
        .map_err(|error| anyhow::anyhow!("invalid work item plan status {value}: {error}"))
}

/// Parses a stored RFC 3339 timestamp into a UTC datetime.
fn chrono_datetime(value: &str) -> Result<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|parsed| parsed.with_timezone(&chrono::Utc))
        .with_context(|| format!("invalid RFC 3339 timestamp {value}"))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct BriefAtomicLinkageReport {
    verified: bool,
    mismatched_linkages: u64,
    missing_linkages: u64,
    pruned_exempt_linkages: u64,
    shared_sequences: u64,
}

impl BriefAtomicLinkageReport {
    fn unmatched_linkages(&self) -> u64 {
        self.missing_linkages
            .saturating_add(self.mismatched_linkages)
    }
}

/// Proves the stored Brief linkage is sound for the atomic created-event
/// contract:
/// - `created_event_seq IS NULL` remains acceptable (legacy/uncertain history).
/// - No two Briefs in the same Agent scope share a non-null `created_event_seq`
///   anywhere in the table, including below a retention watermark.
/// - Whenever any `audit_events` row exists in the Brief's Agent scope at
///   `created_event_seq` (even below the retention watermark), it must be
///   unique and match `kind = 'brief_created'`, Agent identity, and Brief
///   identity.
/// - Only when no `audit_events` row exists for that Agent at
///   `created_event_seq` AND `0 < created_event_seq < oldest_retained_seq`
///   from that Agent's explicit `audit_event_retention_watermarks` row is the
///   absence exempt from `unmatched`. Absent/zero watermarks, other scopes'
///   watermarks, and sequences at or above the boundary are never exempt, and
///   watermarks are never inferred from empty tables or `MIN(event_seq)`.
fn verify_brief_atomic_linkage(connection: &Connection) -> Result<BriefAtomicLinkageReport> {
    if !table_exists(connection, "briefs")? || !table_exists(connection, "audit_events")? {
        return Ok(BriefAtomicLinkageReport::default());
    }
    let linkage_column: i64 = connection.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('briefs')
         WHERE name = 'created_event_seq'",
        [],
        |row| row.get(0),
    )?;
    if linkage_column == 0 {
        return Ok(BriefAtomicLinkageReport::default());
    }
    let has_watermarks = table_exists(connection, "audit_event_retention_watermarks")?;
    let linkage_sql = if has_watermarks {
        "WITH evaluated AS (
           SELECT
             b.created_event_seq AS seq,
             COALESCE(w.oldest_retained_seq, 0) AS oldest_retained_seq,
             (
               SELECT COUNT(*) FROM audit_events e
               WHERE e.event_seq = b.created_event_seq
                 AND COALESCE(e.agent_id, json_extract(e.data_json, '$.data.agent_id')) = b.agent_id
             ) AS scope_events,
             (
               SELECT COUNT(*) FROM audit_events e
               WHERE e.event_seq = b.created_event_seq
                 AND e.kind = 'brief_created'
                 AND COALESCE(e.agent_id, json_extract(e.data_json, '$.data.agent_id')) = b.agent_id
                 AND COALESCE(json_extract(e.data_json, '$.data.agent_id'), e.agent_id) = b.agent_id
                 AND json_extract(e.data_json, '$.data.brief_id') = b.evidence_id
             ) AS matching_events
           FROM briefs b
           LEFT JOIN audit_event_retention_watermarks w
             ON w.scope_key = 'agent:' || b.agent_id
           WHERE b.created_event_seq IS NOT NULL
         )
         SELECT
           COALESCE(SUM(CASE
             WHEN scope_events = 0 AND seq > 0 AND seq < oldest_retained_seq THEN 1
             ELSE 0
           END), 0),
           COALESCE(SUM(CASE
             WHEN scope_events = 0 AND NOT (seq > 0 AND seq < oldest_retained_seq) THEN 1
             ELSE 0
           END), 0),
           COALESCE(SUM(CASE
             WHEN scope_events > 0 AND NOT (scope_events = 1 AND matching_events = 1) THEN 1
             ELSE 0
           END), 0)
         FROM evaluated"
    } else {
        "WITH evaluated AS (
           SELECT
             (
               SELECT COUNT(*) FROM audit_events e
               WHERE e.event_seq = b.created_event_seq
                 AND COALESCE(e.agent_id, json_extract(e.data_json, '$.data.agent_id')) = b.agent_id
             ) AS scope_events,
             (
               SELECT COUNT(*) FROM audit_events e
               WHERE e.event_seq = b.created_event_seq
                 AND e.kind = 'brief_created'
                 AND COALESCE(e.agent_id, json_extract(e.data_json, '$.data.agent_id')) = b.agent_id
                 AND COALESCE(json_extract(e.data_json, '$.data.agent_id'), e.agent_id) = b.agent_id
                 AND json_extract(e.data_json, '$.data.brief_id') = b.evidence_id
             ) AS matching_events
           FROM briefs b
           WHERE b.created_event_seq IS NOT NULL
         )
         SELECT
           0,
           COALESCE(SUM(CASE WHEN scope_events = 0 THEN 1 ELSE 0 END), 0),
           COALESCE(SUM(CASE
             WHEN scope_events > 0 AND NOT (scope_events = 1 AND matching_events = 1) THEN 1
             ELSE 0
           END), 0)
         FROM evaluated"
    };
    let (pruned_exempt, missing_unexempt, mismatched_present): (i64, i64, i64) = connection
        .query_row(linkage_sql, [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    let shared_sequences: i64 = connection.query_row(
        "SELECT COUNT(*) FROM (
           SELECT agent_id, created_event_seq FROM briefs
           WHERE created_event_seq IS NOT NULL
           GROUP BY agent_id, created_event_seq HAVING COUNT(*) > 1
         )",
        [],
        |row| row.get(0),
    )?;
    let report = BriefAtomicLinkageReport {
        verified: missing_unexempt == 0 && mismatched_present == 0 && shared_sequences == 0,
        mismatched_linkages: mismatched_present.max(0) as u64,
        missing_linkages: missing_unexempt.max(0) as u64,
        pruned_exempt_linkages: pruned_exempt.max(0) as u64,
        shared_sequences: shared_sequences.max(0) as u64,
    };
    if !report.verified {
        tracing::warn!(
            unmatched = report.unmatched_linkages(),
            missing_unexempt = report.missing_linkages,
            mismatched_present = report.mismatched_linkages,
            pruned_exempt = report.pruned_exempt_linkages,
            shared_sequences = report.shared_sequences,
            "brief created_event_seq linkage verification failed"
        );
    }
    Ok(report)
}

struct InventoryDiagnostics<'a>(&'a [String]);

impl std::fmt::Display for InventoryDiagnostics<'_> {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, diagnostic) in self.0.iter().enumerate() {
            if index != 0 {
                output.write_str(", ")?;
            }
            output.write_str(diagnostic)?;
        }
        Ok(())
    }
}

fn event_projection_effect_proof(
    connection: &Connection,
    event_log_epoch: &str,
) -> Result<Option<EventProjectionEffectProof>> {
    let mut statement = connection.prepare(
        "SELECT verified, verification_version, event_log_epoch,
                    event_generation, verified_event_generation
             FROM observer_sync_capability_verifications
             WHERE capability = ?1",
    )?;
    let proof = statement
        .query([EVENT_PROJECTION_EFFECT_COMPLETE])?
        .next()?
        .map(|row| {
            let verified = row.get::<_, i64>(0)? != 0;
            let verification_version = row.get(1)?;
            let epoch_matches = match row.get_ref(2)? {
                rusqlite::types::ValueRef::Null => false,
                value => value.as_str()? == event_log_epoch,
            };
            Ok(EventProjectionEffectProof {
                verified,
                verification_version,
                event_log_epoch_matches: epoch_matches,
                event_generation: row.get(3)?,
                verified_event_generation: row.get(4)?,
            })
        })
        .transpose();
    proof
}

fn reusable_event_projection_effect_verification(
    connection: &Connection,
    event_log_epoch: &str,
) -> Result<Option<bool>> {
    Ok(
        event_projection_effect_proof(connection, event_log_epoch)?.and_then(|proof| {
            (proof.verification_version == EVENT_PROJECTION_EFFECT_VERIFIER_VERSION
                && proof.event_log_epoch_matches
                && proof.event_generation >= 0
                && proof.event_generation == proof.verified_event_generation)
                .then_some(proof.verified)
        }),
    )
}

#[cfg(any(test, feature = "test-support"))]
fn current_event_projection_effect_verification(connection: &Connection) -> Result<Option<bool>> {
    let mut statement =
        connection.prepare("SELECT value FROM runtime_metadata WHERE key = 'event_log_epoch'")?;
    let mut rows = statement.query([])?;
    let row = rows
        .next()?
        .ok_or_else(|| anyhow::anyhow!("runtime metadata key event_log_epoch is missing"))?;
    reusable_event_projection_effect_verification(connection, row.get_ref(0)?.as_str()?)
}

pub fn evaluate_event_projection_effect_status(
    connection: &Connection,
) -> EventProjectionEffectStatus {
    const REOPEN_HINT: &str =
        "restart daemon or reopen runtime database to run full projection-effect inventory verification";
    const INVENTORY_HINT: &str =
        "inspect unsupported audit_events classifications and remediate before restarting daemon to re-verify";
    const INTEGRITY_HINT: &str =
        "inspect runtime database metadata and restart daemon to re-verify observer-sync foundations";

    let epoch = match connection
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = 'event_log_epoch'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
    {
        Ok(Some(epoch)) => epoch,
        Ok(None) => {
            tracing::debug!("runtime metadata key event_log_epoch is missing");
            return EventProjectionEffectStatus {
                complete: false,
                reason_code: "event_log_epoch_missing",
                verification_version: None,
                event_log_epoch_matches: false,
                event_generation: None,
                verified_event_generation: None,
                recovery_hint: INTEGRITY_HINT,
            };
        }
        Err(error) => {
            tracing::debug!(
                %error,
                "failed to load observer sync event projection verification proof"
            );
            return EventProjectionEffectStatus {
                complete: false,
                reason_code: "proof_load_error",
                verification_version: None,
                event_log_epoch_matches: false,
                event_generation: None,
                verified_event_generation: None,
                recovery_hint: INTEGRITY_HINT,
            };
        }
    };

    match event_projection_effect_proof(connection, &epoch) {
        Ok(Some(proof)) => {
            if proof.verification_version != EVENT_PROJECTION_EFFECT_VERIFIER_VERSION {
                EventProjectionEffectStatus {
                    complete: false,
                    reason_code: "verification_version_mismatch",
                    verification_version: Some(proof.verification_version),
                    event_log_epoch_matches: proof.event_log_epoch_matches,
                    event_generation: Some(proof.event_generation),
                    verified_event_generation: Some(proof.verified_event_generation),
                    recovery_hint: REOPEN_HINT,
                }
            } else if !proof.event_log_epoch_matches {
                EventProjectionEffectStatus {
                    complete: false,
                    reason_code: "event_log_epoch_mismatch",
                    verification_version: Some(proof.verification_version),
                    event_log_epoch_matches: false,
                    event_generation: Some(proof.event_generation),
                    verified_event_generation: Some(proof.verified_event_generation),
                    recovery_hint: REOPEN_HINT,
                }
            } else if proof.event_generation < 0 {
                EventProjectionEffectStatus {
                    complete: false,
                    reason_code: "invalid_event_generation",
                    verification_version: Some(proof.verification_version),
                    event_log_epoch_matches: true,
                    event_generation: Some(proof.event_generation),
                    verified_event_generation: Some(proof.verified_event_generation),
                    recovery_hint: REOPEN_HINT,
                }
            } else if proof.event_generation != proof.verified_event_generation {
                EventProjectionEffectStatus {
                    complete: false,
                    reason_code: "event_generation_drift",
                    verification_version: Some(proof.verification_version),
                    event_log_epoch_matches: true,
                    event_generation: Some(proof.event_generation),
                    verified_event_generation: Some(proof.verified_event_generation),
                    recovery_hint: REOPEN_HINT,
                }
            } else if !proof.verified {
                EventProjectionEffectStatus {
                    complete: false,
                    reason_code: "inventory_unverified",
                    verification_version: Some(proof.verification_version),
                    event_log_epoch_matches: true,
                    event_generation: Some(proof.event_generation),
                    verified_event_generation: Some(proof.verified_event_generation),
                    recovery_hint: INVENTORY_HINT,
                }
            } else {
                EventProjectionEffectStatus {
                    complete: true,
                    reason_code: "verified",
                    verification_version: Some(proof.verification_version),
                    event_log_epoch_matches: true,
                    event_generation: Some(proof.event_generation),
                    verified_event_generation: Some(proof.verified_event_generation),
                    recovery_hint: "",
                }
            }
        }
        Ok(None) => EventProjectionEffectStatus {
            complete: false,
            reason_code: "proof_missing",
            verification_version: None,
            event_log_epoch_matches: false,
            event_generation: None,
            verified_event_generation: None,
            recovery_hint: REOPEN_HINT,
        },
        Err(error) => {
            tracing::debug!(
                %error,
                "failed to load observer sync event projection verification proof"
            );
            EventProjectionEffectStatus {
                complete: false,
                reason_code: "proof_load_error",
                verification_version: None,
                event_log_epoch_matches: false,
                event_generation: None,
                verified_event_generation: None,
                recovery_hint: INTEGRITY_HINT,
            }
        }
    }
}

fn capture_reusable_true_event_projection_effect_proof(
    connection: &Connection,
) -> Result<Option<TrustedAuditEventRewriteProof>> {
    if !table_exists(connection, "observer_sync_capability_verifications")?
        || !table_exists(connection, "runtime_metadata")?
    {
        return Ok(None);
    }
    let event_log_epoch: Option<String> = match connection
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = 'event_log_epoch'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
    {
        Ok(epoch) => epoch,
        Err(_) => return Ok(None),
    };
    let Some(event_log_epoch) = event_log_epoch else {
        return Ok(None);
    };
    let Some(proof) = event_projection_effect_proof(connection, &event_log_epoch)? else {
        return Ok(None);
    };
    if !proof.verified
        || proof.verification_version != EVENT_PROJECTION_EFFECT_VERIFIER_VERSION
        || !proof.event_log_epoch_matches
        || proof.event_generation < 0
        || proof.event_generation != proof.verified_event_generation
    {
        return Ok(None);
    }
    Ok(Some(TrustedAuditEventRewriteProof {
        event_log_epoch,
        verified_event_generation: proof.verified_event_generation,
    }))
}

fn persist_event_projection_effect_verification(
    connection: &Connection,
    verified: bool,
    event_log_epoch: &str,
    verified_at: &str,
    detail: &str,
) -> Result<()> {
    connection.execute(
        "INSERT INTO observer_sync_capability_verifications (
             capability, verified, verified_at, detail, verification_version,
             event_log_epoch, event_generation, verified_event_generation
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0)
         ON CONFLICT(capability) DO UPDATE SET
           verified = excluded.verified,
           verified_at = excluded.verified_at,
           detail = excluded.detail,
           verification_version = excluded.verification_version,
           event_log_epoch = excluded.event_log_epoch,
           verified_event_generation =
             observer_sync_capability_verifications.event_generation",
        rusqlite::params![
            EVENT_PROJECTION_EFFECT_COMPLETE,
            verified,
            verified_at,
            detail,
            EVENT_PROJECTION_EFFECT_VERIFIER_VERSION,
            event_log_epoch,
        ],
    )?;
    Ok(())
}

fn table_exists(connection: &Connection, table: &str) -> Result<bool> {
    let count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |row| row.get(0),
    )?;
    Ok(count == 1)
}

fn verification_tables_exist(connection: &Connection) -> Result<bool> {
    let count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'
         AND name IN ('agent_identity_reservations', 'observer_sync_capability_verifications')",
        [],
        |row| row.get(0),
    )?;
    Ok(count == 2)
}

fn count_rows(connection: &Connection, sql: &str) -> Result<u64> {
    let count: i64 = connection.query_row(sql, [], |row| row.get(0))?;
    Ok(count.max(0) as u64)
}

fn persist_verification(
    connection: &Connection,
    capability: &str,
    verified: bool,
    verified_at: &str,
    detail: &str,
) -> Result<()> {
    connection.execute(
        "INSERT INTO observer_sync_capability_verifications (capability, verified, verified_at, detail)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(capability) DO UPDATE SET
           verified = excluded.verified,
           verified_at = excluded.verified_at,
           detail = excluded.detail",
        rusqlite::params![capability, verified, verified_at, detail],
    )?;
    Ok(())
}

pub fn read_foundations(connection: &Connection) -> Result<ObserverSyncFoundationVerification> {
    read_foundations_with_projection_effect_status(connection).map(|(foundations, _)| foundations)
}

pub fn read_foundations_with_projection_effect_status(
    connection: &Connection,
) -> Result<(
    ObserverSyncFoundationVerification,
    EventProjectionEffectStatus,
)> {
    let verified = |capability: &str| -> bool {
        match connection
            .query_row(
                "SELECT verified FROM observer_sync_capability_verifications
                 WHERE capability = ?1",
                [capability],
                |row| row.get::<_, i64>(0),
            )
            .optional()
        {
            Ok(value) => value.is_some_and(|value| value != 0),
            Err(error) => {
                tracing::debug!(
                    capability,
                    %error,
                    "failed to load observer sync capability verification"
                );
                false
            }
        }
    };
    let projection_effect_status = evaluate_event_projection_effect_status(connection);
    let foundations = ObserverSyncFoundationVerification {
        runtime_identity_stable: verified(RUNTIME_IDENTITY_STABLE),
        agent_identity_reserved: verified(AGENT_IDENTITY_RESERVED),
        roster_snapshot_verified: verified(ROSTER_SNAPSHOT_VERIFIED),
        projection_snapshot_verified: verified(PROJECTION_SNAPSHOT_VERIFIED),
        event_projection_effect_complete: projection_effect_status.complete,
        brief_atomic_linkage_verified: verified(BRIEF_ATOMIC_LINKAGE_VERIFIED),
        conversation_read_verified: verified(CONVERSATION_READ_VERIFIED),
    };
    Ok((foundations, projection_effect_status))
}

/// Diagnostic and reservation probe hooks supplied by the connection owner.
pub struct ObserverSync {
    pub write_probe_identity: fn(&Transaction<'_>, &AgentIdentityRecord) -> Result<()>,
    pub diagnostics: &'static StorageDiagnostics,
}

impl ObserverSync {
    /// Recomputes the S1 foundation verifications and persists the results.
    ///
    /// Must run after `ensure_runtime_identity_metadata` so the runtime id and
    /// epoch exist. Structural database errors propagate; invariant violations
    /// are recorded as `verified = 0`.
    pub fn verify_observer_sync_foundations(&self, connection: &mut Connection) -> Result<()> {
        if !verification_tables_exist(connection)? {
            return Ok(());
        }

        let runtime_id = self.read_metadata(connection, "runtime_id")?;
        let event_log_epoch = self.read_metadata(connection, "event_log_epoch")?;
        let policy_generation: u64 = self
            .read_metadata(connection, "visibility_policy_generation")?
            .parse()
            .context("invalid visibility policy generation")?;

        // Compare the public scope's fixed encoding without allocating Strings.
        // The roster snapshot still serves the same encoded scope verbatim.
        let public_scope = holon_domain::ids::visibility_scope_id_bytes(
            &runtime_id,
            PUBLIC_SCOPE_PRINCIPAL,
            PUBLIC_SCOPE_ENTITLEMENT,
            policy_generation,
        );
        let runtime_identity_stable = !runtime_id.is_empty()
            && !event_log_epoch.is_empty()
            && public_scope
                == holon_domain::ids::visibility_scope_id_bytes(
                    &runtime_id,
                    PUBLIC_SCOPE_PRINCIPAL,
                    PUBLIC_SCOPE_ENTITLEMENT,
                    policy_generation,
                );

        // Name-accepted upgrade paths can leave historical source tables absent;
        // the reservation invariant cannot be verified against a missing source,
        // so the capability stays off instead of failing the open.
        let required_sources = ["agent_identities", "agent_states", "agent_deletion_jobs"];
        let mut missing_sources = [""; 3];
        let mut missing_source_count = 0;
        for table in required_sources {
            if !table_exists(connection, table).unwrap_or(false) {
                missing_sources[missing_source_count] = table;
                missing_source_count += 1;
            }
        }
        let missing_sources = &missing_sources[..missing_source_count];

        let (missing_reservations, active_reservations_without_registry, tombstone_state_drift) =
            if missing_sources.is_empty() {
                (
                    count_rows(
                        connection,
                        "SELECT COUNT(*) FROM agent_identities i
                         LEFT JOIN agent_identity_reservations r ON r.agent_id = i.agent_id
                         WHERE r.agent_id IS NULL",
                    )?,
                    count_rows(
                        connection,
                        "SELECT COUNT(*) FROM agent_identity_reservations r
                         LEFT JOIN agent_identities i ON i.agent_id = r.agent_id
                         WHERE r.reservation_state = 'active' AND i.agent_id IS NULL",
                    )?,
                    count_rows(
                        connection,
                        "SELECT COUNT(*) FROM agent_identities i
                         JOIN agent_identity_reservations r ON r.agent_id = i.agent_id
                         WHERE (i.status IN ('deleted', 'archived')) !=
                               (r.reservation_state = 'retired')",
                    )?,
                )
            } else {
                (0, 0, 0)
            };
        let agent_state_identity_mismatch = if missing_sources.is_empty() {
            self.count_agent_state_identity_mismatches(connection)?
        } else {
            0
        };
        // A completed deletion job whose id is available again is only a
        // violation when the reuse bypassed the audited reincarnation path:
        // a sanctioned re-creation flips the identity reservation back to
        // active with source='reincarnation' inside the reincarnation
        // transaction. Missing reservation rows (COALESCE '') stay counted.
        let completed_deletion_with_available_registry = if missing_sources.is_empty() {
            count_rows(
                connection,
                "SELECT COUNT(*) FROM agent_deletion_jobs d
                 JOIN agent_identities i ON i.agent_id = d.agent_id
                 LEFT JOIN agent_identity_reservations r ON r.agent_id = d.agent_id
                 WHERE d.status = 'completed'
                   AND i.status NOT IN ('deleted', 'archived')
                   AND NOT (i.status = 'active' AND COALESCE(r.source, '') = 'reincarnation')",
            )?
        } else {
            0
        };
        let enforcement_probe_passed = self.probe_reservation_enforcement(connection)?;

        let agent_identity_reserved = missing_sources.is_empty()
            && missing_reservations == 0
            && active_reservations_without_registry == 0
            && tombstone_state_drift == 0
            && agent_state_identity_mismatch == 0
            && completed_deletion_with_available_registry == 0
            && enforcement_probe_passed;

        let now = self.observer_verification_timestamp(chrono::Utc::now())?;
        let identity_detail =
            self.verification_success_detail(&VerificationSuccessDetail::RuntimeIdentity {
                event_log_epoch: &event_log_epoch,
                public_scope_id_fingerprint: std::str::from_utf8(&public_scope[..16])
                    .expect("visibility scope encoding is ASCII"),
                runtime_id: &runtime_id,
                visibility_policy_generation: policy_generation,
            })?;
        let reserved_detail =
            self.verification_success_detail(&VerificationSuccessDetail::IdentityReservations {
                active_reservations_without_registry,
                agent_state_identity_mismatch,
                completed_deletion_with_available_registry,
                enforcement_probe: if enforcement_probe_passed {
                    "passed"
                } else {
                    "failed"
                },
                missing_reservations,
                missing_source_tables: missing_sources,
                tombstone_state_drift,
            })?;
        persist_verification(
            connection,
            RUNTIME_IDENTITY_STABLE,
            runtime_identity_stable,
            &now,
            &identity_detail,
        )?;
        persist_verification(
            connection,
            AGENT_IDENTITY_RESERVED,
            agent_identity_reserved,
            &now,
            &reserved_detail,
        )?;
        {
            let transaction = connection.transaction()?;
            if reusable_event_projection_effect_verification(&transaction, &event_log_epoch)?
                .is_none()
            {
                let inventory = self.verify_event_projection_effect_inventory(&transaction);
                let inventory_detail = match &inventory {
                    Ok(complete) => {
                        self.verification_success_detail(&VerificationSuccessDetail::Inventory {
                            complete: *complete,
                            registry_kinds: holon_domain::runtime_event::ALL_RUNTIME_EVENT_KINDS
                                .len(),
                            source: "full_inventory",
                        })?
                    }
                    Err(error) => self.verification_error_detail(error, Some("full_inventory"))?,
                };
                persist_event_projection_effect_verification(
                    &transaction,
                    inventory.unwrap_or(false),
                    &event_log_epoch,
                    &now,
                    &inventory_detail,
                )?;
            }
            transaction.commit()?;
        }
        let linkage = verify_brief_atomic_linkage(connection);
        let linkage_detail = match &linkage {
            Ok(report) => {
                self.verification_success_detail(&VerificationSuccessDetail::BriefLinkage {
                    mismatched_linkages: report.mismatched_linkages,
                    missing_linkages: report.missing_linkages,
                    pruned_exempt_linkages: report.pruned_exempt_linkages,
                    shared_sequences: report.shared_sequences,
                    unmatched_linkages: report.unmatched_linkages(),
                    verified: report.verified,
                })?
            }
            Err(error) => self.verification_error_detail(error, None)?,
        };
        persist_verification(
            connection,
            BRIEF_ATOMIC_LINKAGE_VERIFIED,
            linkage.as_ref().is_ok_and(|report| report.verified),
            &now,
            &linkage_detail,
        )?;
        let roster = self.verify_roster_snapshot_view(connection);
        let roster_detail = match &roster {
            Ok(verified) => {
                self.verification_success_detail(&VerificationSuccessDetail::Roster {
                    verified: *verified,
                })?
            }
            Err(error) => self.verification_error_detail(error, None)?,
        };
        persist_verification(
            connection,
            ROSTER_SNAPSHOT_VERIFIED,
            roster.unwrap_or(false),
            &now,
            &roster_detail,
        )?;
        let projection = self.verify_projection_snapshot_view(connection);
        let projection_detail = match &projection {
            Ok(verified) => {
                self.verification_success_detail(&VerificationSuccessDetail::Projection {
                    boundary_rule: "event_head_seq",
                    verified: *verified,
                })?
            }
            Err(error) => self.verification_error_detail(error, None)?,
        };
        persist_verification(
            connection,
            PROJECTION_SNAPSHOT_VERIFIED,
            projection.unwrap_or(false),
            &now,
            &projection_detail,
        )?;
        let conversation = verify_conversation_read_view(connection);
        let conversation_detail = match &conversation {
            Ok(verified) => {
                self.verification_success_detail(&VerificationSuccessDetail::Conversation {
                    boundary_rule: "deferred_read_transaction_event_head",
                    cursor_key: "durable_runtime_metadata",
                    legacy_unattributed_briefs: "existing_briefs_surface",
                    verified: *verified,
                })?
            }
            Err(error) => self.verification_error_detail(error, None)?,
        };
        persist_verification(
            connection,
            CONVERSATION_READ_VERIFIED,
            conversation.unwrap_or(false),
            &now,
            &conversation_detail,
        )?;
        Ok(())
    }

    /// Returns `row: None` when the Agent is not active, so unknown and
    /// deleted identities stay indistinguishable to callers and no
    /// membership metadata leaks through the endpoint. Authenticated
    /// observers may snapshot active subagents too (#5180); roster listing
    /// membership stays a separate contract.
    pub fn collect_agent_projection_anchors(
        &self,
        connection: &Connection,
        agent_id: &str,
    ) -> Result<AgentProjectionSnapshotRows> {
        let runtime_id = self.read_metadata(connection, "runtime_id")?;
        let event_log_epoch = self.read_metadata(connection, "event_log_epoch")?;
        let visibility_policy_generation: u64 = self
            .read_metadata(connection, "visibility_policy_generation")?
            .parse()
            .context("invalid visibility policy generation")?;

        let membership = connection
            .query_row(
                "SELECT i.payload_json, s.payload_json,
                        (SELECT COUNT(*) FROM queue_entries q
                         WHERE q.agent_id = s.agent_id AND q.status IN ('queued', 'interrupted'))
                 FROM agent_identities i
                 LEFT JOIN agent_states s ON s.agent_id = i.agent_id
                 WHERE i.agent_id = ?1 AND i.status = 'active'",
                [agent_id],
                |row| {
                    Ok((
                        self.projection_text(row, 0)?,
                        self.projection_optional_text(row, 1)?,
                        row.get::<_, usize>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((identity_json, agent_state_json, pending_input_count)) = membership else {
            return Ok(AgentProjectionSnapshotRows {
                runtime_id,
                event_log_epoch,
                visibility_policy_generation,
                row: None,
            });
        };
        let canonical_relations = AgentRelations
            .canonical_relations_from_connection(connection, agent_id)?
            .context("active projection member has no canonical relation projection")?;

        let (oldest, head): (i64, i64) = connection.query_row(
            "SELECT
               COALESCE((
                 SELECT oldest_retained_seq FROM audit_event_retention_watermarks
                 WHERE scope_key = 'agent:' || ?1
               ), 0),
               COALESCE((
                 SELECT last_value FROM runtime_sequences
                 WHERE domain = 'audit_event' AND scope_key = 'agent:' || ?1
               ), 0)",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let to_seq = |value: i64| -> Result<u64> {
            u64::try_from(value).context("stored audit event sequence is negative")
        };

        // Current WorkItem anchor: the focused row wins; without focus the
        // most recently updated open WorkItem keeps the card meaningful. Both
        // orders are deterministic on ties via work_item_id.
        let current_work_item = connection
            .query_row(
                "SELECT work_item_id, state, plan_status, revision, updated_at FROM work_items
                 WHERE agent_id = ?1 AND current_focus = 1
                 ORDER BY updated_at DESC, work_item_id DESC LIMIT 1",
                [agent_id],
                |row| self.work_item_anchor_row(row),
            )
            .optional()?;
        let current_work_item = match current_work_item {
            Some(row) => Some(row),
            None => connection
                .query_row(
                    "SELECT work_item_id, state, plan_status, revision, updated_at FROM work_items
                     WHERE agent_id = ?1 AND state = 'open'
                     ORDER BY updated_at DESC, work_item_id DESC LIMIT 1",
                    [agent_id],
                    |row| self.work_item_anchor_row(row),
                )
                .optional()?,
        };

        let latest_message_id: Option<String> = connection
            .query_row(
                "SELECT evidence_id FROM messages WHERE agent_id = ?1
                 ORDER BY created_at DESC, evidence_id DESC LIMIT 1",
                [agent_id],
                |row| self.projection_text(row, 0),
            )
            .optional()?;
        let latest_transcript_entry_id: Option<String> = connection
            .query_row(
                "SELECT evidence_id FROM transcript_entries WHERE agent_id = ?1
                 ORDER BY created_at DESC, evidence_id DESC LIMIT 1",
                [agent_id],
                |row| self.projection_text(row, 0),
            )
            .optional()?;
        let latest_brief = {
            let _query = self.diagnostics.start(StorageStage::AgentLatestBrief);
            connection
                .query_row(AGENT_LATEST_BRIEF_SQL, [agent_id], |row| {
                    Ok(AgentRosterLatestBriefRow {
                        brief_id: self.projection_text(row, 0)?,
                        created_event_seq: row.get(1)?,
                        created_at: self.projection_text(row, 2)?,
                        preview: self.projection_optional_text(row, 3)?,
                    })
                })
                .optional()?
        };

        Ok(AgentProjectionSnapshotRows {
            runtime_id,
            event_log_epoch,
            visibility_policy_generation,
            row: Some(AgentProjectionSnapshotRow {
                agent_id: agent_id.to_string(),
                identity_json,
                canonical_relations,
                agent_state_json,
                pending_input_count,
                event_head_seq: to_seq(head)?,
                oldest_retained_seq: to_seq(oldest)?,
                current_work_item,
                latest_message_id,
                latest_transcript_entry_id,
                latest_brief,
            }),
        })
    }

    /// Collects every roster anchor family from one connection. The caller
    /// decides the transaction boundary; the snapshot read path wraps this in
    /// one deferred read transaction, and verification calls it directly.
    pub fn collect_agent_roster_rows(
        &self,
        connection: &Connection,
    ) -> Result<AgentRosterSnapshotRows> {
        let runtime_id = self.read_metadata(connection, "runtime_id")?;
        let event_log_epoch = self.read_metadata(connection, "event_log_epoch")?;
        let visibility_policy_generation: u64 = self
            .read_metadata(connection, "visibility_policy_generation")?
            .parse()
            .context("invalid visibility policy generation")?;

        let mut identities = Vec::new();
        {
            let mut statement = connection.prepare(AGENT_ROSTER_IDENTITIES_SQL)?;
            let rows = statement.query_map([], |row| {
                Ok((
                    self.projection_text(row, 0)?,
                    self.projection_text(row, 1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                identities.push(row?);
            }
        }

        let mut latest_briefs: HashMap<String, AgentRosterLatestBriefRow> = HashMap::new();
        {
            let _query = self.diagnostics.start(StorageStage::RosterLatestBriefs);
            // Drive the lookup from the bounded public roster so SQLite selects
            // one latest Brief per member instead of repeating the selector for
            // every historical Brief belonging to that member.
            let mut statement = connection.prepare(AGENT_ROSTER_LATEST_BRIEFS_SQL)?;
            let rows = statement.query_map([], |row| {
                Ok((
                    self.projection_text(row, 0)?,
                    self.projection_text(row, 1)?,
                    row.get::<_, Option<i64>>(2)?,
                    self.projection_text(row, 3)?,
                    self.projection_optional_text(row, 4)?,
                ))
            })?;
            for row in rows {
                let (agent_id, brief_id, created_event_seq, created_at, preview) = row?;
                latest_briefs.insert(
                    agent_id,
                    AgentRosterLatestBriefRow {
                        brief_id,
                        created_event_seq,
                        created_at,
                        preview,
                    },
                );
            }
        }

        let mut agent_states: HashMap<String, (String, usize)> = HashMap::new();
        {
            let mut statement = connection.prepare(AGENT_ROSTER_STATES_SQL)?;
            let rows = statement.query_map([], |row| {
                Ok((
                    self.projection_text(row, 0)?,
                    self.projection_text(row, 1)?,
                    row.get::<_, usize>(2)?,
                ))
            })?;
            for row in rows {
                let (agent_id, payload, pending) = row?;
                agent_states.insert(agent_id, (payload, pending));
            }
        }

        let to_seq = |value: i64| -> Result<u64> {
            u64::try_from(value).context("stored audit event sequence is negative")
        };
        let mut rows = Vec::with_capacity(identities.len());
        for (agent_id, identity_json, head, oldest) in identities {
            let (agent_state_json, pending_input_count) = agent_states
                .remove(&agent_id)
                .map_or((None, 0), |(payload, pending)| (Some(payload), pending));
            rows.push(AgentRosterRow {
                event_head_seq: to_seq(head)?,
                oldest_retained_seq: to_seq(oldest)?,
                latest_brief: latest_briefs.remove(&agent_id),
                agent_state_json,
                pending_input_count,
                agent_id,
                identity_json,
            });
        }
        Ok(AgentRosterSnapshotRows {
            runtime_id,
            event_log_epoch,
            visibility_policy_generation,
            rows,
        })
    }

    /// Advances the durable projection-effect proof for one event inserted by the
    /// trusted append path. The insert trigger has already advanced
    /// `event_generation`; only a proof that covered the immediately preceding
    /// generation may advance. Writes outside the trusted helper therefore leave
    /// a stale proof and force fail-closed full re-verification on next open.
    pub fn record_appended_event_projection_effect(
        &self,
        connection: &Connection,
        event: &AuditEvent,
    ) -> Result<()> {
        if !table_exists(connection, "observer_sync_capability_verifications")? {
            return Ok(());
        }
        let Some(proof) = event_projection_effect_proof(connection, &event.event_log_epoch)? else {
            return Ok(());
        };
        if proof.verification_version != EVENT_PROJECTION_EFFECT_VERIFIER_VERSION
            || !proof.event_log_epoch_matches
            || proof.event_generation <= 0
            || proof.verified_event_generation != proof.event_generation - 1
        {
            return Ok(());
        }

        let classification = holon_domain::runtime_event::classify_projection_effect(
            &event.kind,
            event.contract_version,
            &event.payload_schema,
            event.payload_schema_version,
        );
        let now = self.observer_verification_timestamp(chrono::Utc::now())?;
        let updated = match classification {
            holon_domain::runtime_event::ProjectionEffectClassification::Exact(_)
            | holon_domain::runtime_event::ProjectionEffectClassification::ConservativeLegacy(_) => {
                connection.execute(
                    "UPDATE observer_sync_capability_verifications
                     SET verified_event_generation = event_generation,
                         verified_at = ?1
                     WHERE capability = ?2
                       AND verification_version = ?3
                       AND event_log_epoch = ?4
                       AND event_generation = ?5
                       AND verified_event_generation = ?6",
                    rusqlite::params![
                        now,
                        EVENT_PROJECTION_EFFECT_COMPLETE,
                        EVENT_PROJECTION_EFFECT_VERIFIER_VERSION,
                        event.event_log_epoch,
                        proof.event_generation,
                        proof.verified_event_generation,
                    ],
                )?
            }
            holon_domain::runtime_event::ProjectionEffectClassification::Unsupported(reason) => {
                #[derive(serde::Serialize)]
                struct Detail<'a> {
                    complete: bool,
                    kind: &'a str,
                    reason: &'static str,
                    source: &'static str,
                }
                use holon_domain::runtime_event::UnsupportedProjectionEvent;
                let reason = match reason {
                    UnsupportedProjectionEvent::UnknownTypedKind => "UnknownTypedKind",
                    UnsupportedProjectionEvent::PayloadSchemaMismatch => "PayloadSchemaMismatch",
                    UnsupportedProjectionEvent::FuturePayloadSchemaVersion => {
                        "FuturePayloadSchemaVersion"
                    }
                    UnsupportedProjectionEvent::InvalidMetadata => "InvalidMetadata",
                };
                let detail = Detail {
                    complete: false,
                    kind: &event.kind,
                    reason,
                    source: "trusted_append",
                };
                let detail = serde_json::to_string(&detail)?;
                connection.execute(
                    "UPDATE observer_sync_capability_verifications
                     SET verified = 0,
                         verified_at = ?1,
                         detail = ?2,
                         verified_event_generation = event_generation
                     WHERE capability = ?3
                       AND verification_version = ?4
                       AND event_log_epoch = ?5
                       AND event_generation = ?6
                       AND verified_event_generation = ?7",
                    rusqlite::params![
                        now,
                        detail,
                        EVENT_PROJECTION_EFFECT_COMPLETE,
                        EVENT_PROJECTION_EFFECT_VERIFIER_VERSION,
                        event.event_log_epoch,
                        proof.event_generation,
                        proof.verified_event_generation,
                    ],
                )?
            }
        };
        if updated == 0 {
            tracing::debug!(
                event_id = %event.id,
                event_generation = proof.event_generation,
                verified_event_generation = proof.verified_event_generation,
                "projection-effect proof did not advance after trusted append"
            );
        }
        Ok(())
    }

    /// Runs trusted, classification-preserving `audit_events` body redactions
    /// inside an existing write transaction and advances
    /// `verified_event_generation` by the exact trigger count `N > 0` iff:
    /// 1. Before the rewrite, the proof is reusable and `verified = true`
    ///    (matching classifier version and `event_log_epoch`, and both
    ///    generations equal to the same non-negative `G`);
    /// 2. Every updated row keeps its classification inputs (`kind`,
    ///    `contract_version`, `payload_schema`, `payload_schema_version`)
    ///    unchanged;
    /// 3. Immediately after the rewrite, `verified = 1`, classifier version and
    ///    `event_log_epoch` still match, `verified_event_generation == G`, and
    ///    `event_generation == G + N`.
    ///
    /// Never writes `verified = 1`, never masks pre-existing drift or negative
    /// proofs, and never advances on zero hits or unexpected generation deltas.
    pub fn preserve_event_projection_effect_proof_for_redaction<F>(
        &self,
        tx: &Transaction<'_>,
        run_redaction: F,
    ) -> Result<usize>
    where
        F: FnOnce(&mut TrustedAuditEventRedactionTx<'_, '_>) -> Result<()>,
    {
        let pre_proof = capture_reusable_true_event_projection_effect_proof(tx)?;
        let mut redaction = TrustedAuditEventRedactionTx {
            tx,
            updated_rows: 0,
            classification_preserved: true,
            track_classification: pre_proof.is_some(),
        };
        run_redaction(&mut redaction)?;

        let Some(pre_proof) = pre_proof else {
            return Ok(redaction.updated_rows);
        };
        if !redaction.classification_preserved {
            tracing::debug!(
                updated_rows = redaction.updated_rows,
                verified_event_generation = pre_proof.verified_event_generation,
                "projection-effect proof did not advance because audit event classification inputs changed"
            );
            return Ok(redaction.updated_rows);
        }
        if redaction.updated_rows == 0 {
            return Ok(0);
        }
        let Some(expected_generation) = i64::try_from(redaction.updated_rows)
            .ok()
            .and_then(|delta| pre_proof.verified_event_generation.checked_add(delta))
        else {
            tracing::debug!(
                updated_rows = redaction.updated_rows,
                verified_event_generation = pre_proof.verified_event_generation,
                "projection-effect proof did not advance due to generation arithmetic overflow"
            );
            return Ok(redaction.updated_rows);
        };

        let now = self.observer_verification_timestamp(chrono::Utc::now())?;
        let updated = tx.execute(
            "UPDATE observer_sync_capability_verifications
             SET verified_event_generation = event_generation,
                 verified_at = ?1
             WHERE capability = ?2
               AND verified = 1
               AND verification_version = ?3
               AND event_log_epoch = ?4
               AND EXISTS (
                 SELECT 1 FROM runtime_metadata
                 WHERE key = 'event_log_epoch' AND value = ?4
               )
               AND event_generation = ?5
               AND verified_event_generation = ?6",
            rusqlite::params![
                now,
                EVENT_PROJECTION_EFFECT_COMPLETE,
                EVENT_PROJECTION_EFFECT_VERIFIER_VERSION,
                pre_proof.event_log_epoch,
                expected_generation,
                pre_proof.verified_event_generation,
            ],
        )?;
        if updated == 0 {
            tracing::debug!(
                updated_rows = redaction.updated_rows,
                expected_generation,
                verified_event_generation = pre_proof.verified_event_generation,
                "projection-effect proof did not advance after trusted audit redaction"
            );
        }
        Ok(redaction.updated_rows)
    }

    pub fn agent_event_recovery_window_on(
        &self,
        connection: &Connection,
        agent_id: Option<&str>,
    ) -> Result<AgentEventRecoveryWindow> {
        let scope_key = crate::sequences::audit_event_sequence_scope(agent_id);
        let mut statement = connection.prepare(
            "SELECT
                   (SELECT value FROM runtime_metadata WHERE key = 'event_log_epoch'),
                   COALESCE((
                     SELECT oldest_retained_seq FROM audit_event_retention_watermarks
                     WHERE scope_key = ?1
                   ), 0),
                   COALESCE((
                     SELECT last_value FROM runtime_sequences
                     WHERE domain = 'audit_event' AND scope_key = ?1
                   ), 0)",
        )?;
        let mut rows = statement.query([scope_key])?;
        let row = rows.next()?.context("event recovery metadata is absent")?;
        let epoch = row.get_ref(0)?.as_str()?;
        let oldest: i64 = row.get(1)?;
        let head: i64 = row.get(2)?;
        Ok(AgentEventRecoveryWindow {
            event_log_epoch: epoch.to_owned(),
            oldest_retained_seq: u64::try_from(oldest)
                .context("stored audit retention watermark is negative")?,
            event_head_seq: u64::try_from(head)
                .context("stored audit event sequence is negative")?,
        })
    }

    fn verification_success_detail(&self, detail: &impl serde::Serialize) -> Result<String> {
        Ok(serde_json::to_string(detail)?)
    }

    fn verification_error_detail(
        &self,
        error: &anyhow::Error,
        source: Option<&str>,
    ) -> Result<String> {
        struct ErrorText<'a>(&'a anyhow::Error);
        impl serde::Serialize for ErrorText<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(&format_args!("{:#}", self.0))
            }
        }
        #[derive(serde::Serialize)]
        struct Detail<'a> {
            error: ErrorText<'a>,
            #[serde(skip_serializing_if = "Option::is_none")]
            source: Option<&'a str>,
        }
        let detail = Detail {
            error: ErrorText(error),
            source,
        };
        Ok(serde_json::to_string(&detail)?)
    }

    /// Proves the roster read view is assemblable and sound for this database:
    /// every active candidate's identity and committed state payloads
    /// parse, latest-Brief timestamps parse, and event windows are ordered.
    /// A row that cannot assemble would fail a whole snapshot response, so the
    /// capability degrades instead.
    fn verify_roster_snapshot_view(&self, connection: &Connection) -> Result<bool> {
        for table in [
            "agent_identities",
            "agent_states",
            "queue_entries",
            "agent_lifecycle_attachment_records",
            "agent_supervisions",
            "agent_deletion_jobs",
            "work_items",
            "wait_conditions",
            "audit_events",
            "audit_event_retention_watermarks",
            "runtime_sequences",
            "briefs",
        ] {
            if !table_exists(connection, table)? {
                return Ok(false);
            }
        }
        let candidates = self.collect_roster_candidates(connection)?;
        let mut anchors = self.collect_selected_roster_anchors(
            connection,
            &candidates
                .iter()
                .map(|row| row.agent_id.as_str())
                .collect::<Vec<_>>(),
        )?;
        for row in candidates {
            let identity = serde_json::from_str::<AgentIdentityRecord>(&row.identity_json)
                .with_context(|| {
                    format!("unreadable roster identity payload for {}", row.agent_id)
                })?;
            anyhow::ensure!(
                identity.agent_id == row.agent_id
                    && (identity.status == holon_domain::AgentRegistryStatus::Active
                        || (identity.status == holon_domain::AgentRegistryStatus::Deleting
                            && row.deletion_since.is_some())),
                "roster identity scope differs for {}",
                row.agent_id
            );
            if let Some(state_json) = row.state_json.as_deref() {
                let state = serde_json::from_str::<holon_domain::AgentState>(state_json)
                    .with_context(|| {
                        format!("unreadable roster agent state payload for {}", row.agent_id)
                    })?;
                anyhow::ensure!(state.id == row.agent_id, "roster state scope differs");
            }
            for value in [row.state_updated_at, row.cleanup_since, row.deletion_since]
                .into_iter()
                .flatten()
            {
                chrono_datetime(&value)?;
            }
            let anchor = anchors
                .remove(&row.agent_id)
                .context("missing roster anchors")?;
            if let Some(brief) = anchor.latest_brief {
                chrono_datetime(&brief.created_at).with_context(|| {
                    format!("unreadable latest brief timestamp for {}", row.agent_id)
                })?;
            }
            anyhow::ensure!(
                anchor.event_head_seq.saturating_add(1) >= anchor.oldest_retained_seq,
                "roster event window for {} is inverted",
                row.agent_id
            );
        }
        Ok(true)
    }

    /// Proves the per-Agent projection snapshot read boundary is assemblable
    /// and sound for this database: every active public member's projection
    /// anchors parse (identity, committed state, current WorkItem, latest
    /// Brief) and event windows are ordered. A row that cannot assemble would
    /// fail a whole snapshot response, so the capability degrades instead.
    fn verify_projection_snapshot_view(&self, connection: &Connection) -> Result<bool> {
        for table in [
            "agent_identities",
            "agent_lifecycle_attachment_records",
            "agent_durability_records",
            "agent_states",
            "queue_entries",
            "audit_events",
            "audit_event_retention_watermarks",
            "runtime_sequences",
            "briefs",
            "work_items",
            "messages",
            "transcript_entries",
        ] {
            if !table_exists(connection, table)? {
                return Ok(false);
            }
        }
        // Keep metadata and roster SQL-shape validation even without members.
        // Only borrow IDs; do not copy the other roster anchors.
        self.read_metadata(connection, "runtime_id")?;
        self.read_metadata(connection, "event_log_epoch")?;
        self.read_metadata(connection, "visibility_policy_generation")?
            .parse::<u64>()
            .context("invalid visibility policy generation")?;
        let mut members = connection.prepare(AGENT_ROSTER_IDENTITIES_SQL)?;
        drop(connection.prepare(AGENT_ROSTER_LATEST_BRIEFS_SQL)?);
        drop(connection.prepare(AGENT_ROSTER_STATES_SQL)?);
        let mut members = members.query([])?;
        while let Some(member) = members.next()? {
            let agent_id = member.get_ref(0)?.as_str()?;
            let rows = self.collect_agent_projection_anchors(connection, agent_id)?;
            let Some(row) = rows.row else {
                // Membership cannot change between the two collects on one
                // connection; treat absence as a failed verification.
                anyhow::bail!(
                    "projection snapshot member {} disappeared inside one read view",
                    agent_id
                );
            };
            serde_json::from_str::<AgentIdentityRecord>(&row.identity_json).with_context(|| {
                format!(
                    "unreadable projection identity payload for {}",
                    row.agent_id
                )
            })?;
            if let Some(state_json) = row.agent_state_json.as_deref() {
                serde_json::from_str::<holon_domain::AgentState>(state_json).with_context(
                    || {
                        format!(
                            "unreadable projection agent state payload for {}",
                            row.agent_id
                        )
                    },
                )?;
            }
            if let Some(work_item) = row.current_work_item.as_ref() {
                parse_work_item_state(&work_item.state)
                    .with_context(|| format!("unreadable work item state for {}", row.agent_id))?;
                if let Some(plan_status) = work_item.plan_status.as_deref() {
                    parse_work_item_plan_status(plan_status).with_context(|| {
                        format!("unreadable work item plan status for {}", row.agent_id)
                    })?;
                }
                anyhow::ensure!(
                    work_item.revision >= 0,
                    "negative work item revision for {}",
                    row.agent_id
                );
                chrono_datetime(&work_item.updated_at).with_context(|| {
                    format!("unreadable work item timestamp for {}", row.agent_id)
                })?;
            }
            if let Some(brief) = row.latest_brief.as_ref() {
                chrono_datetime(&brief.created_at).with_context(|| {
                    format!("unreadable latest brief timestamp for {}", row.agent_id)
                })?;
            }
            anyhow::ensure!(
                row.event_head_seq.saturating_add(1) >= row.oldest_retained_seq,
                "projection event window for {} is inverted",
                row.agent_id
            );
        }
        Ok(true)
    }

    fn projection_text(&self, row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<String> {
        let value = row.get_ref(column)?;
        let text = value.as_str().map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(column, value.data_type(), Box::new(error))
        })?;
        Ok(text.to_owned())
    }

    fn projection_optional_text(
        &self,
        row: &rusqlite::Row<'_>,
        column: usize,
    ) -> rusqlite::Result<Option<String>> {
        if row.get_ref(column)? == rusqlite::types::ValueRef::Null {
            Ok(None)
        } else {
            self.projection_text(row, column).map(Some)
        }
    }

    fn work_item_anchor_row(
        &self,
        row: &rusqlite::Row<'_>,
    ) -> rusqlite::Result<AgentProjectionWorkItemRow> {
        Ok(AgentProjectionWorkItemRow {
            work_item_id: self.projection_text(row, 0)?,
            state: self.projection_text(row, 1)?,
            plan_status: self.projection_optional_text(row, 2)?,
            revision: row.get(3)?,
            updated_at: self.projection_text(row, 4)?,
        })
    }

    /// Proves every stored audit event classifies soundly under the registry
    /// classification used for the additive `projection_effect` field. Exact typed
    /// and recognizable legacy events are both soundly classified.
    /// Unsupported typed shapes cannot be inventoried by this binary, so
    /// `events.projection-effect.v1` stays unadvertised.
    fn verify_event_projection_effect_inventory(&self, connection: &Connection) -> Result<bool> {
        if !table_exists(connection, "audit_events")? {
            return Ok(false);
        }
        let mut statement = connection.prepare(
            "SELECT kind,
                    COALESCE(json_extract(data_json, '$.payload_schema'), ''),
                    COALESCE(json_extract(data_json, '$.payload_schema_version'), 0),
                    COALESCE(json_extract(data_json, '$.contract_version'), 1),
                    COUNT(*)
             FROM audit_events
             GROUP BY kind,
                      COALESCE(json_extract(data_json, '$.payload_schema'), ''),
                      COALESCE(json_extract(data_json, '$.payload_schema_version'), 0),
                      COALESCE(json_extract(data_json, '$.contract_version'), 1)",
        )?;
        let mut rows = statement.query([])?;
        let mut unclassified = Vec::new();
        while let Some(row) = rows.next()? {
            let kind = row.get_ref(0)?.as_str()?;
            let payload_schema = row.get_ref(1)?.as_str()?;
            let payload_schema_version = row.get::<_, i64>(2)?;
            let contract_version = row.get::<_, i64>(3)?;
            let count = row.get::<_, i64>(4)?;
            let classification = match (
                u32::try_from(contract_version),
                u32::try_from(payload_schema_version),
            ) {
                (Ok(contract_version), Ok(payload_schema_version)) => {
                    holon_domain::runtime_event::classify_projection_effect(
                        kind,
                        contract_version,
                        payload_schema,
                        payload_schema_version,
                    )
                }
                _ => holon_domain::runtime_event::ProjectionEffectClassification::Unsupported(
                    holon_domain::runtime_event::UnsupportedProjectionEvent::InvalidMetadata,
                ),
            };
            if let holon_domain::runtime_event::ProjectionEffectClassification::Unsupported(
                reason,
            ) = classification
            {
                unclassified.push(self.inventory_diagnostic(format_args!(
                    "{kind}@{payload_schema}v{payload_schema_version}/cv{contract_version}\
                     /reason={reason:?}/count={count}"
                ))?);
            }
        }
        if unclassified.is_empty() {
            return Ok(true);
        }
        // Logged, not failed: the capability degrades, startup does not.
        tracing::warn!(
            unclassified = %InventoryDiagnostics(&unclassified),
            "audit events outside the projection-effect inventory"
        );
        Ok(false)
    }

    fn inventory_diagnostic(&self, arguments: std::fmt::Arguments<'_>) -> Result<String> {
        Ok(std::fmt::format(arguments))
    }

    fn observer_verification_timestamp(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<String> {
        Ok(now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    }

    /// Proves the creation guard is wired into the registry write path: an
    /// Active identity write for a retired reservation must be rejected, while
    /// re-asserting the tombstone stays legal. Runs inside a transaction that is
    /// always rolled back.
    fn probe_reservation_enforcement(&self, connection: &mut Connection) -> Result<bool> {
        let transaction = connection.transaction()?;
        let probe_id = "__observer_sync_reservation_probe__";
        let now = self.observer_verification_timestamp(chrono::Utc::now())?;
        transaction.execute(
            "INSERT INTO agent_identity_reservations (agent_id, reservation_state, reserved_at, retired_at, source)
             VALUES (?1, 'retired', ?2, NULL, 'verification_probe')",
            rusqlite::params![probe_id, now],
        )?;
        let mut probe = AgentIdentityRecord::new(
            probe_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        let availability_write = (self.write_probe_identity)(&transaction, &probe);
        let rejected_availability_write = availability_write.is_err();
        probe.status = AgentRegistryStatus::Deleted;
        let tombstone_write = (self.write_probe_identity)(&transaction, &probe);
        let accepted_tombstone_write = tombstone_write.is_ok();
        transaction.rollback()?;
        Ok(rejected_availability_write && accepted_tombstone_write)
    }

    fn count_agent_state_identity_mismatches(&self, connection: &Connection) -> Result<u64> {
        let mut statement =
            connection.prepare("SELECT agent_id, payload_json FROM agent_states")?;
        let mut rows = statement.query([])?;
        let mut mismatches = 0u64;
        while let Some(row) = rows.next()? {
            let row_agent_id = row.get_ref(0)?.as_str()?;
            let payload_json = row.get_ref(1)?.as_str()?;
            let payload = serde_json::from_str::<serde_json::Value>(payload_json).ok();
            let payload_agent_id = payload
                .as_ref()
                .and_then(|payload| payload.get("id"))
                .and_then(serde_json::Value::as_str);
            if payload_agent_id != Some(row_agent_id) {
                mismatches += 1;
            }
        }
        Ok(mismatches)
    }

    fn read_metadata(&self, connection: &Connection, key: &str) -> Result<String> {
        let mut statement =
            connection.prepare("SELECT value FROM runtime_metadata WHERE key = ?1")?;
        let mut rows = statement.query([key])?;
        let row = rows
            .next()?
            .ok_or_else(|| anyhow::anyhow!("runtime metadata key {key} is missing"))?;
        let value = row.get_ref(0)?.as_str()?;
        Ok(value.to_owned())
    }
}

#[cfg(test)]
mod tests;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod test_support;
