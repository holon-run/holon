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
    keys::ServerInstanceSpec, EventServerDiscovery, EventServerFactory, EventStreamReader,
    EventTransportError, MultiplexedEventConnection, PollTransportError, StreamReadError,
};
use crate::mcp::{
    credentials::build_connect_options_with_fingerprint,
    diagnosis,
    subscriptions::{is_get_updates_conflict, stdio_poll_error_summary},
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
    McpClient, McpError, PollEventsParams, PollEventsResult, StreamEventsParams,
};

const CURSOR_EXPIRED_CODES: &[&str] = &["CURSOR_EXPIRED", "OUT_OF_WINDOW"];
const AUTH_ERROR_CODES: &[&str] = &["AUTHENTICATION_FAILED", "PERMISSION_DENIED"];
const INVALID_REQUEST_CODES: &[&str] = &["INVALID_ARGUMENTS", "INVALID_CURSOR"];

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
    if err.remote_category(CURSOR_EXPIRED_CODES).is_some()
        || err
            .structured_remote_error()
            .and_then(|e| e.code(CURSOR_EXPIRED_CODES))
            .is_some()
    {
        return EventTransportError::CursorExpired {
            summary: format!("MCP {op}: resume cursor expired or out of replay window"),
        };
    }
    let summary = if transport_kind == "stdio" {
        stdio_poll_error_summary(op, &err)
    } else {
        err.to_string()
    };
    if err.is_disconnected() || !still_usable {
        return EventTransportError::ConnectionLost { summary, kind };
    }
    if err.remote_category(INVALID_REQUEST_CODES).is_some()
        || err
            .structured_remote_error()
            .and_then(|e| e.code(INVALID_REQUEST_CODES))
            .is_some()
        || matches!(err.json_rpc_code(), Some(-32601 | -32602))
    {
        return EventTransportError::StreamRejected {
            summary,
            kind: kind.or(Some(McpSubscriptionFailureKind::InvalidConfiguration)),
            retryable: false,
        };
    }
    if err.remote_category(AUTH_ERROR_CODES).is_some()
        || err
            .structured_remote_error()
            .and_then(|e| e.code(AUTH_ERROR_CODES))
            .is_some()
        || err.is_authentication()
    {
        let retryable = err
            .structured_remote_error()
            .map(|e| e.retryable)
            .unwrap_or(true);
        return EventTransportError::StreamRejected {
            summary,
            kind: Some(McpSubscriptionFailureKind::CredentialsUnavailable),
            retryable,
        };
    }
    match err {
        McpError::UnsupportedCapability | McpError::Configuration => {
            EventTransportError::StreamRejected {
                summary,
                kind: kind.or(Some(McpSubscriptionFailureKind::InvalidConfiguration)),
                retryable: false,
            }
        }
        McpError::Timeout
        | McpError::Protocol {
            json_rpc_code: None,
        } if op != "events/stream" => EventTransportError::ConnectionLost { summary, kind },
        other => {
            let retryable = other
                .structured_remote_error()
                .map(|e| e.retryable)
                .unwrap_or(true);
            EventTransportError::StreamRejected {
                summary,
                kind,
                retryable,
            }
        }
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
/// [`StreamReadError::StreamFailed`] without copying untrusted `message` or raw
/// `data` fields.
pub(super) fn map_stream_rejected(code: i64, data: Option<&Value>) -> StreamReadError {
    let raw_code = data
        .and_then(Value::as_object)
        .and_then(|obj| obj.get("code"))
        .and_then(Value::as_str);
    let structured_retryable = data
        .and_then(Value::as_object)
        .and_then(|obj| obj.get("retryable"))
        .and_then(Value::as_bool);

    if raw_code.is_some_and(|c| CURSOR_EXPIRED_CODES.contains(&c)) {
        return StreamReadError::StreamFailed {
            summary: format!(
                "MCP events/stream rejected (JSON-RPC code: {code}): resume cursor expired or out of replay window"
            ),
            kind: Some(McpSubscriptionFailureKind::InvalidConfiguration),
            retryable: false,
            cursor_expired: true,
        };
    }
    if raw_code.is_some_and(|c| AUTH_ERROR_CODES.contains(&c)) {
        return StreamReadError::StreamFailed {
            summary: format!(
                "MCP events/stream rejected (JSON-RPC code: {code}): authentication or permission failed"
            ),
            kind: Some(McpSubscriptionFailureKind::CredentialsUnavailable),
            retryable: structured_retryable.unwrap_or(true),
            cursor_expired: false,
        };
    }
    if raw_code.is_some_and(|c| INVALID_REQUEST_CODES.contains(&c))
        || matches!(code, -32601 | -32602)
    {
        return StreamReadError::StreamFailed {
            summary: format!(
                "MCP events/stream rejected (JSON-RPC code: {code}): invalid stream request"
            ),
            kind: Some(McpSubscriptionFailureKind::InvalidConfiguration),
            retryable: false,
            cursor_expired: false,
        };
    }
    StreamReadError::StreamFailed {
        summary: format!("MCP events/stream rejected (JSON-RPC code: {code})"),
        kind: None,
        retryable: structured_retryable.unwrap_or(true),
        cursor_expired: false,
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
                    EventStreamEndReason::Rejected { code, data, .. } => {
                        Err(map_stream_rejected(code, data.as_ref()))
                    }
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
