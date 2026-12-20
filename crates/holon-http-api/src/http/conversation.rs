//! Bounded conversation snapshot reads and projected change streaming.

use super::*;
use crate::domain::conversation::{
    ConversationActivity, ConversationChange, ConversationShadowDiagnostics,
    ConversationTurnSummary, DetailCoverage, PendingInput, CONVERSATION_QUERY_VERSION,
    CONVERSATION_SCHEMA_VERSION,
};
use crate::runtime_db::conversation::{
    ConversationChangeBatch, ConversationIdentity, ConversationReadError, ConversationResetReason,
    ConversationSnapshot, MAX_CONVERSATION_CHANGE_ACTIVITIES, MAX_CONVERSATION_CHANGE_EVENTS,
};

pub(crate) const CONVERSATION_SUMMARY_DEFAULT_LIMIT: usize = 30;
pub(crate) const CONVERSATION_ACTIVITY_DEFAULT_LIMIT: usize = 50;
pub const CONVERSATION_SHADOW_DEFAULT_LIMIT: usize = 30;
pub(crate) const CONVERSATION_TURN_MAX_SERIALIZED_BYTES: usize = 64 * 1024;
pub(crate) const CONVERSATION_ACTIVITY_ITEM_MAX_SERIALIZED_BYTES: usize = 256 * 1024;
pub(crate) const CONVERSATION_SUMMARY_MAX_SERIALIZED_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const CONVERSATION_ACTIVITY_MAX_SERIALIZED_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const CONVERSATION_READ_TIMEOUT: Duration = Duration::from_secs(10);
const CONVERSATION_STREAM_QUEUE_CAPACITY: usize = 32;
const CONVERSATION_STREAM_SEND_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn identity_changed() -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::CONFLICT,
        HttpErrorEnvelope::new(
            "conversation_identity_changed",
            "The conversation agent identity is no longer available.",
        )
        .retryable(false),
    )
}

pub(crate) fn request_incarnation(
    headers: &HeaderMap,
) -> Result<Option<u64>, (StatusCode, Json<Value>)> {
    headers
        .get("x-holon-expected-incarnation")
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|value| *value > 0)
                .ok_or_else(identity_changed)
        })
        .transpose()
}

/// Admission is against the identity captured with the data, never a second read.
pub(crate) fn bind_response(
    request: &HeaderMap,
    identity: &ConversationIdentity,
    mut response: AxumResponse,
) -> AxumResponse {
    if let Some(expected) = request.get("x-holon-expected-incarnation") {
        if expected
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            != Some(identity.agent_incarnation)
        {
            return identity_changed().into_response();
        }
    }
    let Ok(agent_id) = HeaderValue::from_str(&identity.agent_id) else {
        return identity_changed().into_response();
    };
    response.headers_mut().insert("x-holon-agent-id", agent_id);
    response.headers_mut().insert(
        "x-holon-agent-incarnation",
        HeaderValue::from(identity.agent_incarnation),
    );
    response
}

#[derive(Debug, Clone)]
pub(crate) struct ConversationReadLimits {
    pub max_turn_serialized_bytes: usize,
    pub max_activity_item_serialized_bytes: usize,
    pub max_summary_serialized_bytes: usize,
    pub max_activity_serialized_bytes: usize,
    pub timeout: Duration,
}

impl Default for ConversationReadLimits {
    fn default() -> Self {
        Self {
            max_turn_serialized_bytes: CONVERSATION_TURN_MAX_SERIALIZED_BYTES,
            max_activity_item_serialized_bytes: CONVERSATION_ACTIVITY_ITEM_MAX_SERIALIZED_BYTES,
            max_summary_serialized_bytes: CONVERSATION_SUMMARY_MAX_SERIALIZED_BYTES,
            max_activity_serialized_bytes: CONVERSATION_ACTIVITY_MAX_SERIALIZED_BYTES,
            timeout: CONVERSATION_READ_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationReadQuery {
    pub limit: Option<usize>,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationLocateRequest {
    pub source_ref: String,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConversationLocateResponse {
    pub schema_version: u32,
    pub query_version: u32,
    pub agent_id: String,
    pub status: String,
    pub source_ref: String,
    pub target: Option<crate::runtime_db::conversation::ConversationLocateTarget>,
    pub reason: Option<String>,
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_scope_id: String,
    pub window: Option<ConversationSummaryResponse>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(crate) struct ConversationHistoryCoverage {
    pub first_turn_key: Option<crate::domain::conversation::TurnKey>,
    pub last_turn_key: Option<crate::domain::conversation::TurnKey>,
    pub membership_upper_bound: Option<crate::domain::conversation::TurnKey>,
    pub has_older: bool,
    pub has_newer: bool,
    pub reaches_oldest: bool,
    pub reaches_latest: bool,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConversationStreamQuery {
    pub after: Option<String>,
    pub limit: Option<usize>,
    pub activity_limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationShadowQuery {
    pub turn_limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConversationSummaryResponse {
    pub schema_version: u32,
    pub query_version: u32,
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_scope_id: String,
    pub snapshot_through_seq: u64,
    pub event_head_seq: u64,
    pub oldest_retained_seq: u64,
    pub snapshot_cursor: String,
    pub turns: Vec<ConversationTurnSummary>,
    pub active_turns: Vec<ConversationTurnSummary>,
    pub pending_inputs: Vec<PendingInput>,
    pub next_before_cursor: Option<String>,
    pub next_after_cursor: Option<String>,
    pub(crate) coverage: ConversationHistoryCoverage,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConversationActivityResponse {
    pub schema_version: u32,
    pub query_version: u32,
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_scope_id: String,
    pub snapshot_through_seq: u64,
    pub event_head_seq: u64,
    pub oldest_retained_seq: u64,
    pub snapshot_cursor: String,
    pub turn: ConversationTurnSummary,
    pub detail_revision: u64,
    pub activities: Vec<ConversationActivity>,
    pub coverage: DetailCoverage,
    pub next_before_cursor: Option<String>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConversationStreamMessage {
    BatchBegin {
        batch_id: String,
        schema_version: u32,
        query_version: u32,
        runtime_id: String,
        event_log_epoch: String,
        visibility_scope_id: String,
        from_seq: u64,
        through_seq: u64,
    },
    OperatorUpsert {
        input: PendingInput,
    },
    OperatorRemove {
        message_id: String,
        revision: u64,
    },
    TurnSummaryUpsert {
        turn: ConversationTurnSummary,
    },
    ActivityUpsert {
        turn_id: String,
        activity: ConversationActivity,
    },
    DetailInvalidated {
        turn_id: String,
        detail_revision: u64,
    },
    Checkpoint {
        batch_id: String,
        event_log_epoch: String,
        visibility_scope_id: String,
        through_seq: u64,
        checkpoint: String,
    },
    ResetRequired {
        reason: ConversationStreamResetReason,
        oldest_retained_seq: Option<u64>,
        event_head_seq: Option<u64>,
        hint: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationStreamResetReason {
    RetentionExpired,
    CursorAhead,
    ReplayLimitExceeded,
    SchemaVersionMismatch,
    QueryVersionMismatch,
    EventLogEpochMismatch,
    CursorRejected,
    AgentNotFound,
    AgentIdentityChanged,
    StreamRecoveryFailed,
    SlowConsumer,
}

impl ConversationStreamMessage {
    fn event_name(&self) -> &'static str {
        match self {
            Self::BatchBegin { .. } => "batch_begin",
            Self::OperatorUpsert { .. } => "operator_upsert",
            Self::OperatorRemove { .. } => "operator_remove",
            Self::TurnSummaryUpsert { .. } => "turn_summary_upsert",
            Self::ActivityUpsert { .. } => "activity_upsert",
            Self::DetailInvalidated { .. } => "detail_invalidated",
            Self::Checkpoint { .. } => "checkpoint",
            Self::ResetRequired { .. } => "reset_required",
        }
    }
}

#[derive(Debug)]
enum BoundedBlockingReadError {
    Timeout,
    Join(tokio::task::JoinError),
}

async fn bounded_blocking_read<T, F>(
    timeout: Duration,
    read: F,
) -> std::result::Result<T, BoundedBlockingReadError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    match tokio::time::timeout(timeout, tokio::task::spawn_blocking(read)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(BoundedBlockingReadError::Join(error)),
        Err(_) => Err(BoundedBlockingReadError::Timeout),
    }
}

pub async fn stream(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ConversationStreamQuery>,
) -> AxumResponse {
    if let Err(error) = authorize_remote_access(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let expected_incarnation = match request_incarnation(&headers) {
        Ok(expected) => expected,
        Err(error) => return error.into_response(),
    };
    let header_cursor = match headers.get("last-event-id") {
        Some(value) => match value.to_str() {
            Ok(value) if !value.is_empty() => Some(value.to_string()),
            Ok(_) => None,
            Err(_) => {
                crate::diagnostics::record_conversation_cursor_failure();
                return http_error(
                    StatusCode::BAD_REQUEST,
                    HttpErrorEnvelope::new(
                        "conversation_cursor_malformed",
                        "Last-Event-ID is not valid UTF-8",
                    ),
                )
                .into_response();
            }
        },
        None => None,
    };
    let after = header_cursor.or(query.after);
    let event_limit = query.limit.unwrap_or(MAX_CONVERSATION_CHANGE_EVENTS);
    let activity_limit = query
        .activity_limit
        .unwrap_or(MAX_CONVERSATION_CHANGE_ACTIVITIES);
    let (scope_principal, scope_entitlement) =
        match observer_sync::observer_principal_and_entitlement(&headers, &state) {
            Ok(authority) => authority,
            Err(error) => return authentication_error_response(error).into_response(),
        };
    let host = state.host.clone();
    let mut live_rx = host.subscribe_events();
    let initial_agent_id = agent_id.clone();
    let initial_after = after.clone();
    let initial_principal = scope_principal.clone();
    let read_timeout = state.conversation_read_limits.timeout;
    let recovery_started_at = std::time::Instant::now();
    let initial = match bounded_blocking_read(read_timeout, move || {
        host.runtime_db()
            .conversation()
            .with_expected_incarnation(expected_incarnation)
            .change_batch(
                &initial_agent_id,
                initial_after.as_deref(),
                event_limit,
                activity_limit,
                &initial_principal,
                scope_entitlement,
            )
    })
    .await
    {
        Ok(Ok(Some(batch))) => {
            crate::diagnostics::record_conversation_stream_recovery(recovery_started_at.elapsed());
            batch
        }
        Ok(Ok(None)) => return agent_not_found().into_response(),
        Ok(Err(error)) => return conversation_stream_error(error).into_response(),
        Err(BoundedBlockingReadError::Join(error)) => {
            return error_response(error.into()).into_response()
        }
        Err(BoundedBlockingReadError::Timeout) => {
            return timeout_error("stream recovery", read_timeout).into_response()
        }
    };

    let identity = initial.identity.clone();
    let admission = bind_response(&headers, &identity, StatusCode::OK.into_response());
    if admission.status() != StatusCode::OK {
        return admission;
    }
    let (tx, rx) = tokio::sync::mpsc::channel(CONVERSATION_STREAM_QUEUE_CAPACITY);
    let tx = BoundStreamSender {
        tx,
        identity: identity.clone(),
        identity_bound: expected_incarnation.is_some(),
    };
    let host = state.host.clone();
    tokio::spawn(async move {
        let mut checkpoint = initial.checkpoint.clone();
        let mut through_seq = initial.through_seq;
        if !send_change_batch(&tx, initial).await {
            return;
        }
        let expected_incarnation = tx.identity.agent_incarnation;
        let mut lifecycle_check = tokio::time::interval(EVENT_STREAM_HEARTBEAT_INTERVAL);
        lifecycle_check.tick().await;
        loop {
            let published = tokio::select! {
                _ = tx.tx.closed() => return,
                _ = lifecycle_check.tick() => Ok(true),
                published = live_rx.recv() => published.map(|published|
                    published.agent_id.as_deref() == Some(agent_id.as_str())
                        && published.event.event_seq > through_seq),
            };
            match published {
                Ok(true) => {
                    let host = host.clone();
                    let agent_id_for_read = agent_id.clone();
                    let after = checkpoint.clone();
                    let scope_principal = scope_principal.clone();
                    let recovery_started_at = std::time::Instant::now();
                    let batch = bounded_blocking_read(read_timeout, move || {
                        host.runtime_db()
                            .conversation()
                            .with_expected_incarnation(Some(expected_incarnation))
                            .change_batch(
                                &agent_id_for_read,
                                Some(&after),
                                event_limit,
                                activity_limit,
                                &scope_principal,
                                scope_entitlement,
                            )
                    })
                    .await;
                    match batch {
                        Ok(Ok(Some(batch))) => {
                            crate::diagnostics::record_conversation_stream_recovery(
                                recovery_started_at.elapsed(),
                            );
                            if batch.through_seq == through_seq && batch.changes.is_empty() {
                                continue;
                            }
                            checkpoint = batch.checkpoint.clone();
                            through_seq = batch.through_seq;
                            if !send_change_batch(&tx, batch).await {
                                return;
                            }
                        }
                        Ok(Ok(None)) => {
                            crate::diagnostics::record_conversation_reset(
                                crate::diagnostics::ConversationResetMetricReason::AgentNotFound,
                            );
                            let _ = send_stream_message(
                                &tx,
                                identity_changed_reset(tx.identity_bound),
                                None,
                            )
                            .await;
                            return;
                        }
                        Ok(Err(error)) => {
                            record_background_stream_error(&error);
                            let _ = send_stream_message(
                                &tx,
                                reset_message_for_error(&error, tx.identity_bound),
                                None,
                            )
                            .await;
                            return;
                        }
                        Err(BoundedBlockingReadError::Join(error)) => {
                            warn!(%error, "conversation stream recovery task failed");
                            return;
                        }
                        Err(BoundedBlockingReadError::Timeout) => {
                            warn!(?read_timeout, %agent_id, "conversation stream recovery timed out");
                            crate::diagnostics::record_conversation_timeout();
                            crate::diagnostics::record_conversation_reset(
                                crate::diagnostics::ConversationResetMetricReason::StreamRecoveryFailed,
                            );
                            let _ = send_stream_message(
                                &tx,
                                ConversationStreamMessage::ResetRequired {
                                    reason: ConversationStreamResetReason::StreamRecoveryFailed,
                                    oldest_retained_seq: None,
                                    event_head_seq: None,
                                    hint: "bootstrap a fresh conversation snapshot".to_string(),
                                },
                                None,
                            )
                            .await;
                            return;
                        }
                    }
                }
                Ok(false) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    warn!(skipped, %agent_id, "conversation stream receiver lagged");
                    crate::diagnostics::record_conversation_slow_consumer();
                    crate::diagnostics::record_conversation_reset(
                        crate::diagnostics::ConversationResetMetricReason::SlowConsumer,
                    );
                    let _ = send_stream_message(
                        &tx,
                        ConversationStreamMessage::ResetRequired {
                            reason: ConversationStreamResetReason::SlowConsumer,
                            oldest_retained_seq: None,
                            event_head_seq: None,
                            hint: "bootstrap a fresh conversation snapshot".to_string(),
                        },
                        None,
                    )
                    .await;
                    return;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    bind_response(
        &headers,
        &identity,
        holon_server::sse::heartbeat_sse(rx, EVENT_STREAM_HEARTBEAT_INTERVAL),
    )
}

struct BoundStreamSender {
    tx: tokio::sync::mpsc::Sender<std::result::Result<Event, anyhow::Error>>,
    identity: ConversationIdentity,
    identity_bound: bool,
}

async fn send_change_batch(tx: &BoundStreamSender, batch: ConversationChangeBatch) -> bool {
    send_change_batch_with_timeout(tx, batch, CONVERSATION_STREAM_SEND_TIMEOUT).await
}

async fn send_change_batch_with_timeout(
    tx: &BoundStreamSender,
    batch: ConversationChangeBatch,
    send_timeout: Duration,
) -> bool {
    if batch.identity != tx.identity {
        let _ = send_stream_message(tx, identity_changed_reset(tx.identity_bound), None).await;
        return false;
    }
    let batch_id = format!("conversation:{}:{}", batch.from_seq, batch.through_seq);
    if !send_stream_message_with_timeout(
        tx,
        ConversationStreamMessage::BatchBegin {
            batch_id: batch_id.clone(),
            schema_version: CONVERSATION_SCHEMA_VERSION,
            query_version: CONVERSATION_QUERY_VERSION,
            runtime_id: batch.runtime_id,
            event_log_epoch: batch.event_log_epoch.clone(),
            visibility_scope_id: batch.visibility_scope_id.clone(),
            from_seq: batch.from_seq,
            through_seq: batch.through_seq,
        },
        None,
        send_timeout,
    )
    .await
    {
        return false;
    }
    for change in batch.changes {
        let message = match change {
            ConversationChange::OperatorUpsert { input } => {
                ConversationStreamMessage::OperatorUpsert { input }
            }
            ConversationChange::OperatorRemove {
                message_id,
                revision,
            } => ConversationStreamMessage::OperatorRemove {
                message_id,
                revision,
            },
            ConversationChange::TurnSummaryUpsert { turn } => {
                ConversationStreamMessage::TurnSummaryUpsert { turn }
            }
            ConversationChange::ActivityUpsert { turn_id, activity } => {
                ConversationStreamMessage::ActivityUpsert { turn_id, activity }
            }
            ConversationChange::DetailInvalidated {
                turn_id,
                detail_revision,
            } => ConversationStreamMessage::DetailInvalidated {
                turn_id,
                detail_revision,
            },
        };
        if !send_stream_message_with_timeout(tx, message, None, send_timeout).await {
            return false;
        }
    }
    let checkpoint = batch.checkpoint;
    send_stream_message_with_timeout(
        tx,
        ConversationStreamMessage::Checkpoint {
            batch_id,
            event_log_epoch: batch.event_log_epoch,
            visibility_scope_id: batch.visibility_scope_id,
            through_seq: batch.through_seq,
            checkpoint: checkpoint.clone(),
        },
        Some(checkpoint),
        send_timeout,
    )
    .await
}

async fn send_stream_message(
    tx: &BoundStreamSender,
    message: ConversationStreamMessage,
    id: Option<String>,
) -> bool {
    send_stream_message_with_timeout(tx, message, id, CONVERSATION_STREAM_SEND_TIMEOUT).await
}

async fn send_stream_message_with_timeout(
    tx: &BoundStreamSender,
    message: ConversationStreamMessage,
    id: Option<String>,
    send_timeout: Duration,
) -> bool {
    let event_name = message.event_name();
    #[derive(Serialize)]
    struct BoundMessage<'a> {
        #[serde(flatten)]
        identity: &'a ConversationIdentity,
        #[serde(flatten)]
        message: ConversationStreamMessage,
    }
    let mut event = match Event::default().event(event_name).json_data(BoundMessage {
        identity: &tx.identity,
        message,
    }) {
        Ok(event) => event,
        Err(error) => {
            warn!(%error, event_name, "failed to serialize conversation stream message");
            return false;
        }
    };
    if let Some(id) = id {
        event = event.id(id);
    }
    match tokio::time::timeout(send_timeout, tx.tx.send(Ok(event))).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => false,
        Err(_) => {
            crate::diagnostics::record_conversation_slow_consumer();
            false
        }
    }
}

fn stream_reset_reason(reason: ConversationResetReason) -> ConversationStreamResetReason {
    match reason {
        ConversationResetReason::RetentionExpired => {
            ConversationStreamResetReason::RetentionExpired
        }
        ConversationResetReason::CursorAhead => ConversationStreamResetReason::CursorAhead,
        ConversationResetReason::ReplayLimitExceeded => {
            ConversationStreamResetReason::ReplayLimitExceeded
        }
    }
}

fn identity_changed_reset(identity_bound: bool) -> ConversationStreamMessage {
    ConversationStreamMessage::ResetRequired {
        reason: if identity_bound {
            ConversationStreamResetReason::AgentIdentityChanged
        } else {
            ConversationStreamResetReason::AgentNotFound
        },
        oldest_retained_seq: None,
        event_head_seq: None,
        hint: "resolve the agent identity before opening another conversation".into(),
    }
}

fn reset_message_for_error(
    error: &anyhow::Error,
    identity_bound: bool,
) -> ConversationStreamMessage {
    if matches!(
        error.downcast_ref::<ConversationReadError>(),
        Some(ConversationReadError::IdentityChanged)
    ) {
        return identity_changed_reset(identity_bound);
    }
    if let Some(ConversationReadError::ResetRequired {
        reason,
        oldest_retained_seq,
        event_head_seq,
        ..
    }) = error.downcast_ref::<ConversationReadError>()
    {
        return ConversationStreamMessage::ResetRequired {
            reason: stream_reset_reason(*reason),
            oldest_retained_seq: Some(*oldest_retained_seq),
            event_head_seq: Some(*event_head_seq),
            hint: "bootstrap a fresh conversation snapshot".to_string(),
        };
    }
    if let Some(ConversationReadError::Cursor(cursor_error)) =
        error.downcast_ref::<ConversationReadError>()
    {
        let reason = match cursor_error {
            crate::domain::conversation::CursorDecodeError::SchemaVersionMismatch { .. } => {
                ConversationStreamResetReason::SchemaVersionMismatch
            }
            crate::domain::conversation::CursorDecodeError::QueryVersionMismatch { .. } => {
                ConversationStreamResetReason::QueryVersionMismatch
            }
            crate::domain::conversation::CursorDecodeError::EventLogEpochMismatch => {
                ConversationStreamResetReason::EventLogEpochMismatch
            }
            _ => ConversationStreamResetReason::CursorRejected,
        };
        return ConversationStreamMessage::ResetRequired {
            reason,
            oldest_retained_seq: None,
            event_head_seq: None,
            hint: "bootstrap a fresh conversation snapshot".to_string(),
        };
    }
    ConversationStreamMessage::ResetRequired {
        reason: ConversationStreamResetReason::StreamRecoveryFailed,
        oldest_retained_seq: None,
        event_head_seq: None,
        hint: "bootstrap a fresh conversation snapshot".to_string(),
    }
}

pub async fn locate(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<ConversationLocateRequest>,
) -> AxumResponse {
    let started_at = std::time::Instant::now();
    if let Err(error) = authorize_remote_access(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let expected_incarnation = match request_incarnation(&headers) {
        Ok(expected) => expected,
        Err(error) => return error.into_response(),
    };
    let (principal, entitlement) =
        match observer_sync::observer_principal_and_entitlement(&headers, &state) {
            Ok(authority) => authority,
            Err(error) => return authentication_error_response(error).into_response(),
        };
    let limits = state.conversation_read_limits.clone();
    let host = state.host.clone();
    let response_agent_id = agent_id.clone();
    let result = match tokio::time::timeout(
        limits.timeout,
        tokio::task::spawn_blocking(move || {
            host.runtime_db()
                .conversation()
                .with_expected_incarnation(expected_incarnation)
                .locate_source(
                    &agent_id,
                    &request.source_ref,
                    request.limit.unwrap_or(CONVERSATION_SUMMARY_DEFAULT_LIMIT),
                    &principal,
                    entitlement,
                )
        }),
    )
    .await
    {
        Ok(Ok(Ok(Some(result)))) => result,
        Ok(Ok(Ok(None))) => return agent_not_found().into_response(),
        Ok(Ok(Err(error))) => return conversation_error(error).into_response(),
        Ok(Err(error)) => return error_response(error.into()).into_response(),
        Err(_) => return timeout_error("locate", limits.timeout).into_response(),
    };
    let identity = result.identity.clone();
    let response = ConversationLocateResponse {
        schema_version: CONVERSATION_SCHEMA_VERSION,
        query_version: CONVERSATION_QUERY_VERSION,
        agent_id: response_agent_id,
        status: result.status.into(),
        source_ref: result.source_ref,
        target: result.target,
        reason: result.reason.map(str::to_owned),
        runtime_id: result.runtime_id,
        event_log_epoch: result.event_log_epoch,
        visibility_scope_id: result.visibility_scope_id,
        window: result.window.map(summary_response),
    };
    if let Some(window) = &response.window {
        if let Some(error) = oversized_turn(
            window.turns.iter().chain(window.active_turns.iter()),
            limits.max_turn_serialized_bytes,
        ) {
            return error.into_response();
        }
    }
    let bytes = match serialize_json("/agents/{agent_id}/conversation/locate", &response) {
        Ok(bytes) => bytes,
        Err(error) => return error.into_response(),
    };
    if bytes.len() > limits.max_summary_serialized_bytes {
        return payload_too_large(
            "conversation_snapshot_too_large",
            "conversation locate window exceeds the maximum serialized response size",
            bytes.len(),
            limits.max_summary_serialized_bytes,
        )
        .into_response();
    }
    bind_response(
        &headers,
        &identity,
        traced_json_bytes("/agents/{agent_id}/conversation/locate", started_at, bytes),
    )
}

fn deletion_control_error(
    error: crate::runtime_db::turn_content_deletion::TurnContentDeletionError,
) -> (StatusCode, Json<Value>) {
    use crate::runtime_db::turn_content_deletion::{
        TurnContentDeletionConflict, TurnContentDeletionError,
    };
    match error {
        TurnContentDeletionError::NotFound => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("turn_not_found", "The turn does not exist for this agent.")
                .retryable(false),
        ),
        TurnContentDeletionError::Conflict(TurnContentDeletionConflict::ActiveExecution) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "turn_active",
                "The turn is still executing or holds unsettled results; stop execution and retry after settlement.",
            )
            .retryable(true),
        ),
        TurnContentDeletionError::Conflict(TurnContentDeletionConflict::RevisionConflict) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "turn_revision_conflict",
                "The turn changed since the deletion was confirmed; re-confirm the scope.",
            )
            .retryable(true),
        ),
        TurnContentDeletionError::Conflict(TurnContentDeletionConflict::AgentArchiveInProgress) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "agent_archive_in_progress",
                "A whole-agent deletion with archival already owns this agent's content.",
            )
            .retryable(false),
        ),
        TurnContentDeletionError::Conflict(TurnContentDeletionConflict::SharedContent) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "turn_content_shared",
                "Turn content is shared with another turn; refusing partial deletion.",
            )
            .retryable(false),
        ),
        TurnContentDeletionError::Conflict(TurnContentDeletionConflict::SealedReference) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "turn_sealed_reference",
                "Sealed input-evidence eligibility still requires this content.",
            )
            .retryable(false),
        ),
    }
}

/// Confirmation impact scope for turn deletion. Body-free on every path.
pub async fn turn_deletion_preview(
    Path((agent_id, turn_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> AxumResponse {
    if let Err(error) = authorize_control(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let host = state.host.clone();
    let preview = match tokio::task::spawn_blocking(move || {
        crate::runtime_db::turn_content_deletion::preview_turn_content_deletion(
            host.runtime_db(),
            &agent_id,
            &turn_id,
        )
    })
    .await
    {
        Ok(Ok(preview)) => preview,
        Ok(Err(error)) => return error_response(error).into_response(),
        Err(error) => return error_response(error.into()).into_response(),
    };
    match preview {
        Some(preview) => Json(preview).into_response(),
        None => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("turn_not_found", "The turn does not exist for this agent.")
                .retryable(false),
        )
        .into_response(),
    }
}

pub async fn delete_turn_content(
    Path((agent_id, turn_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<DeleteTurnContentQuery>,
) -> AxumResponse {
    if let Err(error) = authorize_control(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let expected_revision = query.expected_revision;
    let host = state.host.clone();
    let outcome = match tokio::task::spawn_blocking(move || {
        crate::runtime_db::turn_content_deletion::delete_turn_content(
            host.runtime_db(),
            &agent_id,
            &turn_id,
            expected_revision,
            chrono::Utc::now(),
        )
    })
    .await
    {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => return error_response(error).into_response(),
        Err(error) => return error_response(error.into()).into_response(),
    };
    match outcome {
        Ok(deletion) => Json(deletion).into_response(),
        Err(error) => deletion_control_error(error).into_response(),
    }
}

pub async fn withdraw_message(
    Path((agent_id, message_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> AxumResponse {
    use crate::runtime_db::input_withdrawal::InputWithdrawalError;
    if let Err(error) = authorize_control(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let host = state.host.clone();
    let outcome = match tokio::task::spawn_blocking(move || {
        crate::runtime_db::input_withdrawal::withdraw_input(
            host.runtime_db(),
            &agent_id,
            &message_id,
            chrono::Utc::now(),
        )
    })
    .await
    {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => return error_response(error).into_response(),
        Err(error) => return error_response(error.into()).into_response(),
    };
    match outcome {
        Ok(withdrawal) => Json(withdrawal).into_response(),
        Err(InputWithdrawalError::NotFound) => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new(
                "message_not_found",
                "The message does not exist for this agent.",
            )
            .retryable(false),
        )
        .into_response(),
        Err(InputWithdrawalError::NotOperatorInput) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "input_not_withdrawable",
                "Only operator-submitted unexecuted input can be withdrawn.",
            )
            .retryable(false),
        )
        .into_response(),
        Err(InputWithdrawalError::AlreadyClaimed { status }) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "input_already_claimed",
                format!(
                    "Execution already claimed this input (status: {status}); stop the execution \
                     and delete the turn after settlement."
                )
                .as_str(),
            )
            .retryable(true),
        )
        .into_response(),
    }
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct DeleteTurnContentQuery {
    pub expected_revision: Option<u64>,
}

pub async fn summary(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ConversationReadQuery>,
) -> AxumResponse {
    let started_at = std::time::Instant::now();
    if let Err(error) = authorize_remote_access(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let expected_incarnation = match request_incarnation(&headers) {
        Ok(expected) => expected,
        Err(error) => return error.into_response(),
    };
    let limits = state.conversation_read_limits.clone();
    let limit = query.limit.unwrap_or(CONVERSATION_SUMMARY_DEFAULT_LIMIT);
    let before = query.before;
    let after = query.after;
    let host = state.host.clone();
    let (scope_principal, scope_entitlement) =
        match observer_sync::observer_principal_and_entitlement(&headers, &state) {
            Ok(authority) => authority,
            Err(error) => return authentication_error_response(error).into_response(),
        };
    if limits.timeout.is_zero() {
        return timeout_error("summary", limits.timeout).into_response();
    }
    let snapshot = match tokio::time::timeout(
        limits.timeout,
        tokio::task::spawn_blocking(move || {
            host.runtime_db()
                .conversation()
                .with_expected_incarnation(expected_incarnation)
                .summary_window_snapshot(
                    &agent_id,
                    limit,
                    before.as_deref(),
                    after.as_deref(),
                    &scope_principal,
                    scope_entitlement,
                )
        }),
    )
    .await
    {
        Ok(Ok(Ok(Some(snapshot)))) => snapshot,
        Ok(Ok(Ok(None))) => return agent_not_found().into_response(),
        Ok(Ok(Err(error))) => return conversation_error(error).into_response(),
        Ok(Err(error)) => return error_response(error.into()).into_response(),
        Err(_) => return timeout_error("summary", limits.timeout).into_response(),
    };
    let identity = snapshot.identity.clone();
    let response = summary_response(snapshot);
    if let Some(error) = oversized_turn(
        response.turns.iter().chain(response.active_turns.iter()),
        limits.max_turn_serialized_bytes,
    ) {
        return error.into_response();
    }
    let bytes = match serialize_json("/agents/{agent_id}/conversation", &response) {
        Ok(bytes) => bytes,
        Err(error) => return error.into_response(),
    };
    if bytes.len() > limits.max_summary_serialized_bytes {
        return payload_too_large(
            "conversation_snapshot_too_large",
            "conversation summary snapshot exceeds the maximum serialized response size",
            bytes.len(),
            limits.max_summary_serialized_bytes,
        )
        .into_response();
    }
    let etag = etag_for_bytes(&bytes);
    if if_none_match_satisfied(&headers, &etag) {
        return bind_response(&headers, &identity, not_modified_response(etag));
    }
    crate::diagnostics::record_conversation_summary(started_at.elapsed(), bytes.len());
    bind_response(
        &headers,
        &identity,
        traced_json_bytes_with_etag("/agents/{agent_id}/conversation", started_at, bytes, etag),
    )
}

pub async fn activities(
    Path((agent_id, turn_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ConversationReadQuery>,
) -> AxumResponse {
    let started_at = std::time::Instant::now();
    if let Err(error) = authorize_remote_access(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let expected_incarnation = match request_incarnation(&headers) {
        Ok(expected) => expected,
        Err(error) => return error.into_response(),
    };
    if query.after.is_some() {
        return conversation_error(
            ConversationReadError::InvalidRequest(
                "after is supported only for conversation history".into(),
            )
            .into(),
        )
        .into_response();
    }
    let limits = state.conversation_read_limits.clone();
    let limit = query.limit.unwrap_or(CONVERSATION_ACTIVITY_DEFAULT_LIMIT);
    let before = query.before;
    let host = state.host.clone();
    let (scope_principal, scope_entitlement) =
        match observer_sync::observer_principal_and_entitlement(&headers, &state) {
            Ok(authority) => authority,
            Err(error) => return authentication_error_response(error).into_response(),
        };
    let snapshot = match tokio::time::timeout(
        limits.timeout,
        tokio::task::spawn_blocking(move || {
            host.runtime_db()
                .conversation()
                .with_expected_incarnation(expected_incarnation)
                .activity_snapshot(
                    &agent_id,
                    &turn_id,
                    limit,
                    before.as_deref(),
                    &scope_principal,
                    scope_entitlement,
                )
        }),
    )
    .await
    {
        Ok(Ok(Ok(Some(snapshot)))) => snapshot,
        Ok(Ok(Ok(None))) => return agent_not_found().into_response(),
        Ok(Ok(Err(error))) => return conversation_error(error).into_response(),
        Ok(Err(error)) => return error_response(error.into()).into_response(),
        Err(_) => return timeout_error("activity", limits.timeout).into_response(),
    };
    let identity = snapshot.identity.clone();
    let Some(response) = activity_response(snapshot) else {
        return http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new(
                "conversation_turn_not_found",
                "no conversation turn for this request",
            ),
        )
        .into_response();
    };
    if let Some(error) = oversized_turn(
        std::iter::once(&response.turn),
        limits.max_turn_serialized_bytes,
    ) {
        return error.into_response();
    }
    for activity in &response.activities {
        let serialized_bytes = match serde_json::to_vec(activity) {
            Ok(bytes) => bytes.len(),
            Err(error) => return error_response(error.into()).into_response(),
        };
        if serialized_bytes > limits.max_activity_item_serialized_bytes {
            return payload_too_large(
                "conversation_activity_too_large",
                "conversation activity item exceeds the maximum serialized size",
                serialized_bytes,
                limits.max_activity_item_serialized_bytes,
            )
            .into_response();
        }
    }
    let bytes = match serialize_json("/agents/{agent_id}/turns/{turn_id}/activities", &response) {
        Ok(bytes) => bytes,
        Err(error) => return error.into_response(),
    };
    if bytes.len() > limits.max_activity_serialized_bytes {
        return payload_too_large(
            "conversation_activity_page_too_large",
            "conversation activity page exceeds the maximum serialized response size",
            bytes.len(),
            limits.max_activity_serialized_bytes,
        )
        .into_response();
    }
    crate::diagnostics::record_conversation_activity(started_at.elapsed(), bytes.len());
    bind_response(
        &headers,
        &identity,
        traced_json_bytes(
            "/agents/{agent_id}/turns/{turn_id}/activities",
            started_at,
            bytes,
        ),
    )
}

pub async fn shadow_diagnostics(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ConversationShadowQuery>,
) -> AxumResponse {
    let started_at = std::time::Instant::now();
    if let Err(error) = authorize_control(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let limits = state.conversation_read_limits.clone();
    let turn_limit = query
        .turn_limit
        .unwrap_or(CONVERSATION_SHADOW_DEFAULT_LIMIT);
    let host = state.host.clone();
    let (scope_principal, scope_entitlement) =
        match observer_sync::observer_principal_and_entitlement(&headers, &state) {
            Ok(authority) => authority,
            Err(error) => return authentication_error_response(error).into_response(),
        };
    let diagnostics: ConversationShadowDiagnostics = match tokio::time::timeout(
        limits.timeout,
        tokio::task::spawn_blocking(move || {
            host.runtime_db().conversation().shadow_diagnostics(
                &agent_id,
                turn_limit,
                &scope_principal,
                scope_entitlement,
            )
        }),
    )
    .await
    {
        Ok(Ok(Ok(Some(diagnostics)))) => diagnostics,
        Ok(Ok(Ok(None))) => return agent_not_found().into_response(),
        Ok(Ok(Err(error))) => return conversation_error(error).into_response(),
        Ok(Err(error)) => return error_response(error.into()).into_response(),
        Err(_) => return timeout_error("shadow diagnostics", limits.timeout).into_response(),
    };
    crate::diagnostics::record_conversation_shadow(
        started_at.elapsed(),
        diagnostics.mismatch_count,
        diagnostics.legacy_unattributed_briefs,
    );
    let bytes = match serialize_json(
        "/control/agents/{agent_id}/conversation/shadow-diagnostics",
        &diagnostics,
    ) {
        Ok(bytes) => bytes,
        Err(error) => return error.into_response(),
    };
    if bytes.len() > limits.max_summary_serialized_bytes {
        return payload_too_large(
            "conversation_shadow_diagnostics_too_large",
            "conversation shadow diagnostics exceeds the maximum serialized response size",
            bytes.len(),
            limits.max_summary_serialized_bytes,
        )
        .into_response();
    }
    traced_json_bytes(
        "/control/agents/{agent_id}/conversation/shadow-diagnostics",
        started_at,
        bytes,
    )
}

fn summary_response(
    snapshot: ConversationSnapshot<crate::domain::conversation::ConversationSummaryPage>,
) -> ConversationSummaryResponse {
    let page = snapshot.value;
    let has_older = snapshot.next_before_cursor.is_some();
    let has_newer = snapshot.next_after_cursor.is_some();
    let first_turn_key = page.turns.first().map(|turn| turn.key.clone());
    let last_turn_key = page.turns.last().map(|turn| turn.key.clone());
    ConversationSummaryResponse {
        schema_version: CONVERSATION_SCHEMA_VERSION,
        query_version: CONVERSATION_QUERY_VERSION,
        runtime_id: snapshot.runtime_id,
        event_log_epoch: snapshot.event_log_epoch,
        visibility_scope_id: snapshot.visibility_scope_id,
        snapshot_through_seq: snapshot.event_head_seq,
        event_head_seq: snapshot.event_head_seq,
        oldest_retained_seq: snapshot.oldest_retained_seq,
        snapshot_cursor: snapshot.snapshot_cursor,
        turns: page.turns,
        active_turns: page.active_turns,
        pending_inputs: page.pending_inputs,
        next_before_cursor: snapshot.next_before_cursor,
        next_after_cursor: snapshot.next_after_cursor,
        coverage: ConversationHistoryCoverage {
            first_turn_key,
            last_turn_key,
            membership_upper_bound: page.membership_upper_bound,
            has_older,
            has_newer,
            reaches_oldest: !has_older,
            reaches_latest: !has_newer,
        },
        has_more: page.has_more,
    }
}

fn activity_response(
    snapshot: ConversationSnapshot<Option<crate::domain::conversation::ConversationActivityPage>>,
) -> Option<ConversationActivityResponse> {
    let page = snapshot.value?;
    Some(ConversationActivityResponse {
        schema_version: CONVERSATION_SCHEMA_VERSION,
        query_version: CONVERSATION_QUERY_VERSION,
        runtime_id: snapshot.runtime_id,
        event_log_epoch: snapshot.event_log_epoch,
        visibility_scope_id: snapshot.visibility_scope_id,
        snapshot_through_seq: snapshot.event_head_seq,
        event_head_seq: snapshot.event_head_seq,
        oldest_retained_seq: snapshot.oldest_retained_seq,
        snapshot_cursor: snapshot.snapshot_cursor,
        turn: page.turn,
        detail_revision: page.detail_revision,
        activities: page.activities,
        coverage: page.coverage,
        next_before_cursor: snapshot.next_before_cursor,
        has_more: page.has_more,
    })
}

fn agent_not_found() -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::NOT_FOUND,
        HttpErrorEnvelope::new("agent_not_found", "no accessible Agent for this request"),
    )
}

pub(crate) fn conversation_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    let Some(error) = error.downcast_ref::<ConversationReadError>() else {
        return error_response(error);
    };
    record_conversation_read_error(error);
    match error {
        ConversationReadError::IdentityChanged => identity_changed(),
        ConversationReadError::InvalidRequest(_) => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("conversation_invalid_request", error.to_string()),
        ),
        ConversationReadError::SourceNotFound => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("conversation_source_not_found", error.to_string()),
        ),
        ConversationReadError::InvalidLimit {
            resource,
            minimum,
            maximum,
            actual,
        } => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("conversation_invalid_limit", error.to_string())
                .extension("resource", *resource)
                .extension("minimum", *minimum)
                .extension("maximum", *maximum)
                .extension("actual", *actual),
        ),
        ConversationReadError::CountLimitExceeded { resource, limit } => http_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            HttpErrorEnvelope::new("conversation_count_limit_exceeded", error.to_string())
                .extension("resource", *resource)
                .extension("limit", *limit),
        ),
        ConversationReadError::CursorOutsideCoverage => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("conversation_cursor_outside_coverage", error.to_string())
                .hint("restart from a fresh conversation snapshot"),
        ),
        ConversationReadError::Cursor(cursor_error) => {
            let code = match cursor_error {
                crate::domain::conversation::CursorDecodeError::Malformed => {
                    "conversation_cursor_malformed"
                }
                crate::domain::conversation::CursorDecodeError::Tampered => {
                    "conversation_cursor_tampered"
                }
                crate::domain::conversation::CursorDecodeError::KindMismatch => {
                    "conversation_cursor_kind_mismatch"
                }
                crate::domain::conversation::CursorDecodeError::BindingMismatch => {
                    "conversation_cursor_scope_mismatch"
                }
                crate::domain::conversation::CursorDecodeError::EventLogEpochMismatch => {
                    "conversation_cursor_event_log_epoch_mismatch"
                }
                crate::domain::conversation::CursorDecodeError::SchemaVersionMismatch {
                    ..
                } => "conversation_cursor_schema_version_mismatch",
                crate::domain::conversation::CursorDecodeError::QueryVersionMismatch { .. } => {
                    "conversation_cursor_query_version_mismatch"
                }
            };
            http_error(
                StatusCode::BAD_REQUEST,
                HttpErrorEnvelope::new(code, error.to_string()),
            )
        }
        ConversationReadError::ResetRequired {
            reason,
            requested_seq,
            oldest_retained_seq,
            event_head_seq,
        } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("conversation_reset_required", error.to_string())
                .hint("restart from a fresh conversation snapshot")
                .extension(
                    "reason",
                    serde_json::to_value(stream_reset_reason(*reason))
                        .expect("conversation reset reason must serialize"),
                )
                .extension("requested_seq", *requested_seq)
                .extension("oldest_retained_seq", *oldest_retained_seq)
                .extension("event_head_seq", *event_head_seq),
        ),
    }
}

fn conversation_stream_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    if let Some(ConversationReadError::Cursor(cursor_error)) =
        error.downcast_ref::<ConversationReadError>()
    {
        if matches!(
            cursor_error,
            crate::domain::conversation::CursorDecodeError::SchemaVersionMismatch { .. }
                | crate::domain::conversation::CursorDecodeError::QueryVersionMismatch { .. }
                | crate::domain::conversation::CursorDecodeError::EventLogEpochMismatch
        ) {
            record_conversation_read_error(
                error
                    .downcast_ref::<ConversationReadError>()
                    .expect("conversation error was matched above"),
            );
            record_cursor_reset(cursor_error);
            return http_error(
                StatusCode::CONFLICT,
                HttpErrorEnvelope::new("conversation_reset_required", error.to_string())
                    .hint("restart from a fresh conversation snapshot")
                    .extension(
                        "reason",
                        match cursor_error {
                            crate::domain::conversation::CursorDecodeError::SchemaVersionMismatch {
                                ..
                            } => "schema_version_mismatch",
                            crate::domain::conversation::CursorDecodeError::QueryVersionMismatch {
                                ..
                            } => "query_version_mismatch",
                            _ => "event_log_epoch_mismatch",
                        },
                    ),
            );
        }
    }
    conversation_error(error)
}

fn record_conversation_read_error(error: &ConversationReadError) {
    match error {
        ConversationReadError::IdentityChanged
        | ConversationReadError::InvalidRequest(_)
        | ConversationReadError::SourceNotFound => {}
        ConversationReadError::InvalidLimit { .. }
        | ConversationReadError::CountLimitExceeded { .. } => {
            crate::diagnostics::record_conversation_limit_failure();
        }
        ConversationReadError::CursorOutsideCoverage | ConversationReadError::Cursor(_) => {
            crate::diagnostics::record_conversation_cursor_failure();
        }
        ConversationReadError::ResetRequired { reason, .. } => {
            record_reset_reason(*reason);
        }
    }
}

fn record_background_stream_error(error: &anyhow::Error) {
    let Some(error) = error.downcast_ref::<ConversationReadError>() else {
        return;
    };
    record_conversation_read_error(error);
    if let ConversationReadError::Cursor(error) = error {
        record_cursor_reset(error);
    }
}

fn record_reset_reason(reason: ConversationResetReason) {
    let reason = match reason {
        ConversationResetReason::RetentionExpired => {
            crate::diagnostics::ConversationResetMetricReason::RetentionExpired
        }
        ConversationResetReason::CursorAhead => {
            crate::diagnostics::ConversationResetMetricReason::CursorAhead
        }
        ConversationResetReason::ReplayLimitExceeded => {
            crate::diagnostics::ConversationResetMetricReason::ReplayLimitExceeded
        }
    };
    crate::diagnostics::record_conversation_reset(reason);
}

fn record_cursor_reset(error: &crate::domain::conversation::CursorDecodeError) {
    let reason = match error {
        crate::domain::conversation::CursorDecodeError::SchemaVersionMismatch { .. } => {
            crate::diagnostics::ConversationResetMetricReason::SchemaVersionMismatch
        }
        crate::domain::conversation::CursorDecodeError::QueryVersionMismatch { .. } => {
            crate::diagnostics::ConversationResetMetricReason::QueryVersionMismatch
        }
        crate::domain::conversation::CursorDecodeError::EventLogEpochMismatch => {
            crate::diagnostics::ConversationResetMetricReason::EventLogEpochMismatch
        }
        crate::domain::conversation::CursorDecodeError::BindingMismatch => {
            crate::diagnostics::ConversationResetMetricReason::VisibilityScopeMismatch
        }
        _ => return,
    };
    crate::diagnostics::record_conversation_reset(reason);
}

fn oversized_turn<'a>(
    turns: impl Iterator<Item = &'a ConversationTurnSummary>,
    max_serialized_bytes: usize,
) -> Option<(StatusCode, Json<Value>)> {
    for turn in turns {
        let serialized_bytes = match serde_json::to_vec(turn) {
            Ok(bytes) => bytes.len(),
            Err(error) => return Some(error_response(error.into())),
        };
        if serialized_bytes > max_serialized_bytes {
            crate::diagnostics::record_conversation_payload_failure();
            return Some(http_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                HttpErrorEnvelope::new(
                    "conversation_turn_too_large",
                    "conversation turn exceeds the maximum serialized size",
                )
                .extension("turn_id", turn.turn_id.clone())
                .extension("serialized_bytes", serialized_bytes)
                .extension("max_serialized_bytes", max_serialized_bytes),
            ));
        }
    }
    None
}

fn payload_too_large(
    code: &'static str,
    message: &'static str,
    serialized_bytes: usize,
    max_serialized_bytes: usize,
) -> (StatusCode, Json<Value>) {
    crate::diagnostics::record_conversation_payload_failure();
    http_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        HttpErrorEnvelope::new(code, message)
            .extension("serialized_bytes", serialized_bytes)
            .extension("max_serialized_bytes", max_serialized_bytes),
    )
}

fn timeout_error(kind: &'static str, timeout: Duration) -> (StatusCode, Json<Value>) {
    crate::diagnostics::record_conversation_timeout();
    http_error(
        StatusCode::SERVICE_UNAVAILABLE,
        HttpErrorEnvelope::new(
            "conversation_snapshot_timeout",
            format!(
                "conversation {kind} snapshot exceeded the {} second budget",
                timeout.as_secs()
            ),
        )
        .retryable(true),
    )
}

#[cfg(test)]
mod tests;
