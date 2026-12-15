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
    ConnectorPackageSource, ConnectorTransportConfigFile,
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use holon_runtime::mcp::packages::{
    self, compute_switch_diff, inspect_installed, install_version, list_installed, stage_version,
    CatalogIndex, InstallOutcome, InstalledPackageSummary, OperationFacts, PackageLock,
    PackageSwitchDiff,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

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
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CatalogListResponse {
    pub origin: String,
    pub connectors: Vec<CatalogConnectorRow>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CatalogConnectorRow {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub latest_version: String,
    pub versions: Vec<CatalogVersionRow>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CatalogVersionRow {
    pub version: String,
    pub protocol: String,
    pub base_url: String,
    pub auth_type: String,
    pub capabilities: Vec<String>,
    pub operations: Vec<CatalogOperationRow>,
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
    /// Required when the target address changes; must equal the new base URL.
    pub confirm_target: Option<String>,
    /// Required when the auth type changes; must equal the new auth type.
    pub confirm_auth: Option<String>,
    /// Credential profile to use when the new package requires bearer auth
    /// and the instance has no profile yet (or to replace the profile).
    pub credential: Option<String>,
    /// Item-by-item confirmation of new operations an existing binding
    /// would cover after the switch (wildcard or pre-issued exact grants).
    #[serde(default)]
    pub allow_operations: Vec<String>,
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

fn catalog_rows(index: &CatalogIndex, filter: Option<&str>) -> Vec<CatalogConnectorRow> {
    index
        .connectors
        .values()
        .filter(|connector| filter.is_none_or(|id| connector.id == id))
        .map(|connector| CatalogConnectorRow {
            id: connector.id.clone(),
            name: connector.name.clone(),
            summary: connector.summary.clone(),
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
                    auth_type: entry.auth_type().to_owned(),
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
    let origin =
        packages::resolve_catalog_origin().map_err(|error| bad_request(error.to_string()))?;
    let http = packages::catalog_http_client().map_err(error_response)?;
    let index = packages::fetch_catalog_index(&http, &origin)
        .await
        .map_err(catalog_error)?;
    Ok(Json(CatalogListResponse {
        origin: origin.clone(),
        connectors: catalog_rows(&index, filter.id.as_deref()),
    }))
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
        base_url: lock.base_url.clone(),
        auth_type: lock.auth_type.clone(),
        capabilities: lock.capabilities.clone(),
        files: lock.files.len(),
        installed_at: Some(lock.installed_at),
        lock_error: None,
    }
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
        } => (*source, id.clone(), version.clone()),
        _ => {
            anyhow::bail!(
                "connector '{connector_id}' is not package-backed; only package \
                     instances can upgrade or roll back"
            );
        }
    };
    let bindings = connectors
        .bindings
        .iter()
        .filter(|grant| grant.connector_id == connector_id)
        .cloned()
        .collect();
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
    ConfirmationsRequired {
        target: diff.target_change.is_some(),
        auth: diff.auth_change.is_some(),
        credential: target_lock.auth_type != "none"
            && (instance.credential_profile.is_none()
                || diff.auth_change.is_some()
                || (diff.target_change.is_some() && target_lock.auth_type != "bearer")),
        allow_operations: diff.newly_covered_operations.clone(),
    }
}

fn verify_confirmations(
    diff: &PackageSwitchDiff,
    instance: &ConnectorInstanceConfigFile,
    target_lock: &PackageLock,
    request: &PackageSwitchRequest,
) -> Result<(), String> {
    if let Some(change) = &diff.target_change {
        match request.confirm_target.as_deref() {
            Some(confirmed) if confirmed == change.to => {}
            _ => {
                return Err(format!(
                    "target changes from '{}' to '{}'; re-confirm with confirm_target",
                    change.from, change.to
                ))
            }
        }
    }
    if let Some(change) = &diff.auth_change {
        match request.confirm_auth.as_deref() {
            Some(confirmed) if confirmed == change.to => {}
            _ => {
                return Err(format!(
                    "auth declaration changes from '{}' to '{}'; re-confirm with confirm_auth",
                    change.from, change.to
                ))
            }
        }
    }
    if required_confirmations(diff, instance, target_lock).credential
        && request.credential.is_none()
    {
        return Err(
            "pass credential with a compatible profile id confirmed for the target package"
                .to_owned(),
        );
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
) -> anyhow::Result<Option<crate::config::CredentialStoreLock>> {
    let Some(profile_id) = &instance.credential_profile else {
        lock.validate_credential(None)?;
        return Ok(None);
    };
    let path = crate::config::credential_store_path(home);
    let guard = crate::config::CredentialStoreLock::acquire_blocking(
        &path,
        std::time::Duration::from_secs(10),
    )
    .map_err(|_| anyhow::anyhow!("cannot lock the Holon credential store"))?;
    let store = crate::config::load_credential_store_at(&path).map_err(|_| {
        anyhow::anyhow!("cannot validate connector credentials; check the Holon credential store")
    })?;
    let profile = store
        .profiles
        .get(profile_id)
        .ok_or_else(|| anyhow::anyhow!("connector credential profile is missing"))?;
    lock.validate_credential(Some(profile))?;
    Ok(Some(guard))
}

/// `POST /control/connectors/{connector_id}/upgrade`: switch a package-backed
/// instance to a newer catalog version. Without `confirm` this stages and
/// verifies the target from the catalog and returns the diff; with `confirm`
/// it installs the target package and commits the switch in one audited
/// configuration transaction, keeping the old package for rollback.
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
    // loaded from the local store (rollback). Anonymous and side-effect
    // free; credentials are never sent anywhere in this phase.
    let target: (PackageLock, BTreeMap<String, OperationFacts>) = match kind {
        SwitchKind::Upgrade => {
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
        SwitchKind::Rollback => {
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
        let confirmations = required_confirmations(&diff, &current.instance, &target.0);
        return Ok(Json(PackageSwitchResponse {
            committed: false,
            diff,
            confirmations_required: Some(confirmations),
        }));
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
    let (gate, target_lock, target_ops) = if kind == SwitchKind::Upgrade {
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
    // Recompute the diff under the write lock: a concurrent binding change
    // invalidates the operator's review and fails the commit.
    let diff = compute_switch_diff(
        connector_id,
        current_lock,
        current_ops,
        target_lock,
        target_ops,
        &stored.connectors.bindings,
    );
    let instance_snapshot = instance.clone();
    verify_confirmations(&diff, &instance_snapshot, target_lock, request)
        .map_err(|message| bad_request(message))?;
    let instance = stored
        .connectors
        .instances
        .get_mut(connector_id)
        .expect("checked above");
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
    instance.transport = ConnectorTransportConfigFile::Package {
        source: current_lock.source,
        id: current_lock.id.clone(),
        version: target_lock.version.clone(),
    };
    instance
        .validate(connector_id)
        .map_err(package_edit_error)?;
    let credential_guard = lock_and_validate_credential_profile(home, instance, target_lock)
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
        "newly_covered_operations": diff.newly_covered_operations,
    });
    let final_diff = diff.clone();
    connectors::save_audited_connector_change(state, None, audit, || {
        transaction.save_with_outcome(&stored)
    })?;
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
mod tests {
    use super::*;
    use crate::config::{load_persisted_config_at, AppConfig, ControlAuthMode};
    use crate::host::RuntimeHost;
    use crate::http::router;
    use crate::provider::StubProvider;
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
        response::IntoResponse,
        Router,
    };
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};
    use tempfile::tempdir;
    use tokio::sync::{Mutex, MutexGuard};
    use tower::ServiceExt;

    const V1_MANIFEST: &str = include_str!("../../../../connectors/billing/1.0.0/connector.yaml");
    const V1_SCHEMA: &str = include_str!("../../../../connectors/billing/1.0.0/openapi.yaml");
    const V1_README: &str = include_str!("../../../../connectors/billing/1.0.0/README.md");
    const V2_MANIFEST: &str = include_str!("../../../../connectors/billing/2.0.0/connector.yaml");
    const V2_SCHEMA: &str = include_str!("../../../../connectors/billing/2.0.0/openapi.yaml");
    const V2_README: &str = include_str!("../../../../connectors/billing/2.0.0/README.md");

    static ORIGIN_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    async fn lock_origin() -> MutexGuard<'static, ()> {
        ORIGIN_LOCK.get_or_init(|| Mutex::new(())).lock().await
    }

    /// Sets the test catalog origin override and restores the previous value.
    struct OriginGuard {
        previous: Option<String>,
    }

    impl OriginGuard {
        fn new(origin: &str) -> Self {
            let previous = std::env::var("HOLON_CONNECTOR_CATALOG_ORIGIN").ok();
            std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", origin);
            Self { previous }
        }

        fn update(&self, origin: &str) {
            std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", origin);
        }
    }

    impl Drop for OriginGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("HOLON_CONNECTOR_CATALOG_ORIGIN", value),
                None => std::env::remove_var("HOLON_CONNECTOR_CATALOG_ORIGIN"),
            }
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn billing_files() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            (
                "billing/1.0.0/connector.yaml",
                V1_MANIFEST.as_bytes().to_vec(),
            ),
            ("billing/1.0.0/openapi.yaml", V1_SCHEMA.as_bytes().to_vec()),
            ("billing/1.0.0/README.md", V1_README.as_bytes().to_vec()),
            (
                "billing/2.0.0/connector.yaml",
                V2_MANIFEST.as_bytes().to_vec(),
            ),
            ("billing/2.0.0/openapi.yaml", V2_SCHEMA.as_bytes().to_vec()),
            ("billing/2.0.0/README.md", V2_README.as_bytes().to_vec()),
        ]
    }

    fn version_entry(version: &str, files: &[(&str, Vec<u8>)]) -> Value {
        json!({
            "version": version,
            "protocol": "openapi3",
            "baseUrl": if version == "1.0.0" {
                "https://api.billing.example.com"
            } else {
                "https://api.billing-v2.example.com"
            },
            "auth": {"type": "bearer"},
            "requires": {"capabilities": ["http", "openapi3"]},
            "description": "README.md",
            "files": files.iter().map(|(path, bytes)| json!({
                "path": path, "bytes": bytes.len(), "sha256": sha256_hex(bytes),
            })).collect::<Vec<_>>(),
            "operations": if version == "1.0.0" {
                json!([{"method": "GET", "path": "/invoices", "operationId": "listInvoices"}])
            } else {
                json!([
                    {"method": "GET", "path": "/invoices", "operationId": "listInvoices"},
                    {"method": "POST", "path": "/invoices", "operationId": "createInvoice"},
                ])
            },
        })
    }

    fn billing_index() -> Value {
        let files = billing_files();
        let v1: Vec<(&str, Vec<u8>)> = files[..3].to_vec();
        let v2: Vec<(&str, Vec<u8>)> = files[3..].to_vec();
        json!({
            "schema": 1,
            "basePath": "/connectors/",
            "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
            "connectors": [{
                "id": "billing",
                "name": "Billing",
                "summary": "Example billing service.",
                "versions": [
                    version_entry("1.0.0", &v1),
                    version_entry("2.0.0", &v2),
                ],
            }],
        })
    }

    /// Serve a fixture catalog; returns origin URL, request counter, and task handle.
    async fn serve_catalog(
        index: Value,
        files: Vec<(&'static str, Vec<u8>)>,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let counter = Arc::new(AtomicUsize::new(0));
        let served: HashMap<String, Arc<Vec<u8>>> = files
            .into_iter()
            .map(|(path, bytes)| (format!("/connectors/{path}"), Arc::new(bytes)))
            .collect();
        let served = Arc::new(served);
        let counter_for_router = counter.clone();
        let index_json = Arc::new(index);
        let app = Router::new().route(
            "/connectors/{*path}",
            axum::routing::get(
                move |axum::extract::Path(path): axum::extract::Path<String>| async move {
                    counter_for_router.fetch_add(1, Ordering::SeqCst);
                    let path = format!("/connectors/{path}");
                    if path == "/connectors/index.json" {
                        return axum::Json((*index_json).clone()).into_response();
                    }
                    match served.get(&path) {
                        Some(bytes) => axum::http::Response::builder()
                            .status(200)
                            .body(axum::body::Body::from((**bytes).clone()))
                            .unwrap(),
                        None => axum::http::Response::builder()
                            .status(404)
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), counter, handle)
    }

    fn test_state(home: &std::path::Path) -> AppState {
        // A restart must observe the persisted connector configuration, so
        // the minimal seed is only written for a fresh home.
        let config_path = home.join("config.json");
        if !config_path.exists() {
            fs::write(&config_path, r#"{"model":{"default":"openai/gpt-5.4"}}"#).unwrap();
        }
        let mut config = AppConfig::load_with_home(Some(home.to_path_buf())).unwrap();
        config.control_token = None;
        config.control_auth_mode = ControlAuthMode::Auto;
        let host =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
        AppState::for_unix(host)
    }

    async fn request_json(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let response = app
            .clone()
            .oneshot(
                builder
                    .body(Body::from(body.unwrap_or_default().to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, body)
    }

    async fn install_billing(app: &Router, version: &str) {
        let body = json!({"id": "billing", "version": version}).to_string();
        let (status, response) = request_json(
            app,
            "POST",
            "/api/control/connector-packages/install",
            Some(&body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["id"], "billing");
        assert_eq!(response["version"], version);
    }

    async fn put_profile(app: &Router, profile: &str) {
        let (status, response) = request_json(
            app,
            "PUT",
            &format!("/api/control/runtime/credentials/{profile}"),
            Some(r#"{"kind":"bearer_token","material":"test-token-value"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }

    async fn put_package_definition(
        app: &Router,
        connector_id: &str,
        version: &str,
        profile: Option<&str>,
    ) {
        let mut body = json!({
            "enabled": true,
            "transport": "package",
            "source": "official",
            "id": "billing",
            "version": version,
        });
        if let Some(profile) = profile {
            body["credential_profile"] = json!(profile);
        }
        let (status, response) = request_json(
            app,
            "PUT",
            &format!("/api/control/connectors/{connector_id}"),
            Some(&body.to_string()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }

    async fn bind(app: &Router, agent: &str) {
        let (status, response) = request_json(
            app,
            "PUT",
            &format!("/api/control/agents/{agent}/connectors/billing/binding"),
            Some(r#"{"tools":["*"],"events":[]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }

    async fn unbind(app: &Router, agent: &str) {
        let (status, response) = request_json(
            app,
            "DELETE",
            &format!("/api/control/agents/{agent}/connectors/billing/binding"),
            Some(r#"{"tools":[],"events":[]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }

    async fn sync_billing(app: &Router) -> bool {
        let (status, response) = request_json(
            app,
            "POST",
            "/api/control/connectors",
            Some(r#"{"connector_id":"billing"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        response["instances"][0]["synced"] == json!(true)
    }

    async fn show_definition(app: &Router) -> Value {
        let (status, response) =
            request_json(app, "GET", "/api/control/connectors/billing", None).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        response
    }

    #[tokio::test]
    async fn install_configure_bind_loads_offline_after_restart_with_zero_origin_requests() {
        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let (origin, counter, server) = serve_catalog(billing_index(), billing_files()).await;
        let _env = OriginGuard::new(&origin);
        let state = test_state(home.path());
        let app = router(state.clone());

        install_billing(&app, "1.0.0").await;
        put_profile(&app, "billing-prod").await;
        put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
        bind(&app, "agent-1").await;
        assert!(sync_billing(&app).await);
        let show = show_definition(&app).await;
        assert_eq!(show["instance"]["cached_tool_count"], 1);
        assert_eq!(show["instance"]["binding_count"], 1);
        let requests_after_setup = counter.load(Ordering::SeqCst);
        assert!(requests_after_setup > 0);

        // Stop the catalog origin, clear the regenerable cache, and restart.
        server.abort();
        let _ = server.await;
        holon_runtime::mcp::schema::remove_installation_cache(home.path(), "billing").unwrap();
        drop(app);
        drop(state);

        let app = router(test_state(home.path()));
        assert!(sync_billing(&app).await);
        let show = show_definition(&app).await;
        assert_eq!(show["instance"]["cached_tool_count"], 1);
        assert_eq!(show["instance"]["binding_count"], 1);
        assert_eq!(counter.load(Ordering::SeqCst), requests_after_setup);
    }

    #[tokio::test]
    async fn corrupted_local_copy_reports_error_without_contacting_origin() {
        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let (origin, counter, server) = serve_catalog(billing_index(), billing_files()).await;
        let _env = OriginGuard::new(&origin);
        let state = test_state(home.path());
        let app = router(state.clone());

        install_billing(&app, "1.0.0").await;
        install_billing(&app, "2.0.0").await;
        put_profile(&app, "billing-prod").await;
        put_package_definition(&app, "billing", "2.0.0", Some("billing-prod")).await;
        server.abort();
        let _ = server.await;

        let schema_path = holon_runtime::mcp::packages::package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .join("openapi.yaml");
        let mut bytes = fs::read(&schema_path).unwrap();
        bytes[10] ^= 0x01;
        fs::write(&schema_path, bytes).unwrap();
        let requests_before = counter.load(Ordering::SeqCst);

        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/rollback",
            Some(r#"{"to":"1.0.0"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "package_unavailable");
        let message = body["error"].as_str().unwrap();
        assert!(message.contains("corrupted"), "unexpected error: {message}");
        assert!(message.contains("no catalog fallback"));
        assert_eq!(counter.load(Ordering::SeqCst), requests_before);

        // A corrupt target cannot be saved either. Corrupt the already
        // configured version separately to exercise runtime sync.
        let (status, _) = request_json(
            &app, "PUT", "/api/control/connectors/billing",
            Some(r#"{"transport":"package","source":"official","id":"billing","version":"1.0.0","credential_profile":"billing-prod"}"#),
        ).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        fs::copy(
            &schema_path,
            holon_runtime::mcp::packages::package_dir(
                home.path(),
                ConnectorPackageSource::Official,
                "billing",
                "2.0.0",
            )
            .join("openapi.yaml"),
        )
        .unwrap();
        assert!(!sync_billing(&app).await);
        assert_eq!(counter.load(Ordering::SeqCst), requests_before);
        let show = show_definition(&app).await;
        assert_eq!(show["definition"]["version"], "2.0.0");
    }

    #[tokio::test]
    async fn package_credentials_are_checked_on_save_and_switch() {
        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let (origin, _, _server) = serve_catalog(billing_index(), billing_files()).await;
        let _env = OriginGuard::new(&origin);
        let app = router(test_state(home.path()));
        install_billing(&app, "1.0.0").await;
        install_billing(&app, "2.0.0").await;
        let config = load_persisted_config_at(&home.path().join("config.json")).unwrap();
        assert!(config.connectors.instances.is_empty());
        assert!(config.connectors.bindings.is_empty());
        let path = crate::config::credential_store_path(home.path());
        assert!(!path.exists());
        let url = "/api/control/connectors/billing";
        let mut definition =
            json!({"transport":"package","source":"official","id":"billing","version":"1.0.0"});
        let (status, _) = request_json(&app, "PUT", url, Some(&definition.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        put_profile(&app, "billing-prod").await;
        put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
        // Hold the config transaction across a concurrent profile replacement.
        let config_path = home.path().join("config.json");
        let before = fs::read(&config_path).unwrap();
        let transaction = PersistedConfigTransaction::begin(&config_path).unwrap();
        definition["credential_profile"] = json!("billing-prod");
        definition["version"] = json!("2.0.0");
        let body = definition.to_string();
        let mut save = Box::pin(request_json(&app, "PUT", url, Some(&body)));
        let wait = std::time::Duration::from_millis(100);
        assert!(tokio::time::timeout(wait, &mut save).await.is_err());
        let guard = crate::config::CredentialStoreLock::acquire_blocking(&path, wait).unwrap();
        // A hand edit replaces the named profile with Basic material.
        let mut store: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        store["profiles"]["billing-prod"] =
            json!({"kind":"api_key","username":"fixture","password":"fixture"});
        fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
        drop(transaction);
        assert!(tokio::time::timeout(wait, &mut save).await.is_err());
        drop(guard);
        let (status, _) = save.await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(fs::read(config_path).unwrap(), before);
        let upgrade = r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com"}"#;
        let (status, _) =
            request_json(&app, "POST", &format!("{url}/upgrade"), Some(upgrade)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(persisted_version(home.path()), "1.0.0");
        put_profile(&app, "billing-prod").await;
        let (status, body) =
            request_json(&app, "POST", &format!("{url}/upgrade"), Some(upgrade)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
        let (status, _) = request_json(&app, "POST", &format!("{url}/rollback"),
            Some(r#"{"to":"1.0.0","confirm":true,"confirm_target":"https://api.billing.example.com"}"#)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(persisted_version(home.path()), "2.0.0");
    }

    #[tokio::test]
    async fn package_header_mapping_switch_requires_matching_profile_and_confirmation() {
        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let mut files = billing_files();
        let mut index = billing_index();
        for (i, (version, name, profile, target)) in [
            ("1.0.0", "X-Key", "old", "https://api.billing.example.com"),
            (
                "2.0.0",
                "X-Changed",
                "new",
                "https://api.billing-v2.example.com",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let auth = json!({"type":"headers","fields":[{"name":"key","sensitive":true}],
                "headers":[{"name":name,"template":"{{key}}"}]});
            let range = &mut files[i * 3..i * 3 + 3];
            range[0].1 =
                json!({"formatVersion":1,"id":"billing","version":version,"baseUrl":target,
                "protocol":"openapi3","apiSchema":"openapi.yaml","auth":auth})
                .to_string()
                .into_bytes();
            let mut entry = version_entry(version, range);
            entry["auth"] = auth.clone();
            index["connectors"][0]["versions"][i] = entry;
            crate::config::write_credential_profile_at(
                &crate::config::credential_store_path(home.path()),
                profile,
                serde_json::from_value(json!({"kind":"api_key","fields":{"key":"fixture-private"},
                    "headers":{(name.to_ascii_lowercase()):"{{key}}"},
                    "http_binding":{"target":target,"auth":auth}}))
                .unwrap(),
            )
            .unwrap();
        }
        let (origin, _, _server) = serve_catalog(index, files).await;
        let _env = OriginGuard::new(&origin);
        let app = router(test_state(home.path()));
        install_billing(&app, "1.0.0").await;
        let url = "/api/control/connectors/billing";
        let (status, response) = request_json(&app,"PUT",url,Some(r#"{"transport":"package","source":"official","id":"billing","version":"1.0.0","credential_profile":"new"}"#)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!response.to_string().contains("fixture-private"));
        put_package_definition(&app, "billing", "1.0.0", Some("old")).await;
        for (action, version, target, old, new) in [
            (
                "upgrade",
                "2.0.0",
                "https://api.billing-v2.example.com",
                "old",
                "new",
            ),
            (
                "rollback",
                "1.0.0",
                "https://api.billing.example.com",
                "new",
                "old",
            ),
        ] {
            let url = format!("{url}/{action}");
            let mut request =
                json!({"to":version,"confirm":true,"confirm_target":target,"credential":new});
            for attempt in 0..3 {
                let (status, body) =
                    request_json(&app, "POST", &url, Some(&request.to_string())).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
                assert!(!body.to_string().contains("fixture-private"));
                assert_ne!(persisted_version(home.path()), version);
                request["confirm_auth"] = json!("headers");
                if attempt == 0 {
                    request.as_object_mut().unwrap().remove("credential");
                } else {
                    request["credential"] = json!(old);
                }
            }
            request["credential"] = json!(new);
            let (status, body) = request_json(&app, "POST", &url, Some(&request.to_string())).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(persisted_version(home.path()), version);
        }
    }

    #[tokio::test]
    async fn package_credentials_are_detached_only_on_confirmed_switch_to_none() {
        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let mut index = billing_index();
        let mut files = billing_files();
        files[3].1 = V2_MANIFEST
            .replace("type: bearer", "type: none")
            .into_bytes();
        let mut entry = version_entry("2.0.0", &files[3..]);
        entry["auth"]["type"] = json!("none");
        index["connectors"][0]["versions"][1] = entry;
        let (origin, _, _server) = serve_catalog(index, files).await;
        let _env = OriginGuard::new(&origin);
        let app = router(test_state(home.path()));
        install_billing(&app, "1.0.0").await;
        install_billing(&app, "2.0.0").await;
        put_profile(&app, "billing-prod").await;
        put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
        let path = crate::config::credential_store_path(home.path());
        let original = fs::read(&path).unwrap();
        let url = "/api/control/connectors/billing/upgrade";
        let mut request = json!({"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com","confirm_auth":"none","credential":"billing-prod"});
        let (status, _) = request_json(&app, "POST", url, Some(&request.to_string())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(persisted_version(home.path()), "1.0.0");
        request.as_object_mut().unwrap().remove("credential");
        let (status, body) = request_json(&app, "POST", url, Some(&request.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let config = load_persisted_config_at(&home.path().join("config.json")).unwrap();
        assert!(config.connectors.instances["billing"]
            .credential_profile
            .is_none());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(sync_billing(&app).await);
        let (status, _) = request_json(&app, "PUT", "/api/control/connectors/billing",
            Some(r#"{"transport":"package","source":"official","id":"billing","version":"2.0.0","credential_profile":"billing-prod"}"#)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    fn persisted_version(home: &std::path::Path) -> String {
        let config = load_persisted_config_at(&home.join("config.json")).unwrap();
        match &config
            .connectors
            .instances
            .get("billing")
            .unwrap()
            .transport
        {
            ConnectorTransportConfigFile::Package { version, .. } => version.clone(),
            other => panic!("expected package transport, got {other:?}"),
        }
    }

    fn tampered_billing_files() -> Vec<(&'static str, Vec<u8>)> {
        let mut files = billing_files();
        let index = files
            .iter()
            .position(|(path, _)| *path == "billing/2.0.0/openapi.yaml")
            .unwrap();
        files[index].1.extend_from_slice(b"\n# tampered\n");
        files
    }

    #[tokio::test]
    async fn upgrade_requires_confirmations_rejects_tampered_download_and_rolls_back() {
        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let (origin, _counter, server) = serve_catalog(billing_index(), billing_files()).await;
        let env = OriginGuard::new(&origin);
        let app = router(test_state(home.path()));
        install_billing(&app, "1.0.0").await;
        put_profile(&app, "billing-prod").await;
        put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
        bind(&app, "agent-1").await;

        // Plan shows the diff and required confirmations without changing anything.
        let (status, plan) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/upgrade",
            Some(r#"{"to":"2.0.0"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        assert_eq!(plan["committed"], false);
        assert_eq!(plan["from_version"], "1.0.0");
        assert_eq!(plan["to_version"], "2.0.0");
        assert_eq!(
            plan["target_change"]["from"],
            "https://api.billing.example.com"
        );
        assert_eq!(
            plan["target_change"]["to"],
            "https://api.billing-v2.example.com"
        );
        assert!(plan["auth_change"].is_null());
        assert_eq!(plan["operations_added"].as_array().unwrap().len(), 1);
        assert_eq!(plan["operations_added"][0]["method"], "POST");
        assert_eq!(plan["operations_added"][0]["path"], "/invoices");
        assert_eq!(plan["newly_covered_operations"], json!(["createInvoice"]));
        assert_eq!(plan["bindings"][0]["wildcard"], true);
        assert_eq!(plan["confirmations_required"]["target"], true);
        assert_eq!(plan["confirmations_required"]["auth"], false);
        assert_eq!(plan["confirmations_required"]["credential"], false);
        assert_eq!(
            plan["confirmations_required"]["allow_operations"],
            json!(["createInvoice"])
        );
        assert_eq!(persisted_version(home.path()), "1.0.0");

        // Missing confirmations are rejected and leave the instance untouched.
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/upgrade",
            Some(r#"{"to":"2.0.0","confirm":true}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("confirm_target"));
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/upgrade",
            Some(r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://wrong.example.com"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("confirm_target"));
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/upgrade",
            Some(
                r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com"}"#,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("allow_operations"));
        assert_eq!(persisted_version(home.path()), "1.0.0");

        // A concurrent binding change invalidates the reviewed plan.
        unbind(&app, "agent-1").await;
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/upgrade",
            Some(
                r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com","allow_operations":["createInvoice"]}"#,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("allow_operations"));
        assert_eq!(persisted_version(home.path()), "1.0.0");
        bind(&app, "agent-1").await;

        // A tampered download fails verification and commits nothing.
        server.abort();
        let _ = server.await;
        let (tampered_origin, _, tampered_server) =
            serve_catalog(billing_index(), tampered_billing_files()).await;
        env.update(&tampered_origin);
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/upgrade",
            Some(
                r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com","allow_operations":["createInvoice"]}"#,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
        assert_eq!(body["code"], "catalog_unavailable");
        assert_eq!(persisted_version(home.path()), "1.0.0");
        let v2_dir = holon_runtime::mcp::packages::package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "2.0.0",
        );
        assert!(!v2_dir.exists());
        tampered_server.abort();
        let _ = tampered_server.await;

        // Successful confirmed upgrade keeps the old version and the profile.
        let (good_origin, _, good_server) = serve_catalog(billing_index(), billing_files()).await;
        env.update(&good_origin);
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/upgrade",
            Some(
                r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com","allow_operations":["createInvoice"]}"#,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["committed"], true);
        assert_eq!(body["from_version"], "1.0.0");
        assert_eq!(body["to_version"], "2.0.0");
        assert_eq!(persisted_version(home.path()), "2.0.0");
        let v1_dir = holon_runtime::mcp::packages::package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        );
        assert!(v1_dir.exists() && v2_dir.exists());
        let show = show_definition(&app).await;
        assert_eq!(show["instance"]["credential_profile"], "billing-prod");

        // Rollback works from the local store with the origin stopped.
        good_server.abort();
        let _ = good_server.await;
        let (status, plan) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/rollback",
            Some(r#"{"to":"1.0.0"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        assert_eq!(plan["committed"], false);
        assert_eq!(plan["from_version"], "2.0.0");
        assert_eq!(plan["to_version"], "1.0.0");
        assert_eq!(
            plan["target_change"]["to"],
            "https://api.billing.example.com"
        );
        assert_eq!(plan["confirmations_required"]["target"], true);
        assert_eq!(
            plan["confirmations_required"]["allow_operations"],
            json!([])
        );
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/rollback",
            Some(r#"{"to":"1.0.0","confirm":true}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("confirm_target"));
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/rollback",
            Some(
                r#"{"to":"1.0.0","confirm":true,"confirm_target":"https://api.billing.example.com"}"#,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["committed"], true);
        assert_eq!(body["to_version"], "1.0.0");
        assert_eq!(persisted_version(home.path()), "1.0.0");
        assert!(v1_dir.exists() && v2_dir.exists());
        let show = show_definition(&app).await;
        assert_eq!(show["instance"]["credential_profile"], "billing-prod");
    }

    #[tokio::test]
    async fn upgrade_rejects_an_installed_target_with_a_missing_schema() {
        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let (origin, _, _server) = serve_catalog(billing_index(), billing_files()).await;
        let _env = OriginGuard::new(&origin);
        let app = router(test_state(home.path()));
        install_billing(&app, "1.0.0").await;
        install_billing(&app, "2.0.0").await;
        put_profile(&app, "billing-prod").await;
        put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
        let schema = packages::package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "2.0.0",
        )
        .join("openapi.yaml");
        fs::remove_file(&schema).unwrap();
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/upgrade",
            Some(r#"{"to":"2.0.0","confirm":true,"confirm_target":"https://api.billing-v2.example.com"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "package_unavailable");
        assert!(body["error"].as_str().unwrap().contains("openapi.yaml"));
        assert_eq!(persisted_version(home.path()), "1.0.0");
        assert!(!schema.exists());
    }

    #[tokio::test]
    async fn rollback_rechecks_its_target_after_a_concurrent_uninstall() {
        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let (origin, _, _server) = serve_catalog(billing_index(), billing_files()).await;
        let _env = OriginGuard::new(&origin);
        let state = test_state(home.path());
        let gates = state.connector_catalog_gates.clone();
        let app = router(state);
        install_billing(&app, "1.0.0").await;
        install_billing(&app, "2.0.0").await;
        put_profile(&app, "billing-prod").await;
        put_package_definition(&app, "billing", "2.0.0", Some("billing-prod")).await;

        // Queue DELETE first on the FIFO gate. Each queued request owns
        // one Arc; rollback joins the queue only after reading v1.
        let gate = gates
            .lock(&package_gate_key(
                ConnectorPackageSource::Official,
                "billing",
                "1.0.0",
            ))
            .await;
        let wait_for_queue = |count: usize| {
            let mutex = tokio::sync::OwnedMutexGuard::mutex(&gate);
            tokio::time::timeout(std::time::Duration::from_secs(10), async move {
                while Arc::strong_count(mutex) < 1 + count {
                    tokio::task::yield_now().await;
                }
            })
        };
        let delete_app = app.clone();
        let uninstall = tokio::spawn(async move {
            request_json(
                &delete_app,
                "DELETE",
                "/api/control/connector-packages/official/billing/1.0.0",
                Some("{}"),
            )
            .await
        });
        wait_for_queue(1).await.unwrap();
        let rollback = tokio::spawn(async move {
            request_json(
                &app,
                "POST",
                "/api/control/connectors/billing/rollback",
                Some(r#"{"to":"1.0.0","confirm":true,"confirm_target":"https://api.billing.example.com"}"#),
            )
            .await
        });
        wait_for_queue(2).await.unwrap();
        drop(gate);
        let (status, body) = uninstall.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["removed"], true);
        let (status, body) = rollback.await.unwrap();
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "package_unavailable");
        assert_eq!(persisted_version(home.path()), "2.0.0");
    }

    #[test]
    fn cancelling_delete_keeps_the_gate_until_removal_finishes() {
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap()
            .block_on(cancel_queued_delete());
    }

    async fn cancel_queued_delete() {
        // Park the only blocking worker after all previously queued tasks.
        async fn park_worker() -> std::sync::mpsc::Sender<()> {
            let (started, ready) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = wait.recv();
            });
            ready.await.unwrap();
            release
        }

        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let (origin, _, _server) = serve_catalog(billing_index(), billing_files()).await;
        let _env = OriginGuard::new(&origin);
        let state = test_state(home.path());
        let gates = state.connector_catalog_gates.clone();
        let app = router(state);
        install_billing(&app, "1.0.0").await;
        install_billing(&app, "2.0.0").await;
        put_profile(&app, "billing-prod").await;
        put_package_definition(&app, "billing", "2.0.0", Some("billing-prod")).await;

        let mut delete = Box::pin(request_json(
            &app,
            "DELETE",
            "/api/control/connector-packages/official/billing/1.0.0",
            Some("{}"),
        ));
        let check = park_worker().await;
        assert!(futures_util::poll!(&mut delete).is_pending());
        check.send(()).unwrap();
        // The reference check is done. Queue removal and cancel the request
        // before the worker can touch the filesystem.
        let remove = park_worker().await;
        assert!(futures_util::poll!(&mut delete).is_pending());
        drop(delete);
        let key = package_gate_key(ConnectorPackageSource::Official, "billing", "1.0.0");
        let mut acquire = Box::pin(gates.lock(&key));
        assert!(futures_util::poll!(&mut acquire).is_pending());
        remove.send(()).unwrap();
        drop(acquire.await);

        let (status, body) = request_json(
            &app,
            "POST",
            "/api/control/connectors/billing/rollback",
            Some(r#"{"to":"1.0.0","confirm":true,"confirm_target":"https://api.billing.example.com"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "package_unavailable");
        assert_eq!(persisted_version(home.path()), "2.0.0");
    }

    #[tokio::test]
    async fn uninstall_is_blocked_while_referenced_and_keeps_shared_profile() {
        let _lock = lock_origin().await;
        let home = tempdir().unwrap();
        let (origin, _counter, _server) = serve_catalog(billing_index(), billing_files()).await;
        let _env = OriginGuard::new(&origin);
        let app = router(test_state(home.path()));
        install_billing(&app, "1.0.0").await;
        install_billing(&app, "2.0.0").await;
        put_profile(&app, "billing-prod").await;
        put_package_definition(&app, "billing", "1.0.0", Some("billing-prod")).await;
        bind(&app, "agent-1").await;

        let v1_dir = holon_runtime::mcp::packages::package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        );
        let v2_dir = holon_runtime::mcp::packages::package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "2.0.0",
        );
        let (status, body) = request_json(
            &app,
            "DELETE",
            "/api/control/connector-packages/official/billing/1.0.0",
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "package_in_use");
        assert!(body["error"].as_str().unwrap().contains("billing"));
        assert!(v1_dir.exists());

        // Unbinding alone is not enough: the instance still references the package.
        unbind(&app, "agent-1").await;
        let (status, _) = request_json(
            &app,
            "DELETE",
            "/api/control/connector-packages/official/billing/1.0.0",
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let (status, _) =
            request_json(&app, "DELETE", "/api/control/connectors/billing", None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = request_json(
            &app,
            "DELETE",
            "/api/control/connector-packages/official/billing/1.0.0",
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["removed"], true);
        assert!(!v1_dir.exists());
        assert!(v2_dir.exists());

        // Shared credential profile is untouched by package removal.
        let (status, credentials) =
            request_json(&app, "GET", "/api/control/runtime/credentials", None).await;
        assert_eq!(status, StatusCode::OK);
        let profile = credentials["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|profile| profile["profile"] == "billing-prod")
            .expect("shared credential profile remains");
        assert_eq!(profile["configured"], true);
    }
}
