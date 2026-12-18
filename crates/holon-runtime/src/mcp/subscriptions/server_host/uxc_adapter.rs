//! Production `uxc-mcp` adapter for [`super::McpServerHost`] (`#5582`).
//!
//! Integration boundary (`holon-run/uxc#517`):
//! - Holon does **not** parse MCP stdio framing directly or build a second
//!   protocol multiplexer.
//! - On the currently pinned `uxc-mcp` revision (`8c94b2a3a363`), `McpClient`
//!   supports only one active `events/stream` handle per connection. This
//!   adapter runs a single active stream directly through `McpClient` and fails
//!   closed with [`EventTransportError::MultiplexingUnavailable`] on a second
//!   concurrent stream on the same connection until `holon-run/uxc#517` lands.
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
use tokio::sync::Mutex as AsyncMutex;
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
            client: Arc::new(AsyncMutex::new(Some(client))),
            closed: Arc::new(AtomicBool::new(false)),
        }))
    }
}

struct UxcMultiplexedConnection {
    home_dir: PathBuf,
    connector_id: String,
    transport_kind: &'static str,
    installation: ConnectorInstanceConfigFile,
    credential_lock: crate::mcp::credentials::CredentialLock,
    credential_revision: Option<String>,
    client: Arc<AsyncMutex<Option<McpClient>>>,
    closed: Arc<AtomicBool>,
}

impl UxcMultiplexedConnection {
    async fn connect_secondary_http_client(&self) -> Result<McpClient, EventTransportError> {
        let (options, fresh_revision) = build_connect_options_with_fingerprint(
            &self.home_dir,
            &self.connector_id,
            &self.installation,
            self.credential_lock.clone(),
        )
        .await
        .map_err(|err| EventTransportError::ConnectionLost {
            summary: err.to_string(),
            kind: diagnosis::host_failure(&err, self.transport_kind),
        })?;
        if fresh_revision != self.credential_revision {
            return Err(EventTransportError::ConnectionLost {
                summary: "MCP connector credential revision changed before stream open".to_owned(),
                kind: Some(McpSubscriptionFailureKind::CredentialsUnavailable),
            });
        }
        let mut client = McpClient::connect(options).await.map_err(|err| {
            EventTransportError::ConnectionLost {
                summary: err.to_string(),
                kind: diagnosis::client_failure(&err, self.transport_kind),
            }
        })?;
        let _ = client
            .discover()
            .await
            .map_err(|err| self.map_client_error("server/discover", err))?;
        Ok(client)
    }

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

    fn map_client_error(&self, op: &'static str, err: McpError) -> EventTransportError {
        let kind = diagnosis::client_failure(&err, self.transport_kind);
        if err.remote_category(CURSOR_EXPIRED_CODES).is_some() {
            return EventTransportError::CursorExpired {
                summary: format!("MCP {op}: resume cursor expired or out of replay window"),
            };
        }
        let summary = if self.transport_kind == "stdio" {
            stdio_poll_error_summary(op, &err)
        } else {
            err.to_string()
        };
        match err {
            McpError::Disconnected | McpError::Timeout => {
                EventTransportError::ConnectionLost { summary, kind }
            }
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
}

#[async_trait]
impl MultiplexedEventConnection for UxcMultiplexedConnection {
    async fn discover(&self) -> Result<EventServerDiscovery, EventTransportError> {
        let mut guard = self.client.lock().await;
        let Some(client) = guard.as_mut() else {
            return Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is unavailable for discover".to_owned(),
                kind: None,
            });
        };
        let discovery = client
            .discover()
            .await
            .map_err(|err| self.map_client_error("server/discover", err))?;
        Ok(EventServerDiscovery {
            events_capable: discovery.capabilities.events,
            server_name: discovery.server_info.as_ref().map(|info| info.name.clone()),
            server_version: discovery
                .server_info
                .as_ref()
                .map(|info| info.version.clone()),
        })
    }

    async fn list_events_page(
        &self,
        params: ListEventsParams,
    ) -> Result<ListEventsResult, EventTransportError> {
        let mut guard = self.client.lock().await;
        let Some(client) = guard.as_mut() else {
            return Err(EventTransportError::ConnectionLost {
                summary: "MCP event connection is unavailable for events/list".to_owned(),
                kind: None,
            });
        };
        client
            .list_events_page(params)
            .await
            .map_err(|err| self.map_client_error("events/list", err))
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
        let mut guard = self.client.lock().await;
        if let Some(client) = guard.as_mut() {
            return client
                .poll_events_once(params)
                .await
                .map_err(|err| self.map_poll_error(err));
        }
        drop(guard);

        if self.transport_kind == "streamable_http" {
            let mut secondary =
                self.connect_secondary_http_client()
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
            summary: EventTransportError::MultiplexingUnavailable.to_string(),
            kind: Some(McpSubscriptionFailureKind::InvalidConfiguration),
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
        let taken_primary = {
            let mut guard = self.client.lock().await;
            guard.take()
        };
        let (mut client, is_primary) = match taken_primary {
            Some(client) => (client, true),
            None if self.transport_kind == "streamable_http" => {
                (self.connect_secondary_http_client().await?, false)
            }
            None => return Err(EventTransportError::MultiplexingUnavailable),
        };

        match client.open_event_stream(params).await {
            Ok(handle) => Ok(Box::new(UxcEventStreamReader {
                client: Some(client),
                handle: Some(handle),
                return_slot: is_primary.then(|| self.client.clone()),
                closed: self.closed.clone(),
            })),
            Err(err) => {
                let mapped = self.map_client_error("events/stream", err);
                let is_connection_lost =
                    matches!(mapped, EventTransportError::ConnectionLost { .. });
                if is_connection_lost || !is_primary {
                    let _ = client.close().await;
                } else {
                    let mut guard = self.client.lock().await;
                    *guard = Some(client);
                }
                Err(mapped)
            }
        }
    }

    async fn close(&self) -> Result<(), EventTransportError> {
        self.closed.store(true, Ordering::Release);
        let client = {
            let mut guard = self.client.lock().await;
            guard.take()
        };
        if let Some(client) = client {
            let _ = client.close().await;
        }
        Ok(())
    }
}

struct UxcEventStreamReader {
    client: Option<McpClient>,
    handle: Option<EventStreamHandle>,
    return_slot: Option<Arc<AsyncMutex<Option<McpClient>>>>,
    closed: Arc<AtomicBool>,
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
            if let Some(handle) = self.handle.take() {
                let _ = client.close_event_stream(handle).await;
            }
            if let Some(slot) = self.return_slot.as_ref() {
                if !self.closed.load(Ordering::Acquire) {
                    let mut guard = slot.lock().await;
                    if guard.is_none() && !self.closed.load(Ordering::Acquire) {
                        *guard = Some(client);
                        return Ok(());
                    }
                }
            }
            let _ = client.close().await;
        }
        Ok(())
    }
}
