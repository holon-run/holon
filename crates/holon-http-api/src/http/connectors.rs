//! Daemon-only connector management over the control plane (#5140).
//!
//! Shared connector definitions decide which local programs the daemon
//! launches and where existing credentials are sent, so definition-level
//! writes (`add`/overwrite, `remove`, enable/disable) require trusted
//! management admission: the Unix control socket, a valid control token, or
//! an authenticated session. Loopback TCP without a token never writes
//! shared definitions (#5140 requirement 2). Online reads and per-agent
//! `bind`/`sync`/`unbind` keep the generic `authorize_control` admission used
//! by the rest of the control plane; caller declarations are audit
//! provenance only and never gate these operations.
//!
//! Every mutation appends exactly one audit event before the config change is
//! committed. When the audit write fails, the change is not committed and no
//! sync is started.

use super::{
    authenticate_session, authentication_error_response, authorize_control,
    authorize_control_token_credential, bad_request, control::declared_control_caller,
    error_response, http_error, ApiJson, AppState, AuditEvent, AuthenticationError,
    AuthenticationResult, HttpErrorEnvelope,
};
use crate::config::{
    credential_store_path, load_credential_store_at, load_persisted_config_at,
    normalize_credential_profile_id, validate_http_connector_credential_profile,
    ConnectorBindingConfigFile, ConnectorConfigFile, ConnectorInstanceConfigFile,
    McpEventBindingConfigFile, PersistedConfigTransaction,
};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use holon_domain::ids::validate_agent_id_format;
use holon_runtime::mcp::{invalidate_scoped_indexes, schema};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

type HttpResult<T> = Result<T, (StatusCode, Json<Value>)>;

const DEFINITION_AUDIT_KIND: &str = "connector_definition_write";
const BINDING_AUDIT_KIND: &str = "connector_binding_write";
const SYNC_AUDIT_KIND: &str = "connector_sync";

/// Shared-definition writes require trusted management admission: trusted
/// local (Unix control socket), an authenticated session, or the independent
/// static control token where the control plane admits it. This excludes the
/// generic Local-mode fallback for loopback TCP with no credential.
pub(crate) fn authorize_trusted_management(
    headers: &HeaderMap,
    state: &AppState,
) -> AuthenticationResult<()> {
    if state.uses_trusted_local_admission() {
        return Ok(());
    }
    if state.host.config().auth.mode == crate::authentication::AuthenticationMode::Oidc {
        return authorize_control(headers, state);
    }
    let session_error = match authenticate_session(headers, state) {
        Ok(_) => return Ok(()),
        Err(error @ AuthenticationError::Infrastructure(_)) => Some(error),
        Err(AuthenticationError::Rejected(_)) => None,
    };
    let token_result = if state.host.config().control_token.is_some() {
        authorize_control_token_credential(headers, state)
    } else {
        Err(AuthenticationError::Rejected(
            "shared connector definition writes require trusted management admission: \
             use the unix control socket, a control token, or an authenticated session",
        ))
    };
    token_result.map_err(|rejection| session_error.unwrap_or(rejection))
}

/// Audit provenance for connector management: the declared caller agent when
/// present, empty otherwise. Never a gate.
fn audit_source(headers: &HeaderMap) -> HttpResult<String> {
    Ok(declared_control_caller(headers)?
        .map(str::to_owned)
        .unwrap_or_default())
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorDefinitionSummary {
    pub connector_id: String,
    pub enabled: bool,
    pub description: Option<String>,
    pub transport: String,
    pub credential_profile: Option<String>,
    pub env_keys: Vec<String>,
    pub min_poll_interval_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub request_timeout_ms: Option<u64>,
    pub close_timeout_ms: Option<u64>,
    pub idle_ttl_secs: Option<u64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorBindingEventSummary {
    pub event_name: String,
    pub allowed_argument_keys: Vec<String>,
    pub allowed_delivery: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorBindingSummary {
    pub agent_id: String,
    pub tools: Vec<String>,
    pub events: Vec<ConnectorBindingEventSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorDefinitionListResponse {
    pub instances: Vec<ConnectorDefinitionSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorDefinitionShowResponse {
    pub instance: ConnectorDefinitionSummary,
    pub bindings: Vec<ConnectorBindingSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorDefinitionWriteResponse {
    #[serde(flatten)]
    pub instance: ConnectorDefinitionSummary,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorDefinitionRemoveResponse {
    pub connector_id: String,
    pub removed: bool,
    pub removed_bindings: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectorEnabledRequest {
    pub enabled: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorBindingWriteResponse {
    pub agent_id: String,
    pub connector_id: String,
    pub bound: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorBindingRemoveResponse {
    pub agent_id: String,
    pub connector_id: String,
    pub unbound: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectorBindingUpsertRequest {
    /// Granted tool names; `*` grants every tool. Defaults to `["*"]` when
    /// both tools and events are empty.
    pub tools: Vec<String>,
    /// Granted MCP event bindings with argument and delivery constraints.
    pub events: Vec<McpEventBindingConfigFile>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectorBindingRemoveRequest {
    /// Tool names to remove; `*` clears the tool grant. Empty removes the
    /// whole binding.
    pub tools: Vec<String>,
    /// Event names to remove. Empty removes the whole binding.
    pub events: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectorSyncRequest {
    /// Restrict the sync to one connector; omit to sync every enabled
    /// connector.
    pub connector_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorSyncRow {
    pub connector_id: String,
    pub synced: bool,
    /// Operations the schema sync skipped, keyed by operation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_operations: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorSyncResponse {
    pub instances: Vec<ConnectorSyncRow>,
}

fn validate_segment(value: &str, label: &str) -> anyhow::Result<()> {
    if value.is_empty()
        || value.len() > 128
        || matches!(value, "." | "..")
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        anyhow::bail!("invalid {label}");
    }
    Ok(())
}

fn validate_agent_selector(agent_id: &str) -> anyhow::Result<()> {
    if agent_id != "*" {
        validate_agent_id_format(agent_id)?;
    }
    Ok(())
}

fn installation_summary(
    connector_id: &str,
    installation: &ConnectorInstanceConfigFile,
) -> ConnectorDefinitionSummary {
    ConnectorDefinitionSummary {
        connector_id: connector_id.to_owned(),
        enabled: installation.enabled,
        description: installation.description.clone(),
        transport: installation.transport.kind_str().to_owned(),
        credential_profile: installation.credential_profile.clone(),
        env_keys: installation.env.keys().cloned().collect(),
        min_poll_interval_ms: installation.min_poll_interval_ms,
        connect_timeout_ms: installation.connect_timeout_ms,
        request_timeout_ms: installation.request_timeout_ms,
        close_timeout_ms: installation.close_timeout_ms,
        idle_ttl_secs: installation.idle_ttl_secs,
    }
}

fn grant_summary(grant: &ConnectorBindingConfigFile) -> ConnectorBindingSummary {
    ConnectorBindingSummary {
        agent_id: grant.agent_id.clone(),
        tools: grant.tools.clone(),
        events: grant
            .events
            .iter()
            .map(|event| ConnectorBindingEventSummary {
                event_name: event.event_name.clone(),
                allowed_argument_keys: event.allowed_arguments.keys().cloned().collect(),
                allowed_delivery: event.allowed_delivery.clone(),
            })
            .collect(),
    }
}

fn validate_credential_binding(
    home: &std::path::Path,
    installation: &ConnectorInstanceConfigFile,
) -> anyhow::Result<()> {
    if installation.transport.is_mcp() {
        return Ok(());
    }
    let Some(profile_id) = &installation.credential_profile else {
        return Ok(());
    };
    let store = load_credential_store_at(&credential_store_path(home)).map_err(|_| {
        anyhow::anyhow!("cannot validate connector credentials; check the Holon credential store")
    })?;
    let profile = store.profiles.get(profile_id).ok_or_else(|| {
        anyhow::anyhow!(
            "connector credential profile is missing; configure it before installing or \
             granting the connector"
        )
    })?;
    validate_http_connector_credential_profile(profile)
}

fn get_installation<'a>(
    connectors: &'a ConnectorConfigFile,
    id: &str,
) -> anyhow::Result<&'a ConnectorInstanceConfigFile> {
    validate_segment(id, "connector ID")?;
    connectors
        .instances
        .get(id)
        .ok_or_else(|| anyhow::anyhow!("unknown connector '{id}'"))
}

fn load_connectors(state: &AppState) -> anyhow::Result<ConnectorConfigFile> {
    Ok(load_persisted_config_at(&state.host.config().config_file_path)?.connectors)
}

fn append_connector_audit(
    state: &AppState,
    agent_id: Option<&str>,
    kind: &str,
    data: Value,
) -> anyhow::Result<()> {
    state
        .host
        .runtime_db()
        .audit_events()
        .append(agent_id, &AuditEvent::legacy(kind, data))?;
    Ok(())
}

/// Map config edit failures onto control-plane statuses: unknown connectors
/// are 404, validation problems are 400, anything else is a runtime error.
fn edit_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    let message = error.to_string();
    if message.starts_with("unknown connector") {
        return http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("connector_not_found", message),
        );
    }
    bad_request(message)
}

fn audit_unavailable(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        HttpErrorEnvelope::new(
            "audit_unavailable",
            format!("connector change not committed: audit write failed ({error})"),
        ),
    )
}

/// Apply one connector mutation under the config write lock. The
/// single-change audit event is written before the commit, so an audit
/// failure aborts without saving (#5140 fail-closed audit).
fn commit_connector_mutation(
    state: &AppState,
    agent_id: Option<&str>,
    audit: Value,
    apply: impl FnOnce(&mut ConnectorConfigFile) -> anyhow::Result<()>,
) -> Result<(), (StatusCode, Json<Value>)> {
    let config = state.host.config();
    let transaction =
        PersistedConfigTransaction::begin(&config.config_file_path).map_err(edit_error)?;
    let mut stored = transaction.load().map_err(edit_error)?;
    apply(&mut stored.connectors).map_err(edit_error)?;
    stored.connectors.validate().map_err(edit_error)?;
    let kind = if agent_id.is_some() {
        BINDING_AUDIT_KIND
    } else {
        DEFINITION_AUDIT_KIND
    };
    append_connector_audit(state, agent_id, kind, audit).map_err(audit_unavailable)?;
    transaction.save(&stored).map_err(edit_error)?;
    Ok(())
}

async fn spawn_config_task<T, F>(task: F) -> HttpResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, (StatusCode, Json<Value>)> + Send + 'static,
{
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|error| error_response(anyhow::anyhow!("connector task failed: {error}")))?
}

pub(super) async fn definitions_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> HttpResult<Json<ConnectorDefinitionListResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let state_for_read = state.clone();
    let instances = spawn_config_task(move || {
        let connectors = load_connectors(&state_for_read).map_err(edit_error)?;
        Ok(connectors
            .instances
            .iter()
            .map(|(id, installation)| installation_summary(id, installation))
            .collect())
    })
    .await?;
    Ok(Json(ConnectorDefinitionListResponse { instances }))
}

pub(super) async fn definition_show(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
) -> HttpResult<Json<ConnectorDefinitionShowResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let state_for_read = state.clone();
    let connector_id_for_read = connector_id.clone();
    let (instance, bindings) = spawn_config_task(move || {
        let connectors = load_connectors(&state_for_read).map_err(edit_error)?;
        let installation =
            get_installation(&connectors, &connector_id_for_read).map_err(edit_error)?;
        let instance = installation_summary(&connector_id_for_read, installation);
        let bindings = connectors
            .bindings
            .iter()
            .filter(|grant| grant.connector_id == connector_id_for_read)
            .map(grant_summary)
            .collect();
        Ok((instance, bindings))
    })
    .await?;
    Ok(Json(ConnectorDefinitionShowResponse { instance, bindings }))
}

pub(super) async fn definition_put(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    ApiJson(definition): ApiJson<ConnectorInstanceConfigFile>,
) -> HttpResult<Json<ConnectorDefinitionWriteResponse>> {
    authorize_trusted_management(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let state_for_write = state.clone();
    let connector_id_for_write = connector_id.clone();
    let (instance, sync_target) = spawn_config_task(move || {
        definition_put_blocking(
            &state_for_write,
            &connector_id_for_write,
            definition,
            &source,
        )
    })
    .await?;
    if let Some((home, id, installation)) = sync_target {
        // Best-effort parity with the CLI add path: a saved enabled MCP
        // definition gets its schema refreshed, failures only warn.
        if let Err(error) = schema::sync_installation(&home, &id, &installation).await {
            tracing::warn!("connector {id:?} saved; schema sync failed: {error}");
        }
    }
    Ok(Json(ConnectorDefinitionWriteResponse { instance }))
}

fn definition_put_blocking(
    state: &AppState,
    connector_id: &str,
    mut definition: ConnectorInstanceConfigFile,
    source: &str,
) -> Result<
    (
        ConnectorDefinitionSummary,
        Option<(PathBuf, String, ConnectorInstanceConfigFile)>,
    ),
    (StatusCode, Json<Value>),
> {
    validate_segment(connector_id, "connector ID").map_err(edit_error)?;
    let home = state.host.config().home_dir.clone();
    let existing_enabled = load_connectors(state)
        .map_err(edit_error)?
        .instances
        .get(connector_id)
        .map(|installation| installation.enabled);
    // Parity with the CLI add rule: overwriting a disabled definition keeps
    // it disabled unless the definition is new.
    definition.enabled = definition.enabled && existing_enabled.unwrap_or(true);
    if let Some(profile) = definition.credential_profile.as_deref() {
        definition.credential_profile = Some(
            normalize_credential_profile_id(profile)
                .map_err(edit_error)?
                .to_owned(),
        );
    }
    definition.validate(connector_id).map_err(edit_error)?;
    validate_credential_binding(&home, &definition).map_err(edit_error)?;
    let operation = if existing_enabled.is_some() {
        "overwrite"
    } else {
        "add"
    };
    let audit = json!({
        "source": source,
        "agent_id": Value::Null,
        "connector_id": connector_id,
        "operation": operation,
        "result": "applied",
    });
    let enabled = definition.enabled;
    let is_mcp = definition.transport.is_mcp();
    commit_connector_mutation(state, None, audit, |connectors| {
        connectors
            .instances
            .insert(connector_id.to_owned(), definition.clone());
        Ok(())
    })?;
    let instance = installation_summary(connector_id, &definition);
    let sync_target = if enabled && is_mcp {
        Some((home, connector_id.to_owned(), definition))
    } else {
        None
    };
    Ok((instance, sync_target))
}

pub(super) async fn definition_set_enabled(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ConnectorEnabledRequest>,
) -> HttpResult<Json<ConnectorDefinitionWriteResponse>> {
    authorize_trusted_management(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let state_for_write = state.clone();
    let connector_id_for_write = connector_id.clone();
    let instance = spawn_config_task(move || {
        definition_set_enabled_blocking(
            &state_for_write,
            &connector_id_for_write,
            request.enabled,
            &source,
        )
    })
    .await?;
    Ok(Json(ConnectorDefinitionWriteResponse { instance }))
}

fn definition_set_enabled_blocking(
    state: &AppState,
    connector_id: &str,
    enabled: bool,
    source: &str,
) -> Result<ConnectorDefinitionSummary, (StatusCode, Json<Value>)> {
    let audit = json!({
        "source": source,
        "agent_id": Value::Null,
        "connector_id": connector_id,
        "operation": if enabled { "enable" } else { "disable" },
        "result": "applied",
    });
    let mut summary = None;
    commit_connector_mutation(state, None, audit, |connectors| {
        let installation = get_installation(connectors, connector_id)?;
        if enabled {
            installation.validate(connector_id)?;
        }
        let installation = connectors
            .instances
            .get_mut(connector_id)
            .expect("get_installation verified the connector exists");
        installation.enabled = enabled;
        summary = Some(installation_summary(connector_id, installation));
        Ok(())
    })?;
    Ok(summary.expect("commit applied the enabled change"))
}

pub(super) async fn definition_remove(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
) -> HttpResult<Json<ConnectorDefinitionRemoveResponse>> {
    authorize_trusted_management(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let state_for_write = state.clone();
    let connector_id_for_write = connector_id.clone();
    let removed_bindings = spawn_config_task(move || {
        definition_remove_blocking(&state_for_write, &connector_id_for_write, &source)
    })
    .await?;
    Ok(Json(ConnectorDefinitionRemoveResponse {
        connector_id,
        removed: true,
        removed_bindings,
    }))
}

fn definition_remove_blocking(
    state: &AppState,
    connector_id: &str,
    source: &str,
) -> Result<usize, (StatusCode, Json<Value>)> {
    let home = state.host.config().home_dir.clone();
    let audit = json!({
        "source": source,
        "agent_id": Value::Null,
        "connector_id": connector_id,
        "operation": "remove",
        "result": "applied",
    });
    let mut removed_bindings = 0usize;
    commit_connector_mutation(state, None, audit, |connectors| {
        get_installation(connectors, connector_id)?;
        connectors.instances.remove(connector_id);
        let before = connectors.bindings.len();
        connectors
            .bindings
            .retain(|grant| grant.connector_id != connector_id);
        removed_bindings = before - connectors.bindings.len();
        Ok(())
    })?;
    // Cache and scoped-index cleanup after the commit, mirroring the CLI
    // remove path.
    holon_runtime::mcp::schema::remove_installation_cache(&home, connector_id)
        .map_err(edit_error)?;
    if let Err(error) = invalidate_scoped_indexes(&home, "*", connector_id) {
        tracing::warn!("configuration saved; scoped connector index cleanup failed: {error}");
    }
    Ok(removed_bindings)
}

pub(super) async fn binding_upsert(
    State(state): State<Arc<AppState>>,
    Path((agent_id, connector_id)): Path<(String, String)>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ConnectorBindingUpsertRequest>,
) -> HttpResult<Json<ConnectorBindingWriteResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let state_for_write = state.clone();
    let agent_id_for_write = agent_id.clone();
    let connector_id_for_write = connector_id.clone();
    spawn_config_task(move || {
        binding_upsert_blocking(
            &state_for_write,
            &agent_id_for_write,
            &connector_id_for_write,
            request,
            &source,
        )
    })
    .await?;
    Ok(Json(ConnectorBindingWriteResponse {
        agent_id,
        connector_id,
        bound: true,
    }))
}

fn binding_upsert_blocking(
    state: &AppState,
    agent_id: &str,
    connector_id: &str,
    request: ConnectorBindingUpsertRequest,
    source: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    validate_agent_selector(agent_id).map_err(edit_error)?;
    let mut tools = request.tools;
    let events = request.events;
    if tools.is_empty() && events.is_empty() {
        tools = vec!["*".to_owned()];
    }
    let event_names: Vec<String> = events
        .iter()
        .map(|event| event.event_name.clone())
        .collect();
    let audit = json!({
        "source": source,
        "agent_id": agent_id,
        "connector_id": connector_id,
        "operation": "bind",
        "tools": tools,
        "events": event_names,
        "result": "applied",
    });
    let home = state.host.config().home_dir.clone();
    commit_connector_mutation(state, Some(agent_id), audit, |connectors| {
        let installation = get_installation(connectors, connector_id)?.clone();
        validate_credential_binding(&home, &installation)?;
        connectors.upsert_binding(agent_id, connector_id, &tools, &events)?;
        Ok(())
    })
}

pub(super) async fn binding_remove(
    State(state): State<Arc<AppState>>,
    Path((agent_id, connector_id)): Path<(String, String)>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ConnectorBindingRemoveRequest>,
) -> HttpResult<Json<ConnectorBindingRemoveResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let state_for_write = state.clone();
    let agent_id_for_write = agent_id.clone();
    let connector_id_for_write = connector_id.clone();
    spawn_config_task(move || {
        binding_remove_blocking(
            &state_for_write,
            &agent_id_for_write,
            &connector_id_for_write,
            &request.tools,
            &request.events,
            &source,
        )
    })
    .await?;
    Ok(Json(ConnectorBindingRemoveResponse {
        agent_id,
        connector_id,
        unbound: true,
    }))
}

fn binding_remove_blocking(
    state: &AppState,
    agent_id: &str,
    connector_id: &str,
    tools: &[String],
    events: &[String],
    source: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    validate_agent_selector(agent_id).map_err(edit_error)?;
    let audit = json!({
        "source": source,
        "agent_id": agent_id,
        "connector_id": connector_id,
        "operation": "unbind",
        "tools": tools,
        "events": events,
        "result": "applied",
    });
    let home = state.host.config().home_dir.clone();
    commit_connector_mutation(state, Some(agent_id), audit, |connectors| {
        connectors.remove_binding(agent_id, connector_id, tools, events)?;
        Ok(())
    })?;
    if let Err(error) = invalidate_scoped_indexes(&home, agent_id, connector_id) {
        tracing::warn!("configuration saved; scoped connector index cleanup failed: {error}");
    }
    Ok(())
}

pub(super) async fn sync_shared(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ConnectorSyncRequest>,
) -> HttpResult<Json<ConnectorSyncResponse>> {
    authorize_trusted_management(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let state_for_read = state.clone();
    let targets: Vec<(String, ConnectorInstanceConfigFile)> = spawn_config_task(move || {
        let connectors = load_connectors(&state_for_read).map_err(edit_error)?;
        let chosen: Vec<(String, ConnectorInstanceConfigFile)> =
            match request.connector_id.as_deref() {
                Some(id) => {
                    let installation = get_installation(&connectors, id).map_err(edit_error)?;
                    if !installation.enabled {
                        return Err(edit_error(anyhow::anyhow!("connector '{id}' is disabled")));
                    }
                    vec![(id.to_owned(), installation.clone())]
                }
                None => connectors
                    .instances
                    .iter()
                    .filter(|(_, installation)| installation.enabled)
                    .map(|(id, installation)| (id.clone(), installation.clone()))
                    .collect(),
            };
        Ok(chosen)
    })
    .await?;
    let home = state.host.config().home_dir.clone();
    let mut rows = Vec::new();
    for (id, installation) in targets {
        // One audit event per sync trigger, written before the sync starts.
        append_connector_audit(
            &state,
            None,
            SYNC_AUDIT_KIND,
            json!({
                "source": source,
                "agent_id": Value::Null,
                "connector_id": id,
                "operation": "sync",
                "result": "started",
            }),
        )
        .map_err(audit_unavailable)?;
        rows.push(sync_one(&home, &id, &installation).await);
    }
    Ok(Json(ConnectorSyncResponse { instances: rows }))
}

pub(super) async fn sync_agent(
    State(state): State<Arc<AppState>>,
    Path((agent_id, connector_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> HttpResult<Json<ConnectorSyncResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let state_for_read = state.clone();
    let agent_id_for_read = agent_id.clone();
    let connector_id_for_read = connector_id.clone();
    let (id, installation) = spawn_config_task(move || {
        let connectors = load_connectors(&state_for_read).map_err(edit_error)?;
        let installation =
            get_installation(&connectors, &connector_id_for_read).map_err(edit_error)?;
        let bound = connectors.bindings.iter().any(|grant| {
            grant.connector_id == connector_id_for_read && grant.matches_agent(&agent_id_for_read)
        });
        if !bound {
            return Err(http_error(
                StatusCode::FORBIDDEN,
                HttpErrorEnvelope::new(
                    "grant_denied",
                    format!(
                        "agent '{agent_id_for_read}' has no binding to connector \
                         '{connector_id_for_read}'"
                    ),
                ),
            ));
        }
        if !installation.enabled {
            return Err(edit_error(anyhow::anyhow!(
                "connector '{connector_id_for_read}' is disabled"
            )));
        }
        Ok((connector_id_for_read, installation.clone()))
    })
    .await?;
    let home = state.host.config().home_dir.clone();
    append_connector_audit(
        &state,
        Some(&agent_id),
        SYNC_AUDIT_KIND,
        json!({
            "source": source,
            "agent_id": agent_id,
            "connector_id": id,
            "operation": "sync",
            "result": "started",
        }),
    )
    .map_err(audit_unavailable)?;
    let row = sync_one(&home, &id, &installation).await;
    Ok(Json(ConnectorSyncResponse {
        instances: vec![row],
    }))
}

async fn sync_one(
    home: &std::path::Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
) -> ConnectorSyncRow {
    match schema::sync_installation(home, id, installation).await {
        Ok(skipped) if !skipped.is_empty() => ConnectorSyncRow {
            connector_id: id.to_owned(),
            synced: true,
            skipped_operations: Some(skipped),
        },
        Ok(_) => ConnectorSyncRow {
            connector_id: id.to_owned(),
            synced: true,
            skipped_operations: None,
        },
        Err(error) => {
            tracing::warn!("schema sync for connector {id:?} failed: {error}");
            ConnectorSyncRow {
                connector_id: id.to_owned(),
                synced: false,
                skipped_operations: None,
            }
        }
    }
}
