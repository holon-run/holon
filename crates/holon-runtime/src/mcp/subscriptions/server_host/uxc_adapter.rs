//! Production `uxc-mcp` adapter for [`super::McpServerHost`] (`#5582`).
//!
//! Integration boundary (`holon-run/uxc#517`):
//! - Holon does **not** parse MCP stdio framing directly or build a second
//!   protocol multiplexer.
//! - On the currently pinned `uxc-mcp` revision (`8c94b2a3a363`), `McpClient`
//!   supports only one active `events/stream` handle per connection. This
//!   adapter runs a single active stream directly through `McpClient` and fails
//!   closed with [`EventTransportError::MultiplexingUnavailable`] on a second
//!   concurrent stdio stream on the same connection (without silently spawning
//!   a second child process); peers wait for slot release or `holon-run/uxc#517`.
//! - Once `holon-run/uxc#517` provides multiplexed stream handles on
//!   `McpClient`, only this adapter file needs updating to delegate concurrent
//!   `open_stream` calls to the new `uxc-mcp` API.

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
use holon_config::ConnectorInstanceConfigFile;
use holon_inbox::McpSubscriptionFailureKind;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::{oneshot, Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;
use uxc_mcp::{
    EventStreamHandle, EventStreamMessage, ListEventsParams, ListEventsResult, McpClient, McpError,
    PollEventsParams, PollEventsResult, StreamEventsParams,
};

const CURSOR_EXPIRED_CODES: &[&str] = &["CURSOR_EXPIRED", "OUT_OF_WINDOW"];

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
            home_dir: spec.home_dir.clone(),
            connector_id: spec.connector_id.clone(),
            transport_kind: spec.transport_kind,
            installation: spec.installation.clone(),
            credential_lock: spec.credential_lock.clone(),
            credential_revision: spec.credential_revision.clone(),
            slot: Arc::new(AsyncMutex::new(PrimaryClientSlot::Idle(client))),
            slot_notify: Arc::new(Notify::new()),
            closed: Arc::new(AtomicBool::new(false)),
            close_cancel: CancellationToken::new(),
        }))
    }
}

enum PrimaryClientSlot {
    Idle(McpClient),
    InUseByStream,
    Broken {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
    Closed,
}

struct UxcMultiplexedConnection {
    home_dir: PathBuf,
    connector_id: String,
    transport_kind: &'static str,
    installation: ConnectorInstanceConfigFile,
    credential_lock: crate::mcp::credentials::CredentialLock,
    credential_revision: Option<String>,
    slot: Arc<AsyncMutex<PrimaryClientSlot>>,
    slot_notify: Arc<Notify>,
    closed: Arc<AtomicBool>,
    close_cancel: CancellationToken,
}

fn map_client_error(
    transport_kind: &'static str,
    op: &'static str,
    err: McpError,
) -> EventTransportError {
    let kind = diagnosis::client_failure(&err, transport_kind);
    if err.remote_category(CURSOR_EXPIRED_CODES).is_some() {
        return EventTransportError::CursorExpired {
            summary: format!("MCP {op}: resume cursor expired or out of replay window"),
        };
    }
    let summary = if transport_kind == "stdio" {
        stdio_poll_error_summary(op, &err)
    } else {
        err.to_string()
    };
    match err {
        McpError::Disconnected
        | McpError::Timeout
        | McpError::Protocol {
            json_rpc_code: None,
        } => EventTransportError::ConnectionLost { summary, kind },
        McpError::UnsupportedCapability | McpError::Configuration => {
            EventTransportError::StreamRejected {
                summary,
                kind: kind.or(Some(McpSubscriptionFailureKind::InvalidConfiguration)),
                retryable: false,
            }
        }
        _ => EventTransportError::StreamRejected {
            summary,
            kind,
            retryable: true,
        },
    }
}

async fn return_or_close_primary(
    slot: Arc<AsyncMutex<PrimaryClientSlot>>,
    slot_notify: Arc<Notify>,
    closed: Arc<AtomicBool>,
    client: McpClient,
    broken: Option<(String, Option<McpSubscriptionFailureKind>)>,
) {
    {
        let mut guard = slot.lock().await;
        if closed.load(Ordering::Acquire) || matches!(*guard, PrimaryClientSlot::Closed) {
            *guard = PrimaryClientSlot::Closed;
        } else if let Some((summary, kind)) = broken {
            *guard = PrimaryClientSlot::Broken { summary, kind };
        } else {
            *guard = PrimaryClientSlot::Idle(client);
            slot_notify.notify_waiters();
            return;
        }
    }
    let _ = client.close().await;
    slot_notify.notify_waiters();
}

async fn connect_secondary_http_client(
    home_dir: PathBuf,
    connector_id: String,
    transport_kind: &'static str,
    installation: ConnectorInstanceConfigFile,
    credential_lock: crate::mcp::credentials::CredentialLock,
    credential_revision: Option<String>,
) -> Result<McpClient, EventTransportError> {
    let (options, fresh_revision) = build_connect_options_with_fingerprint(
        &home_dir,
        &connector_id,
        &installation,
        credential_lock,
    )
    .await
    .map_err(|err| EventTransportError::ConnectionLost {
        summary: err.to_string(),
        kind: diagnosis::host_failure(&err, transport_kind),
    })?;
    if fresh_revision != credential_revision {
        return Err(EventTransportError::ConnectionLost {
            summary: "MCP connector credential revision changed before stream open".to_owned(),
            kind: Some(McpSubscriptionFailureKind::CredentialsUnavailable),
        });
    }
    let mut client =
        McpClient::connect(options)
            .await
            .map_err(|err| EventTransportError::ConnectionLost {
                summary: err.to_string(),
                kind: diagnosis::client_failure(&err, transport_kind),
            })?;
    let _ = client
        .discover()
        .await
        .map_err(|err| map_client_error(transport_kind, "server/discover", err))?;
    Ok(client)
}

impl UxcMultiplexedConnection {
    fn map_poll_error(&self, err: McpError) -> PollTransportError {
        if self.transport_kind == "stdio" && is_get_updates_conflict(&err) {
            return PollTransportError::Conflict {
                summary: stdio_poll_error_summary("events/poll", &err),
            };
        }
        let kind = diagnosis::client_failure(&err, self.transport_kind);
        let summary = if self.transport_kind == "stdio" {
            stdio_poll_error_summary("events/poll", &err)
        } else {
            err.to_string()
        };
        // Preserve existing poll retry semantics: only validated stdio
        // GET_UPDATES_CONFLICT keeps the transport; other poll failures
        // trigger unified connection recovery.
        PollTransportError::ConnectionLost { summary, kind }
    }
}

#[async_trait]
impl MultiplexedEventConnection for UxcMultiplexedConnection {
    async fn discover(&self) -> Result<EventServerDiscovery, EventTransportError> {
        let mut guard = self.slot.lock().await;
        match &mut *guard {
            PrimaryClientSlot::Idle(client) => match client.discover().await {
                Ok(discovery) => Ok(EventServerDiscovery {
                    events_capable: discovery.capabilities.events,
                    server_name: discovery.server_info.as_ref().map(|info| info.name.clone()),
                    server_version: discovery
                        .server_info
                        .as_ref()
                        .map(|info| info.version.clone()),
                }),
                Err(err) => {
                    let mapped = map_client_error(self.transport_kind, "server/discover", err);
                    if let EventTransportError::ConnectionLost { summary, kind } = &mapped {
                        let prev = std::mem::replace(
                            &mut *guard,
                            PrimaryClientSlot::Broken {
                                summary: summary.clone(),
                                kind: *kind,
                            },
                        );
                        drop(guard);
                        if let PrimaryClientSlot::Idle(client) = prev {
                            let _ = client.close().await;
                        }
                        self.slot_notify.notify_waiters();
                    }
                    Err(mapped)
                }
            },
            PrimaryClientSlot::Broken { summary, kind } => {
                Err(EventTransportError::ConnectionLost {
                    summary: summary.clone(),
                    kind: *kind,
                })
            }
            PrimaryClientSlot::Closed => Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is closed".to_owned(),
                kind: None,
            }),
            PrimaryClientSlot::InUseByStream => Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is unavailable for discover".to_owned(),
                kind: None,
            }),
        }
    }

    async fn list_events_page(
        &self,
        params: ListEventsParams,
    ) -> Result<ListEventsResult, EventTransportError> {
        let mut guard = self.slot.lock().await;
        match &mut *guard {
            PrimaryClientSlot::Idle(client) => match client.list_events_page(params).await {
                Ok(page) => Ok(page),
                Err(err) => {
                    let mapped = map_client_error(self.transport_kind, "events/list", err);
                    if let EventTransportError::ConnectionLost { summary, kind } = &mapped {
                        let prev = std::mem::replace(
                            &mut *guard,
                            PrimaryClientSlot::Broken {
                                summary: summary.clone(),
                                kind: *kind,
                            },
                        );
                        drop(guard);
                        if let PrimaryClientSlot::Idle(client) = prev {
                            let _ = client.close().await;
                        }
                        self.slot_notify.notify_waiters();
                    }
                    Err(mapped)
                }
            },
            PrimaryClientSlot::Broken { summary, kind } => {
                Err(EventTransportError::ConnectionLost {
                    summary: summary.clone(),
                    kind: *kind,
                })
            }
            PrimaryClientSlot::Closed => Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is closed".to_owned(),
                kind: None,
            }),
            PrimaryClientSlot::InUseByStream => Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is unavailable for events/list".to_owned(),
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
        // Serialize `events/poll` requests cleanly over the single shared
        // `McpClient` connection (1 process, 1 connection, N independent polls,
        // 0 streams — works immediately without `holon-run/uxc#517`).
        let mut guard = self.slot.lock().await;
        match &mut *guard {
            PrimaryClientSlot::Idle(client) => match client.poll_events_once(params).await {
                Ok(page) => return Ok(page),
                Err(err) => {
                    let mapped = self.map_poll_error(err);
                    if let PollTransportError::ConnectionLost { summary, kind } = &mapped {
                        let prev = std::mem::replace(
                            &mut *guard,
                            PrimaryClientSlot::Broken {
                                summary: summary.clone(),
                                kind: *kind,
                            },
                        );
                        drop(guard);
                        if let PrimaryClientSlot::Idle(client) = prev {
                            let _ = client.close().await;
                        }
                        self.slot_notify.notify_waiters();
                    }
                    return Err(mapped);
                }
            },
            PrimaryClientSlot::Broken { summary, kind } => {
                return Err(PollTransportError::ConnectionLost {
                    summary: summary.clone(),
                    kind: *kind,
                });
            }
            PrimaryClientSlot::Closed => {
                return Err(PollTransportError::ConnectionLost {
                    summary: "MCP event connection is closed".to_owned(),
                    kind: None,
                });
            }
            PrimaryClientSlot::InUseByStream => {}
        }
        drop(guard);

        if self.transport_kind == "streamable_http" {
            let mut secondary = connect_secondary_http_client(
                self.home_dir.clone(),
                self.connector_id.clone(),
                self.transport_kind,
                self.installation.clone(),
                self.credential_lock.clone(),
                self.credential_revision.clone(),
            )
            .await
            .map_err(|err| match err {
                EventTransportError::ConnectionLost { summary, kind } => {
                    PollTransportError::ConnectionLost { summary, kind }
                }
                other => PollTransportError::RequestFailed {
                    summary: other.to_string(),
                    kind: None,
                },
            })?;
            let result = secondary
                .poll_events_once(params)
                .await
                .map_err(|err| self.map_poll_error(err));
            let _ = secondary.close().await;
            return result;
        }

        Err(PollTransportError::RequestFailed {
            summary: "MCP event connection is currently occupied by an active stdio stream \
                      (waiting for slot release or holon-run/uxc#517)"
                .to_owned(),
            kind: None,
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
        // Take exclusive ownership of the single-stream `McpClient` for the
        // duration of this stream. Once `holon-run/uxc#517` lands, `McpClient`
        // will expose concurrent stream handles without moving the client.
        //
        // For stdio/package child processes, never silently spawn a second
        // process — fail closed with `MultiplexingUnavailable`. For stateless
        // Streamable HTTP endpoints (no child process), open a secondary HTTP
        // stream client within the same verified credential revision so
        // existing concurrent HTTP streams continue working until `uxc#517`.
        //
        // Both primary and secondary `open_event_stream` calls execute inside
        // a spawned task so cancelling a single binding's `open_stream` future
        // never drops the shared `McpClient` mid-handshake or strands the slot.
        let primary_client = {
            let mut guard = self.slot.lock().await;
            match &*guard {
                PrimaryClientSlot::Closed => {
                    return Err(EventTransportError::ConnectionLost {
                        summary: "MCP event connection is closed".to_owned(),
                        kind: None,
                    });
                }
                PrimaryClientSlot::Broken { summary, kind } => {
                    return Err(EventTransportError::ConnectionLost {
                        summary: summary.clone(),
                        kind: *kind,
                    });
                }
                PrimaryClientSlot::Idle(_) => {
                    match std::mem::replace(&mut *guard, PrimaryClientSlot::InUseByStream) {
                        PrimaryClientSlot::Idle(client) => Some(client),
                        _ => unreachable!(),
                    }
                }
                PrimaryClientSlot::InUseByStream => None,
            }
        };

        let (tx, rx) = oneshot::channel();
        if let Some(mut client) = primary_client {
            let slot = self.slot.clone();
            let slot_notify = self.slot_notify.clone();
            let closed = self.closed.clone();
            let close_cancel = self.close_cancel.clone();
            let transport_kind = self.transport_kind;
            tokio::spawn(async move {
                let open_result = tokio::select! {
                    biased;
                    _ = close_cancel.cancelled() => {
                        return_or_close_primary(slot, slot_notify, closed, client, None).await;
                        let _ = tx.send(Err(EventTransportError::ConnectionLost {
                            summary: "MCP event connection is closed".to_owned(),
                            kind: None,
                        }));
                        return;
                    }
                    res = client.open_event_stream(params) => res,
                };
                match open_result {
                    Ok(handle) => {
                        let reader: Box<dyn EventStreamReader> = Box::new(UxcEventStreamReader {
                            client: Some(client),
                            handle: Some(handle),
                            return_slot: Some(slot),
                            slot_notify: Some(slot_notify),
                            closed,
                        });
                        if let Err(Ok(reader)) = tx.send(Ok(reader)) {
                            // Caller cancelled `open_stream` while awaiting:
                            // cleanly cancel the stream and return the primary
                            // client to `Idle` without killing the process.
                            let _ = reader.cancel().await;
                        }
                    }
                    Err(err) => {
                        let mapped = map_client_error(transport_kind, "events/stream", err);
                        let broken = match &mapped {
                            EventTransportError::ConnectionLost { summary, kind } => {
                                Some((summary.clone(), *kind))
                            }
                            _ => None,
                        };
                        return_or_close_primary(slot, slot_notify, closed, client, broken).await;
                        let _ = tx.send(Err(mapped));
                    }
                }
            });
            return rx.await.unwrap_or_else(|_| {
                Err(EventTransportError::ConnectionLost {
                    summary: "MCP event stream open task exited unexpectedly".to_owned(),
                    kind: None,
                })
            });
        }

        if self.transport_kind == "streamable_http" {
            let home_dir = self.home_dir.clone();
            let connector_id = self.connector_id.clone();
            let transport_kind = self.transport_kind;
            let installation = self.installation.clone();
            let credential_lock = self.credential_lock.clone();
            let credential_revision = self.credential_revision.clone();
            let closed = self.closed.clone();
            let close_cancel = self.close_cancel.clone();
            tokio::spawn(async move {
                let connected = tokio::select! {
                    biased;
                    _ = close_cancel.cancelled() => {
                        let _ = tx.send(Err(EventTransportError::ConnectionLost {
                            summary: "MCP event connection is closed".to_owned(),
                            kind: None,
                        }));
                        return;
                    }
                    res = connect_secondary_http_client(
                        home_dir,
                        connector_id,
                        transport_kind,
                        installation,
                        credential_lock,
                        credential_revision,
                    ) => res,
                };
                let mut client = match connected {
                    Ok(client) => client,
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        return;
                    }
                };
                let open_result = tokio::select! {
                    biased;
                    _ = close_cancel.cancelled() => {
                        let _ = client.close().await;
                        let _ = tx.send(Err(EventTransportError::ConnectionLost {
                            summary: "MCP event connection is closed".to_owned(),
                            kind: None,
                        }));
                        return;
                    }
                    res = client.open_event_stream(params) => res,
                };
                match open_result {
                    Ok(handle) => {
                        let reader: Box<dyn EventStreamReader> = Box::new(UxcEventStreamReader {
                            client: Some(client),
                            handle: Some(handle),
                            return_slot: None,
                            slot_notify: None,
                            closed,
                        });
                        if let Err(Ok(reader)) = tx.send(Ok(reader)) {
                            let _ = reader.cancel().await;
                        }
                    }
                    Err(err) => {
                        let mapped = map_client_error(transport_kind, "events/stream", err);
                        let _ = client.close().await;
                        let _ = tx.send(Err(mapped));
                    }
                }
            });
            return rx.await.unwrap_or_else(|_| {
                Err(EventTransportError::ConnectionLost {
                    summary: "MCP event stream open task exited unexpectedly".to_owned(),
                    kind: None,
                })
            });
        }

        Err(EventTransportError::MultiplexingUnavailable)
    }

    async fn wait_slot_available(&self) {
        loop {
            let notified = self.slot_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let guard = self.slot.lock().await;
                if !matches!(*guard, PrimaryClientSlot::InUseByStream) {
                    return;
                }
            }
            notified.await;
        }
    }

    async fn close(&self) -> Result<(), EventTransportError> {
        self.closed.store(true, Ordering::Release);
        self.close_cancel.cancel();
        let prev = {
            let mut guard = self.slot.lock().await;
            std::mem::replace(&mut *guard, PrimaryClientSlot::Closed)
        };
        self.slot_notify.notify_waiters();
        if let PrimaryClientSlot::Idle(client) = prev {
            let _ = client.close().await;
        }
        Ok(())
    }
}

struct UxcEventStreamReader {
    client: Option<McpClient>,
    handle: Option<EventStreamHandle>,
    return_slot: Option<Arc<AsyncMutex<PrimaryClientSlot>>>,
    slot_notify: Option<Arc<Notify>>,
    closed: Arc<AtomicBool>,
}

impl Drop for UxcEventStreamReader {
    fn drop(&mut self) {
        let Some(mut client) = self.client.take() else {
            return;
        };
        let handle = self.handle.take();
        let return_slot = self.return_slot.take();
        let slot_notify = self.slot_notify.take();
        let closed = self.closed.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                if let Some(handle) = handle {
                    let _ = client.close_event_stream(handle).await;
                }
                if let (Some(slot), Some(notify)) = (return_slot, slot_notify) {
                    return_or_close_primary(slot, notify, closed, client, None).await;
                } else {
                    let _ = client.close().await;
                }
            });
        }
    }
}

#[async_trait]
impl EventStreamReader for UxcEventStreamReader {
    async fn next(&mut self) -> Result<Option<EventStreamMessage>, StreamReadError> {
        let (Some(client), Some(handle)) = (self.client.as_mut(), self.handle.as_mut()) else {
            return Ok(None);
        };
        match client.next_event_message(handle).await {
            Some(msg) => Ok(Some(msg)),
            None => Ok(None),
        }
    }

    async fn cancel(mut self: Box<Self>) -> Result<(), EventTransportError> {
        if let Some(mut client) = self.client.take() {
            let close_err = if let Some(handle) = self.handle.take() {
                client.close_event_stream(handle).await.err()
            } else {
                None
            };
            let return_slot = self.return_slot.take();
            let slot_notify = self.slot_notify.take();
            if let (Some(slot), Some(notify)) = (return_slot, slot_notify) {
                let broken = close_err.and_then(|err| match err {
                    McpError::Disconnected | McpError::Timeout => Some((
                        "MCP event connection lost while closing stream".to_owned(),
                        None,
                    )),
                    _ => None,
                });
                return_or_close_primary(slot, notify, self.closed.clone(), client, broken).await;
                return Ok(());
            }
            let _ = client.close().await;
        }
        Ok(())
    }
}
