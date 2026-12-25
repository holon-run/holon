//! HTTP control endpoints for MCP inbox subscriptions (`holon inbox sub`) and
//! host-proxied on-demand MCP tool calls (`holon mcp <list|tools|call>`).

use super::{
    authentication_error_response, authorize_control, control::declared_control_caller,
    error_response, http_error, inbox::authorize_inbox_target, ApiJson, AppState,
    HttpErrorEnvelope,
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use holon_runtime::mcp::{
    McpClientErrorKind, McpConnectorSessionKillResult, McpConnectorSessionListResult,
    McpConnectorSessionRestartResult, McpHostError, McpInstallationListResult,
    McpSubscriptionAddRequest, McpSubscriptionAddResult, McpSubscriptionDiagnosticItem,
    McpSubscriptionRemoveResult, McpSubscriptionSummary, McpToolCallOutcome, McpToolListResult,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

type HttpResult<T> = Result<T, (StatusCode, Json<Value>)>;

fn mcp_error(error: McpHostError) -> (StatusCode, Json<Value>) {
    match error {
        McpHostError::SourceUnavailable(message) => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("source_unavailable", message),
        ),
        McpHostError::AmbiguousSource {
            event_name,
            candidates,
        } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "ambiguous_source",
                format!("multiple granted MCP installations offer event '{event_name}'; specify connector_id"),
            )
            .extension("event_name", event_name)
            .extension("candidates", candidates),
        ),
        McpHostError::SourceConflict(message) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("source_conflict", message),
        ),
        McpHostError::GrantDenied(message) => http_error(
            StatusCode::FORBIDDEN,
            HttpErrorEnvelope::new("mcp_grant_denied", message),
        ),
        McpHostError::InvalidArguments(message) => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("mcp_invalid_arguments", message),
        ),
        McpHostError::UnsupportedCapability(message) => http_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            HttpErrorEnvelope::new("mcp_unsupported_capability", message),
        ),
        McpHostError::SubscriptionNotFound(message) => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("subscription_not_found", message),
        ),
        McpHostError::SessionNotFound(message) => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("session_not_found", message),
        ),
        McpHostError::StdioLaunchFailed { kind, message } => match kind {
            holon_runtime::mcp::StdioLaunchFailureKind::MissingCommand => http_error(
                StatusCode::BAD_REQUEST,
                HttpErrorEnvelope::new("mcp_runtime_tool_missing", message),
            ),
            holon_runtime::mcp::StdioLaunchFailureKind::StartupOrDependencyFailed => http_error(
                StatusCode::BAD_GATEWAY,
                HttpErrorEnvelope::new("mcp_dependency_launch_failed", message),
            ),
        },
        McpHostError::UpstreamHttpStatus { status } => http_error(
            StatusCode::BAD_GATEWAY,
            HttpErrorEnvelope::new(
                "connector_upstream_http_error",
                format!("Upstream HTTP {status}"),
            )
            .extension("upstream_status", status),
        ),
        ref err @ McpHostError::Client(_) => {
            let message = err.to_string();
            match err.client_error_kind() {
                Some(McpClientErrorKind::Configuration) => http_error(
                    StatusCode::BAD_REQUEST,
                    HttpErrorEnvelope::new("mcp_configuration_error", message),
                ),
                Some(McpClientErrorKind::Authentication) => http_error(
                    StatusCode::BAD_GATEWAY,
                    HttpErrorEnvelope::new("mcp_authentication_failed", message),
                ),
                Some(McpClientErrorKind::Timeout) => http_error(
                    StatusCode::GATEWAY_TIMEOUT,
                    HttpErrorEnvelope::new("mcp_timeout", message),
                ),
                Some(McpClientErrorKind::UnsupportedCapability) => http_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    HttpErrorEnvelope::new("mcp_unsupported_capability", message),
                ),
                _ => http_error(
                    StatusCode::BAD_GATEWAY,
                    HttpErrorEnvelope::new("mcp_transport_error", message),
                ),
            }
        }
        McpHostError::Storage(err) => error_response(err),
    }
}

// ── Inbox MCP Subscription endpoints ───────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxMcpSubscriptionListResponse {
    pub ok: bool,
    pub agent_id: String,
    pub items: Vec<McpSubscriptionSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxMcpSubscriptionDiagnosticListResponse {
    pub ok: bool,
    pub agent_id: String,
    pub items: Vec<McpSubscriptionDiagnosticItem>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxMcpSubscriptionDiagnosticStatusResponse {
    pub ok: bool,
    pub subscription: McpSubscriptionDiagnosticItem,
}

#[derive(Deserialize)]
pub(super) struct SubscriptionQuery {
    view: Option<SubscriptionView>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SubscriptionView {
    Diagnosis,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxMcpSubscriptionAddResponse {
    pub ok: bool,
    pub agent_id: String,
    #[serde(flatten)]
    pub subscription: McpSubscriptionAddResult,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxMcpSubscriptionStatusResponse {
    pub ok: bool,
    pub subscription: McpSubscriptionSummary,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxMcpSubscriptionRemoveResponse {
    pub ok: bool,
    #[serde(flatten)]
    pub removed: McpSubscriptionRemoveResult,
}

pub(super) async fn subscriptions_list(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<SubscriptionQuery>,
) -> HttpResult<Response> {
    authorize_inbox_target(&headers, &state, &agent_id)?;
    if query.view == Some(SubscriptionView::Diagnosis) {
        let items = state
            .host
            .mcp_subscription_diagnostics(&agent_id, None)
            .await
            .map_err(mcp_error)?;
        return Ok(Json(InboxMcpSubscriptionDiagnosticListResponse {
            ok: true,
            agent_id,
            items,
        })
        .into_response());
    }
    let items = state
        .host
        .mcp_list_subscriptions(&agent_id)
        .await
        .map_err(mcp_error)?;
    Ok(Json(InboxMcpSubscriptionListResponse {
        ok: true,
        agent_id,
        items,
    })
    .into_response())
}

pub(super) async fn subscriptions_add(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<McpSubscriptionAddRequest>,
) -> HttpResult<Json<InboxMcpSubscriptionAddResponse>> {
    authorize_inbox_target(&headers, &state, &agent_id)?;
    let subscription = state
        .host
        .mcp_add_subscription(&agent_id, request)
        .await
        .map_err(mcp_error)?;
    Ok(Json(InboxMcpSubscriptionAddResponse {
        ok: true,
        agent_id,
        subscription,
    }))
}

pub(super) async fn subscriptions_status(
    State(state): State<Arc<AppState>>,
    Path((agent_id, binding_id)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<SubscriptionQuery>,
) -> HttpResult<Response> {
    authorize_inbox_target(&headers, &state, &agent_id)?;
    if query.view == Some(SubscriptionView::Diagnosis) {
        let subscription = state
            .host
            .mcp_subscription_diagnostics(&agent_id, Some(&binding_id))
            .await
            .map_err(mcp_error)?
            .into_iter()
            .next()
            .ok_or_else(|| {
                mcp_error(McpHostError::SubscriptionNotFound(
                    "subscription not found".into(),
                ))
            })?;
        return Ok(Json(InboxMcpSubscriptionDiagnosticStatusResponse {
            ok: true,
            subscription,
        })
        .into_response());
    }
    let subscription = state
        .host
        .mcp_subscription_status(&agent_id, &binding_id)
        .await
        .map_err(mcp_error)?;
    Ok(Json(InboxMcpSubscriptionStatusResponse {
        ok: true,
        subscription,
    })
    .into_response())
}

pub(super) async fn subscriptions_remove(
    State(state): State<Arc<AppState>>,
    Path((agent_id, binding_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> HttpResult<Json<InboxMcpSubscriptionRemoveResponse>> {
    authorize_inbox_target(&headers, &state, &agent_id)?;
    let removed = state
        .host
        .mcp_remove_subscription(&agent_id, &binding_id)
        .await
        .map_err(mcp_error)?;
    Ok(Json(InboxMcpSubscriptionRemoveResponse {
        ok: true,
        removed,
    }))
}

// ── Host-proxied MCP Tool endpoints ────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
pub struct McpInstallationListResponse {
    pub ok: bool,
    #[serde(flatten)]
    pub result: McpInstallationListResult,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct McpToolListResponse {
    pub ok: bool,
    pub agent_id: String,
    #[serde(flatten)]
    pub result: McpToolListResult,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpToolCallRequest {
    pub tool_name: String,
    #[serde(default)]
    pub arguments: Option<Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct McpToolCallResponse {
    pub ok: bool,
    pub agent_id: String,
    #[serde(flatten)]
    pub result: McpToolCallOutcome,
}

pub(super) async fn installations_list(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
) -> HttpResult<Json<McpInstallationListResponse>> {
    authorize_inbox_target(&headers, &state, &agent_id)?;
    let result = state
        .host
        .mcp_list_installations(&agent_id)
        .map_err(mcp_error)?;
    Ok(Json(McpInstallationListResponse { ok: true, result }))
}

pub(super) async fn tools_list(
    State(state): State<Arc<AppState>>,
    Path((agent_id, connector_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> HttpResult<Json<McpToolListResponse>> {
    authorize_inbox_target(&headers, &state, &agent_id)?;
    let result = state
        .host
        .mcp_list_tools(&agent_id, &connector_id)
        .await
        .map_err(mcp_error)?;
    Ok(Json(McpToolListResponse {
        ok: true,
        agent_id,
        result,
    }))
}

pub(super) async fn tools_call(
    State(state): State<Arc<AppState>>,
    Path((agent_id, connector_id)): Path<(String, String)>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<McpToolCallRequest>,
) -> HttpResult<Json<McpToolCallResponse>> {
    authorize_inbox_target(&headers, &state, &agent_id)?;
    let result = state
        .host
        .mcp_call_tool(
            &agent_id,
            &connector_id,
            &request.tool_name,
            request.arguments,
        )
        .await
        .map_err(mcp_error)?;
    Ok(Json(McpToolCallResponse {
        ok: true,
        agent_id,
        result,
    }))
}

// ── Connector MCP Session management endpoints ─────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectorSessionsQuery {
    #[serde(default)]
    agent_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct McpConnectorSessionListResponse {
    pub ok: bool,
    #[serde(flatten)]
    pub result: McpConnectorSessionListResult,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConnectorSessionKillRequest {
    pub session_key: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct McpConnectorSessionKillResponse {
    pub ok: bool,
    #[serde(flatten)]
    pub result: McpConnectorSessionKillResult,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct McpConnectorSessionRestartResponse {
    pub ok: bool,
    #[serde(flatten)]
    pub result: McpConnectorSessionRestartResult,
}

pub(super) async fn connector_sessions_list(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<ConnectorSessionsQuery>,
) -> HttpResult<Json<McpConnectorSessionListResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let _ = declared_control_caller(&headers)?;
    let result = state
        .host
        .mcp_list_connector_sessions(&connector_id, query.agent_id.as_deref())
        .await
        .map_err(mcp_error)?;
    Ok(Json(McpConnectorSessionListResponse { ok: true, result }))
}

pub(super) async fn connector_session_kill(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<McpConnectorSessionKillRequest>,
) -> HttpResult<Json<McpConnectorSessionKillResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let _ = declared_control_caller(&headers)?;
    let result = state
        .host
        .mcp_kill_connector_session(&connector_id, &request.session_key)
        .await
        .map_err(mcp_error)?;
    Ok(Json(McpConnectorSessionKillResponse { ok: true, result }))
}

pub(super) async fn connector_sessions_restart(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
) -> HttpResult<Json<McpConnectorSessionRestartResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let _ = declared_control_caller(&headers)?;
    let result = state
        .host
        .mcp_restart_connector_sessions(&connector_id)
        .await
        .map_err(mcp_error)?;
    Ok(Json(McpConnectorSessionRestartResponse {
        ok: true,
        result,
    }))
}

#[cfg(test)]
mod tests;
