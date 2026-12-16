//! Thin `uxc-mcp` transport adapter implementing [`ExclusiveSourceConnector`]
//! and [`ExclusiveSourceConnection`] over `uxc_mcp::McpClient`.
//!
//! This adapter is not wired into production `subscriptions.rs` workers until
//! `#5476` connects durable `holon-inbox` fan-out.

use super::{
    classify_consumption_declaration, validate_resolve_params, ConsumptionPath,
    ExclusiveSourceConnection, ExclusiveSourceConnector, ResolveSubscriptionRequest,
    ResolvedSourceSubscription, SourceCollectError, SourceHostConnectionSpec, SourceHostError,
    SourceStopError, ALLOWED_STRUCTURED_ERROR_CODES,
};
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use uxc_mcp::{
    CollectEventsParams, CollectEventsResult, EventDescriptor, ListEventsParams, McpClient,
    McpConnectOptions, McpError, ResolveEventParams,
};

const MAX_EVENT_CATALOG_PAGES: usize = 16;

/// Resolves connector transport options for a given `connector_id` alias.
/// Keeps credential injection inside Holon's host boundary without exposing
/// secrets in `ExclusiveHostKey` or `events/resolve` payloads.
#[async_trait]
pub trait McpConnectOptionsProvider: Send + Sync {
    async fn connect_options(
        &self,
        connector_id: &str,
    ) -> Result<McpConnectOptions, SourceHostError>;
}

/// `uxc_mcp::McpClient`-backed implementation of [`ExclusiveSourceConnector`].
pub struct UxcExclusiveSourceConnector {
    options_provider: Arc<dyn McpConnectOptionsProvider>,
}

impl UxcExclusiveSourceConnector {
    pub fn new(options_provider: Arc<dyn McpConnectOptionsProvider>) -> Self {
        Self { options_provider }
    }
}

#[async_trait]
impl ExclusiveSourceConnector for UxcExclusiveSourceConnector {
    async fn resolve(
        &self,
        request: &ResolveSubscriptionRequest,
    ) -> Result<ResolvedSourceSubscription, SourceHostError> {
        let mut params = ResolveEventParams::new(request.event_name.clone());
        params.arguments = request.arguments.clone();
        if !request.installation_scope.is_empty() {
            params.installation_scope = Some(request.installation_scope.clone());
        }
        validate_resolve_params(&params)?;

        let options = self
            .options_provider
            .connect_options(&request.connector_id)
            .await?;
        let mut client = McpClient::connect(options)
            .await
            .map_err(map_resolve_mcp_error)?;

        let result = async {
            let discovery = client.discover().await.map_err(map_resolve_mcp_error)?;
            if !discovery.capabilities.events {
                return Err(SourceHostError::UnsupportedCapability(
                    "MCP installation does not advertise io.modelcontextprotocol/events",
                ));
            }
            let descriptor = find_descriptor(&mut client, &request.event_name).await?;
            let path =
                classify_consumption_declaration(&descriptor, request.known_exclusive_source)?;
            let ConsumptionPath::ExclusiveSingleConsumer { recovery } = path else {
                return Err(SourceHostError::NotExclusiveSource {
                    event_name: request.event_name.clone(),
                });
            };
            let resolved = client
                .resolve_event(params)
                .await
                .map_err(map_resolve_mcp_error)?;
            Ok(ResolvedSourceSubscription {
                declared_recovery: Some(recovery),
                resolved,
            })
        }
        .await;

        let _ = client.close().await;
        result
    }

    async fn open_connection(
        &self,
        spec: &SourceHostConnectionSpec,
    ) -> Result<Arc<dyn ExclusiveSourceConnection>, SourceHostError> {
        let options = self
            .options_provider
            .connect_options(&spec.connector_id)
            .await?;
        let mut client = McpClient::connect(options)
            .await
            .map_err(map_resolve_mcp_error)?;
        let discovery = match client.discover().await {
            Ok(d) => d,
            Err(err) => {
                let _ = client.close().await;
                return Err(map_resolve_mcp_error(err));
            }
        };
        if !discovery.capabilities.events {
            let _ = client.close().await;
            return Err(SourceHostError::UnsupportedCapability(
                "MCP installation does not advertise io.modelcontextprotocol/events",
            ));
        }
        Ok(Arc::new(UxcSourceConnection {
            client: AsyncMutex::new(Some(client)),
        }))
    }
}

struct UxcSourceConnection {
    client: AsyncMutex<Option<McpClient>>,
}

#[async_trait]
impl ExclusiveSourceConnection for UxcSourceConnection {
    async fn collect(
        &self,
        params: CollectEventsParams,
        cancel: CancellationToken,
    ) -> Result<CollectEventsResult, SourceCollectError> {
        let mut guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(SourceCollectError::Cancelled),
            guard = self.client.lock() => guard,
        };
        let Some(client) = guard.as_mut() else {
            return Err(SourceCollectError::Stopped);
        };
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(SourceCollectError::Cancelled),
            res = client.collect_events_once(params) => res,
        };
        outcome.map_err(map_collect_mcp_error)
    }

    async fn stop(&self) -> Result<(), SourceStopError> {
        let client = self.client.lock().await.take();
        if let Some(client) = client {
            client
                .close()
                .await
                .map_err(|_| SourceStopError::new("failed to close MCP client connection"))?;
        }
        Ok(())
    }
}

async fn find_descriptor(
    client: &mut McpClient,
    event_name: &str,
) -> Result<EventDescriptor, SourceHostError> {
    let mut cursor = None;
    for _ in 0..MAX_EVENT_CATALOG_PAGES {
        let page = client
            .list_events_page(ListEventsParams { cursor })
            .await
            .map_err(map_resolve_mcp_error)?;
        if let Some(found) = page.events.into_iter().find(|d| d.name == event_name) {
            return Ok(found);
        }
        match page.next_cursor {
            Some(next) if !next.is_empty() => cursor = Some(next),
            _ => break,
        }
    }
    Err(SourceHostError::DescriptorNotFound {
        event_name: event_name.to_owned(),
    })
}

fn map_resolve_mcp_error(error: McpError) -> SourceHostError {
    if let Some(structured) = error.structured_remote_error() {
        let code = structured
            .code(ALLOWED_STRUCTURED_ERROR_CODES)
            .unwrap_or("PROTOCOL_ERROR");
        return match code {
            "UNSUPPORTED_CONTRACT_VERSION" => {
                SourceHostError::UnsupportedContractVersion { version: -1 }
            }
            "AUTHENTICATION_FAILED" | "PERMISSION_DENIED" => SourceHostError::AuthorizationDenied {
                reason: "upstream authentication or permission denied",
            },
            "IDENTITY_UNAVAILABLE" => SourceHostError::IdentityUnavailable {
                code: "IDENTITY_UNAVAILABLE",
            },
            _ => SourceHostError::ResolveFailed {
                code,
                json_rpc_code: error.json_rpc_code(),
            },
        };
    }
    if error.is_authentication() {
        return SourceHostError::AuthorizationDenied {
            reason: "upstream authentication failed",
        };
    }
    if matches!(error, McpError::UnsupportedCapability) {
        return SourceHostError::UnsupportedCapability(
            "MCP server does not support exclusive events contract",
        );
    }
    SourceHostError::ResolveFailed {
        code: if error.is_disconnected() {
            "UPSTREAM_UNAVAILABLE"
        } else {
            "PROTOCOL_ERROR"
        },
        json_rpc_code: error.json_rpc_code(),
    }
}

pub(super) fn map_collect_mcp_error(error: McpError) -> SourceCollectError {
    if let Some(structured) = error.structured_remote_error() {
        let code = structured
            .code(ALLOWED_STRUCTURED_ERROR_CODES)
            .unwrap_or("PROTOCOL_ERROR");
        if code == "GET_UPDATES_CONFLICT" {
            return SourceCollectError::Conflict {
                retry_after_ms: structured.retry_after_ms,
                json_rpc_code: error.json_rpc_code(),
            };
        }
        if structured.retryable {
            return SourceCollectError::Retryable {
                code,
                retry_after_ms: structured.retry_after_ms,
                json_rpc_code: error.json_rpc_code(),
            };
        }
        return SourceCollectError::NonRetryable {
            code,
            json_rpc_code: error.json_rpc_code(),
        };
    }
    if error.json_rpc_code() == Some(-32000)
        && error.remote_category(&["GET_UPDATES_CONFLICT"]) == Some("GET_UPDATES_CONFLICT")
    {
        return SourceCollectError::Conflict {
            retry_after_ms: None,
            json_rpc_code: Some(-32000),
        };
    }
    if error.is_authentication() {
        return SourceCollectError::NonRetryable {
            code: "AUTHENTICATION_FAILED",
            json_rpc_code: error.json_rpc_code(),
        };
    }
    if error.is_disconnected() || matches!(error, McpError::Timeout) {
        return SourceCollectError::Retryable {
            code: "UPSTREAM_UNAVAILABLE",
            retry_after_ms: None,
            json_rpc_code: error.json_rpc_code(),
        };
    }
    if matches!(error, McpError::CollectCursorType { .. }) {
        return SourceCollectError::NonRetryable {
            code: "INVALID_CURSOR",
            json_rpc_code: error.json_rpc_code(),
        };
    }
    SourceCollectError::NonRetryable {
        code: "PROTOCOL_ERROR",
        json_rpc_code: error.json_rpc_code(),
    }
}
