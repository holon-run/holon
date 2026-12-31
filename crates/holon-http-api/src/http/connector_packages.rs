//! Connector package catalog, store, and instance version lifecycle over
//! the control plane (stage 2 of #5351).
//!
//! Discovery, install, upgrade, and rollback are shared host operations used
//! by `holon config connector` (and later the GUI). Packages are declarative
//! data verified against the catalog index digests; installing never grants
//! tool permissions, and switching an instance between package versions is
//! one audited, atomic configuration transaction that keeps the old package
//! available for rollback. Uninstall is blocked while any instance still
//! references the package and never touches credential profiles.

use super::{
    authentication_error_response, authorize_control, bad_request, connectors, error_response,
    http_error, ApiJson, AppState, AuditEvent, HttpErrorEnvelope,
};
use crate::config::{normalize_credential_profile_id, PersistedConfigTransaction};
use crate::config::{
    ConnectorBindingConfigFile, ConnectorConfigFile, ConnectorInstanceConfigFile,
    ConnectorPackageMcpTransport, ConnectorPackageProtocol, ConnectorPackageSource,
    ConnectorTransportConfigFile, HttpConnectorAuth,
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    Json,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use holon_runtime::mcp::packages::{
    self, compute_switch_diff, export_package, inspect_installed, install_version, list_installed,
    mcp_spec_requires_credential_profile, stage_version,
    validate_mcp_package_config_and_credentials, CatalogIndex, CustomImportInput,
    CustomImportRequest, InstallOutcome, InstalledPackageSummary, McpConfigFieldSpec,
    McpCredentialSlotSpec, McpPermission, OperationFacts, PackageHttpAuth, PackageLock,
    PackageSwitchDiff,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

mod oauth_auth_code;
pub(crate) use oauth_auth_code::{
    oauth_auth_code_capabilities, oauth_auth_code_complete, oauth_auth_code_start,
};
pub use oauth_auth_code::{
    PackageOAuthAuthCodeCapabilitiesResponse, PackageOAuthAuthCodeCompleteRequest,
    PackageOAuthAuthCodeCompleteResponse, PackageOAuthAuthCodeStartRequest,
    PackageOAuthAuthCodeStartResponse,
};

mod oauth_device;
pub(crate) use oauth_device::{
    oauth_device_cancel, oauth_device_capabilities, oauth_device_start, ConnectorOAuthDeviceJobs,
};
pub use oauth_device::{
    PackageOAuthDeviceCancelResponse, PackageOAuthDeviceCapabilitiesResponse,
    PackageOAuthDeviceStartRequest, PackageOAuthDeviceStartResponse,
};

type HttpResult<T> = Result<T, (StatusCode, Json<Value>)>;

const PACKAGE_AUDIT_KIND: &str = "connector_package_write";

/// Audit provenance for connector package management: the declared caller
/// agent when present, empty otherwise. Never a gate.
fn audit_source(headers: &HeaderMap) -> HttpResult<String> {
    Ok(super::control::declared_control_caller(headers)?
        .map(str::to_owned)
        .unwrap_or_default())
}

fn append_package_audit(state: &AppState, data: Value) -> HttpResult<AuditEvent> {
    state
        .host
        .runtime_db()
        .audit_events()
        .append(None, &AuditEvent::legacy(PACKAGE_AUDIT_KIND, data))
        .map_err(|error| {
            http_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                HttpErrorEnvelope::new(
                    "audit_unavailable",
                    format!("connector package change not committed: audit write failed ({error})"),
                ),
            )
        })
}

/// Map catalog-origin/network failures to a 502 with a stable code.
fn catalog_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::BAD_GATEWAY,
        HttpErrorEnvelope::new("catalog_unavailable", error.to_string()),
    )
}

pub(super) fn package_gate_key(source: ConnectorPackageSource, id: &str, version: &str) -> String {
    format!("package/{}/{}/{}", source.as_str(), id, version)
}

fn validate_segment(segment: &str, label: &str) -> HttpResult<()> {
    if segment.is_empty()
        || segment.len() > 128
        || segment.chars().any(|c| c.is_control() || c.is_whitespace())
        || matches!(segment, "." | "..")
    {
        return Err(bad_request(format!("invalid {label}")));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Request/response contracts
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CatalogFilter {
    /// Restrict the listing to one connector id.
    pub id: Option<String>,
    /// Restrict the listing to connectors tagged with an exact category slug.
    pub category: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CatalogListResponse {
    pub origin: String,
    pub connectors: Vec<CatalogConnectorRow>,
    /// Present when all entries in the catalog use newer protocols or MCP
    /// transports unknown to this client build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_notice: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CatalogConnectorRow {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Authenticated control-plane URL for this connector's optional catalog
    /// logo. The canonical path is always advertised; the icon route returns
    /// `404 connector_icon_not_found` when the catalog has no asset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    pub latest_version: String,
    pub versions: Vec<CatalogVersionRow>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CatalogVersionRow {
    pub version: String,
    pub protocol: String,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_schema: Option<String>,
    pub auth_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_auth: Option<PackageHttpAuth>,
    pub capabilities: Vec<String>,
    pub operations: Vec<CatalogOperationRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Vec<McpConfigFieldSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credentials: Option<Vec<McpCredentialSlotSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<McpPermission>>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CatalogOperationRow {
    pub method: String,
    pub path: String,
    pub operation_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PackageInstallRequest {
    pub id: String,
    /// Exact version; defaults to the latest catalog version.
    pub version: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageInstallResponse {
    #[serde(flatten)]
    pub package: InstalledPackageSummary,
    /// `installed` or `already_present` (same digests; idempotent).
    pub outcome: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PackageImportRequest {
    pub id: String,
    pub version: String,
    /// Base URL the imported connector targets.
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    /// Import the document from a host-local file path.
    pub file: Option<String>,
    /// Import a pasted document (full text).
    pub document: Option<String>,
    /// Import from an anonymous HTTPS (or loopback HTTP) URL. Redirects are
    /// never followed; sensitive URL parameters are never persisted.
    pub url: Option<String>,
    /// Display name recorded in the package; defaults to the document's
    /// `info.title`.
    pub name: Option<String>,
    /// Short summary; defaults to the document's `info.description`.
    pub summary: Option<String>,
    /// Auth the package requires: `none` or `bearer` (custom packages only).
    #[serde(rename = "authType", default = "default_import_auth_type")]
    pub auth_type: String,
}

fn default_import_auth_type() -> String {
    "none".to_owned()
}

/// Body limit for the import route: the document cap plus JSON escaping
/// headroom, keeping the paste entrance consistent with the file and URL
/// entrances instead of the framework default. The runtime still enforces
/// the exact document cap after deserialization.
pub(super) const IMPORT_BODY_LIMIT_BYTES: usize = 2 * packages::CUSTOM_IMPORT_MAX_BYTES as usize;

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageImportResponse {
    #[serde(flatten)]
    pub package: InstalledPackageSummary,
    /// `installed` or `already_present` (same content; idempotent).
    pub outcome: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageExportFile {
    /// Version-local file path inside the package.
    pub path: String,
    /// File bytes, base64-encoded. Declarative content only: no credential
    /// material, profiles, grants, or bindings are ever exported.
    pub bytes: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageExportResponse {
    pub source: String,
    pub id: String,
    pub version: String,
    pub files: Vec<PackageExportFile>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageListResponse {
    pub packages: Vec<InstalledPackageSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageUninstallResponse {
    pub source: String,
    pub id: String,
    pub version: String,
    pub removed: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PackageSwitchRequest {
    /// Target version. Upgrade: optional when `latest` is true. Rollback:
    /// required; the target must already be installed locally.
    pub to: Option<String>,
    /// Upgrade only: switch to the latest catalog version.
    #[serde(default)]
    pub latest: bool,
    /// Without `confirm` the request is a plan: it stages and verifies the
    /// target and returns the diff plus required confirmations, changing
    /// nothing. With `confirm` it commits the switch atomically.
    #[serde(default)]
    pub confirm: bool,
    /// Optional assertion of the new base URL for older clients.
    pub confirm_target: Option<String>,
    /// Optional assertion of the new auth type for older clients.
    pub confirm_auth: Option<String>,
    /// Credential profile to use when the new package requires auth
    /// and the instance has no profile yet (or to replace the profile).
    pub credential: Option<String>,
    /// Item-by-item confirmation of new operations an existing binding
    /// would cover after the switch (wildcard or pre-issued exact grants).
    #[serde(default)]
    pub allow_operations: Vec<String>,
    /// Required for MCP packages when the declared command or args change;
    /// must equal the target version's exact `command`.
    #[serde(default)]
    pub confirm_command: Option<String>,
    /// Required for MCP packages when the declared command or args change;
    /// must equal the target version's exact `args` array.
    #[serde(default)]
    pub confirm_args: Option<Vec<String>>,
    /// Required for MCP packages when requested permissions change; must
    /// enumerate the target version's permission set.
    #[serde(default)]
    pub confirm_permissions: Vec<String>,
    /// Required for MCP packages when declared credential slots or env
    /// mappings change.
    #[serde(default)]
    pub confirm_credentials: bool,
    /// Required for MCP packages when command/args, credential mapping, or
    /// permissions change while agent bindings exist; must enumerate every
    /// affected agent_id.
    #[serde(default)]
    pub confirm_bindings: Vec<String>,
    /// Optional updated typed config map for MCP stdio packages.
    #[serde(default)]
    pub config: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConfirmationsRequired {
    /// Pass `confirm_target` equal to the new base URL.
    pub target: bool,
    /// Pass `confirm_auth` equal to the new auth type.
    pub auth: bool,
    /// Pass `credential` with a compatible profile id.
    pub credential: bool,
    /// Enumerate exactly these operation ids in `allow_operations`.
    pub allow_operations: Vec<String>,
    /// Pass `confirm_command` and `confirm_args` matching the target's exact
    /// command and args array.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub command: bool,
    /// Enumerate these permissions in `confirm_permissions`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    /// Pass `confirm_credentials: true` to confirm credential mapping changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub credentials: bool,
    /// Enumerate these affected agent_ids in `confirm_bindings`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageSwitchResponse {
    /// False for a plan (nothing changed); true for a committed switch.
    pub committed: bool,
    #[serde(flatten)]
    pub diff: PackageSwitchDiff,
    /// Present on plans: what a follow-up confirmed request must carry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmations_required: Option<ConfirmationsRequired>,
}

// ---------------------------------------------------------------------------
// Handlers: catalog discovery, install, list, uninstall
// ---------------------------------------------------------------------------

fn catalog_rows(
    index: &CatalogIndex,
    id_filter: Option<&str>,
    category_filter: Option<&str>,
) -> Vec<CatalogConnectorRow> {
    index
        .connectors
        .values()
        .filter(|connector| id_filter.is_none_or(|id| connector.id == id))
        .filter(|connector| {
            category_filter.is_none_or(|slug| connector.categories.iter().any(|c| c == slug))
        })
        .map(|connector| CatalogConnectorRow {
            id: connector.id.clone(),
            name: connector.name.clone(),
            summary: connector.summary.clone(),
            protocol: connector.protocol.clone(),
            categories: connector.categories.clone(),
            icon_url: connector
                .icon_path
                .as_ref()
                .map(|_| format!("/control/connector-packages/catalog/{}/icon", connector.id)),
            latest_version: connector
                .versions
                .last()
                .map(|entry| entry.version.clone())
                .unwrap_or_default(),
            versions: connector
                .versions
                .iter()
                .map(|entry| CatalogVersionRow {
                    version: entry.version.clone(),
                    protocol: entry.protocol.clone(),
                    base_url: entry.base_url.clone(),
                    api_schema: entry.api_schema.clone(),
                    auth_type: entry.auth_type().to_owned(),
                    http_auth: entry
                        .auth
                        .as_ref()
                        .and_then(|auth| PackageHttpAuth::from_declaration(&entry.base_url, auth)),
                    capabilities: entry.capabilities.clone(),
                    operations: entry
                        .operations
                        .iter()
                        .map(|operation| CatalogOperationRow {
                            method: operation.method.clone(),
                            path: operation.path.clone(),
                            operation_id: operation.operation_id.clone(),
                        })
                        .collect(),
                    methods: entry.methods.clone(),
                    transport: entry.mcp_transport().map(str::to_owned),
                    command: entry.mcp.as_ref().map(|m| m.command.clone()),
                    args: entry.mcp.as_ref().map(|m| m.args.clone()),
                    config: entry
                        .mcp
                        .as_ref()
                        .filter(|m| !m.config.is_empty())
                        .map(|m| m.config.clone()),
                    credentials: entry
                        .mcp
                        .as_ref()
                        .filter(|m| !m.credentials.is_empty())
                        .map(|m| m.credentials.clone()),
                    permissions: entry
                        .mcp
                        .as_ref()
                        .filter(|m| !m.permissions.is_empty())
                        .map(|m| m.permissions.clone())
                        .or_else(|| {
                            entry
                                .remote_mcp
                                .as_ref()
                                .filter(|m| !m.permissions.is_empty())
                                .map(|m| m.permissions.clone())
                        }),
                })
                .collect(),
        })
        .collect()
}

/// `GET /control/connector-packages/catalog`: discovery from the built-in
/// catalog origin. Read-only; never touches the local store.
pub(super) async fn catalog_index(
    State(state): State<Arc<AppState>>,
    Query(filter): Query<CatalogFilter>,
    headers: HeaderMap,
) -> HttpResult<Json<CatalogListResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    if let Some(id) = filter.id.as_deref() {
        validate_segment(id, "connector package id")?;
    }
    if let Some(category) = filter.category.as_deref() {
        packages::validate_category_slug(category)
            .map_err(|error| bad_request(error.to_string()))?;
    }
    let origin =
        packages::resolve_catalog_origin().map_err(|error| bad_request(error.to_string()))?;
    let http = packages::catalog_http_client().map_err(error_response)?;
    let index = packages::fetch_catalog_index(&http, &origin)
        .await
        .map_err(catalog_error)?;
    if let Some(id) = filter.id.as_deref() {
        if index.skipped_unsupported.contains_key(id) {
            let err = index
                .connector(id)
                .expect_err("skipped unsupported id must error");
            return Err(bad_request(err.to_string()));
        }
    }
    let connectors = catalog_rows(&index, filter.id.as_deref(), filter.category.as_deref());
    let upgrade_notice = if filter.id.is_none()
        && filter.category.is_none()
        && connectors.is_empty()
        && !index.skipped_unsupported.is_empty()
    {
        Some(
            "No compatible connector packages are available in this catalog for your current \
             Holon version; upgrade Holon to use newer protocols or MCP transports."
                .to_owned(),
        )
    } else {
        None
    };
    Ok(Json(CatalogListResponse {
        origin: origin.clone(),
        connectors,
        upgrade_notice,
    }))
}

/// `GET /control/connector-packages/catalog/{connector_id}/icon`: authenticated
/// catalog-level service logo. Read-only; never touches the local store.
pub(super) async fn catalog_icon(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
) -> HttpResult<Response> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    ConnectorPackageSource::validate_package_id(&connector_id)
        .map_err(|error| bad_request(error.to_string()))?;
    let origin =
        packages::resolve_catalog_origin().map_err(|error| bad_request(error.to_string()))?;
    let http = packages::catalog_http_client().map_err(error_response)?;
    let icon_path = format!("icons/{connector_id}.png");
    let bytes = packages::fetch_catalog_icon(&http, &origin, &connector_id, &icon_path)
        .await
        .map_err(catalog_error)?
        .ok_or_else(|| {
            http_error(
                StatusCode::NOT_FOUND,
                HttpErrorEnvelope::new(
                    "connector_icon_not_found",
                    format!("catalog has no icon for connector '{connector_id}'"),
                ),
            )
        })?;
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "image/png")
        .header("cache-control", "private, max-age=3600")
        .header("x-content-type-options", "nosniff")
        .body(axum::body::Body::from(bytes))
        .map_err(|error| {
            error_response(anyhow::anyhow!(
                "failed to build catalog icon response: {error}"
            ))
        })
}

/// `POST /control/connector-packages/install`: download one catalog version
/// into the package store after full verification. Installing a package
/// grants nothing: instances, credential profiles, and agent bindings are
/// separate explicit steps.
pub(super) async fn install(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<PackageInstallRequest>,
) -> HttpResult<Json<PackageInstallResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let audit_source = audit_source(&headers)?;
    ConnectorPackageSource::validate_package_id(&request.id)
        .map_err(|error| bad_request(error.to_string()))?;
    if let Some(version) = request.version.as_deref() {
        ConnectorPackageSource::validate_package_version(version)
            .map_err(|error| bad_request(error.to_string()))?;
    }
    // Stage 2 installs from the official catalog only; custom import is S3.
    let source_kind = ConnectorPackageSource::Official;
    let origin =
        packages::resolve_catalog_origin().map_err(|error| bad_request(error.to_string()))?;
    let http = packages::catalog_http_client().map_err(error_response)?;
    let index = packages::fetch_catalog_index(&http, &origin)
        .await
        .map_err(catalog_error)?;
    let (connector, entry, _is_latest) = index
        .version(&request.id, request.version.as_deref())
        .map_err(|error| bad_request(error.to_string()))?;
    let entry_version = entry.version.clone();
    let gate = state
        .connector_catalog_gates
        .lock(&package_gate_key(source_kind, &request.id, &entry_version))
        .await;
    let home = state.host.config().home_dir.clone();
    let id = request.id.clone();
    let (outcome, lock) = install_version(&http, &home, &origin, source_kind, connector, entry)
        .await
        .map_err(|error| {
            error
                .downcast()
                .map(package_state_error)
                .unwrap_or_else(catalog_error)
        })?;
    drop(gate);
    append_package_audit(
        &state,
        json!({
            "source": audit_source,
            "operation": "install",
            "package_source": source_kind.as_str(),
            "id": id,
            "version": entry_version,
            "outcome": match outcome {
                InstallOutcome::Installed => "installed",
                InstallOutcome::AlreadyPresent => "already_present",
            },
        }),
    )?;
    let package = summary_from_lock(&lock);
    Ok(Json(PackageInstallResponse {
        package,
        outcome: match outcome {
            InstallOutcome::Installed => "installed".to_owned(),
            InstallOutcome::AlreadyPresent => "already_present".to_owned(),
        },
    }))
}

fn summary_from_lock(lock: &PackageLock) -> InstalledPackageSummary {
    InstalledPackageSummary {
        source: lock.source.as_str().to_owned(),
        id: lock.id.clone(),
        version: lock.version.clone(),
        name: lock.name.clone(),
        summary: lock.summary.clone(),
        protocol: lock.protocol.clone(),
        transport: lock.mcp_transport_str().map(str::to_owned),
        base_url: lock.base_url.clone(),
        api_schema: lock.api_schema.clone(),
        auth_type: lock.auth_type.clone(),
        http_auth: lock.http_auth(),
        capabilities: lock.capabilities.clone(),
        mcp: lock.mcp.clone(),
        remote_mcp: lock.remote_mcp.clone(),
        files: lock.files.len(),
        installed_at: Some(lock.installed_at),
        lock_error: None,
    }
}

/// `POST /control/connector-packages/import`: import a custom OpenAPI 3
/// document into the custom package store from one of three entrances: a
/// host-local file, a pasted document, or an anonymous HTTPS URL. The
/// document is validated (single document, in-document references only),
/// the manifest is completed from the request, and the full local copy is
/// digest-locked. Importing grants nothing: registering an instance,
/// configuring a credential profile, and binding an agent stay separate.
/// A same version with different content is rejected; the same content is
/// an idempotent no-op.
pub(super) async fn import_custom(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<PackageImportRequest>,
) -> HttpResult<Json<PackageImportResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let audit_source = audit_source(&headers)?;
    ConnectorPackageSource::validate_package_id(&request.id)
        .map_err(|error| bad_request(error.to_string()))?;
    ConnectorPackageSource::validate_package_version(&request.version)
        .map_err(|error| bad_request(error.to_string()))?;
    let auth = match request.auth_type.as_str() {
        "none" => HttpConnectorAuth::None {},
        "bearer" => HttpConnectorAuth::Bearer {},
        other => {
            return Err(bad_request(format!(
                "custom packages support none or bearer auth only, not '{other}'"
            )))
        }
    };
    let entrances = [
        request.file.is_some(),
        request.document.is_some(),
        request.url.is_some(),
    ]
    .into_iter()
    .filter(|present| *present)
    .count();
    if entrances != 1 {
        return Err(bad_request(
            "pass exactly one import entrance: file, document, or url",
        ));
    }
    let input = if let Some(path) = &request.file {
        CustomImportInput::File {
            path: PathBuf::from(path),
        }
    } else if let Some(document) = &request.document {
        CustomImportInput::Document {
            bytes: document.clone().into_bytes(),
        }
    } else {
        let url = request
            .url
            .clone()
            .expect("one entrance is present and not file or document");
        CustomImportInput::Url { url }
    };
    let entrance = match &input {
        CustomImportInput::File { .. } => "file",
        CustomImportInput::Document { .. } => "paste",
        CustomImportInput::Url { .. } => "url",
    };
    let import = CustomImportRequest {
        id: request.id.clone(),
        version: request.version.clone(),
        name: request.name.clone(),
        summary: request.summary.clone(),
        base_url: request.base_url.clone(),
        auth,
        input,
    };
    let gate = state
        .connector_catalog_gates
        .lock(&package_gate_key(
            ConnectorPackageSource::Custom,
            &request.id,
            &request.version,
        ))
        .await;
    let home = state.host.config().home_dir.clone();
    let http = packages::catalog_http_client().map_err(error_response)?;
    let (outcome, lock) = packages::import_custom_package(&http, &home, &import)
        .await
        .map_err(|error| {
            error
                .downcast()
                .map(package_state_error)
                .unwrap_or_else(|error| bad_request(error.to_string()))
        })?;
    drop(gate);
    // The audit carries the sanitized origin only: URL query parameters
    // never reach persistent storage.
    append_package_audit(
        &state,
        json!({
            "source": audit_source,
            "operation": "import",
            "package_source": "custom",
            "id": request.id,
            "version": request.version,
            "entrance": entrance,
            "origin": lock.origin,
            "outcome": match outcome {
                InstallOutcome::Installed => "installed",
                InstallOutcome::AlreadyPresent => "already_present",
            },
        }),
    )?;
    let package = summary_from_lock(&lock);
    Ok(Json(PackageImportResponse {
        package,
        outcome: match outcome {
            InstallOutcome::Installed => "installed".to_owned(),
            InstallOutcome::AlreadyPresent => "already_present".to_owned(),
        },
    }))
}

/// `GET /control/connector-packages`: list installed packages from the local
/// store only. No network access.
pub(super) async fn installed_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> HttpResult<Json<PackageListResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let state_for_read = state.clone();
    let packages = super::connectors::spawn_config_task(move || {
        list_installed(&state_for_read.host.config().home_dir).map_err(error_response)
    })
    .await?;
    Ok(Json(PackageListResponse { packages }))
}

/// `GET /control/connector-packages/{source}/{id}/{version}/export`: return
/// the secret-free declarative files of an installed package for
/// contribution. The package is re-verified first; the local lock file,
/// credential profiles, grants, and bindings are never exported.
pub(super) async fn export(
    State(state): State<Arc<AppState>>,
    Path((source_raw, id, version)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> HttpResult<Json<PackageExportResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let source_kind = ConnectorPackageSource::parse(&source_raw)
        .ok_or_else(|| bad_request(format!("unknown package source '{source_raw}'")))?;
    ConnectorPackageSource::validate_package_id(&id)
        .map_err(|error| bad_request(error.to_string()))?;
    ConnectorPackageSource::validate_package_version(&version)
        .map_err(|error| bad_request(error.to_string()))?;
    let home = state.host.config().home_dir.clone();
    let files = export_package(&home, source_kind, &id, &version)
        .await
        .map_err(package_state_error)?;
    let files = files
        .into_iter()
        .map(|file| PackageExportFile {
            path: file.path,
            bytes: STANDARD.encode(file.bytes),
        })
        .collect();
    Ok(Json(PackageExportResponse {
        source: source_kind.as_str().to_owned(),
        id,
        version,
        files,
    }))
}

fn referencing_connectors(
    connectors: &ConnectorConfigFile,
    source: ConnectorPackageSource,
    id: &str,
    version: &str,
) -> Vec<String> {
    connectors
        .instances
        .iter()
        .filter(|(_, installation)| {
            matches!(
                &installation.transport,
                ConnectorTransportConfigFile::Package {
                    source: bound_source,
                    id: bound_id,
                    version: bound_version,
                    ..
                } if *bound_source == source && bound_id == id && bound_version == version
            )
        })
        .map(|(connector_id, _)| connector_id.clone())
        .collect()
}

/// `DELETE /control/connector-packages/{source}/{id}/{version}`: remove one
/// installed package. Blocked while any connector instance (enabled or not)
/// still references it; credential profiles and other packages are never
/// touched.
pub(super) async fn uninstall(
    State(state): State<Arc<AppState>>,
    Path((source_raw, id, version)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> HttpResult<Json<PackageUninstallResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let audit_source = audit_source(&headers)?;
    let source_kind = ConnectorPackageSource::parse(&source_raw)
        .ok_or_else(|| bad_request(format!("unknown package source '{source_raw}'")))?;
    ConnectorPackageSource::validate_package_id(&id)
        .map_err(|error| bad_request(error.to_string()))?;
    ConnectorPackageSource::validate_package_version(&version)
        .map_err(|error| bad_request(error.to_string()))?;
    let gate = state
        .connector_catalog_gates
        .lock(&package_gate_key(source_kind, &id, &version))
        .await;
    let state_for_check = state.clone();
    let (id_for_check, version_for_check) = (id.clone(), version.clone());
    let references = super::connectors::spawn_config_task(move || {
        let connectors = connectors::load_connectors(&state_for_check).map_err(error_response)?;
        Ok(referencing_connectors(
            &connectors,
            source_kind,
            &id_for_check,
            &version_for_check,
        ))
    })
    .await?;
    if !references.is_empty() {
        return Err(http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "package_in_use",
                format!(
                    "package {}/{}/{} is referenced by connector instance(s) {}; remove or \
                     re-point them before uninstalling",
                    source_kind.as_str(),
                    id,
                    version,
                    references.join(", ")
                ),
            ),
        ));
    }
    let state_for_remove = state.clone();
    let (id_for_remove, version_for_remove) = (id.clone(), version.clone());
    super::connectors::spawn_config_task(move || {
        // Cancellation detaches this task. Keep the gate until removal
        // finishes so a switch cannot bind the package in the meantime.
        let _gate = gate;
        packages::uninstall_package(
            &state_for_remove.host.config().home_dir,
            source_kind,
            &id_for_remove,
            &version_for_remove,
        )
        .map_err(error_response)
    })
    .await?;
    append_package_audit(
        &state,
        json!({
            "source": audit_source,
            "operation": "uninstall",
            "package_source": source_kind.as_str(),
            "id": id,
            "version": version,
            "referencing_connectors": references,
        }),
    )?;
    Ok(Json(PackageUninstallResponse {
        source: source_kind.as_str().to_owned(),
        id,
        version,
        removed: true,
    }))
}

// ---------------------------------------------------------------------------
// Handlers: instance upgrade and rollback
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwitchKind {
    Upgrade,
    Rollback,
}

impl SwitchKind {
    fn operation(self) -> &'static str {
        match self {
            Self::Upgrade => "upgrade",
            Self::Rollback => "rollback",
        }
    }
}

/// Current package reference of a package-backed connector instance.
#[derive(Debug, Clone)]
struct InstancePackageState {
    instance: ConnectorInstanceConfigFile,
    source_kind: ConnectorPackageSource,
    package_id: String,
    current_version: String,
    bindings: Vec<ConnectorBindingConfigFile>,
}

fn read_instance_package_state(
    state: &AppState,
    connector_id: &str,
) -> anyhow::Result<InstancePackageState> {
    let connectors = connectors::load_connectors(state)?;
    let instance = connectors
        .instances
        .get(connector_id)
        .ok_or_else(|| anyhow::anyhow!("unknown connector '{connector_id}'"))?
        .clone();
    let (source_kind, package_id, current_version) = match &instance.transport {
        ConnectorTransportConfigFile::Package {
            source,
            id,
            version,
            ..
        } => (*source, id.clone(), version.clone()),
        _ => {
            anyhow::bail!(
                "connector '{connector_id}' is not package-backed; only package \
                     instances can upgrade or roll back"
            );
        }
    };
    let bindings = connectors.effective_switch_bindings(connector_id);
    Ok(InstancePackageState {
        instance,
        source_kind,
        package_id,
        current_version,
        bindings,
    })
}

fn required_confirmations(
    diff: &PackageSwitchDiff,
    instance: &ConnectorInstanceConfigFile,
    target_lock: &PackageLock,
) -> ConfirmationsRequired {
    if target_lock.is_mcp_stdio() {
        let needs_binding_reconfirm = (diff.command_change.is_some()
            || diff.permissions_change.is_some()
            || diff.credential_slots_change.is_some())
            && !diff.bindings.is_empty();
        let bindings: Vec<String> = if needs_binding_reconfirm {
            diff.bindings
                .iter()
                .map(|binding| binding.agent_id.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        let needs_profile = target_lock.mcp.as_ref().is_some_and(|spec| {
            instance.credential_profile.is_none() && mcp_spec_requires_credential_profile(spec)
        });
        return ConfirmationsRequired {
            target: false,
            auth: false,
            credential: needs_profile,
            allow_operations: Vec::new(),
            command: diff.command_change.is_some(),
            permissions: diff
                .permissions_change
                .as_ref()
                .map(|change| change.to.clone())
                .unwrap_or_default(),
            credentials: diff.credential_slots_change.is_some(),
            bindings,
        };
    }
    if target_lock.is_remote_mcp() || target_lock.is_graphql() {
        // Dynamic-toolset remote packages cannot diff a static operation list,
        // so switching versions while bindings exist requires explicit
        // confirmation of every affected bound agent.
        let bindings: Vec<String> = diff
            .bindings
            .iter()
            .map(|binding| binding.agent_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        return ConfirmationsRequired {
            target: false,
            auth: false,
            credential: target_lock.auth_type != "none" && instance.credential_profile.is_none(),
            allow_operations: Vec::new(),
            command: false,
            permissions: diff
                .permissions_change
                .as_ref()
                .map(|change| change.to.clone())
                .unwrap_or_default(),
            credentials: false,
            bindings,
        };
    }
    ConfirmationsRequired {
        target: false,
        auth: false,
        credential: target_lock.auth_type != "none" && instance.credential_profile.is_none(),
        allow_operations: diff.newly_covered_operations.clone(),
        command: false,
        permissions: Vec::new(),
        credentials: false,
        bindings: Vec::new(),
    }
}

fn verify_confirmations(
    diff: &PackageSwitchDiff,
    instance: &ConnectorInstanceConfigFile,
    target_lock: &PackageLock,
    request: &PackageSwitchRequest,
) -> Result<(), String> {
    let required_flags = required_confirmations(diff, instance, target_lock);
    if target_lock.is_mcp_stdio() {
        if let Some(change) = &diff.command_change {
            let command_ok = request.confirm_command.as_deref() == Some(change.to_command.as_str());
            let args_ok = request.confirm_args.as_deref() == Some(change.to_args.as_slice());
            if !command_ok || !args_ok {
                return Err(format!(
                    "command/args change to '{}' {:?}; re-confirm exact target command and args \
                     with confirm_command and confirm_args",
                    change.to_command, change.to_args
                ));
            }
        }
        if let Some(change) = &diff.permissions_change {
            let expected: BTreeSet<&str> = change.to.iter().map(String::as_str).collect();
            let provided: BTreeSet<&str> = request
                .confirm_permissions
                .iter()
                .map(String::as_str)
                .collect();
            if expected != provided {
                return Err(format!(
                    "permissions change from {:?} to {:?}; re-confirm exact target permissions \
                     with confirm_permissions",
                    change.from, change.to
                ));
            }
        }
        if required_flags.credentials && !request.confirm_credentials {
            return Err(
                "credential slots or mapping changed; re-confirm with confirm_credentials: true"
                    .to_owned(),
            );
        }
        if required_flags.credential && request.credential.is_none() {
            return Err(
                "pass credential with a compatible non-HTTP-bound profile id for the target MCP \
                 package"
                    .to_owned(),
            );
        }
        if !required_flags.bindings.is_empty() {
            let expected: BTreeSet<&str> =
                required_flags.bindings.iter().map(String::as_str).collect();
            let provided: BTreeSet<&str> = request
                .confirm_bindings
                .iter()
                .map(String::as_str)
                .collect();
            if expected != provided {
                let missing: Vec<&str> = expected.difference(&provided).copied().collect();
                let unexpected: Vec<&str> = provided.difference(&expected).copied().collect();
                return Err(format!(
                    "confirm_bindings must re-confirm every affected agent binding \
                     (required {expected:?}, missing {missing:?}, unexpected {unexpected:?})"
                ));
            }
        }
        return Ok(());
    }
    if request
        .confirm_target
        .as_ref()
        .is_some_and(|url| url != &target_lock.base_url)
    {
        return Err("confirm_target does not match the target URL".into());
    }
    if request
        .confirm_auth
        .as_ref()
        .is_some_and(|auth| auth != &target_lock.auth_type)
    {
        return Err("confirm_auth does not match the target declaration".into());
    }
    if required_flags.credential && request.credential.is_none() {
        return Err("pass credential with a compatible profile id".to_owned());
    }
    if target_lock.is_remote_mcp() || target_lock.is_graphql() {
        if let Some(change) = &diff.permissions_change {
            let expected: BTreeSet<&str> = change.to.iter().map(String::as_str).collect();
            let provided: BTreeSet<&str> = request
                .confirm_permissions
                .iter()
                .map(String::as_str)
                .collect();
            if expected != provided {
                return Err(format!(
                    "permissions change from {:?} to {:?}; re-confirm exact target permissions \
                     with confirm_permissions",
                    change.from, change.to
                ));
            }
        }
        if !required_flags.bindings.is_empty() {
            let expected: BTreeSet<&str> =
                required_flags.bindings.iter().map(String::as_str).collect();
            let provided: BTreeSet<&str> = request
                .confirm_bindings
                .iter()
                .map(String::as_str)
                .collect();
            if expected != provided {
                let missing: Vec<&str> = expected.difference(&provided).copied().collect();
                let unexpected: Vec<&str> = provided.difference(&expected).copied().collect();
                return Err(format!(
                    "confirm_bindings must re-confirm every affected agent binding for dynamic \
                     toolset switch (required {expected:?}, missing {missing:?}, unexpected {unexpected:?})"
                ));
            }
        }
        return Ok(());
    }
    let required: BTreeSet<&str> = diff
        .newly_covered_operations
        .iter()
        .map(String::as_str)
        .collect();
    let provided: BTreeSet<&str> = request
        .allow_operations
        .iter()
        .map(String::as_str)
        .collect();
    if required != provided {
        let missing: Vec<&str> = required.difference(&provided).copied().collect();
        let unexpected: Vec<&str> = provided.difference(&required).copied().collect();
        return Err(format!(
            "allow_operations must confirm every new operation an existing binding would \
             cover after the switch (required {:?}, missing {:?}, unexpected {:?})",
            required, missing, unexpected
        ));
    }
    Ok(())
}

/// Acquire after the config transaction and keep the guard through its save
/// so cooperating profile writers cannot invalidate the checked material.
pub(super) fn lock_and_validate_credential_profile(
    home: &std::path::Path,
    instance: &ConnectorInstanceConfigFile,
    lock: &PackageLock,
    require_complete: bool,
) -> anyhow::Result<Option<crate::config::CredentialStoreLock>> {
    let (guard, profile) = match &instance.credential_profile {
        None => (None, None),
        Some(profile_id) => {
            let path = crate::config::credential_store_path(home);
            let guard = crate::config::CredentialStoreLock::acquire_blocking(
                &path,
                std::time::Duration::from_secs(10),
            )
            .map_err(|_| anyhow::anyhow!("cannot lock the Holon credential store"))?;
            let store = crate::config::load_credential_store_at(&path).map_err(|_| {
                anyhow::anyhow!(
                    "cannot validate connector credentials; check the Holon credential store"
                )
            })?;
            let profile = store
                .profiles
                .get(profile_id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("connector credential profile is missing"))?;
            (Some(guard), Some(profile))
        }
    };
    lock.validate_credential(profile.as_ref())?;
    if lock.is_mcp_stdio() {
        let mcp_spec = lock.mcp_spec()?;
        let config = match &instance.transport {
            ConnectorTransportConfigFile::Package { config, .. } => config,
            _ => anyhow::bail!("MCP package validation requires package transport"),
        };
        validate_mcp_package_config_and_credentials(
            mcp_spec,
            config,
            profile.as_ref(),
            require_complete,
        )?;
    }
    Ok(guard)
}

/// `POST /control/connectors/{connector_id}/upgrade`: switch a package-backed
/// instance to a newer catalog version. Without `confirm` this stages and
/// verifies the target from the catalog and returns the diff; with `confirm`
/// it installs the target package and commits the switch in one audited
/// configuration transaction, keeping the old package for rollback.
/// A custom-source instance never consults the catalog: the target must
/// already be imported, and the same confirmation rules apply.
pub(super) async fn upgrade(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<PackageSwitchRequest>,
) -> HttpResult<Json<PackageSwitchResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    validate_segment(&connector_id, "connector ID")?;
    if request.to.is_none() && !request.latest {
        return Err(bad_request(
            "specify the target version or set latest to true",
        ));
    }
    switch_package(
        &state,
        &headers,
        &connector_id,
        request,
        SwitchKind::Upgrade,
    )
    .await
}

/// `POST /control/connectors/{connector_id}/rollback`: switch a
/// package-backed instance back to an already installed older version. The
/// target is read from the local store; no catalog access is needed.
pub(super) async fn rollback(
    State(state): State<Arc<AppState>>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<PackageSwitchRequest>,
) -> HttpResult<Json<PackageSwitchResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    validate_segment(&connector_id, "connector ID")?;
    if request.to.is_none() {
        return Err(bad_request("rollback requires the explicit target version"));
    }
    if request.latest {
        return Err(bad_request("rollback does not support latest"));
    }
    switch_package(
        &state,
        &headers,
        &connector_id,
        request,
        SwitchKind::Rollback,
    )
    .await
}

async fn switch_package(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    connector_id: &str,
    request: PackageSwitchRequest,
    kind: SwitchKind,
) -> HttpResult<Json<PackageSwitchResponse>> {
    let audit_caller = audit_source(headers)?;
    let home = state.host.config().home_dir.clone();
    let state_for_read = state.clone();
    let connector_id_for_read = connector_id.to_owned();
    let current = super::connectors::spawn_config_task(move || {
        read_instance_package_state(&state_for_read, &connector_id_for_read)
            .map_err(|error| package_edit_error(error))
    })
    .await?;

    // Resolve and verify the target: staged from the catalog (upgrade) or
    // loaded from the local store (rollback, and every switch of a custom
    // package: custom versions arrive by import, never from the catalog).
    // Anonymous and side-effect free; credentials are never sent anywhere
    // in this phase.
    let target: (PackageLock, BTreeMap<String, OperationFacts>) = match (kind, current.source_kind)
    {
        (SwitchKind::Upgrade, ConnectorPackageSource::Official) => {
            let origin = packages::resolve_catalog_origin()
                .map_err(|error| bad_request(error.to_string()))?;
            let http = packages::catalog_http_client().map_err(error_response)?;
            let index = packages::fetch_catalog_index(&http, &origin)
                .await
                .map_err(catalog_error)?;
            let (connector, entry, _is_latest) = index
                .version(&current.package_id, request.to.as_deref())
                .map_err(package_edit_error)?;
            if entry.version == current.current_version {
                return Err(bad_request(format!(
                    "connector '{connector_id}' already uses package version {}",
                    current.current_version
                )));
            }
            let staged =
                stage_version(&http, &home, &origin, current.source_kind, connector, entry)
                    .await
                    .map_err(catalog_error)?;
            (staged.lock.clone(), staged.operations.clone())
            // `staged` is dropped here for the plan path; the commit path
            // re-stages below so nothing unverified is ever committed.
        }
        (SwitchKind::Rollback, ConnectorPackageSource::Official) => {
            let target_version = request.to.clone().unwrap_or_default();
            if target_version == current.current_version {
                return Err(bad_request(format!(
                    "connector '{connector_id}' already uses package version {}",
                    current.current_version
                )));
            }
            let (package, _document, operations) = inspect_installed(
                &home,
                current.source_kind,
                &current.package_id,
                &target_version,
            )
            .await
            .map_err(|error| package_state_error(error))?;
            (package.lock.clone(), operations)
        }
        (_, ConnectorPackageSource::Custom) => {
            let target_version = request.to.clone().unwrap_or_default();
            if target_version.is_empty() {
                return Err(bad_request(
                    "custom packages switch to an imported version; pass the target version",
                ));
            }
            if target_version == current.current_version {
                return Err(bad_request(format!(
                    "connector '{connector_id}' already uses package version {}",
                    current.current_version
                )));
            }
            let (package, _document, operations) = inspect_installed(
                &home,
                current.source_kind,
                &current.package_id,
                &target_version,
            )
            .await
            .map_err(|error| package_state_error(error))?;
            (package.lock.clone(), operations)
        }
    };
    let target_version = target.0.version.clone();

    // Current-side facts for the diff. The current package is verified
    // locally; a missing or corrupted package fails closed here.
    let (current_package, _current_document, current_operations) = inspect_installed(
        &home,
        current.source_kind,
        &current.package_id,
        &current.current_version,
    )
    .await
    .map_err(|error| package_state_error(error))?;

    if current_package.lock.protocol != target.0.protocol {
        return Err(bad_request(format!(
            "cannot switch package '{}' across protocols ('{}' -> '{}')",
            current.package_id, current_package.lock.protocol, target.0.protocol
        )));
    }
    if current_package.lock.mcp_transport() != target.0.mcp_transport() {
        return Err(bad_request(format!(
            "cannot switch MCP package '{}' across transports ({:?} -> {:?})",
            current.package_id,
            current_package.lock.mcp_transport_str(),
            target.0.mcp_transport_str()
        )));
    }

    // Preview only a local snapshot. Commit still validates the selected ID
    // under the store lock, even if the snapshot was compatible.
    let mut needs_replacement = false;
    if !target.0.is_mcp_stdio()
        && target.0.auth_type != "none"
        && (!request.confirm || request.credential.is_none())
    {
        if let Some(id) = current.instance.credential_profile.clone() {
            let path = crate::config::credential_store_path(&home);
            let lock = target.0.clone();
            needs_replacement = super::connectors::spawn_config_task(move || {
                let store = crate::config::load_credential_store_at(&path).map_err(|_| {
                    bad_request(
                        "cannot validate connector credentials; check the Holon credential store",
                    )
                })?;
                Ok(lock.validate_credential(store.profiles.get(&id)).is_err())
            })
            .await?;
        }
    }

    if !request.confirm {
        // Plan: show the diff and what a confirmed request must carry.
        // Nothing is installed, switched, or granted.
        let diff = compute_switch_diff(
            connector_id,
            &current_package.lock,
            &current_operations,
            &target.0,
            &target.1,
            &current.bindings,
        );
        let mut confirmations = required_confirmations(&diff, &current.instance, &target.0);
        confirmations.credential |= needs_replacement;
        return Ok(Json(PackageSwitchResponse {
            committed: false,
            diff,
            confirmations_required: Some(confirmations),
        }));
    }

    if needs_replacement {
        return Err(bad_request("pass credential with a compatible profile id"));
    }

    // Confirmed path: the reviewed diff must still carry every required
    // confirmation before anything is installed. A request that misses a
    // confirmation is rejected without touching the package store, so a
    // refused upgrade leaves no half-installed target version behind.
    let reviewed_diff = compute_switch_diff(
        connector_id,
        &current_package.lock,
        &current_operations,
        &target.0,
        &target.1,
        &current.bindings,
    );
    verify_confirmations(&reviewed_diff, &current.instance, &target.0, &request)
        .map_err(|message| bad_request(message))?;

    // Commit: hold the target package gate so uninstall cannot race the
    // switch, then install the target package (upgrade only), then commit
    // the instance switch in one configuration transaction.
    let gate = state
        .connector_catalog_gates
        .lock(&package_gate_key(
            current.source_kind,
            &current.package_id,
            &target_version,
        ))
        .await;
    // The committed package is the one verified under the gate, so the
    // enforced diff must describe exactly that content and not the earlier
    // planning copy.
    // Custom switches (and every rollback) resolve the target from the
    // local store under the gate instead of re-staging from the catalog.
    let (gate, target_lock, target_ops) = if kind == SwitchKind::Upgrade
        && current.source_kind == ConnectorPackageSource::Official
    {
        // Re-stage under the gate so an unverified package is never
        // committed: fetch the index again, verify digests, then atomically
        // install. A failure here leaves the current version untouched.
        let origin =
            packages::resolve_catalog_origin().map_err(|error| bad_request(error.to_string()))?;
        let http = packages::catalog_http_client().map_err(error_response)?;
        let index = packages::fetch_catalog_index(&http, &origin)
            .await
            .map_err(catalog_error)?;
        let (connector, entry, _is_latest) = index
            .version(&current.package_id, Some(&target_version))
            .map_err(package_edit_error)?;
        let staged = stage_version(&http, &home, &origin, current.source_kind, connector, entry)
            .await
            .map_err(catalog_error)?;
        let staged_home = home.clone();
        super::connectors::spawn_config_task(move || {
            let (_, lock, operations) = packages::commit_staged_package(&staged_home, &staged)
                .map_err(|error| {
                    error
                        .downcast()
                        .map(package_state_error)
                        .unwrap_or_else(package_edit_error)
                })?;
            Ok((gate, lock, operations))
        })
        .await?
    } else {
        let (package, _, operations) = inspect_installed(
            &home,
            current.source_kind,
            &current.package_id,
            &target_version,
        )
        .await
        .map_err(package_state_error)?;
        if package.lock != target.0 {
            return Err(bad_request(
                "rollback target changed during the switch; re-run the plan",
            ));
        }
        (gate, package.lock, operations)
    };

    let state_for_commit = state.clone();
    let connector_id_for_commit = connector_id.to_owned();
    let current_lock = current_package.lock.clone();
    let current_ops = current_operations.clone();
    let current_version_for_commit = current.current_version.clone();
    let operation = kind.operation();
    let commit_home = home.clone();
    let is_mcp_target = target_lock.is_mcp();
    let final_diff = super::connectors::spawn_config_task(move || {
        // A cancelled request must not release the gate while this blocking
        // transaction can still commit.
        let _gate = gate;
        commit_package_switch(
            &state_for_commit,
            &commit_home,
            &connector_id_for_commit,
            &current_lock,
            &current_ops,
            &target_lock,
            &target_ops,
            &current_version_for_commit,
            &request,
            operation,
            &audit_caller,
        )
    })
    .await?;
    if is_mcp_target {
        let _ = state
            .host
            .mcp_restart_connector_sessions(connector_id)
            .await;
    }
    Ok(Json(PackageSwitchResponse {
        committed: true,
        diff: final_diff,
        confirmations_required: None,
    }))
}

/// Map config edit failures onto control-plane statuses (404 for unknown
/// connectors, 400 for validation problems).
fn package_edit_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    let message = error.to_string();
    if message.starts_with("unknown connector") {
        return http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("connector_not_found", message),
        );
    }
    bad_request(message)
}

/// Map local package state failures (missing or corrupted package) to a
/// 409 with a stable code. The message always names the reinstall path.
fn package_state_error(error: holon_runtime::mcp::McpHostError) -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::CONFLICT,
        HttpErrorEnvelope::new("package_unavailable", error.to_string()),
    )
}

/// Commit the instance version switch: one configuration transaction that
/// recomputes the diff against the current bindings, enforces every
/// confirmation, applies the switch, validates, and saves with audit.
/// A rejected or failed switch leaves the old version active.
#[allow(clippy::too_many_arguments)]
fn commit_package_switch(
    state: &AppState,
    home: &std::path::Path,
    connector_id: &str,
    current_lock: &PackageLock,
    current_ops: &BTreeMap<String, OperationFacts>,
    target_lock: &PackageLock,
    target_ops: &BTreeMap<String, OperationFacts>,
    expected_current_version: &str,
    request: &PackageSwitchRequest,
    operation: &str,
    audit_source: &str,
) -> HttpResult<PackageSwitchDiff> {
    let config = state.host.config();
    let transaction =
        PersistedConfigTransaction::begin(&config.config_file_path).map_err(package_edit_error)?;
    let mut stored = transaction.load().map_err(package_edit_error)?;
    let instance = stored
        .connectors
        .instances
        .get(connector_id)
        .ok_or_else(|| package_edit_error(anyhow::anyhow!("unknown connector '{connector_id}'")))?;
    let ConnectorTransportConfigFile::Package {
        source: bound_source,
        id: bound_id,
        version: bound_version,
        config: existing_config,
        allow_launch: existing_allow_launch,
        ..
    } = &instance.transport
    else {
        return Err(package_edit_error(anyhow::anyhow!(
            "connector '{connector_id}' is not package-backed anymore; re-run the plan"
        )));
    };
    if bound_version != expected_current_version
        || bound_id != &current_lock.id
        || *bound_source != current_lock.source
    {
        return Err(package_edit_error(anyhow::anyhow!(
            "connector '{connector_id}' changed during the switch; re-run the plan"
        )));
    }
    if current_lock.protocol != target_lock.protocol {
        return Err(bad_request(format!(
            "cannot switch package '{}' across protocols ('{}' -> '{}')",
            current_lock.id, current_lock.protocol, target_lock.protocol
        )));
    }
    if current_lock.mcp_transport() != target_lock.mcp_transport() {
        return Err(bad_request(format!(
            "cannot switch MCP package '{}' across transports ({:?} -> {:?})",
            current_lock.id,
            current_lock.mcp_transport_str(),
            target_lock.mcp_transport_str()
        )));
    }
    let existing_config = existing_config.clone();
    let existing_allow_launch = *existing_allow_launch;
    // Recompute the diff under the write lock: a concurrent binding change
    // invalidates the operator's review and fails the commit.
    let effective_bindings = stored.connectors.effective_switch_bindings(connector_id);
    let diff = compute_switch_diff(
        connector_id,
        current_lock,
        current_ops,
        target_lock,
        target_ops,
        &effective_bindings,
    );
    let instance_snapshot = instance.clone();
    verify_confirmations(&diff, &instance_snapshot, target_lock, request)
        .map_err(|message| bad_request(message))?;
    let existing_credential_profile = instance.credential_profile.clone();
    stored.connectors.materialize_access();
    let instance = stored
        .connectors
        .instances
        .get_mut(connector_id)
        .expect("checked above");
    if target_lock.is_mcp_stdio() {
        let target_mcp = target_lock.mcp_spec().map_err(package_edit_error)?;
        if target_mcp.credentials.is_empty() && request.credential.is_none() {
            instance.credential_profile = None;
        } else if let Some(credential) = request.credential.as_deref() {
            instance.credential_profile = Some(
                normalize_credential_profile_id(credential)
                    .map_err(package_edit_error)?
                    .to_owned(),
            );
        }
        let next_config = request
            .config
            .clone()
            .unwrap_or_else(|| existing_config.clone());
        // Changing command, args, config, credential mapping/profile, or
        // permissions invalidates prior launch approval; the operator must
        // explicitly approve launch again after switching.
        let launch_contract_changed = diff.command_change.is_some()
            || diff.permissions_change.is_some()
            || diff.credential_slots_change.is_some()
            || diff.config_change.is_some()
            || next_config != existing_config
            || instance.credential_profile != existing_credential_profile;
        let next_allow_launch = existing_allow_launch && !launch_contract_changed;
        instance.transport = ConnectorTransportConfigFile::Package {
            source: current_lock.source,
            id: current_lock.id.clone(),
            version: target_lock.version.clone(),
            protocol: Some(ConnectorPackageProtocol::Mcp),
            mcp_transport: None,
            config: next_config,
            allow_launch: next_allow_launch,
        };
        instance
            .validate(connector_id)
            .map_err(package_edit_error)?;
        let credential_guard =
            lock_and_validate_credential_profile(home, instance, target_lock, next_allow_launch)
                .map_err(package_edit_error)?;
        let audit = json!({
            "source": audit_source,
            "agent_id": Value::Null,
            "connector_id": connector_id,
            "operation": operation,
            "package_source": current_lock.source.as_str(),
            "package_id": current_lock.id,
            "from_version": current_lock.version,
            "to_version": target_lock.version,
            "command_change": diff.command_change,
            "permissions_change": diff.permissions_change,
            "credential_slots_change": diff.credential_slots_change,
            "config_change": diff.config_change,
            "allow_launch": next_allow_launch,
        });
        let final_diff = diff.clone();
        connectors::save_audited_connector_change(
            state,
            connectors::DEFINITION_AUDIT_KIND,
            audit,
            || transaction.save_with_outcome(&stored),
        )?;
        drop(credential_guard);
        if let Err(error) =
            holon_runtime::mcp::schema::remove_installation_cache(home, connector_id)
        {
            tracing::warn!(%error, "connector catalog cache eviction after package switch failed");
        }
        if let Err(error) = holon_runtime::mcp::invalidate_scoped_indexes(home, "*", connector_id) {
            tracing::warn!(%error, "scoped index invalidation after package switch failed");
        }
        return Ok(final_diff);
    }
    // Never inherit a hand-edited reference from an anonymous instance.
    if current_lock.auth_type == "none" && instance.credential_profile.is_some() {
        return Err(bad_request(
            "anonymous package cannot have a credential profile",
        ));
    }
    if target_lock.auth_type == "none" && request.credential.is_none() {
        instance.credential_profile = None;
    } else if let Some(credential) = request.credential.as_deref() {
        instance.credential_profile = Some(
            normalize_credential_profile_id(credential)
                .map_err(package_edit_error)?
                .to_owned(),
        );
    }
    let next_protocol = if target_lock.is_openapi() {
        None
    } else {
        Some(target_lock.package_protocol().map_err(package_edit_error)?)
    };
    let next_mcp_transport = if target_lock.is_remote_mcp() {
        Some(ConnectorPackageMcpTransport::StreamableHttp)
    } else {
        None
    };
    instance.transport = ConnectorTransportConfigFile::Package {
        source: current_lock.source,
        id: current_lock.id.clone(),
        version: target_lock.version.clone(),
        protocol: next_protocol,
        mcp_transport: next_mcp_transport,
        config: BTreeMap::new(),
        allow_launch: false,
    };
    instance
        .validate(connector_id)
        .map_err(package_edit_error)?;
    let credential_guard = lock_and_validate_credential_profile(home, instance, target_lock, true)
        .map_err(package_edit_error)?;
    let audit = json!({
        "source": audit_source,
        "agent_id": Value::Null,
        "connector_id": connector_id,
        "operation": operation,
        "package_source": current_lock.source.as_str(),
        "package_id": current_lock.id,
        "from_version": current_lock.version,
        "to_version": target_lock.version,
        "tools_unknown": diff.tools_unknown,
        "schema_change": diff.schema_change,
        "newly_covered_operations": diff.newly_covered_operations,
    });
    let final_diff = diff.clone();
    connectors::save_audited_connector_change(
        state,
        connectors::DEFINITION_AUDIT_KIND,
        audit,
        || transaction.save_with_outcome(&stored),
    )?;
    drop(credential_guard);
    // Evict the regenerable catalog cache so the next sync, listing, or
    // tool call builds from the new package version.
    if let Err(error) = holon_runtime::mcp::schema::remove_installation_cache(home, connector_id) {
        tracing::warn!(%error, "connector catalog cache eviction after package switch failed");
    }
    if let Err(error) = holon_runtime::mcp::invalidate_scoped_indexes(home, "*", connector_id) {
        tracing::warn!(%error, "scoped index invalidation after package switch failed");
    }
    Ok(final_diff)
}

#[cfg(test)]
mod categories_tests;
#[cfg(test)]
mod mcp_stdio_tests;
#[cfg(test)]
mod multi_protocol_tests;
#[cfg(test)]
mod oauth_auth_code_tests;
#[cfg(test)]
mod oauth_device_tests;
#[cfg(test)]
mod tests;
