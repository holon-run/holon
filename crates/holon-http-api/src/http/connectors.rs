//! Daemon-only connector management over the control plane (#5140).
//!
//! Definitions and bindings use ordinary control admission. Caller declarations
//! identify audit provenance, not permission to change configuration.
//!
//! Mutations require a prepared audit event before committing the config and
//! record a correlated outcome afterward. Sync requires its own audit event
//! before discovery starts. All control-plane connector audits are host-scoped
//! (`agent_id = NULL`); any target agent selector is recorded only in redacted
//! audit `data` so bind, unbind, and sync never create private per-agent audit
//! rows.

use super::{
    authentication_error_response, authorize_control, bad_request,
    control::declared_control_caller, error_response, http_error, ApiJson, AppState, AuditEvent,
    HttpErrorEnvelope,
};
use crate::config::{
    credential_store_path, load_credential_store_at, load_persisted_config_at,
    normalize_credential_profile_id, validate_http_connector_credential_profile,
    ConnectorAccessConfigFile, ConnectorAccessScope, ConnectorAccessSource, ConnectorConfigFile,
    ConnectorInstanceConfigFile, ConnectorPackageSource, ConnectorTransportConfigFile,
    McpEventBindingConfigFile, PersistedConfigSaveOutcome, PersistedConfigTransaction,
};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use holon_domain::ids::validate_agent_id_format;
use holon_runtime::mcp::{
    credentials, invalidate_scoped_indexes, schema, McpClientErrorKind, McpHostError,
    StdioLaunchFailureKind,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

type HttpResult<T> = Result<T, (StatusCode, Json<Value>)>;

pub(super) const DEFINITION_AUDIT_KIND: &str = "connector_definition_write";
pub(super) const BINDING_AUDIT_KIND: &str = "connector_binding_write";
const WRITE_OUTCOME_AUDIT_KIND: &str = "connector_write_outcome";
const SYNC_AUDIT_KIND: &str = "connector_sync";

/// Serialize catalog discovery and definition changes by ID across listeners,
/// without blocking discovery for other connectors.
#[derive(Default)]
pub(super) struct ConnectorCatalogGates(Mutex<BTreeMap<String, Weak<AsyncMutex<()>>>>);

impl ConnectorCatalogGates {
    pub(super) async fn lock(&self, id: &str) -> OwnedMutexGuard<()> {
        let gate = {
            let mut gates = self
                .0
                .lock()
                .expect("connector catalog gates lock poisoned");
            gates.retain(|_, gate| gate.strong_count() > 0);
            match gates.get(id).and_then(Weak::upgrade) {
                Some(gate) => gate,
                None => {
                    let gate = Arc::new(AsyncMutex::new(()));
                    gates.insert(id.to_owned(), Arc::downgrade(&gate));
                    gate
                }
            }
        };
        gate.lock_owned().await
    }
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
    #[serde(default)]
    pub has_cached_catalog: bool,
    #[serde(default)]
    pub cached_tool_count: usize,
    #[serde(default)]
    pub cached_event_count: usize,
    #[serde(default)]
    pub binding_count: usize,
    /// Explicit launch approval state for MCP stdio package instances.
    /// Omitted for non-MCP-package connectors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_launch: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorBindingEventSummary {
    pub event_name: String,
    pub allowed_argument_keys: Vec<String>,
    #[serde(default)]
    pub allowed_arguments: BTreeMap<String, Value>,
    pub allowed_delivery: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorBindingSummary {
    pub agent_id: String,
    pub tools: Vec<String>,
    pub events: Vec<ConnectorBindingEventSummary>,
    /// Effective projection source (`canonical` or `legacy_migrated`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ConnectorAccessSource>,
    /// Whether this access row is direct or inherited via `"*"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_scope: Option<ConnectorAccessScope>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorNormalizeResponse {
    pub normalized: bool,
    pub changed: bool,
    pub already_canonical: bool,
    pub access_count: usize,
    pub legacy_binding_count: usize,
    pub source: ConnectorAccessSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorDefinitionListResponse {
    pub instances: Vec<ConnectorDefinitionSummary>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct McpPackageConfigMappingPreview {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: holon_runtime::mcp::packages::McpConfigFieldType,
    pub env: String,
    pub required: bool,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_value: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct McpPackageCredentialMappingPreview {
    pub name: String,
    pub env: String,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_profile: Option<String>,
}

/// Secret-free launch preview for an MCP stdio package instance, returned so
/// CLI and GUI operators can inspect source, exact command, itemized args,
/// config/credential env mappings (never secret values), permissions, and
/// local-execution warnings before approving launch.
#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct McpPackageLaunchPreview {
    pub source: String,
    pub package_id: String,
    pub version: String,
    pub origin: String,
    pub command: String,
    pub args: Vec<String>,
    pub config_mappings: Vec<McpPackageConfigMappingPreview>,
    pub credential_mappings: Vec<McpPackageCredentialMappingPreview>,
    pub permissions: Vec<holon_runtime::mcp::packages::McpPermission>,
    pub allow_launch: bool,
    pub execution_warning: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorDefinitionShowResponse {
    pub instance: ConnectorDefinitionSummary,
    /// Full editable connector definition (including `env` verbatim for
    /// authenticated control-plane operators).
    pub definition: ConnectorInstanceConfigFile,
    pub bindings: Vec<ConnectorBindingSummary>,
    /// Locally cached tool/event catalog summary from `$HOLON_HOME/connectors/<id>/manifest.json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<schema::CachedCatalogSummary>,
    /// Secret-free launch preview for MCP stdio package instances.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_preview: Option<McpPackageLaunchPreview>,
    /// Diagnostic error when an MCP stdio package instance cannot produce a
    /// launch preview (for example a corrupted or legacy `plugin` package that
    /// must be reinstalled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_preview_error: Option<String>,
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

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectorLaunchApprovalRequest {
    pub allow_launch: bool,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ConnectorSyncError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectorSyncRow {
    pub connector_id: String,
    pub synced: bool,
    /// Operations the schema sync skipped, keyed by operation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_operations: Option<std::collections::BTreeMap<String, String>>,
    /// Secret-free diagnostic when `synced` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ConnectorSyncError>,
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
    home: &std::path::Path,
    connector_id: &str,
    installation: &ConnectorInstanceConfigFile,
    binding_count: usize,
) -> ConnectorDefinitionSummary {
    let counts = schema::read_cached_catalog_counts(home, connector_id);
    let allow_launch = match &installation.transport {
        ConnectorTransportConfigFile::Package { allow_launch, .. }
            if installation.transport.is_mcp_stdio_package() =>
        {
            Some(*allow_launch)
        }
        _ => None,
    };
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
        has_cached_catalog: counts.is_some(),
        cached_tool_count: counts.map_or(0, |c| c.tool_count),
        cached_event_count: counts.map_or(0, |c| c.event_count),
        binding_count,
        allow_launch,
    }
}

fn binding_count_for(connectors: &ConnectorConfigFile, connector_id: &str) -> usize {
    connectors
        .effective_access()
        .iter()
        .filter(|entry| entry.connector_id == connector_id)
        .count()
}

fn access_binding_summary(
    entry: &ConnectorAccessConfigFile,
    source: ConnectorAccessSource,
) -> ConnectorBindingSummary {
    ConnectorBindingSummary {
        agent_id: entry.agent_id.clone(),
        tools: vec!["*".to_owned()],
        events: Vec::new(),
        source: Some(source),
        access_scope: Some(if entry.agent_id == "*" {
            ConnectorAccessScope::Inherited
        } else {
            ConnectorAccessScope::Direct
        }),
    }
}

fn build_mcp_launch_preview(
    home: &std::path::Path,
    installation: &ConnectorInstanceConfigFile,
) -> (Option<McpPackageLaunchPreview>, Option<String>) {
    if !installation.transport.is_mcp_stdio_package() {
        return (None, None);
    }
    let ConnectorTransportConfigFile::Package {
        source,
        id,
        version,
        config,
        allow_launch,
        ..
    } = &installation.transport
    else {
        return (None, None);
    };
    let package = match holon_runtime::mcp::packages::load_package(home, *source, id, version) {
        Ok(package) => package,
        Err(error) => return (None, Some(error.to_string())),
    };
    let spec = match package.lock.mcp_spec() {
        Ok(spec) => spec,
        Err(error) => return (None, Some(error.to_string())),
    };
    let config_mappings = spec
        .config
        .iter()
        .map(|field| {
            let explicit = config.get(&field.name).cloned();
            let effective_value = explicit.or_else(|| field.default.clone());
            McpPackageConfigMappingPreview {
                name: field.name.clone(),
                field_type: field.field_type,
                env: field.env.clone(),
                required: field.required,
                configured: effective_value.is_some(),
                effective_value,
            }
        })
        .collect();
    let credential_mappings = spec
        .credentials
        .iter()
        .map(|slot| McpPackageCredentialMappingPreview {
            name: slot.name.clone(),
            env: slot.env.clone(),
            required: slot.required,
            credential_profile: installation.credential_profile.clone(),
        })
        .collect();
    (
        Some(McpPackageLaunchPreview {
            source: source.as_str().to_owned(),
            package_id: id.clone(),
            version: version.clone(),
            origin: package.lock.origin.clone(),
            command: spec.command.clone(),
            args: spec.args.clone(),
            config_mappings,
            credential_mappings,
            permissions: spec.permissions.clone(),
            allow_launch: *allow_launch,
            execution_warning: holon_runtime::mcp::packages::MCP_PACKAGE_EXECUTION_WARNING
                .to_owned(),
        }),
        None,
    )
}

fn validate_credential_binding(
    home: &std::path::Path,
    installation: &ConnectorInstanceConfigFile,
) -> anyhow::Result<Option<crate::config::CredentialStoreLock>> {
    if let crate::config::ConnectorTransportConfigFile::Package {
        source,
        id,
        version,
        ..
    } = &installation.transport
    {
        let package = holon_runtime::mcp::packages::load_package(home, *source, id, version)?;
        let require_complete =
            !package.lock.is_mcp_stdio() || installation.transport.launch_permitted();
        return super::connector_packages::lock_and_validate_credential_profile(
            home,
            installation,
            &package.lock,
            require_complete,
        );
    }
    if installation.transport.is_mcp() {
        return Ok(None);
    }
    let Some(profile_id) = &installation.credential_profile else {
        return Ok(None);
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
    validate_http_connector_credential_profile(profile, &installation.transport)?;
    Ok(None)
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

pub(super) fn load_connectors(state: &AppState) -> anyhow::Result<ConnectorConfigFile> {
    Ok(load_persisted_config_at(&state.host.config().config_file_path)?.connectors)
}

fn append_connector_audit(state: &AppState, kind: &str, data: Value) -> anyhow::Result<AuditEvent> {
    state
        .host
        .runtime_db()
        .audit_events()
        .append(None, &AuditEvent::legacy(kind, data))
}

#[derive(Debug)]
struct ConnectorCommandUnavailableError(String);

impl std::fmt::Display for ConnectorCommandUnavailableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConnectorCommandUnavailableError {}

fn validate_manual_stdio_command(
    connector_id: &str,
    transport: &ConnectorTransportConfigFile,
) -> anyhow::Result<()> {
    if let ConnectorTransportConfigFile::Stdio { program, .. } = transport {
        if let Err(error) = credentials::validate_stdio_command_available(connector_id, program) {
            return Err(ConnectorCommandUnavailableError(error.to_string()).into());
        }
    }
    Ok(())
}

/// Map config edit failures onto control-plane statuses: unknown connectors
/// are 404, validation problems are 400, anything else is a runtime error.
fn edit_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    if let Some(unavailable) = error.downcast_ref::<ConnectorCommandUnavailableError>() {
        return http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("connector_command_unavailable", unavailable.0.clone()),
        );
    }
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

/// Prepare the audited change and publish it while holding the config write lock.
fn commit_connector_mutation<T>(
    state: &AppState,
    kind: &str,
    apply: impl FnOnce(&mut ConnectorConfigFile) -> anyhow::Result<(T, Value)>,
) -> HttpResult<T> {
    let config = state.host.config();
    let transaction =
        PersistedConfigTransaction::begin(&config.config_file_path).map_err(edit_error)?;
    let mut stored = transaction.load().map_err(edit_error)?;
    let (result, audit) = apply(&mut stored.connectors).map_err(edit_error)?;
    stored.connectors.materialize_access();
    stored.connectors.validate().map_err(edit_error)?;
    save_audited_connector_change(state, kind, audit, || {
        transaction.save_with_outcome(&stored)
    })?;
    Ok(result)
}

pub(super) fn save_audited_connector_change(
    state: &AppState,
    kind: &str,
    mut audit: Value,
    save: impl FnOnce() -> anyhow::Result<PersistedConfigSaveOutcome>,
) -> HttpResult<()> {
    audit["result"] = json!("prepared");
    let prepared = append_connector_audit(state, kind, audit).map_err(audit_unavailable)?;
    let (result, durability, status) = match save() {
        Ok(PersistedConfigSaveOutcome::Durable) => ("applied", "confirmed", Ok(())),
        Ok(PersistedConfigSaveOutcome::ReplacedWithoutDirectorySync(error)) => {
            tracing::warn!(%error, "connector configuration replaced but directory sync failed");
            ("applied", "unconfirmed", Ok(()))
        }
        Err(error) => ("not_applied", "not_applicable", Err(edit_error(error))),
    };
    // The intent is fail-closed. Once the file has been replaced, an outcome
    // append error cannot undo it or truthfully turn the request into a failure.
    if let Err(error) = append_connector_audit(
        state,
        WRITE_OUTCOME_AUDIT_KIND,
        json!({"prepared_event_id": prepared.id, "result": result, "durability": durability}),
    ) {
        tracing::warn!(%error, event_id = %prepared.id, "connector write outcome audit unavailable");
    }
    status
}

pub(super) async fn spawn_config_task<T, F>(task: F) -> HttpResult<T>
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
        let home = &state_for_read.host.config().home_dir;
        let connectors = load_connectors(&state_for_read).map_err(edit_error)?;
        Ok(connectors
            .instances
            .iter()
            .map(|(id, installation)| {
                installation_summary(home, id, installation, binding_count_for(&connectors, id))
            })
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
    let (instance, definition, bindings, catalog, launch_preview, launch_preview_error) =
        spawn_config_task(move || {
            let home = &state_for_read.host.config().home_dir;
            let connectors = load_connectors(&state_for_read).map_err(edit_error)?;
            let installation =
                get_installation(&connectors, &connector_id_for_read).map_err(edit_error)?;
            let source = connectors.effective_access_source();
            let bindings: Vec<_> = connectors
                .effective_access()
                .iter()
                .filter(|entry| entry.connector_id == connector_id_for_read)
                .map(|entry| access_binding_summary(entry, source))
                .collect();
            let instance =
                installation_summary(home, &connector_id_for_read, installation, bindings.len());
            let catalog = schema::read_cached_catalog_summary(home, &connector_id_for_read)
                .ok()
                .flatten();
            let (launch_preview, launch_preview_error) =
                build_mcp_launch_preview(home, installation);
            Ok((
                instance,
                installation.clone(),
                bindings,
                catalog,
                launch_preview,
                launch_preview_error,
            ))
        })
        .await?;
    Ok(Json(ConnectorDefinitionShowResponse {
        instance,
        definition,
        bindings,
        catalog,
        launch_preview,
        launch_preview_error,
    }))
}

pub(super) async fn definition_put(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    ApiJson(definition): ApiJson<ConnectorInstanceConfigFile>,
) -> HttpResult<Json<ConnectorDefinitionWriteResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let gate = state.connector_catalog_gates.lock(&connector_id).await;
    // A package-backed instance pins the referenced package: hold the same
    // gate the uninstall path uses so a package cannot be removed while its
    // referencing instance is being registered.
    let package_gate = match &definition.transport {
        crate::config::ConnectorTransportConfigFile::Package {
            source,
            id,
            version,
            ..
        } => Some(
            state
                .connector_catalog_gates
                .lock(&super::connector_packages::package_gate_key(
                    *source, id, version,
                ))
                .await,
        ),
        _ => None,
    };
    let state_for_write = state.clone();
    let connector_id_for_write = connector_id.clone();
    let (_gate, _package_gate, definition, binding_count, evict_sessions) =
        spawn_config_task(move || {
            definition_put_blocking(
                &state_for_write,
                &connector_id_for_write,
                definition,
                &source,
            )
            .map(|(definition, binding_count, evict_sessions)| {
                (
                    gate,
                    package_gate,
                    definition,
                    binding_count,
                    evict_sessions,
                )
            })
        })
        .await?;
    if evict_sessions {
        let _ = state
            .host
            .mcp_restart_connector_sessions(&connector_id)
            .await;
    }
    let home = &state.host.config().home_dir;
    if definition.enabled && definition.transport.is_mcp() {
        // Best-effort parity with the CLI add path: a saved enabled MCP
        // definition gets its schema refreshed, failures only warn.
        if let Err(error) = schema::sync_installation(home, &connector_id, &definition).await {
            tracing::warn!("connector {connector_id:?} saved; schema sync failed: {error}");
        }
    }
    Ok(Json(ConnectorDefinitionWriteResponse {
        instance: installation_summary(home, &connector_id, &definition, binding_count),
    }))
}

/// The exact package reference of a transport, or `None` for non-package
/// transports.
fn package_reference(
    transport: &ConnectorTransportConfigFile,
) -> Option<(ConnectorPackageSource, String, String)> {
    match transport {
        ConnectorTransportConfigFile::Package {
            source,
            id,
            version,
            ..
        } => Some((*source, id.clone(), version.clone())),
        _ => None,
    }
}

fn definition_put_blocking(
    state: &AppState,
    connector_id: &str,
    mut definition: ConnectorInstanceConfigFile,
    source: &str,
) -> HttpResult<(ConnectorInstanceConfigFile, usize, bool)> {
    validate_segment(connector_id, "connector ID").map_err(edit_error)?;
    let home = state.host.config().home_dir.clone();
    if let Some(profile) = definition.credential_profile.as_deref() {
        definition.credential_profile = Some(
            normalize_credential_profile_id(profile)
                .map_err(edit_error)?
                .to_owned(),
        );
    }
    // Resolve package protocol and MCP transport from the locally locked
    // definition before structural validation so callers never need to guess
    // protocol branches, and mismatched declarations are rejected explicitly.
    let mut is_mcp_stdio_package = false;
    if let ConnectorTransportConfigFile::Package {
        source: pkg_source,
        id,
        version,
        protocol,
        mcp_transport,
        ..
    } = &mut definition.transport
    {
        let package = holon_runtime::mcp::packages::load_package(&home, *pkg_source, id, version)
            .map_err(|error| edit_error(anyhow::anyhow!("{error}")))?;
        let lock_protocol = package.lock.package_protocol().map_err(edit_error)?;
        let lock_mcp_transport = package.lock.mcp_transport();
        if let Some(declared) = *protocol {
            if declared != lock_protocol {
                return Err(edit_error(anyhow::anyhow!(
                    "package '{id}@{version}' uses protocol '{}', not '{}'",
                    lock_protocol.as_str(),
                    declared.as_str()
                )));
            }
        }
        if let Some(declared_transport) = *mcp_transport {
            if Some(declared_transport) != lock_mcp_transport {
                return Err(edit_error(anyhow::anyhow!(
                    "package '{id}@{version}' does not use MCP transport '{}'",
                    declared_transport.as_str()
                )));
            }
        }
        match lock_protocol {
            crate::config::ConnectorPackageProtocol::Openapi3 => {
                *mcp_transport = None;
            }
            crate::config::ConnectorPackageProtocol::Mcp => {
                *protocol = Some(crate::config::ConnectorPackageProtocol::Mcp);
                if package.lock.is_remote_mcp() {
                    *mcp_transport =
                        Some(crate::config::ConnectorPackageMcpTransport::StreamableHttp);
                } else {
                    is_mcp_stdio_package = true;
                }
            }
            crate::config::ConnectorPackageProtocol::Graphql => {
                *protocol = Some(crate::config::ConnectorPackageProtocol::Graphql);
                *mcp_transport = None;
            }
            crate::config::ConnectorPackageProtocol::Jsonrpc => {
                *protocol = Some(crate::config::ConnectorPackageProtocol::Jsonrpc);
                *mcp_transport = None;
            }
        }
    }
    definition.validate(connector_id).map_err(edit_error)?;
    // Keep the package credential guard outside the closure through config save.
    let mut _credential_guard = None;
    let (definition, binding_count, evict_sessions, evict_cache) =
        commit_connector_mutation(state, DEFINITION_AUDIT_KIND, |connectors| {
            _credential_guard = validate_credential_binding(&home, &definition)?;
            let existing = connectors.instances.get(connector_id);
            // A registered instance ID cannot be re-pointed at a different
            // package (or transport kind): same-name custom and official
            // packages coexist, and a new package takes a new instance ID
            // instead of taking over the old configuration or bindings.
            if let Some(existing) = existing {
                let existing_package = package_reference(&existing.transport);
                let new_package = package_reference(&definition.transport);
                if existing_package != new_package
                    && (existing_package.is_some() || new_package.is_some())
                {
                    anyhow::bail!(
                        "connector '{connector_id}' is already registered with a different \
                         transport; register the package under a new connector ID, or switch \
                         versions through upgrade or rollback"
                    );
                }
            }
            // Configuring an MCP stdio package never enables plugin launch
            // directly: launch approval must go through the explicit
            // launch-approval step, and editing config or credential_profile
            // revokes prior approval.
            if is_mcp_stdio_package {
                if let ConnectorTransportConfigFile::Package {
                    config,
                    allow_launch,
                    ..
                } = &mut definition.transport
                {
                    let unchanged_approved = existing.is_some_and(|prev| {
                        prev.credential_profile == definition.credential_profile
                            && matches!(
                                &prev.transport,
                                ConnectorTransportConfigFile::Package {
                                    config: prev_config,
                                    allow_launch: true,
                                    ..
                                } if prev_config == config
                            )
                    });
                    if *allow_launch && !unchanged_approved {
                        anyhow::bail!(
                            "configuring an MCP package cannot enable launch directly; \
                             approve launch explicitly via launch-approval"
                        );
                    }
                }
            }
            // An overwrite cannot undo a disable already committed by another writer.
            definition.enabled &= existing.is_none_or(|installation| installation.enabled);
            if definition.enabled {
                validate_manual_stdio_command(connector_id, &definition.transport)?;
            }
            // Converge legacy `poll_scope`: omit redundant `shared`, and preserve an
            // existing explicit `per_agent` isolation override across unrelated edits
            // so round-trips never silently relax isolation.
            if definition.poll_scope == Some(crate::config::McpSessionScope::Shared) {
                definition.poll_scope = None;
            } else if definition.poll_scope.is_none()
                && definition.transport.supports_mcp()
                && existing.is_some_and(|installation| installation.forces_isolated_polling())
            {
                definition.poll_scope = Some(crate::config::McpSessionScope::PerAgent);
            }
            let identity_changed = existing.is_some_and(|prev| {
                prev.credential_profile != definition.credential_profile
                    || prev.transport != definition.transport
            });
            let evict_sessions = existing.is_some()
                && (identity_changed
                    || !definition.enabled
                    || (is_mcp_stdio_package && !definition.transport.launch_permitted()));
            let operation = if existing.is_some() {
                "overwrite"
            } else {
                "add"
            };
            connectors
                .instances
                .insert(connector_id.to_owned(), definition.clone());
            let binding_count = binding_count_for(connectors, connector_id);
            Ok((
                (definition, binding_count, evict_sessions, identity_changed),
                json!({
                    "source": source,
                    "agent_id": Value::Null,
                    "connector_id": connector_id,
                    "operation": operation,
                }),
            ))
        })?;
    if evict_cache {
        if let Err(error) = schema::remove_installation_cache(&home, connector_id) {
            tracing::warn!(%error, "connector discovery cache eviction after instance update failed");
        }
        if let Err(error) = holon_runtime::mcp::invalidate_scoped_indexes(&home, "*", connector_id)
        {
            tracing::warn!(%error, "scoped index invalidation after instance update failed");
        }
    }
    Ok((definition, binding_count, evict_sessions))
}

pub(super) async fn definition_set_launch_approval(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ConnectorLaunchApprovalRequest>,
) -> HttpResult<Json<ConnectorDefinitionWriteResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let gate = state.connector_catalog_gates.lock(&connector_id).await;
    let state_for_write = state.clone();
    let connector_id_for_write = connector_id.clone();
    let allow_launch = request.allow_launch;
    let instance = spawn_config_task(move || {
        let _gate = gate;
        definition_set_launch_approval_blocking(
            &state_for_write,
            &connector_id_for_write,
            allow_launch,
            &source,
        )
    })
    .await?;
    if !allow_launch {
        let _ = state
            .host
            .mcp_restart_connector_sessions(&connector_id)
            .await;
    }
    Ok(Json(ConnectorDefinitionWriteResponse { instance }))
}

fn definition_set_launch_approval_blocking(
    state: &AppState,
    connector_id: &str,
    allow_launch: bool,
    source: &str,
) -> Result<ConnectorDefinitionSummary, (StatusCode, Json<Value>)> {
    let home = state.host.config().home_dir.clone();
    let mut _credential_guard = None;
    commit_connector_mutation(state, DEFINITION_AUDIT_KIND, |connectors| {
        let installation = get_installation(connectors, connector_id)?.clone();
        let ConnectorTransportConfigFile::Package {
            source: pkg_source,
            id,
            version,
            protocol,
            mcp_transport,
            ..
        } = &installation.transport
        else {
            anyhow::bail!(
                "connector '{connector_id}' is not an MCP stdio package; launch approval \
                 applies only to MCP stdio package instances"
            );
        };
        if matches!(
            *mcp_transport,
            Some(crate::config::ConnectorPackageMcpTransport::StreamableHttp)
        ) {
            anyhow::bail!(
                "connector '{connector_id}' uses a Remote MCP (streamable_http) package; \
                 launch approval applies only to MCP stdio package instances"
            );
        }
        let (command_audit, args_audit, permissions_audit, resolved_mcp) = if allow_launch {
            let package =
                holon_runtime::mcp::packages::load_package(&home, *pkg_source, id, version)?;
            if !package.lock.is_mcp_stdio() {
                anyhow::bail!(
                    "connector '{connector_id}' uses a non-stdio package; launch approval applies \
                     only to MCP stdio package instances"
                );
            }
            let mcp_spec = package.lock.mcp_spec()?;
            _credential_guard = super::connector_packages::lock_and_validate_credential_profile(
                &home,
                &installation,
                &package.lock,
                true,
            )?;
            (
                Value::String(mcp_spec.command.clone()),
                json!(mcp_spec.args),
                json!(mcp_spec
                    .permissions
                    .iter()
                    .map(|p| p.as_str())
                    .collect::<Vec<_>>()),
                true,
            )
        } else {
            if matches!(
                *protocol,
                Some(
                    crate::config::ConnectorPackageProtocol::Openapi3
                        | crate::config::ConnectorPackageProtocol::Graphql
                        | crate::config::ConnectorPackageProtocol::Jsonrpc
                )
            ) {
                anyhow::bail!(
                    "connector '{connector_id}' uses a non-stdio package; launch approval applies \
                     only to MCP stdio package instances"
                );
            }
            // Revoking launch approval is a fail-safe downgrade and must
            // succeed even when local package files are missing, corrupted, or
            // in an incompatible legacy format.
            let best_effort_lock = holon_runtime::mcp::packages::read_lock_best_effort(
                &home,
                *pkg_source,
                id,
                version,
            );
            if best_effort_lock
                .as_ref()
                .is_some_and(|lock| !lock.is_mcp_stdio())
            {
                anyhow::bail!(
                    "connector '{connector_id}' uses a non-stdio package; launch approval applies \
                     only to MCP stdio package instances"
                );
            }
            let best_effort_spec = best_effort_lock
                .as_ref()
                .and_then(|lock| lock.mcp_spec().ok());
            match best_effort_spec {
                Some(mcp_spec) => (
                    Value::String(mcp_spec.command.clone()),
                    json!(mcp_spec.args),
                    json!(mcp_spec
                        .permissions
                        .iter()
                        .map(|p| p.as_str())
                        .collect::<Vec<_>>()),
                    true,
                ),
                None => (
                    Value::Null,
                    Value::Null,
                    json!([]),
                    *protocol == Some(crate::config::ConnectorPackageProtocol::Mcp),
                ),
            }
        };
        let binding_count = binding_count_for(connectors, connector_id);
        let stored = connectors
            .instances
            .get_mut(connector_id)
            .expect("get_installation verified the connector exists");
        if let ConnectorTransportConfigFile::Package {
            protocol,
            allow_launch: flag,
            ..
        } = &mut stored.transport
        {
            if resolved_mcp {
                *protocol = Some(crate::config::ConnectorPackageProtocol::Mcp);
            }
            *flag = allow_launch;
        }
        let audit = json!({
            "source": source,
            "agent_id": Value::Null,
            "connector_id": connector_id,
            "operation": if allow_launch { "approve_launch" } else { "revoke_launch" },
            "command": command_audit,
            "args": args_audit,
            "permissions": permissions_audit,
        });
        Ok((
            installation_summary(&home, connector_id, stored, binding_count),
            audit,
        ))
    })
}

pub(super) async fn definition_set_enabled(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ConnectorEnabledRequest>,
) -> HttpResult<Json<ConnectorDefinitionWriteResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let gate = state.connector_catalog_gates.lock(&connector_id).await;
    let state_for_write = state.clone();
    let connector_id_for_write = connector_id.clone();
    let instance = spawn_config_task(move || {
        let _gate = gate;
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
    });
    let home = state.host.config().home_dir.clone();
    commit_connector_mutation(state, DEFINITION_AUDIT_KIND, |connectors| {
        let installation = get_installation(connectors, connector_id)?;
        if enabled {
            installation.validate(connector_id)?;
            validate_manual_stdio_command(connector_id, &installation.transport)?;
        }
        let binding_count = binding_count_for(connectors, connector_id);
        let installation = connectors
            .instances
            .get_mut(connector_id)
            .expect("get_installation verified the connector exists");
        installation.enabled = enabled;
        Ok((
            installation_summary(&home, connector_id, installation, binding_count),
            audit,
        ))
    })
}

pub(super) async fn definition_remove(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
) -> HttpResult<Json<ConnectorDefinitionRemoveResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let gate = state.connector_catalog_gates.lock(&connector_id).await;
    let state_for_write = state.clone();
    let connector_id_for_write = connector_id.clone();
    let removed_bindings = spawn_config_task(move || {
        let _gate = gate;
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
    });
    let removed_bindings = commit_connector_mutation(state, DEFINITION_AUDIT_KIND, |connectors| {
        get_installation(connectors, connector_id)?;
        connectors.materialize_access();
        connectors.instances.remove(connector_id);
        let access = connectors
            .access
            .as_mut()
            .expect("materialize_access initializes canonical access");
        let before = access.len();
        access.retain(|entry| entry.connector_id != connector_id);
        Ok((before - access.len(), audit))
    })?;
    // The per-connector gate still excludes concurrent definition recreation
    // and discovery. Cleanup cannot turn an already committed DELETE into a
    // reported configuration failure.
    if let Err(error) = schema::remove_installation_cache(&home, connector_id) {
        tracing::warn!("configuration saved; connector cache cleanup failed: {error}");
    }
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
    let home = state.host.config().home_dir.clone();
    let mut _credential_guard = None;
    commit_connector_mutation(state, BINDING_AUDIT_KIND, |connectors| {
        let installation = get_installation(connectors, connector_id)?.clone();
        _credential_guard = validate_credential_binding(&home, &installation)?;
        connectors.upsert_binding(agent_id, connector_id, &tools, &events)?;
        let scopes = events
            .iter()
            .map(|event| (&event.event_name, event))
            .collect::<BTreeMap<_, _>>();
        Ok((
            (),
            json!({
                "source": source,
                "agent_id": agent_id,
                "connector_id": connector_id,
                "operation": "bind",
                "tools": tools,
                "events": scopes.keys().collect::<Vec<_>>(),
                "event_scopes": scopes.into_values().map(event_audit_scope).collect::<Vec<_>>(),
            }),
        ))
    })
}

fn event_audit_scope(event: &McpEventBindingConfigFile) -> Value {
    let argument_keys: Vec<_> = event
        .allowed_arguments
        .keys()
        .map(|key| {
            if key.chars().any(char::is_control) {
                "<redacted>"
            } else {
                key.as_str()
            }
        })
        .collect();
    let delivery: BTreeSet<_> = event.allowed_delivery.iter().map(String::as_str).collect();
    json!({
        "event_name": event.event_name,
        "allowed_argument_keys": argument_keys,
        "allowed_delivery": if delivery.is_empty() {
            BTreeSet::from(["poll", "stream"])
        } else {
            delivery
        },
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
    let home = state.host.config().home_dir.clone();
    commit_connector_mutation(state, BINDING_AUDIT_KIND, |connectors| {
        connectors.remove_binding(agent_id, connector_id, tools, events)?;
        Ok((
            (),
            json!({
                "source": source,
                "agent_id": agent_id,
                "connector_id": connector_id,
                "operation": "unbind",
                "tools": ["*"],
                "events": [],
                "event_scopes": [],
            }),
        ))
    })?;
    if let Err(error) = invalidate_scoped_indexes(&home, agent_id, connector_id) {
        tracing::warn!("configuration saved; scoped connector index cleanup failed: {error}");
    }
    Ok(())
}

pub(super) async fn normalize(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> HttpResult<Json<ConnectorNormalizeResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let state_for_write = state.clone();
    let response = spawn_config_task(move || normalize_blocking(&state_for_write, &source)).await?;
    Ok(Json(response))
}

fn normalize_blocking(
    state: &AppState,
    source: &str,
) -> Result<ConnectorNormalizeResponse, (StatusCode, Json<Value>)> {
    let config = state.host.config();
    let transaction =
        PersistedConfigTransaction::begin(&config.config_file_path).map_err(edit_error)?;
    let mut stored = transaction.load().map_err(edit_error)?;
    let report = stored.connectors.materialize_access();
    stored.connectors.validate().map_err(edit_error)?;
    if report.materialized {
        let audit = json!({
            "source": source,
            "agent_id": Value::Null,
            "connector_id": Value::Null,
            "operation": "normalize",
            "access_count": report.access_count,
            "legacy_binding_count": report.legacy_binding_count,
            "already_canonical": report.already_canonical,
        });
        save_audited_connector_change(state, DEFINITION_AUDIT_KIND, audit, || {
            transaction.save_with_outcome(&stored)
        })?;
    }
    Ok(ConnectorNormalizeResponse {
        normalized: true,
        changed: report.materialized,
        already_canonical: report.already_canonical,
        access_count: report.access_count,
        legacy_binding_count: report.legacy_binding_count,
        source: stored.connectors.effective_access_source(),
        warning: report.warning,
    })
}

pub(super) async fn sync_shared(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ConnectorSyncRequest>,
) -> HttpResult<Json<ConnectorSyncResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source = audit_source(&headers)?;
    let explicit = request.connector_id.is_some();
    let targets = match request.connector_id {
        Some(id) => vec![id],
        None => {
            let state_for_read = state.clone();
            spawn_config_task(move || {
                let connectors = load_connectors(&state_for_read).map_err(edit_error)?;
                Ok(connectors
                    .instances
                    .into_iter()
                    .filter_map(|(id, installation)| installation.enabled.then_some(id))
                    .collect())
            })
            .await?
        }
    };
    let home = &state.host.config().home_dir;
    let mut rows = Vec::new();
    for id in targets {
        let _gate = state.connector_catalog_gates.lock(&id).await;
        // A bulk snapshot is a list of IDs, never a stale definition to sync
        // after another request has removed, disabled, or overwritten it.
        let state_for_read = state.clone();
        let target = id.clone();
        let installation = spawn_config_task(move || {
            let mut connectors = load_connectors(&state_for_read).map_err(edit_error)?;
            if explicit {
                let installation = get_installation(&connectors, &target).map_err(edit_error)?;
                if !installation.enabled {
                    return Err(edit_error(anyhow::anyhow!(
                        "connector '{target}' is disabled"
                    )));
                }
            }
            Ok(connectors
                .instances
                .remove(&target)
                .filter(|installation| installation.enabled))
        })
        .await?;
        let Some(installation) = installation else {
            continue;
        };
        // One audit event per sync trigger, written before the sync starts.
        append_connector_audit(
            &state,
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
        rows.push(sync_one(home, &id, &installation).await);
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
    let _gate = state.connector_catalog_gates.lock(&connector_id).await;
    let state_for_read = state.clone();
    let agent_id_for_read = agent_id.clone();
    let connector_id_for_read = connector_id.clone();
    let (id, installation) = spawn_config_task(move || {
        let connectors = load_connectors(&state_for_read).map_err(edit_error)?;
        let installation =
            get_installation(&connectors, &connector_id_for_read).map_err(edit_error)?;
        let bound = connectors.has_connector_access(&agent_id_for_read, &connector_id_for_read);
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

pub(super) fn connector_sync_error(connector_id: &str, error: &McpHostError) -> ConnectorSyncError {
    match error {
        McpHostError::StdioLaunchFailed { kind, message } => {
            let code = match kind {
                StdioLaunchFailureKind::MissingCommand => "connector_command_unavailable",
                StdioLaunchFailureKind::StartupOrDependencyFailed => "mcp_dependency_launch_failed",
            };
            ConnectorSyncError {
                code: code.to_owned(),
                message: message.clone(),
            }
        }
        McpHostError::UnsupportedCapability(message) => ConnectorSyncError {
            code: "mcp_unsupported_capability".to_owned(),
            message: message.clone(),
        },
        McpHostError::InvalidArguments(message) => ConnectorSyncError {
            code: "connector_configuration_error".to_owned(),
            message: message.clone(),
        },
        McpHostError::SourceUnavailable(message) => ConnectorSyncError {
            code: "source_unavailable".to_owned(),
            message: message.clone(),
        },
        McpHostError::Client(_) => {
            let (code, message) = match error.client_error_kind() {
                Some(McpClientErrorKind::Configuration) => (
                    "mcp_configuration_error",
                    format!(
                        "schema sync for connector '{connector_id}' failed: invalid connector configuration"
                    ),
                ),
                Some(McpClientErrorKind::Authentication) => (
                    "mcp_authentication_failed",
                    format!(
                        "schema sync for connector '{connector_id}' failed: authentication failed"
                    ),
                ),
                Some(McpClientErrorKind::Timeout) => (
                    "mcp_timeout",
                    format!(
                        "schema sync for connector '{connector_id}' failed: operation timed out"
                    ),
                ),
                Some(McpClientErrorKind::Disconnected) => (
                    "mcp_transport_error",
                    format!(
                        "schema sync for connector '{connector_id}' failed: connection closed before completing discovery"
                    ),
                ),
                Some(McpClientErrorKind::UnsupportedCapability) => (
                    "mcp_unsupported_capability",
                    format!(
                        "schema sync for connector '{connector_id}' failed: server does not support a required capability"
                    ),
                ),
                _ => (
                    "mcp_transport_error",
                    format!(
                        "schema sync for connector '{connector_id}' failed: schema discovery or protocol error"
                    ),
                ),
            };
            ConnectorSyncError {
                code: code.to_owned(),
                message,
            }
        }
        McpHostError::Storage(_)
        | McpHostError::UpstreamHttpStatus { .. }
        | McpHostError::AmbiguousSource { .. }
        | McpHostError::SourceConflict(_)
        | McpHostError::GrantDenied(_)
        | McpHostError::SubscriptionNotFound(_)
        | McpHostError::SessionNotFound(_) => ConnectorSyncError {
            code: "connector_sync_failed".to_owned(),
            message: format!(
                "schema sync failed for connector '{connector_id}'; inspect daemon logs for details"
            ),
        },
    }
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
            error: None,
        },
        Ok(_) => ConnectorSyncRow {
            connector_id: id.to_owned(),
            synced: true,
            skipped_operations: None,
            error: None,
        },
        Err(error) => {
            tracing::warn!("schema sync for connector {id:?} failed: {error}");
            ConnectorSyncRow {
                connector_id: id.to_owned(),
                synced: false,
                skipped_operations: None,
                error: Some(connector_sync_error(id, &error)),
            }
        }
    }
}
