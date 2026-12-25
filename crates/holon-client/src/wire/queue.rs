//! Wire types for the pending-queue management API (#5859).
//!
//! These views are diagnostic metadata derived from queue state; they never
//! grant authority and never expose message bodies.

use holon_domain::Priority;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Filters for `GET /agents/{agent_id}/queue/messages`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QueueMessagesQuery {
    /// Restrict to one pending priority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// Restrict to one origin kind (operator, channel, webhook, timer, task,
    /// system, callback, app).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_kind: Option<String>,
    /// Restrict to messages created before or at this RFC 3339 timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_before: Option<String>,
    /// Offset-based pagination cursor into the current dispatch-ordered
    /// snapshot. The page is a diagnostic view, not a stable log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u16>,
}

impl QueueMessagesQuery {
    pub fn cursor_offset(&self) -> Result<Option<u64>, &'static str> {
        self.cursor
            .as_deref()
            .map(|cursor| cursor.parse().map_err(|_| "invalid queue messages cursor"))
            .transpose()
    }
}

/// One pending queue entry in dispatch order, metadata only.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct QueueMessageSummary {
    pub message_id: String,
    pub priority: Priority,
    pub status: String,
    pub kind: Option<String>,
    pub origin_kind: Option<String>,
    pub authority_class: Option<String>,
    pub delivery_surface: Option<String>,
    pub work_item_id: Option<String>,
    pub task_id: Option<String>,
    pub created_at: String,
    pub enqueued_at: Option<String>,
    /// Milliseconds the entry has been pending, computed at read time.
    pub waiting_ms: u64,
    /// Zero-based position within the entry's own priority class, in
    /// dispatch order.
    pub position_in_priority: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct QueueMessagesPage {
    pub agent_id: String,
    pub total: u64,
    pub entries: Vec<QueueMessageSummary>,
    pub next_cursor: Option<String>,
}

/// Extended diagnostics for one pending (or just-acted-on) queue message.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct QueueMessageInspection {
    #[serde(flatten)]
    pub entry: QueueMessageSummary,
    /// Durable dispatch-order hint (message_seq), when materialized.
    pub message_seq: Option<i64>,
    /// Actions the runtime currently supports for this entry.
    pub available_actions: Vec<QueueMessageAction>,
    /// Pending safe-point injection request, when one exists.
    pub injection_request: Option<QueueInjectionStatus>,
    /// Human-oriented blocking explanations derived from queue state.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueueMessageAction {
    Promote,
    Inject,
    Discard,
}

/// Injection request state. `received` means the message was attached to the
/// target turn; the request is consumed exactly once by queue admission.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct QueueInjectionStatus {
    pub turn_id: String,
    pub requested_at: String,
    pub state: QueueInjectionState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueueInjectionState {
    Requested,
    Received,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PromoteQueueMessageRequest {
    /// Optional safety confirmation. Promotion is idempotent and always
    /// re-evaluates ordering, so confirmation is accepted but not required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PromoteQueueMessageResponse {
    pub agent_id: String,
    pub message_id: String,
    /// False when the entry was already the head of the `next` class.
    pub promoted: bool,
    pub previous_priority: Option<Priority>,
    /// True when the entry sits at the dispatch head and the next
    /// scheduling pass should admit it, absent other blockers.
    pub at_head: bool,
    /// The message remains queued; actual admission still depends on
    /// scheduler state and dependency readiness.
    pub still_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InjectQueueMessageRequest {
    /// Optional expected target turn. When provided and different from the
    /// currently open turn, the request is rejected instead of retargeting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_turn_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InjectQueueMessageResponse {
    pub agent_id: String,
    pub message_id: String,
    pub turn_id: String,
    pub state: QueueInjectionState,
    /// True when this call recorded the first request for the current turn.
    pub first_request: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiscardQueueMessageRequest {
    /// Required explicit reason recorded in the audit trail.
    pub reason: String,
    /// Safety confirmation: must be true to discard operator-submitted input.
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiscardQueueMessageResponse {
    pub agent_id: String,
    pub message_id: String,
    /// `withdrawn` for operator input (body deleted), `dropped` otherwise.
    pub status: String,
    pub discarded_at: String,
    /// False for idempotent retries that found the terminal marker.
    pub first_discard: bool,
    pub reason: String,
}

/// Machine-readable rejection for promote/inject/discard requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueueMessageActionRejection {
    /// Stable rejection code, e.g. `already_claimed`, `timer_wake`,
    /// `task_result_barrier`, `recovery_barrier`, `no_active_turn`,
    /// `turn_changed`, `not_injectable`, `interject_not_promotable`,
    /// `confirm_required`.
    pub code: String,
    pub message: String,
}
