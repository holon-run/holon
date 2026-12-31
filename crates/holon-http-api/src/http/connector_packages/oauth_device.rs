//! OAuth Device Code capability discovery, login job execution, and
//! cancellation for installed `auth: oauth` connector packages.
//!
//! Reuses `holon_runtime::mcp::oauth` so metadata discovery, dynamic client
//! registration, device authorization, token polling, URL validation, and
//! error redaction match `holon config credentials oauth login --flow device_code`.
//! Failure and cancellation paths never write a credential profile or binding.

use super::{
    authentication_error_response, authorize_control, bad_request, error_response, http_error,
    inspect_installed, package_state_error, validate_segment, ApiJson, AppState,
    ConnectorPackageSource, HttpErrorEnvelope, HttpResult,
};
use crate::config::{
    credential_store_path, load_credential_store_at, normalize_credential_profile_id,
    save_credential_store_at, CredentialKind, CredentialProfileFile, CredentialStoreLock,
    OAuthCredentialState,
};
use crate::http::jobs::{JobItem, JobProgress, JobSnapshot, JobStatus};
use axum::{
    extract::{Path, State},
    http::{header::CACHE_CONTROL, HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use holon_runtime::mcp::oauth::{
    self, OAuthDiscoveryOptions, OAuthFlow, OAuthIdentity, OAuthProvider, OAuthTokenResult,
    DEVICE_LOGIN_MAX_TTL_SECONDS,
};
use holon_runtime::mcp::packages::RemoteMcpOAuthDeviceCodeConfig;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

pub(crate) const CONNECTOR_PACKAGE_OAUTH_DEVICE_JOB_KIND: &str =
    "connector_package.oauth.device_login";

const CREDENTIAL_STORE_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_FALLBACK_REGISTRATION_REDIRECT_URI: &str = "http://127.0.0.1:8765/callback";
const DEFAULT_FALLBACK_MCP_SCOPE: &str = "mcp";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeviceJobLifecycle {
    Active,
    Persisting,
    Cancelled,
    Finished,
}

struct ActiveDeviceJob {
    profile: String,
    lifecycle: Arc<Mutex<DeviceJobLifecycle>>,
    cancel_tx: watch::Sender<bool>,
}

#[derive(Default)]
struct DeviceJobsInner {
    active_by_job: HashMap<String, ActiveDeviceJob>,
    reserved_profiles: HashSet<String>,
}

/// Coordinates active connector-package OAuth Device Code jobs so concurrent
/// logins cannot target the same profile and explicit cancellation prevents
/// late credential writes.
#[derive(Default)]
pub struct ConnectorOAuthDeviceJobs {
    inner: Mutex<DeviceJobsInner>,
}

struct ProfileReservationGuard {
    registry: Arc<ConnectorOAuthDeviceJobs>,
    profile: Option<String>,
}

impl ProfileReservationGuard {
    fn defuse(mut self) -> String {
        self.profile
            .take()
            .expect("profile reservation already defused")
    }
}

impl Drop for ProfileReservationGuard {
    fn drop(&mut self) {
        if let Some(profile) = self.profile.take() {
            let mut inner = self.registry.inner.lock().expect("device jobs lock");
            inner.reserved_profiles.remove(&profile);
        }
    }
}

impl ConnectorOAuthDeviceJobs {
    fn reserve_profile(self: &Arc<Self>, profile: &str) -> Result<ProfileReservationGuard, ()> {
        let mut inner = self.inner.lock().expect("device jobs lock");
        if inner.reserved_profiles.contains(profile) {
            return Err(());
        }
        inner.reserved_profiles.insert(profile.to_owned());
        Ok(ProfileReservationGuard {
            registry: self.clone(),
            profile: Some(profile.to_owned()),
        })
    }

    fn register_job(
        &self,
        job_id: String,
        reservation: ProfileReservationGuard,
    ) -> (Arc<Mutex<DeviceJobLifecycle>>, watch::Receiver<bool>) {
        let profile = reservation.defuse();
        let lifecycle = Arc::new(Mutex::new(DeviceJobLifecycle::Active));
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let mut inner = self.inner.lock().expect("device jobs lock");
        inner.active_by_job.insert(
            job_id,
            ActiveDeviceJob {
                profile,
                lifecycle: lifecycle.clone(),
                cancel_tx,
            },
        );
        (lifecycle, cancel_rx)
    }

    fn finish_job(&self, job_id: &str) {
        let mut inner = self.inner.lock().expect("device jobs lock");
        if let Some(entry) = inner.active_by_job.remove(job_id) {
            inner.reserved_profiles.remove(&entry.profile);
        }
    }

    /// Attempt to cancel an active job. Returns `true` only when this call
    /// transitioned the job from `Active` to `Cancelled`, guaranteeing the
    /// background worker cannot persist credentials afterwards.
    fn cancel_job(&self, job_id: &str) -> bool {
        let mut inner = self.inner.lock().expect("device jobs lock");
        let Some(entry) = inner.active_by_job.get(job_id) else {
            return false;
        };
        let transitioned = {
            let mut state = entry.lifecycle.lock().expect("device job lifecycle lock");
            if *state == DeviceJobLifecycle::Active {
                *state = DeviceJobLifecycle::Cancelled;
                true
            } else {
                false
            }
        };
        if transitioned {
            let _ = entry.cancel_tx.send(true);
            if let Some(removed) = inner.active_by_job.remove(job_id) {
                inner.reserved_profiles.remove(&removed.profile);
            }
        }
        transitioned
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageOAuthDeviceCapabilitiesResponse {
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes_supported: Option<Vec<String>>,
    /// Scoped default OAuth scopes applied automatically only for official
    /// Remote MCP OAuth packages declaring matching `auth.deviceCode` metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_scopes: Option<Vec<String>>,
    /// Scoped registration-only loopback redirect URI applied automatically
    /// only for official Remote MCP OAuth packages declaring matching
    /// `auth.deviceCode` metadata whose server advertises `code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_registration_redirect_uri: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PackageOAuthDeviceStartRequest {
    /// New OAuth credential profile ID to create upon successful authorization.
    pub profile: String,
    /// Optional OAuth scopes to request during device authorization.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Optional registration-only redirect URI for providers whose dynamic
    /// client registration rejects device_code requests without redirect_uris.
    /// Never starts a callback listener.
    #[serde(default)]
    pub registration_redirect_uri: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageOAuthDeviceStartResponse {
    pub ok: bool,
    pub login_id: String,
    pub profile: String,
    pub verification_uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri_complete: Option<String>,
    pub user_code: String,
    pub interval: u64,
    pub expires_at: DateTime<Utc>,
    pub job: JobSnapshot,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageOAuthDeviceCancelResponse {
    pub ok: bool,
    pub cancelled: bool,
    pub job: JobSnapshot,
}

pub(super) struct OAuthPackageContext {
    pub(super) endpoint: String,
    pub(super) device_code_fallback: Option<RemoteMcpOAuthDeviceCodeConfig>,
}

struct ResolvedDeviceCodePlan {
    device_endpoint: reqwest::Url,
    used_package_fallback: bool,
    default_scopes: Option<Vec<String>>,
    default_registration_redirect_uri: Option<String>,
}

pub(super) async fn load_oauth_package_context(
    state: &AppState,
    source_raw: &str,
    id: &str,
    version: &str,
    flow_label: &str,
) -> HttpResult<OAuthPackageContext> {
    let source_kind = ConnectorPackageSource::parse(source_raw)
        .ok_or_else(|| bad_request(format!("unknown package source '{source_raw}'")))?;
    ConnectorPackageSource::validate_package_id(id)
        .map_err(|error| bad_request(error.to_string()))?;
    ConnectorPackageSource::validate_package_version(version)
        .map_err(|error| bad_request(error.to_string()))?;
    let home = state.host.config().home_dir.clone();
    let (package, _, _) = inspect_installed(&home, source_kind, id, version)
        .await
        .map_err(package_state_error)?;
    if package.lock.is_mcp_stdio() || package.lock.auth_type != "oauth" {
        return Err(bad_request(format!(
            "{flow_label} is only supported for installed packages with auth type 'oauth'"
        )));
    }
    if package.lock.base_url.trim().is_empty() {
        return Err(bad_request("installed OAuth package is missing base_url"));
    }
    let device_code_fallback = if source_kind == ConnectorPackageSource::Official
        && package.lock.source == ConnectorPackageSource::Official
        && package.lock.is_remote_mcp()
        && package.lock.auth_type == "oauth"
    {
        package.oauth_device_code
    } else {
        None
    };
    Ok(OAuthPackageContext {
        endpoint: package.lock.base_url,
        device_code_fallback,
    })
}

fn provider_advertises_mcp_scope(provider: &OAuthProvider) -> bool {
    provider.scopes_supported.as_deref().is_some_and(|scopes| {
        oauth::parse_scopes(scopes).is_ok_and(|parsed| {
            parsed
                .iter()
                .any(|scope| scope == DEFAULT_FALLBACK_MCP_SCOPE)
        })
    })
}

/// Resolve the effective Device Code endpoint and scoped defaults for an
/// installed OAuth package.
///
/// A valid discovered `device_authorization_endpoint` always takes precedence.
/// Package-declared `auth.deviceCode` fallback is permitted ONLY when:
/// - the package is a verified official Remote MCP OAuth package
/// - discovery succeeded with a verified issuer that matches `auth.deviceCode.issuer` exactly
/// - server metadata does not exclude `urn:ietf:params:oauth:grant-type:device_code`
/// - `auth.deviceCode.deviceAuthorizationEndpoint` passes strict public-HTTPS validation
///
/// Scoped defaults (`mcp` scope and registration-only loopback URI) are
/// restricted to packages whose verified `auth.deviceCode` declaration matches
/// the discovered issuer, so other packages never have scopes widened or
/// registration behavior altered.
fn resolve_device_code_plan(
    provider: &OAuthProvider,
    package_fallback: Option<&RemoteMcpOAuthDeviceCodeConfig>,
) -> Option<ResolvedDeviceCodePlan> {
    let matched_fallback_endpoint = package_fallback.and_then(|declared| {
        if provider.verified_issuer.as_deref() != Some(declared.issuer.as_str()) {
            return None;
        }
        if provider.metadata_excludes_device_code() {
            return None;
        }
        oauth::validate_package_device_code_url(
            &declared.device_authorization_endpoint,
            "package auth.deviceCode.deviceAuthorizationEndpoint",
        )
        .ok()
    });

    let (device_endpoint, used_package_fallback) =
        match (&provider.device, &matched_fallback_endpoint) {
            (Some(discovered), _) => (discovered.clone(), false),
            (None, Some(fallback)) => (fallback.clone(), true),
            (None, None) => return None,
        };

    let (default_scopes, default_registration_redirect_uri) = if matched_fallback_endpoint.is_some()
    {
        let scopes = provider_advertises_mcp_scope(provider)
            .then(|| vec![DEFAULT_FALLBACK_MCP_SCOPE.to_owned()]);
        let redirect = provider
            .supports_response_type("code")
            .then(|| DEFAULT_FALLBACK_REGISTRATION_REDIRECT_URI.to_owned());
        (scopes, redirect)
    } else {
        (None, None)
    };

    Some(ResolvedDeviceCodePlan {
        device_endpoint,
        used_package_fallback,
        default_scopes,
        default_registration_redirect_uri,
    })
}

/// `GET /control/connector-packages/{source}/{id}/{version}/oauth/device`:
/// discover whether the installed OAuth package's authorization server
/// supports OAuth Device Code login (via discovered `device_authorization_endpoint`
/// or a verified official Remote MCP package `auth.deviceCode` fallback).
/// Read-only; never registers clients, never contacts fallback endpoints, and
/// never mutates credentials or connector configuration.
pub(crate) async fn oauth_device_capabilities(
    State(state): State<Arc<AppState>>,
    Path((source_raw, id, version)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> HttpResult<Json<PackageOAuthDeviceCapabilitiesResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let package = load_oauth_package_context(
        &state,
        &source_raw,
        &id,
        &version,
        "OAuth device authorization",
    )
    .await?;
    let http = oauth::http_client().map_err(error_response)?;
    let options = OAuthDiscoveryOptions {
        endpoint: package.endpoint,
        ..Default::default()
    };
    let response = match oauth::discover(&http, &options, OAuthFlow::DeviceCode).await {
        Ok(provider) => {
            match resolve_device_code_plan(&provider, package.device_code_fallback.as_ref()) {
                Some(plan) => PackageOAuthDeviceCapabilitiesResponse {
                    supported: true,
                    issuer: provider.issuer,
                    scopes_supported: provider.scopes_supported,
                    default_scopes: plan.default_scopes,
                    default_registration_redirect_uri: plan.default_registration_redirect_uri,
                },
                None => PackageOAuthDeviceCapabilitiesResponse {
                    supported: false,
                    issuer: None,
                    scopes_supported: None,
                    default_scopes: None,
                    default_registration_redirect_uri: None,
                },
            }
        }
        Err(_) => PackageOAuthDeviceCapabilitiesResponse {
            supported: false,
            issuer: None,
            scopes_supported: None,
            default_scopes: None,
            default_registration_redirect_uri: None,
        },
    };
    Ok(Json(response))
}

/// `POST /control/connector-packages/{source}/{id}/{version}/oauth/device/start`:
/// discover OAuth metadata, dynamically register a public device-code client,
/// request a device code, and start a cancellable background polling job that
/// persists the new OAuth credential profile only upon authorization success.
pub(crate) async fn oauth_device_start(
    State(state): State<Arc<AppState>>,
    Path((source_raw, id, version)): Path<(String, String, String)>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<PackageOAuthDeviceStartRequest>,
) -> HttpResult<impl IntoResponse> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let package = load_oauth_package_context(
        &state,
        &source_raw,
        &id,
        &version,
        "OAuth device authorization",
    )
    .await?;
    let profile = normalize_credential_profile_id(&request.profile)
        .map_err(|error| bad_request(error.to_string()))?;
    let explicit_scopes =
        oauth::parse_scopes(&request.scopes).map_err(|error| bad_request(error.to_string()))?;
    let explicit_registration_redirect = request
        .registration_redirect_uri
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(oauth::validate_registration_redirect_uri)
        .transpose()
        .map_err(|error| bad_request(error.to_string()))?;

    let credential_path = credential_store_path(&state.host.config().home_dir);
    let profile_exists = {
        let path = credential_path.clone();
        let profile = profile.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
            let store = load_credential_store_at(&path)?;
            Ok(store.profiles.contains_key(&profile))
        })
        .await
        .map_err(|error| error_response(anyhow::anyhow!("credential read task failed: {error}")))?
        .map_err(|_| {
            error_response(anyhow::anyhow!(
                "could not read Holon credential store to check profile availability"
            ))
        })?
    };
    if profile_exists {
        return Err(http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "credential_profile_exists",
                format!("credential profile '{profile}' already exists"),
            ),
        ));
    }

    let reservation = state
        .connector_oauth_device_jobs
        .reserve_profile(&profile)
        .map_err(|()| {
            http_error(
                StatusCode::CONFLICT,
                HttpErrorEnvelope::new(
                    "device_login_in_progress",
                    format!("an OAuth device login is already in progress for profile '{profile}'"),
                ),
            )
        })?;

    let http = oauth::http_client().map_err(error_response)?;
    let discovery_options = OAuthDiscoveryOptions {
        endpoint: package.endpoint,
        ..Default::default()
    };
    let provider = oauth::discover(&http, &discovery_options, OAuthFlow::DeviceCode)
        .await
        .map_err(|error| {
            http_error(
                StatusCode::BAD_GATEWAY,
                HttpErrorEnvelope::new("oauth_discovery_failed", error.to_string()),
            )
        })?;
    let plan = resolve_device_code_plan(&provider, package.device_code_fallback.as_ref())
        .ok_or_else(|| {
            http_error(
                StatusCode::BAD_REQUEST,
                HttpErrorEnvelope::new(
                    "oauth_device_code_unsupported",
                    "OAuth authorization server does not support Device Code authorization",
                ),
            )
        })?;
    // For package-declared fallback endpoints, enforce connect-time public IP
    // resolution and IP pinning BEFORE side-effecting client registration or
    // contacting the fallback URL.
    let device_http = if plan.used_package_fallback {
        oauth::public_https_client_for_url(&plan.device_endpoint)
            .await
            .map_err(|error| {
                http_error(
                    StatusCode::BAD_REQUEST,
                    HttpErrorEnvelope::new("oauth_device_endpoint_rejected", error.to_string()),
                )
            })?
    } else {
        http.clone()
    };
    let scopes = if explicit_scopes.is_empty() {
        plan.default_scopes.unwrap_or_default()
    } else {
        explicit_scopes
    };
    let registration_redirect = match explicit_registration_redirect {
        Some(uri) => Some(uri),
        None => plan
            .default_registration_redirect_uri
            .as_deref()
            .map(oauth::validate_registration_redirect_uri)
            .transpose()
            .map_err(error_response)?,
    };
    let identity = provider
        .identity(
            &http,
            None,
            None,
            OAuthFlow::DeviceCode,
            registration_redirect.as_ref(),
        )
        .await
        .map_err(|error| {
            http_error(
                StatusCode::BAD_GATEWAY,
                HttpErrorEnvelope::new("oauth_registration_failed", error.to_string()),
            )
        })?;
    let raw_device = oauth::request_device_code(
        &device_http,
        &plan.device_endpoint,
        &identity,
        &provider.resource,
        &scopes,
    )
    .await
    .map_err(|error| {
        http_error(
            StatusCode::BAD_GATEWAY,
            HttpErrorEnvelope::new("oauth_device_start_failed", error.to_string()),
        )
    })?;
    let device = oauth::validate_device_authorization(raw_device).map_err(|error| {
        http_error(
            StatusCode::BAD_GATEWAY,
            HttpErrorEnvelope::new("oauth_device_start_failed", error.to_string()),
        )
    })?;

    let now = Utc::now();
    let expires_at = now + ChronoDuration::seconds(device.expires_in as i64);
    let job_id = format!("job_{}", Uuid::new_v4().simple());
    let job = JobSnapshot {
        id: job_id.clone(),
        kind: CONNECTOR_PACKAGE_OAUTH_DEVICE_JOB_KIND.into(),
        status: JobStatus::Running,
        phase: "waiting_for_user".into(),
        progress: JobProgress {
            current: 1,
            total: 3,
        },
        summary: format!("Waiting for OAuth device authorization for profile '{profile}'"),
        items: vec![JobItem {
            id: "device_authorization".into(),
            status: JobStatus::Running,
            summary: format!("Waiting for user to authorize OAuth profile '{profile}'"),
            error: None,
        }],
        result: None,
        error: None,
        created_at: now,
        updated_at: now,
    };
    state.jobs.insert(job.clone());
    let (lifecycle, cancel_rx) = state
        .connector_oauth_device_jobs
        .register_job(job_id.clone(), reservation);

    spawn_device_login_worker(DeviceLoginWorkerInput {
        state: state.clone(),
        job_id: job_id.clone(),
        profile: profile.clone(),
        http,
        token_endpoint: provider.token,
        resource: provider.resource,
        identity,
        scopes,
        device_code: device.device_code,
        initial_interval: Duration::from_secs(device.interval),
        expires_in: Duration::from_secs(device.expires_in),
        credential_path,
        lifecycle,
        cancel_rx,
    });

    Ok((
        StatusCode::ACCEPTED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(PackageOAuthDeviceStartResponse {
            ok: true,
            login_id: job_id,
            profile,
            verification_uri: device.verification_uri.to_string(),
            verification_uri_complete: device.verification_uri_complete.map(|url| url.to_string()),
            user_code: device.user_code,
            interval: device.interval,
            expires_at,
            job,
        }),
    ))
}

/// `POST /control/connector-packages/oauth/device/{job_id}/cancel`:
/// cancel an in-flight connector package OAuth Device Code job. Guarantees no
/// credential profile is created after cancellation and frees the profile name
/// for an immediate retry.
pub(crate) async fn oauth_device_cancel(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
    headers: HeaderMap,
) -> HttpResult<impl IntoResponse> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    validate_segment(&job_id, "job ID")?;
    let existing = state.jobs.get(&job_id).ok_or_else(|| {
        http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("job_not_found", format!("job {job_id} was not found")),
        )
    })?;
    if existing.kind != CONNECTOR_PACKAGE_OAUTH_DEVICE_JOB_KIND {
        return Err(http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("job_not_found", format!("job {job_id} was not found")),
        ));
    }
    let cancelled = state.connector_oauth_device_jobs.cancel_job(&job_id);
    if cancelled {
        let message = "OAuth device authorization was cancelled.".to_owned();
        state.jobs.update(&job_id, |job| {
            job.status = JobStatus::Failed;
            job.phase = "cancelled".into();
            job.progress.current = job.progress.total;
            job.summary = "OAuth device authorization cancelled".into();
            job.error = Some(message.clone());
            job.items = vec![JobItem {
                id: "device_authorization".into(),
                status: JobStatus::Failed,
                summary: "OAuth device authorization cancelled".into(),
                error: Some(message),
            }];
        });
    }
    let job = state.jobs.get(&job_id).unwrap_or(existing);
    Ok((
        StatusCode::OK,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(PackageOAuthDeviceCancelResponse {
            ok: true,
            cancelled,
            job,
        }),
    ))
}

struct DeviceLoginWorkerInput {
    state: Arc<AppState>,
    job_id: String,
    profile: String,
    http: reqwest::Client,
    token_endpoint: reqwest::Url,
    resource: reqwest::Url,
    identity: OAuthIdentity,
    scopes: Vec<String>,
    device_code: String,
    initial_interval: Duration,
    expires_in: Duration,
    credential_path: PathBuf,
    lifecycle: Arc<Mutex<DeviceJobLifecycle>>,
    cancel_rx: watch::Receiver<bool>,
}

enum PollLoopOutcome {
    Issued(oauth::OAuthToken),
    Denied,
    Expired,
    Cancelled,
    Failed(String),
}

fn spawn_device_login_worker(input: DeviceLoginWorkerInput) {
    tokio::spawn(async move {
        let DeviceLoginWorkerInput {
            state,
            job_id,
            profile,
            http,
            token_endpoint,
            resource,
            identity,
            scopes,
            device_code,
            initial_interval,
            expires_in,
            credential_path,
            lifecycle,
            mut cancel_rx,
        } = input;

        let outcome = poll_until_terminal(
            &http,
            &token_endpoint,
            &resource,
            &identity,
            &device_code,
            initial_interval,
            expires_in,
            &mut cancel_rx,
        )
        .await;

        match outcome {
            PollLoopOutcome::Cancelled => {
                // Cancellation handler already released registration and marked job.
            }
            PollLoopOutcome::Denied => {
                finish_failed_if_active(
                    &state,
                    &job_id,
                    &lifecycle,
                    "denied",
                    "OAuth device authorization denied",
                    "OAuth device authorization was denied.".into(),
                );
            }
            PollLoopOutcome::Expired => {
                finish_failed_if_active(
                    &state,
                    &job_id,
                    &lifecycle,
                    "expired",
                    "OAuth device authorization expired",
                    "OAuth device code expired. Start a new login to retry.".into(),
                );
            }
            PollLoopOutcome::Failed(message) => {
                finish_failed_if_active(
                    &state,
                    &job_id,
                    &lifecycle,
                    "failed",
                    "OAuth device authorization failed",
                    message,
                );
            }
            PollLoopOutcome::Issued(token) => {
                let can_persist = {
                    let mut guard = lifecycle.lock().expect("device job lifecycle lock");
                    if *guard == DeviceJobLifecycle::Active {
                        *guard = DeviceJobLifecycle::Persisting;
                        true
                    } else {
                        false
                    }
                };
                if !can_persist {
                    // Cancelled concurrently; drop the issued token without saving.
                    return;
                }

                state.jobs.update(&job_id, |job| {
                    job.phase = "persisting_credentials".into();
                    job.progress.current = 2;
                    job.summary = format!("Saving OAuth credential profile '{profile}'");
                    job.items = vec![JobItem {
                        id: "credential_profile".into(),
                        status: JobStatus::Running,
                        summary: format!("Writing OAuth credential profile '{profile}'"),
                        error: None,
                    }];
                });

                let oauth_state = match oauth::build_token_state(
                    &token_endpoint,
                    Some(resource.as_str()),
                    identity,
                    scopes,
                    None,
                    token,
                ) {
                    Ok(oauth_state) => oauth_state,
                    Err(error) => {
                        mark_finished(&state, &job_id, &lifecycle);
                        set_job_failed(
                            &state,
                            &job_id,
                            "failed",
                            "OAuth credential validation failed",
                            error.to_string(),
                        );
                        return;
                    }
                };

                let saved_scopes = oauth_state.scopes.clone();
                let saved_expires_at = oauth_state.expires_at;
                let save_path = credential_path.clone();
                let save_profile = profile.clone();
                let save_result = tokio::task::spawn_blocking(move || {
                    save_new_oauth_profile(&save_path, &save_profile, oauth_state)
                })
                .await
                .map_err(|error| anyhow::anyhow!("OAuth credential save task failed: {error}"))
                .and_then(|result| result);

                match save_result {
                    Ok(()) => match state.host.schedule_config_reload() {
                        Ok(reload_generation) => {
                            mark_finished(&state, &job_id, &lifecycle);
                            state.jobs.update(&job_id, |job| {
                                job.status = JobStatus::Completed;
                                job.phase = "completed".into();
                                job.progress.current = 3;
                                job.summary = format!(
                                    "OAuth device authorization completed for profile '{profile}'"
                                );
                                job.items = vec![JobItem {
                                    id: "credential_profile".into(),
                                    status: JobStatus::Completed,
                                    summary: format!(
                                        "Configured OAuth credential profile '{profile}'"
                                    ),
                                    error: None,
                                }];
                                job.result = Some(json!({
                                    "profile": profile,
                                    "kind": "oauth",
                                    "configured": true,
                                    "scopes": saved_scopes,
                                    "expires_at": saved_expires_at,
                                    "reload_generation": reload_generation,
                                }));
                            });
                        }
                        Err(error) => {
                            mark_finished(&state, &job_id, &lifecycle);
                            set_job_failed(
                                &state,
                                &job_id,
                                "failed",
                                "OAuth credential persisted but reload scheduling failed",
                                error.to_string(),
                            );
                        }
                    },
                    Err(error) => {
                        mark_finished(&state, &job_id, &lifecycle);
                        set_job_failed(
                            &state,
                            &job_id,
                            "failed",
                            "Failed to save OAuth credential profile",
                            error.to_string(),
                        );
                    }
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn poll_until_terminal(
    http: &reqwest::Client,
    token_endpoint: &reqwest::Url,
    resource: &reqwest::Url,
    identity: &OAuthIdentity,
    device_code: &str,
    initial_interval: Duration,
    expires_in: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> PollLoopOutcome {
    let mut interval = initial_interval;
    let max_interval = Duration::from_secs(DEVICE_LOGIN_MAX_TTL_SECONDS);
    let deadline = Instant::now() + expires_in;
    loop {
        if *cancel_rx.borrow() {
            return PollLoopOutcome::Cancelled;
        }
        let now = Instant::now();
        if now >= deadline {
            return PollLoopOutcome::Expired;
        }
        let sleep_for = interval.min(deadline.saturating_duration_since(now));
        tokio::select! {
            _ = tokio::time::sleep(sleep_for) => {}
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    return PollLoopOutcome::Cancelled;
                }
                continue;
            }
        }
        if *cancel_rx.borrow() {
            return PollLoopOutcome::Cancelled;
        }
        if Instant::now() >= deadline {
            return PollLoopOutcome::Expired;
        }
        let poll_future = oauth::token_request(
            http,
            token_endpoint,
            identity,
            vec![
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", device_code),
                ("resource", resource.as_str()),
            ],
            true,
        );
        let result = tokio::select! {
            result = poll_future => result,
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    return PollLoopOutcome::Cancelled;
                }
                continue;
            }
        };
        match result {
            Ok(OAuthTokenResult::Issued(token)) => return PollLoopOutcome::Issued(token),
            Ok(OAuthTokenResult::Pending) => {}
            Ok(OAuthTokenResult::SlowDown) => {
                interval = (interval + Duration::from_secs(5)).min(max_interval);
            }
            Ok(OAuthTokenResult::Denied) => return PollLoopOutcome::Denied,
            Ok(OAuthTokenResult::Expired) => return PollLoopOutcome::Expired,
            Err(error) => return PollLoopOutcome::Failed(error.to_string()),
        }
    }
}

fn finish_failed_if_active(
    state: &AppState,
    job_id: &str,
    lifecycle: &Arc<Mutex<DeviceJobLifecycle>>,
    phase: &str,
    summary: &str,
    message: String,
) {
    let transitioned = {
        let mut guard = lifecycle.lock().expect("device job lifecycle lock");
        if *guard == DeviceJobLifecycle::Active {
            *guard = DeviceJobLifecycle::Finished;
            true
        } else {
            false
        }
    };
    if transitioned {
        state.connector_oauth_device_jobs.finish_job(job_id);
        set_job_failed(state, job_id, phase, summary, message);
    }
}

fn mark_finished(state: &AppState, job_id: &str, lifecycle: &Arc<Mutex<DeviceJobLifecycle>>) {
    let mut guard = lifecycle.lock().expect("device job lifecycle lock");
    *guard = DeviceJobLifecycle::Finished;
    drop(guard);
    state.connector_oauth_device_jobs.finish_job(job_id);
}

fn set_job_failed(state: &AppState, job_id: &str, phase: &str, summary: &str, message: String) {
    state.jobs.update(job_id, |job| {
        job.status = JobStatus::Failed;
        job.phase = phase.into();
        job.progress.current = job.progress.total;
        job.summary = summary.into();
        job.error = Some(message.clone());
        job.items = vec![JobItem {
            id: "device_authorization".into(),
            status: JobStatus::Failed,
            summary: summary.into(),
            error: Some(message),
        }];
    });
}

fn save_new_oauth_profile(
    credential_path: &std::path::Path,
    profile: &str,
    oauth_state: OAuthCredentialState,
) -> anyhow::Result<()> {
    let _lock =
        CredentialStoreLock::acquire_blocking(credential_path, CREDENTIAL_STORE_LOCK_TIMEOUT)
            .map_err(|_| anyhow::anyhow!("could not lock Holon credential store"))?;
    let mut store = load_credential_store_at(credential_path)
        .map_err(|_| anyhow::anyhow!("could not read Holon credential store"))?;
    if store.profiles.contains_key(profile) {
        anyhow::bail!("credential profile '{profile}' already exists");
    }
    let access_token = oauth_state
        .access_token
        .clone()
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("OAuth access token missing"))?;
    let mut entry = CredentialProfileFile::new(CredentialKind::OAuth, access_token);
    entry.oauth = Some(oauth_state);
    store.profiles.insert(profile.to_owned(), entry);
    save_credential_store_at(credential_path, &store)
        .map_err(|_| anyhow::anyhow!("could not save Holon credential store"))?;
    Ok(())
}
