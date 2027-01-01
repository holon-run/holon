use chrono::{DateTime, TimeDelta, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

pub type Result<T> = std::result::Result<T, InboxError>;

#[derive(Debug)]
pub enum InboxError {
    Storage(rusqlite::Error),
    Invalid(&'static str),
    BindingNotFound,
    EntryNotFound,
    WaitNotFound,
    ScopeMismatch,
    StaleGeneration {
        expected: u64,
        supplied: u64,
    },
    BindingInactive(BindingStatus),
    ExternalIdConflict {
        first: EntryRef,
    },
    BatchExternalIdConflict,
    Backpressure(Backpressure),
    GapDetected {
        retained_floor_position: u64,
    },
    PositionBeyondHead {
        head_position: u64,
    },
    InvalidWaitTransition(WaitStatus),
    StreamNotFound,
    PendingDeliveryNotFound,
    SourceStreamConflict(&'static str),
    StaleStreamGeneration {
        expected: u64,
        supplied: u64,
    },
    StaleStreamLease,
    StaleStreamCursor,
    StaleStreamSequence {
        expected: u64,
        supplied: u64,
    },
    SourceBackpressure(crate::SourceBackpressure),
    OutOfOrderPendingDelivery {
        expected_source_seq: u64,
        supplied_source_seq: u64,
    },
}

impl fmt::Display for InboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(e) => write!(f, "inbox storage: {e}"),
            Self::Invalid(e) => f.write_str(e),
            Self::BindingNotFound => f.write_str("binding not found"),
            Self::EntryNotFound => f.write_str("entry not found in owner inbox"),
            Self::WaitNotFound => f.write_str("wait claim not found"),
            Self::ScopeMismatch => f.write_str("inbox scope mismatch"),
            Self::StaleGeneration { expected, supplied } => {
                write!(
                    f,
                    "stale binding generation {supplied} (current: {expected})"
                )
            }
            Self::BindingInactive(status) => write!(f, "binding is not active ({status:?})"),
            Self::ExternalIdConflict { .. } => f.write_str("external event ID payload conflict"),
            Self::BatchExternalIdConflict => {
                f.write_str("conflicting payloads for one external event ID in a rejected page")
            }
            Self::Backpressure(limit) => write!(f, "inbox backpressure: {limit:?}"),
            Self::GapDetected {
                retained_floor_position,
            } => {
                write!(
                    f,
                    "inbox cursor precedes retained floor {retained_floor_position}"
                )
            }
            Self::PositionBeyondHead { head_position } => {
                write!(f, "inbox position exceeds head {head_position}")
            }
            Self::InvalidWaitTransition(status) => {
                write!(f, "invalid wait transition from {status:?}")
            }
            Self::StreamNotFound => f.write_str("source stream not found"),
            Self::PendingDeliveryNotFound => f.write_str("pending source delivery not found"),
            Self::SourceStreamConflict(reason) => write!(f, "source stream conflict: {reason}"),
            Self::StaleStreamGeneration { expected, supplied } => {
                write!(
                    f,
                    "stale stream generation {supplied} (current: {expected})"
                )
            }
            Self::StaleStreamLease => f.write_str("stale stream lease token"),
            Self::StaleStreamCursor => f.write_str("stale stream cursor"),
            Self::StaleStreamSequence { expected, supplied } => {
                write!(f, "stale stream sequence {supplied} (current: {expected})")
            }
            Self::SourceBackpressure(limit) => write!(f, "source stream backpressure: {limit:?}"),
            Self::OutOfOrderPendingDelivery {
                expected_source_seq,
                supplied_source_seq,
            } => {
                write!(
                    f,
                    "out-of-order pending delivery seq {supplied_source_seq} (expected: {expected_source_seq})"
                )
            }
        }
    }
}

impl std::error::Error for InboxError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for InboxError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backpressure {
    PayloadBytes,
    UnreadCount,
    UnreadBytes,
}

#[derive(Debug, Clone)]
pub struct InboxConfig {
    pub max_payload_bytes: u64,
    pub max_unread_count: u64,
    pub max_unread_bytes: u64,
    pub dedup_tombstone_ttl: TimeDelta,
    pub default_page_limit: u64,
    pub max_page_limit: u64,
    pub max_pending_deliveries_per_stream: u64,
    pub max_pending_payload_bytes_per_stream: u64,
    pub source_dedup_tombstone_ttl: TimeDelta,
    pub max_source_dedup_entries_per_stream: u64,
}

impl Default for InboxConfig {
    fn default() -> Self {
        Self {
            max_payload_bytes: 512 * 1024,
            max_unread_count: 10_000,
            max_unread_bytes: 64 * 1024 * 1024,
            dedup_tombstone_ttl: TimeDelta::days(7),
            default_page_limit: 50,
            max_page_limit: 200,
            max_pending_deliveries_per_stream: 2048,
            max_pending_payload_bytes_per_stream: 32 * 1024 * 1024,
            source_dedup_tombstone_ttl: TimeDelta::days(7),
            max_source_dedup_entries_per_stream: 50_000,
        }
    }
}

macro_rules! sql_enum {
    ($name:ident { $($variant:ident => $stored:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        pub enum $name { $(#[serde(rename = $stored)] $variant),+ }

        impl $name {
            pub(crate) fn sql(self) -> &'static str {
                match self { $(Self::$variant => $stored),+ }
            }

            pub(crate) fn read(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Self> {
                crate::parse_column(row, index, |s| match s {
                    $($stored => Ok(Self::$variant)),+,
                    _ => Err(concat!("unknown persisted ", stringify!($name)).into()),
                })
            }
        }
    };
}

sql_enum!(BindingKind {
    ExternalTrigger => "external_trigger",
    McpSubscription => "mcp_subscription",
    Webhook => "webhook",
});
sql_enum!(BindingStatus {
    Opening => "opening",
    Active => "active",
    Paused => "paused",
    Revoked => "revoked",
    Degraded => "degraded",
});
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BindingStopReason {
    RetiredOnTerminal,
    Expired,
    AuthorizationRevoked,
    Revoked,
}

impl BindingStopReason {
    pub(crate) fn sql(self) -> &'static str {
        match self {
            Self::RetiredOnTerminal => "retired_on_terminal",
            Self::Expired => "expired",
            Self::AuthorizationRevoked => "authorization_revoked",
            Self::Revoked => "revoked",
        }
    }

    pub(crate) fn from_sql(value: &str) -> Option<Self> {
        match value {
            "retired_on_terminal" => Some(Self::RetiredOnTerminal),
            "expired" => Some(Self::Expired),
            "authorization_revoked" => Some(Self::AuthorizationRevoked),
            "revoked" => Some(Self::Revoked),
            _ => None,
        }
    }
}
sql_enum!(NotifyPolicy { Coalesced => "coalesced", Quiet => "quiet" });

/// Typed worker evidence for the current degraded generation. Old or
/// unclassified failures have no evidence; `last_error` is not a fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpSubscriptionFailureKind {
    CursorExpired,
    /// Same diagnosis, but the worker cannot establish a fresh baseline.
    CursorExpiredStopped,
    InvalidConfiguration,
    CredentialsUnavailable,
    TemporaryNetworkFailure,
    UpstreamConflict,
}

impl McpSubscriptionFailureKind {
    pub(crate) fn sql(self) -> &'static str {
        match self {
            Self::CursorExpired => "cursor_expired",
            Self::CursorExpiredStopped => "cursor_expired_stopped",
            Self::InvalidConfiguration => "invalid_configuration",
            Self::CredentialsUnavailable => "credentials_unavailable",
            Self::TemporaryNetworkFailure => "temporary_network_failure",
            Self::UpstreamConflict => "upstream_conflict",
        }
    }

    pub(crate) fn from_sql(value: &str) -> Option<Self> {
        match value {
            "cursor_expired" => Some(Self::CursorExpired),
            "cursor_expired_stopped" => Some(Self::CursorExpiredStopped),
            "invalid_configuration" => Some(Self::InvalidConfiguration),
            "credentials_unavailable" => Some(Self::CredentialsUnavailable),
            "temporary_network_failure" => Some(Self::TemporaryNetworkFailure),
            "upstream_conflict" => Some(Self::UpstreamConflict),
            _ => None,
        }
    }
}

/// Internal owner-scoped read projection. Config parsing is left to the
/// diagnostic caller so an invalid config cannot abort the rest of the list.
pub struct McpSubscriptionDiagnosticRow {
    pub binding_id: String,
    pub generation: u64,
    pub status: BindingStatus,
    pub stop_reason: Option<BindingStopReason>,
    pub config_json: Option<String>,
    pub has_checkpoint: bool,
    pub gap_detected: bool,
    pub failure_kind: Option<McpSubscriptionFailureKind>,
}

sql_enum!(WakeClass {
    Immediate => "immediate",
    Windowed => "windowed",
    RecordOnly => "record_only",
});
sql_enum!(WaitStatus {
    Armed => "armed",
    MatchedPending => "matched_pending",
    Admitted => "admitted",
    Cancelled => "cancelled",
});

#[derive(Debug, Clone, PartialEq)]
pub struct BindingSpec {
    pub binding_id: String,
    pub owner_agent_id: String,
    pub kind: BindingKind,
    pub notify_policy: NotifyPolicy,
    pub quiet_window_ms: u64,
    pub max_hold_ms: u64,
    pub status: BindingStatus,
    pub config: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InboxBinding {
    pub spec: BindingSpec,
    pub generation: u64,
    pub stop_reason: Option<BindingStopReason>,
    pub remote_checkpoint: Option<String>,
    pub gap_detected: bool,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Caller-supplied policy and filters for `ensure_webhook_binding`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookOptions {
    pub notify_policy: NotifyPolicy,
    pub quiet_window_ms: u64,
    pub max_hold_ms: u64,
    pub filters: Option<crate::BindingFilters>,
}

impl Default for WebhookOptions {
    fn default() -> Self {
        Self {
            notify_policy: NotifyPolicy::Coalesced,
            quiet_window_ms: 0,
            max_hold_ms: 0,
            filters: None,
        }
    }
}

/// Result of an idempotent webhook binding ensure: the live binding and the
/// full capability token. Only `ensure` and `rotate` ever expose the token.
#[derive(Debug, Clone, PartialEq)]
pub struct WebhookEnsureOutcome {
    pub binding: InboxBinding,
    pub webhook_name: String,
    pub token: String,
    pub rotated: bool,
}

/// Sanitized webhook binding listing; never carries the token secret.
#[derive(Debug, Clone, PartialEq)]
pub struct WebhookBindingSummary {
    pub binding_id: String,
    pub owner_agent_id: String,
    pub webhook_name: String,
    pub generation: u64,
    pub status: BindingStatus,
    pub notify_policy: NotifyPolicy,
    pub quiet_window_ms: u64,
    pub max_hold_ms: u64,
    pub token_fingerprint: String,
    pub filters: Option<crate::BindingFilters>,
    pub gap_detected: bool,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// An active webhook binding resolved from an inbound capability token.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedWebhook {
    pub binding: InboxBinding,
    pub webhook_name: String,
}

/// Caller-supplied options for `ensure_mcp_subscription_binding`.
#[derive(Debug, Clone, PartialEq)]
pub struct McpSubscriptionOptions {
    pub notify_policy: NotifyPolicy,
    pub quiet_window_ms: u64,
    pub max_hold_ms: u64,
    pub config: Value,
}

/// Result of an idempotent MCP subscription binding ensure.
#[derive(Debug, Clone, PartialEq)]
pub struct McpSubscriptionEnsureOutcome {
    pub binding: InboxBinding,
    pub start_position: u64,
    pub created: bool,
}

/// Fence supplied by an authorized caller when operating on a binding.
#[derive(Debug, Clone, Copy)]
pub struct BindingScope<'a> {
    pub owner_agent_id: &'a str,
    pub binding_id: &'a str,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct IncomingEvent<'a> {
    pub external_event_id: Option<&'a str>,
    pub business_keys: crate::BusinessKeys<'a>,
    pub source: &'a str,
    pub event_name: &'a str,
    pub subject: Option<&'a str>,
    pub group_key: Option<&'a str>,
    pub wake_class: WakeClass,
    pub summary: &'a str,
    pub provenance: &'a Value,
    pub occurred_at: DateTime<Utc>,
    pub payload: Option<IncomingPayload<'a>>,
}

#[derive(Debug, Clone, Copy)]
pub struct IncomingPayload<'a> {
    pub content_type: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BatchProgress<'a> {
    /// `None` leaves the checkpoint unchanged; a generation bump clears it.
    pub remote_checkpoint: Option<&'a str>,
    pub gap_detected: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntryRef {
    pub entry_id: String,
    pub position: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Receipt {
    /// Binding reception rules did not accept the event.
    Filtered,
    Inserted(EntryRef),
    Duplicate(EntryRef),
    CoalescedPing(EntryRef),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InboxEntry {
    pub owner_agent_id: String,
    pub entry: EntryRef,
    pub binding_id: String,
    pub binding_generation: u64,
    pub external_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_key: Option<String>,
    pub source: String,
    pub event_name: String,
    pub subject: Option<String>,
    pub group_key: Option<String>,
    pub wake_class: WakeClass,
    pub summary: String,
    pub payload_size: u64,
    pub provenance: Value,
    pub occurred_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
    pub acked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxPayload {
    pub content_type: String,
    pub payload_sha256: String,
    pub bytes: Vec<u8>,
}

impl InboxPayload {
    pub fn parse_json(content_type: &str, bytes: &[u8]) -> Option<Value> {
        let media_type = content_type.split(';').next()?.trim().to_ascii_lowercase();
        if media_type == "application/json" || media_type.ends_with("+json") {
            serde_json::from_slice(bytes).ok()
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryDetail {
    #[serde(default)]
    pub acked_count: usize,
    pub metadata: InboxEntry,
    pub payload: Option<InboxPayload>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ReadQuery<'a> {
    /// Exclusive cursor. `None` starts at the agent's current `retained_floor_position`.
    pub after_position: Option<u64>,
    pub binding_id: Option<&'a str>,
    pub group_key: Option<&'a str>,
    pub group_by_key: bool,
    pub include_acked: bool,
    pub include_payload: bool,
    /// Acknowledge the exact entries returned, not a position prefix.
    pub ack: bool,
    pub limit: Option<u64>,
    pub ack_through: Option<u64>,
}

/// A summary of entries in one bounded page only; the same group may recur
/// on a later page. `latest` is the metadata for `last_position`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EntrySummary {
    pub first_position: u64,
    pub last_position: u64,
    pub count: u64,
    pub latest: InboxEntry,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_payload: Option<InlinePayload>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InlinePayload {
    pub content_type: String,
    pub payload_size: u64,
    pub payload_sha256: String,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_json: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReadPage {
    #[serde(default)]
    pub acked_count: usize,
    pub entries: Vec<EntrySummary>,
    pub last_position: Option<u64>,
    pub next_after_position: u64,
    pub has_more: bool,
}

pub const DEFAULT_CONTEXT_LIMIT: u64 = 10;
pub const MAX_CONTEXT_LIMIT: u64 = 50;

/// MCP ingress historically caps these keys; a key at that cap may be a prefix.
pub const MCP_GROUP_KEY_MAX_CHARS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextBoundary {
    /// There is another matching retained entry beyond this side of the window.
    More,
    /// The end of the recorded scope, not necessarily of the upstream conversation.
    NaturalEnd,
    /// A pruned owner prefix was reached. It may or may not have contained matches.
    RetentionTruncated,
    /// The key or binding history does not support a completeness claim.
    Uncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextScope {
    SameConversation,
    AnchorOnlyNoReliableKey,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContextWindow {
    pub anchor_position: u64,
    pub scope: ContextScope,
    /// Entry metadata in ascending position order, including the anchor once.
    pub entries: Vec<InboxEntry>,
    pub before: ContextBoundary,
    pub after: ContextBoundary,
    /// Highest position pruned for this owner, or zero. Applies even when `before` is `more`.
    pub retained_floor_position: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BusinessKeyPage {
    pub entries: Vec<InboxEntry>,
    pub next_after_position: u64,
    pub has_more: bool,
    /// Earlier deliveries can have been pruned; a miss is not durable proof
    /// that an event was never delivered or processed.
    pub retained_floor_position: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentStatus {
    pub head_position: u64,
    /// Highest position in the contiguous pruned prefix; zero if none.
    pub retained_floor_position: u64,
    pub eligible_wake_position: u64,
    pub discharged_position: u64,
    pub wake_window_started_at: Option<DateTime<Utc>>,
    pub wake_hold_until: Option<DateTime<Utc>>,
    pub wake_attempts: u64,
    pub next_wake_retry_at: Option<DateTime<Utc>>,
    pub last_wake_error: Option<String>,
    pub unread_count: u64,
    pub unread_bytes: u64,
    pub oldest_unread_at: Option<DateTime<Utc>>,
    pub bindings: Vec<BindingHealth>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BindingHealth {
    pub binding_id: String,
    pub kind: BindingKind,
    pub generation: u64,
    pub status: BindingStatus,
    #[serde(default)]
    pub stop_reason: Option<BindingStopReason>,
    pub gap_detected: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueWake {
    pub owner_agent_id: String,
    pub instance: String,
    pub after_position: u64,
    pub eligible_wake_position: u64,
    pub through_position: u64,
}

/// An unprovable pre-v6 candidate cannot independently authorize a wake.
#[derive(Debug)]
pub enum WakeRefresh<T> {
    Ready(T),
    Stale,
    LegacyUnproven { first_position: u64 },
}

/// Generation and owner fence for a runtime wait lifecycle operation.
#[derive(Debug, Clone, Copy)]
pub struct WaitKey<'a> {
    pub owner_agent_id: &'a str,
    pub wait_id: &'a str,
    pub wait_generation: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct ArmWait<'a> {
    pub binding: BindingScope<'a>,
    pub wait_id: &'a str,
    pub wait_generation: u64,
    pub work_item_id: Option<&'a str>,
    pub after_position: u64,
    pub subject: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitClaim {
    pub wait_id: String,
    pub wait_generation: u64,
    pub owner_agent_id: String,
    pub work_item_id: Option<String>,
    pub binding_id: String,
    pub binding_generation: u64,
    pub after_position: u64,
    pub subject: Option<String>,
    pub matched: Option<EntryRef>,
    pub admission_status: WaitStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneResult {
    pub entries_deleted: usize,
    pub tombstones_deleted: usize,
    pub floors_advanced: usize,
    pub source_dedup_deleted: usize,
}
