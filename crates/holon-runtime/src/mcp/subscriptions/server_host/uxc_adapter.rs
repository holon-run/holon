//! Production `uxc-mcp` adapter for [`super::McpServerHost`] (`#5582`, `#5609`).
//!
//! Integration boundary (`holon-run/uxc#517` / `#519`):
//! - Holon does **not** parse MCP stdio framing directly or build a second
//!   protocol multiplexer.
//! - One [`UxcMultiplexedConnection`] owns a single shared [`McpClient`] for
//!   each [`super::ServerInstanceKey`] (for both stdio and Streamable HTTP).
//! - Each [`McpClient::open_event_stream`] call returns an independent
//!   [`EventStream`] whose [`EventStream::recv`] and [`EventStream::close`] do
//!   not hold the client mutex, allowing concurrent streams and ordinary RPCs
//!   (`events/poll`, `events/list`) to proceed independently on one connection.

use super::{
    keys::ServerInstanceSpec,
    stream_error_message::{self, DIAGNOSTIC_SEPARATOR, MAX_ERROR_MESSAGE_CHARS},
    EventServerDiscovery, EventServerFactory, EventStreamReader, EventTransportError,
    MultiplexedEventConnection, PollTransportError, StreamReadError, StructuredStreamErrorCode,
    StructuredStreamErrorScope, StructuredStreamTermination,
};
use crate::mcp::{
    credentials::build_connect_options_with_fingerprint,
    diagnosis,
    subscriptions::{is_get_updates_conflict, stdio_poll_error_summary, MAX_LAST_ERROR_CHARS},
};
use async_trait::async_trait;
use holon_inbox::McpSubscriptionFailureKind;
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::{oneshot, Mutex as AsyncMutex};
use tokio_util::sync::CancellationToken;
use uxc_mcp::{
    EventStream, EventStreamEndReason, EventStreamMessage, ListEventsParams, ListEventsResult,
    McpClient, McpError, McpRemoteErrorScope, PollEventsParams, PollEventsResult,
    StreamEventsParams,
};

const MAX_RETRY_AFTER_MS: u64 = 600_000;
const ALL_KNOWN_STRUCTURED_CODES: &[&str] = &[
    "INVALID_CURSOR",
    "CURSOR_EXPIRED",
    "OUT_OF_WINDOW",
    "GET_UPDATES_CONFLICT",
    "AUTHENTICATION_FAILED",
    "PERMISSION_DENIED",
    "INVALID_ARGUMENTS",
    "IDENTITY_UNAVAILABLE",
    "UPSTREAM_UNAVAILABLE",
    "RATE_LIMITED",
    "UNSUPPORTED_CONTRACT_VERSION",
];

fn map_code_str(raw: &str) -> StructuredStreamErrorCode {
    match raw {
        "INVALID_CURSOR" => StructuredStreamErrorCode::InvalidCursor,
        "CURSOR_EXPIRED" => StructuredStreamErrorCode::CursorExpired,
        "OUT_OF_WINDOW" => StructuredStreamErrorCode::OutOfWindow,
        "GET_UPDATES_CONFLICT" => StructuredStreamErrorCode::GetUpdatesConflict,
        "AUTHENTICATION_FAILED" => StructuredStreamErrorCode::AuthenticationFailed,
        "PERMISSION_DENIED" => StructuredStreamErrorCode::PermissionDenied,
        "INVALID_ARGUMENTS" => StructuredStreamErrorCode::InvalidArguments,
        "IDENTITY_UNAVAILABLE" => StructuredStreamErrorCode::IdentityUnavailable,
        "UPSTREAM_UNAVAILABLE" => StructuredStreamErrorCode::UpstreamUnavailable,
        "RATE_LIMITED" => StructuredStreamErrorCode::RateLimited,
        "UNSUPPORTED_CONTRACT_VERSION" => StructuredStreamErrorCode::UnsupportedContractVersion,
        _ => StructuredStreamErrorCode::Unknown,
    }
}

fn default_retryable_for_code(code: StructuredStreamErrorCode) -> bool {
    match code {
        StructuredStreamErrorCode::InvalidCursor
        | StructuredStreamErrorCode::CursorExpired
        | StructuredStreamErrorCode::OutOfWindow
        | StructuredStreamErrorCode::InvalidArguments
        | StructuredStreamErrorCode::UnsupportedContractVersion
        | StructuredStreamErrorCode::AuthenticationFailed
        | StructuredStreamErrorCode::PermissionDenied => false,
        StructuredStreamErrorCode::GetUpdatesConflict
        | StructuredStreamErrorCode::IdentityUnavailable
        | StructuredStreamErrorCode::UpstreamUnavailable
        | StructuredStreamErrorCode::RateLimited
        | StructuredStreamErrorCode::Unknown => true,
    }
}

fn map_uxc_scope(scope: McpRemoteErrorScope) -> StructuredStreamErrorScope {
    match scope {
        McpRemoteErrorScope::Host => StructuredStreamErrorScope::Host,
        McpRemoteErrorScope::Stream => StructuredStreamErrorScope::Stream,
        McpRemoteErrorScope::Subscription => StructuredStreamErrorScope::Subscription,
        McpRemoteErrorScope::Protocol => StructuredStreamErrorScope::Protocol,
        _ => StructuredStreamErrorScope::Protocol,
    }
}

/// Parse closed structured error fields (`code`, `scope`, `retryable`,
/// `retryAfterMs`) from JSON-RPC `error.data` without inspecting its other
/// keys. The untrusted `message` is only reduced to a bounded snippet.
pub(super) fn parse_structured_termination(
    json_rpc_code: Option<i64>,
    data: Option<&Value>,
    message: Option<&str>,
) -> Option<StructuredStreamTermination> {
    let obj = data?.as_object()?;
    let raw_code = obj.get("code").and_then(Value::as_str)?;
    let code = map_code_str(raw_code);
    let scope = obj
        .get("scope")
        .and_then(Value::as_str)
        .and_then(|s| match s {
            "host" => Some(StructuredStreamErrorScope::Host),
            "stream" => Some(StructuredStreamErrorScope::Stream),
            "subscription" => Some(StructuredStreamErrorScope::Subscription),
            "protocol" => Some(StructuredStreamErrorScope::Protocol),
            _ => None,
        });
    let retryable = obj
        .get("retryable")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| default_retryable_for_code(code));
    let retry_after_ms = obj
        .get("retryAfterMs")
        .and_then(Value::as_u64)
        .map(|ms| ms.min(MAX_RETRY_AFTER_MS));
    let mut term = StructuredStreamTermination {
        json_rpc_code,
        code,
        scope,
        retryable,
        retry_after_ms,
        message_snippet: None,
    };
    term.message_snippet = stream_error_message::sanitize(message, diagnostic_budget(&term));
    Some(term)
}

/// The record layer caps `last_error` at [`MAX_LAST_ERROR_CHARS`]. The fixed
/// summary is always kept in full; the diagnostic gets the room that is left,
/// never more than [`MAX_ERROR_MESSAGE_CHARS`].
fn diagnostic_budget(term: &StructuredStreamTermination) -> usize {
    let fixed_chars = fixed_termination_summary("events/stream", term)
        .chars()
        .count();
    MAX_ERROR_MESSAGE_CHARS.min(
        MAX_LAST_ERROR_CHARS.saturating_sub(fixed_chars + DIAGNOSTIC_SEPARATOR.chars().count()),
    )
}

/// `McpError` is redacted by `uxc-mcp`; the only server text it retains is the
/// `error.message` of an `events/stream` request rejected before the active
/// confirmation. That untrusted message reaches the summary only through
/// [`stream_error_message::sanitize`], exactly like a rejection after active.
fn termination_from_mcp_error(err: &McpError) -> Option<StructuredStreamTermination> {
    if let Some(structured) = err.structured_remote_error() {
        let code = structured
            .code(ALL_KNOWN_STRUCTURED_CODES)
            .map(map_code_str)
            .unwrap_or(StructuredStreamErrorCode::Unknown);
        let mut term = StructuredStreamTermination {
            json_rpc_code: err.json_rpc_code(),
            code,
            scope: Some(map_uxc_scope(structured.scope)),
            retryable: structured.retryable,
            retry_after_ms: structured
                .retry_after_ms
                .map(|ms| ms.min(MAX_RETRY_AFTER_MS)),
            message_snippet: None,
        };
        attach_rejection_message(&mut term, err);
        return Some(term);
    }
    if let Some(category) = err.remote_category(ALL_KNOWN_STRUCTURED_CODES) {
        let code = map_code_str(category);
        let mut term = StructuredStreamTermination {
            json_rpc_code: err.json_rpc_code(),
            code,
            scope: None,
            retryable: default_retryable_for_code(code),
            retry_after_ms: None,
            message_snippet: None,
        };
        attach_rejection_message(&mut term, err);
        return Some(term);
    }
    None
}

fn attach_rejection_message(term: &mut StructuredStreamTermination, err: &McpError) {
    term.message_snippet =
        stream_error_message::sanitize(err.stream_rejection_message(), diagnostic_budget(term));
}

fn failure_kind_for_code(
    code: StructuredStreamErrorCode,
    fallback: Option<McpSubscriptionFailureKind>,
) -> Option<McpSubscriptionFailureKind> {
    match code {
        StructuredStreamErrorCode::CursorExpired | StructuredStreamErrorCode::OutOfWindow => {
            Some(McpSubscriptionFailureKind::CursorExpired)
        }
        StructuredStreamErrorCode::InvalidCursor
        | StructuredStreamErrorCode::InvalidArguments
        | StructuredStreamErrorCode::UnsupportedContractVersion => {
            Some(McpSubscriptionFailureKind::InvalidConfiguration)
        }
        StructuredStreamErrorCode::AuthenticationFailed
        | StructuredStreamErrorCode::PermissionDenied => {
            Some(McpSubscriptionFailureKind::CredentialsUnavailable)
        }
        StructuredStreamErrorCode::GetUpdatesConflict => {
            Some(McpSubscriptionFailureKind::UpstreamConflict)
        }
        StructuredStreamErrorCode::IdentityUnavailable
        | StructuredStreamErrorCode::UpstreamUnavailable
        | StructuredStreamErrorCode::RateLimited => {
            Some(McpSubscriptionFailureKind::TemporaryNetworkFailure)
        }
        StructuredStreamErrorCode::Unknown => fallback,
    }
}

pub(super) fn sanitized_termination_summary(
    op: &str,
    term: &StructuredStreamTermination,
) -> String {
    let mut summary = fixed_termination_summary(op, term);
    if let Some(snippet) = term.message_snippet.as_deref() {
        summary.push_str(DIAGNOSTIC_SEPARATOR);
        summary.push_str(snippet);
    }
    summary
}

/// Fixed part of the summary: closed fields only, never server text.
fn fixed_termination_summary(op: &str, term: &StructuredStreamTermination) -> String {
    let code_str = term.code.as_str();
    let scope_part = term
        .scope
        .map(|s| format!(", scope={}", s.as_str()))
        .unwrap_or_default();
    let rpc_part = term
        .json_rpc_code
        .map(|c| format!(" (JSON-RPC {c})"))
        .unwrap_or_default();
    format!("MCP {op} rejected{rpc_part}: code={code_str}{scope_part}")
}

/// Default production [`EventServerFactory`] backed by embedded `uxc_mcp::McpClient`.
#[derive(Debug, Default)]
pub struct UxcEventServerFactory;

#[async_trait]
impl EventServerFactory for UxcEventServerFactory {
    async fn connect(
        &self,
        spec: &ServerInstanceSpec,
    ) -> Result<Box<dyn MultiplexedEventConnection>, EventTransportError> {
        let (options, fresh_revision) = build_connect_options_with_fingerprint(
            &spec.home_dir,
            &spec.connector_id,
            &spec.installation,
            spec.credential_lock.clone(),
        )
        .await
        .map_err(|err| EventTransportError::ConnectionLost {
            summary: if spec.transport_kind == "stdio" {
                "MCP stdio connection configuration failed".to_owned()
            } else {
                err.to_string()
            },
            kind: diagnosis::host_failure(&err, spec.transport_kind),
        })?;
        if fresh_revision != spec.credential_revision {
            return Err(EventTransportError::ConnectionLost {
                summary: "MCP connector credential revision changed before connect".to_owned(),
                kind: Some(McpSubscriptionFailureKind::CredentialsUnavailable),
            });
        }
        let client = McpClient::connect(options).await.map_err(|err| {
            let kind = diagnosis::client_failure(&err, spec.transport_kind);
            let summary = if spec.transport_kind == "stdio" {
                stdio_poll_error_summary("connect", &err)
            } else {
                err.to_string()
            };
            EventTransportError::ConnectionLost { summary, kind }
        })?;
        Ok(Box::new(UxcMultiplexedConnection {
            transport_kind: spec.transport_kind,
            slot: Arc::new(AsyncMutex::new(ClientSlot::Connected(client))),
            closed: Arc::new(AtomicBool::new(false)),
            close_cancel: CancellationToken::new(),
        }))
    }
}

enum ClientSlot {
    Connected(McpClient),
    Broken {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
    Closed,
}

struct UxcMultiplexedConnection {
    transport_kind: &'static str,
    slot: Arc<AsyncMutex<ClientSlot>>,
    closed: Arc<AtomicBool>,
    close_cancel: CancellationToken,
}

fn map_client_error(
    transport_kind: &'static str,
    op: &'static str,
    err: McpError,
    still_usable: bool,
) -> EventTransportError {
    let kind = diagnosis::client_failure(&err, transport_kind);
    let termination = termination_from_mcp_error(&err);
    if let Some(term) = termination.as_ref() {
        if matches!(
            term.code,
            StructuredStreamErrorCode::CursorExpired | StructuredStreamErrorCode::OutOfWindow
        ) {
            return EventTransportError::CursorExpired {
                summary: sanitized_termination_summary(op, term),
                termination: Some(term.clone()),
            };
        }
    }
    let summary = if let Some(term) = termination.as_ref() {
        sanitized_termination_summary(op, term)
    } else if transport_kind == "stdio" {
        stdio_poll_error_summary(op, &err)
    } else {
        err.to_string()
    };
    if err.is_disconnected() || !still_usable {
        return EventTransportError::ConnectionLost { summary, kind };
    }
    if let Some(term) = termination {
        let mapped_kind = failure_kind_for_code(term.code, kind);
        let retryable = match term.code {
            StructuredStreamErrorCode::InvalidCursor
            | StructuredStreamErrorCode::InvalidArguments
            | StructuredStreamErrorCode::UnsupportedContractVersion => false,
            _ => term.retryable,
        };
        return EventTransportError::StreamRejected {
            summary,
            kind: mapped_kind,
            retryable,
            termination: Some(term),
        };
    }
    if matches!(err.json_rpc_code(), Some(-32601 | -32602)) {
        return EventTransportError::StreamRejected {
            summary,
            kind: kind.or(Some(McpSubscriptionFailureKind::InvalidConfiguration)),
            retryable: false,
            termination: None,
        };
    }
    if err.is_authentication() {
        return EventTransportError::StreamRejected {
            summary,
            kind: Some(McpSubscriptionFailureKind::CredentialsUnavailable),
            retryable: true,
            termination: None,
        };
    }
    match err {
        McpError::UnsupportedCapability | McpError::Configuration => {
            EventTransportError::StreamRejected {
                summary,
                kind: kind.or(Some(McpSubscriptionFailureKind::InvalidConfiguration)),
                retryable: false,
                termination: None,
            }
        }
        McpError::Timeout
        | McpError::Protocol {
            json_rpc_code: None,
            message: None,
        } if op != "events/stream" => EventTransportError::ConnectionLost { summary, kind },
        _ => EventTransportError::StreamRejected {
            summary,
            kind,
            retryable: true,
            termination: None,
        },
    }
}

fn map_poll_error(transport_kind: &'static str, err: McpError) -> PollTransportError {
    if transport_kind == "stdio" && is_get_updates_conflict(&err) {
        return PollTransportError::Conflict {
            summary: stdio_poll_error_summary("events/poll", &err),
        };
    }
    let kind = diagnosis::client_failure(&err, transport_kind);
    let summary = if transport_kind == "stdio" {
        stdio_poll_error_summary("events/poll", &err)
    } else {
        err.to_string()
    };
    // Preserve existing poll retry semantics: only validated stdio
    // GET_UPDATES_CONFLICT keeps the transport; other poll failures
    // trigger unified connection recovery.
    PollTransportError::ConnectionLost { summary, kind }
}

/// Sanitize a mid-stream `EventStreamEndReason::Rejected` into a single-stream
/// [`StreamReadError::StreamFailed`] carrying closed structured fields
/// (`code`, `scope`, `retryable`, `retryAfterMs`) and a bounded snippet of the
/// untrusted `message`, without copying the raw `message` or `data` fields.
pub(super) fn map_stream_rejected(
    code: i64,
    message: Option<&str>,
    data: Option<&Value>,
) -> StreamReadError {
    if let Some(term) = parse_structured_termination(Some(code), data, message) {
        let cursor_expired = matches!(
            term.code,
            StructuredStreamErrorCode::CursorExpired | StructuredStreamErrorCode::OutOfWindow
        );
        let retryable = match term.code {
            StructuredStreamErrorCode::InvalidCursor
            | StructuredStreamErrorCode::CursorExpired
            | StructuredStreamErrorCode::OutOfWindow
            | StructuredStreamErrorCode::InvalidArguments
            | StructuredStreamErrorCode::UnsupportedContractVersion => false,
            _ => term.retryable,
        };
        return StreamReadError::StreamFailed {
            summary: sanitized_termination_summary("events/stream", &term),
            kind: failure_kind_for_code(term.code, None),
            retryable,
            cursor_expired,
            termination: Some(term),
        };
    }
    if matches!(code, -32601 | -32602) {
        return StreamReadError::StreamFailed {
            summary: format!(
                "MCP events/stream rejected (JSON-RPC code: {code}): invalid stream request"
            ),
            kind: Some(McpSubscriptionFailureKind::InvalidConfiguration),
            retryable: false,
            cursor_expired: false,
            termination: None,
        };
    }
    let retryable = data
        .and_then(|v| v.get("retryable"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let retry_after_ms = data
        .and_then(|v| v.get("retryAfterMs"))
        .and_then(Value::as_u64)
        .map(|ms| ms.min(MAX_RETRY_AFTER_MS));
    let scope = data
        .and_then(|v| v.get("scope"))
        .and_then(Value::as_str)
        .and_then(|s| match s {
            "host" => Some(StructuredStreamErrorScope::Host),
            "stream" => Some(StructuredStreamErrorScope::Stream),
            "subscription" => Some(StructuredStreamErrorScope::Subscription),
            "protocol" => Some(StructuredStreamErrorScope::Protocol),
            _ => None,
        });
    let termination = if scope.is_some() || retry_after_ms.is_some() || !retryable {
        Some(StructuredStreamTermination {
            json_rpc_code: Some(code),
            code: StructuredStreamErrorCode::Unknown,
            scope,
            retryable,
            retry_after_ms,
            message_snippet: None,
        })
    } else {
        None
    };
    StreamReadError::StreamFailed {
        summary: format!("MCP events/stream rejected (JSON-RPC code: {code})"),
        kind: None,
        retryable,
        cursor_expired: false,
        termination,
    }
}

#[async_trait]
impl MultiplexedEventConnection for UxcMultiplexedConnection {
    async fn discover(&self) -> Result<EventServerDiscovery, EventTransportError> {
        let mut guard = tokio::select! {
            biased;
            _ = self.close_cancel.cancelled() => {
                return Err(EventTransportError::ConnectionLost {
                    summary: "MCP event connection is closed".to_owned(),
                    kind: None,
                });
            }
            guard = self.slot.lock() => guard,
        };
        match &mut *guard {
            ClientSlot::Connected(client) => match client.discover().await {
                Ok(discovery) => Ok(EventServerDiscovery {
                    events_capable: discovery.capabilities.events,
                    server_name: discovery.server_info.as_ref().map(|info| info.name.clone()),
                    server_version: discovery
                        .server_info
                        .as_ref()
                        .map(|info| info.version.clone()),
                }),
                Err(err) => {
                    let still_usable = client.is_usable();
                    let mapped =
                        map_client_error(self.transport_kind, "server/discover", err, still_usable);
                    if let EventTransportError::ConnectionLost { summary, kind } = &mapped {
                        let prev = std::mem::replace(
                            &mut *guard,
                            ClientSlot::Broken {
                                summary: summary.clone(),
                                kind: *kind,
                            },
                        );
                        drop(guard);
                        if let ClientSlot::Connected(client) = prev {
                            let _ = client.close().await;
                        }
                    }
                    Err(mapped)
                }
            },
            ClientSlot::Broken { summary, kind } => Err(EventTransportError::ConnectionLost {
                summary: summary.clone(),
                kind: *kind,
            }),
            ClientSlot::Closed => Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is closed".to_owned(),
                kind: None,
            }),
        }
    }

    async fn list_events_page(
        &self,
        params: ListEventsParams,
    ) -> Result<ListEventsResult, EventTransportError> {
        let mut guard = tokio::select! {
            biased;
            _ = self.close_cancel.cancelled() => {
                return Err(EventTransportError::ConnectionLost {
                    summary: "MCP event connection is closed".to_owned(),
                    kind: None,
                });
            }
            guard = self.slot.lock() => guard,
        };
        match &mut *guard {
            ClientSlot::Connected(client) => {
                let res = tokio::select! {
                    biased;
                    _ = self.close_cancel.cancelled() => {
                        return Err(EventTransportError::ConnectionLost {
                            summary: "MCP event connection is closed".to_owned(),
                            kind: None,
                        });
                    }
                    res = client.list_events_page(params) => res,
                };
                match res {
                    Ok(page) => Ok(page),
                    Err(err) => {
                        let still_usable = client.is_usable();
                        let mapped =
                            map_client_error(self.transport_kind, "events/list", err, still_usable);
                        if let EventTransportError::ConnectionLost { summary, kind } = &mapped {
                            let prev = std::mem::replace(
                                &mut *guard,
                                ClientSlot::Broken {
                                    summary: summary.clone(),
                                    kind: *kind,
                                },
                            );
                            drop(guard);
                            if let ClientSlot::Connected(client) = prev {
                                let _ = client.close().await;
                            }
                        }
                        Err(mapped)
                    }
                }
            }
            ClientSlot::Broken { summary, kind } => Err(EventTransportError::ConnectionLost {
                summary: summary.clone(),
                kind: *kind,
            }),
            ClientSlot::Closed => Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is closed".to_owned(),
                kind: None,
            }),
        }
    }

    async fn poll_events(
        &self,
        params: PollEventsParams,
    ) -> Result<PollEventsResult, PollTransportError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(PollTransportError::ConnectionLost {
                summary: "MCP event connection is closed".to_owned(),
                kind: None,
            });
        }
        // Run `poll_events_once` in a cancel-isolated task so dropping a single
        // binding's poll future never leaves the shared `McpClient` marked
        // unusable for peer bindings; connection shutdown still interrupts it
        // immediately via `close_cancel`.
        let slot = self.slot.clone();
        let close_cancel = self.close_cancel.clone();
        let transport_kind = self.transport_kind;
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let mut guard = tokio::select! {
                biased;
                _ = close_cancel.cancelled() => {
                    let _ = tx.send(Err(PollTransportError::ConnectionLost {
                        summary: "MCP event connection is closed".to_owned(),
                        kind: None,
                    }));
                    return;
                }
                guard = slot.lock() => guard,
            };
            let result = match &mut *guard {
                ClientSlot::Connected(client) => {
                    let res = tokio::select! {
                        biased;
                        _ = close_cancel.cancelled() => {
                            let _ = tx.send(Err(PollTransportError::ConnectionLost {
                                summary: "MCP event connection is closed".to_owned(),
                                kind: None,
                            }));
                            return;
                        }
                        res = client.poll_events_once(params) => res,
                    };
                    match res {
                        Ok(page) => Ok(page),
                        Err(err) => {
                            let mapped = map_poll_error(transport_kind, err);
                            let still_usable = client.is_usable();
                            let mark_broken = match &mapped {
                                PollTransportError::ConnectionLost { summary, kind } => {
                                    Some((summary.clone(), *kind))
                                }
                                _ if !still_usable => {
                                    Some(("MCP event connection became unusable".to_owned(), None))
                                }
                                _ => None,
                            };
                            if let Some((summary, kind)) = mark_broken {
                                let prev = std::mem::replace(
                                    &mut *guard,
                                    ClientSlot::Broken { summary, kind },
                                );
                                drop(guard);
                                if let ClientSlot::Connected(client) = prev {
                                    let _ = client.close().await;
                                }
                            }
                            Err(mapped)
                        }
                    }
                }
                ClientSlot::Broken { summary, kind } => Err(PollTransportError::ConnectionLost {
                    summary: summary.clone(),
                    kind: *kind,
                }),
                ClientSlot::Closed => Err(PollTransportError::ConnectionLost {
                    summary: "MCP event connection is closed".to_owned(),
                    kind: None,
                }),
            };
            let _ = tx.send(result);
        });
        rx.await.unwrap_or_else(|_| {
            Err(PollTransportError::ConnectionLost {
                summary: "MCP event poll task exited unexpectedly".to_owned(),
                kind: None,
            })
        })
    }

    async fn open_stream(
        &self,
        params: StreamEventsParams,
    ) -> Result<Box<dyn EventStreamReader>, EventTransportError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is closed".to_owned(),
                kind: None,
            });
        }
        // Acquire the client mutex only while opening the stream (`events/stream`
        // request + initial `notifications/events/active`). `uxc_mcp::McpClient::
        // open_event_stream` restores `usable = true` before awaiting and drops
        // its `EventStream` (cancelling the route and sending `notifications/
        // cancelled` on stdio or aborting the SSE reader on HTTP) if this future
        // is cancelled mid-open. Once opened, the returned `EventStream` is read
        // and closed completely independently without holding the client mutex.
        let mut guard = tokio::select! {
            biased;
            _ = self.close_cancel.cancelled() => {
                return Err(EventTransportError::ConnectionLost {
                    summary: "MCP event connection is closed".to_owned(),
                    kind: None,
                });
            }
            guard = self.slot.lock() => guard,
        };
        match &mut *guard {
            ClientSlot::Connected(client) => {
                let open_res = tokio::select! {
                    biased;
                    _ = self.close_cancel.cancelled() => {
                        return Err(EventTransportError::ConnectionLost {
                            summary: "MCP event connection is closed".to_owned(),
                            kind: None,
                        });
                    }
                    res = client.open_event_stream(params) => res,
                };
                match open_res {
                    Ok(stream) => {
                        drop(guard);
                        Ok(Box::new(UxcEventStreamReader {
                            stream: Some(stream),
                            transport_kind: self.transport_kind,
                        }))
                    }
                    Err(err) => {
                        let still_usable = client.is_usable();
                        let mapped = map_client_error(
                            self.transport_kind,
                            "events/stream",
                            err,
                            still_usable,
                        );
                        if let EventTransportError::ConnectionLost { summary, kind } = &mapped {
                            let prev = std::mem::replace(
                                &mut *guard,
                                ClientSlot::Broken {
                                    summary: summary.clone(),
                                    kind: *kind,
                                },
                            );
                            drop(guard);
                            if let ClientSlot::Connected(client) = prev {
                                let _ = client.close().await;
                            }
                        }
                        Err(mapped)
                    }
                }
            }
            ClientSlot::Broken { summary, kind } => Err(EventTransportError::ConnectionLost {
                summary: summary.clone(),
                kind: *kind,
            }),
            ClientSlot::Closed => Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is closed".to_owned(),
                kind: None,
            }),
        }
    }

    async fn close(&self) -> Result<(), EventTransportError> {
        self.closed.store(true, Ordering::Release);
        self.close_cancel.cancel();
        let prev = {
            let mut guard = self.slot.lock().await;
            std::mem::replace(&mut *guard, ClientSlot::Closed)
        };
        if let ClientSlot::Connected(client) = prev {
            let _ = client.close().await;
        }
        Ok(())
    }
}

struct UxcEventStreamReader {
    stream: Option<EventStream>,
    transport_kind: &'static str,
}

#[async_trait]
impl EventStreamReader for UxcEventStreamReader {
    async fn next(&mut self) -> Result<Option<EventStreamMessage>, StreamReadError> {
        let Some(stream) = self.stream.as_mut() else {
            return Ok(None);
        };
        match stream.recv().await {
            Some(EventStreamMessage::Ended { reason }) => {
                self.stream = None;
                match reason {
                    EventStreamEndReason::Overflow => Err(StreamReadError::StreamOverflow),
                    EventStreamEndReason::Disconnected => {
                        if self.transport_kind == "stdio" {
                            Err(StreamReadError::ConnectionLost {
                                summary: "MCP stdio event connection disconnected".to_owned(),
                                kind: None,
                            })
                        } else {
                            // Streamable HTTP runs one SSE response per stream on the
                            // shared client; a single response closing without a final
                            // frame does not by itself prove the shared client/session
                            // is dead. Reopen this stream cleanly; if the server or
                            // session is actually gone, `open_stream` reports
                            // `ConnectionLost` and triggers unified instance recovery.
                            Ok(None)
                        }
                    }
                    EventStreamEndReason::Rejected {
                        code,
                        message,
                        data,
                    } => Err(map_stream_rejected(
                        code,
                        Some(message.as_str()),
                        data.as_ref(),
                    )),
                    _ => Ok(None),
                }
            }
            Some(EventStreamMessage::Terminated) => {
                self.stream = None;
                Ok(Some(EventStreamMessage::Terminated))
            }
            Some(other) => Ok(Some(other)),
            None => {
                self.stream = None;
                Ok(None)
            }
        }
    }

    async fn cancel(mut self: Box<Self>) -> Result<(), EventTransportError> {
        if let Some(stream) = self.stream.take() {
            stream.close();
        }
        Ok(())
    }
}
