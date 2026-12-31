//! OAuth 2.0 Authorization Code + PKCE capability discovery, session start,
//! and callback completion for installed `auth: oauth` connector packages.
//!
//! Reuses `holon_runtime::mcp::oauth` and `holon_runtime::mcp::oauth::session`
//! so discovery, dynamic client registration, `$HOLON_HOME/oauth_sessions`,
//! file locking, 15-minute TTL, state/issuer/denied validation, single-use
//! consumption, and credential store persistence match
//! `holon config credentials oauth start|complete`.
//!
//! Redirect URI security boundary:
//! - Remote Web GUI authorization-code sessions derive `redirect_uri`
//!   exclusively from the host's configured non-loopback HTTPS
//!   `callback_base_url` plus `/oauth/callback`.
//! - Browser `Host`/`Origin`, request payload fields, and package manifests
//!   can never supply or modify the redirect URI.
//! - Loopback `callback_base_url` values are rejected with an explicit
//!   diagnostic code and configuration guidance.
//! - No unauthenticated callback endpoint persists credentials.

use super::{
    authentication_error_response, authorize_control, bad_request, error_response, http_error,
    oauth_device::load_oauth_package_context, ApiJson, AppState, HttpErrorEnvelope, HttpResult,
};
use crate::config::{
    credential_store_path, load_credential_store_at, normalize_credential_profile_id,
    CredentialStoreLock,
};
use axum::{
    extract::{Path, State},
    http::{header::CACHE_CONTROL, HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Utc};
use holon_runtime::mcp::oauth::{
    self,
    session::{
        build_authorization_code_session, complete_authorization_code_session,
        resolve_remote_oauth_redirect_uri, resolve_scopes, OAuthAuthCodeError, OAuthSessions,
    },
    OAuthDiscoveryOptions, OAuthFlow,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

const CREDENTIAL_STORE_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageOAuthAuthCodeCapabilitiesResponse {
    /// Whether both the provider supports Authorization Code + PKCE S256 with
    /// public dynamic client registration AND the host has a valid
    /// deployer-configured non-loopback HTTPS `callback_base_url`.
    pub supported: bool,
    /// Whether the installed package's OAuth authorization server supports
    /// Authorization Code + PKCE S256 with public dynamic client registration.
    pub provider_supported: bool,
    /// Whether the host has a valid non-loopback HTTPS `callback_base_url`
    /// configured for remote Web GUI OAuth callbacks.
    pub callback_configured: bool,
    /// Whether the host's configured `callback_base_url` targets a loopback
    /// address (`localhost`, `127.0.0.1`, or `::1`).
    pub callback_base_url_is_loopback: bool,
    /// Fixed redirect URI derived exclusively from `callback_base_url` +
    /// `/oauth/callback` when `callback_configured` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// Stable diagnostic code explaining why authorization-code login cannot
    /// be started when `supported` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_code: Option<String>,
    /// Human-readable guidance when `supported` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes_supported: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageOAuthAuthCodeStartRequest {
    /// New OAuth credential profile ID to create upon successful authorization.
    pub profile: String,
    /// Optional OAuth scopes to request during authorization.
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageOAuthAuthCodeStartResponse {
    pub ok: bool,
    pub session_id: String,
    pub profile: String,
    pub authorization_url: String,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageOAuthAuthCodeCompleteRequest {
    /// One-time session handle returned by `oauth/authorization-code/start`.
    pub session_id: String,
    /// OAuth credential profile ID associated with the session.
    pub profile: String,
    /// Full callback URL copied from the browser address bar, or a raw
    /// authorization code.
    pub authorization_response: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageOAuthAuthCodeCompleteResponse {
    pub ok: bool,
    pub profile: String,
    pub kind: String,
    pub configured: bool,
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    pub reload_generation: u64,
}

fn map_auth_code_error(error: OAuthAuthCodeError) -> (StatusCode, Json<serde_json::Value>) {
    match error {
        OAuthAuthCodeError::CallbackBaseUrlLoopback => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_callback_base_url_loopback", error.to_string()),
        ),
        OAuthAuthCodeError::CallbackBaseUrlHttpsRequired => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_callback_base_url_https_required", error.to_string()),
        ),
        OAuthAuthCodeError::InvalidSessionId | OAuthAuthCodeError::InvalidSession(_) => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_session_invalid", error.to_string()),
        ),
        OAuthAuthCodeError::SessionNotFound => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new("oauth_session_not_found", error.to_string()),
        ),
        OAuthAuthCodeError::TooManySessions => http_error(
            StatusCode::TOO_MANY_REQUESTS,
            HttpErrorEnvelope::new("oauth_too_many_sessions", error.to_string()),
        ),
        OAuthAuthCodeError::ProfileMismatch => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_session_profile_mismatch", error.to_string()),
        ),
        OAuthAuthCodeError::ResourceMismatch => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_session_resource_mismatch", error.to_string()),
        ),
        OAuthAuthCodeError::SessionExpired => http_error(
            StatusCode::GONE,
            HttpErrorEnvelope::new("oauth_session_expired", error.to_string()),
        ),
        OAuthAuthCodeError::InvalidAuthorizationResponse(_) => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_invalid_authorization_response", error.to_string()),
        ),
        OAuthAuthCodeError::RedirectUriMismatch => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_redirect_uri_mismatch", error.to_string()),
        ),
        OAuthAuthCodeError::StateMismatch => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_state_mismatch", error.to_string()),
        ),
        OAuthAuthCodeError::IssuerMismatch(_) => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_issuer_mismatch", error.to_string()),
        ),
        OAuthAuthCodeError::AuthorizationDenied => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("oauth_authorization_denied", error.to_string()),
        ),
        OAuthAuthCodeError::ProfileAlreadyExists(_) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("credential_profile_exists", error.to_string()),
        ),
        OAuthAuthCodeError::TokenExchangeFailed(_) => http_error(
            StatusCode::BAD_GATEWAY,
            HttpErrorEnvelope::new("oauth_token_exchange_failed", error.to_string()),
        ),
        OAuthAuthCodeError::CredentialStoreFailed(_) => http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            HttpErrorEnvelope::new("oauth_credential_store_failed", error.to_string()),
        ),
    }
}

/// `GET /control/connector-packages/{source}/{id}/{version}/oauth/authorization-code`:
/// discover whether the installed OAuth package supports Authorization Code +
/// PKCE S256 with public dynamic client registration AND whether the host has
/// a valid deployer-configured non-loopback HTTPS `callback_base_url`.
/// Read-only; never registers clients, writes sessions, or mutates credentials.
pub(crate) async fn oauth_auth_code_capabilities(
    State(state): State<Arc<AppState>>,
    Path((source_raw, id, version)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> HttpResult<Json<PackageOAuthAuthCodeCapabilitiesResponse>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let package = load_oauth_package_context(
        &state,
        &source_raw,
        &id,
        &version,
        "OAuth authorization code login",
    )
    .await?;

    let callback_resolution =
        resolve_remote_oauth_redirect_uri(&state.host.config().callback_base_url);
    let (callback_configured, callback_base_url_is_loopback, redirect_uri, callback_issue) =
        match callback_resolution {
            Ok(uri) => (true, false, Some(uri.to_string()), None),
            Err(OAuthAuthCodeError::CallbackBaseUrlLoopback) => (
                false,
                true,
                None,
                Some((
                    "oauth_callback_base_url_loopback".to_owned(),
                    OAuthAuthCodeError::CallbackBaseUrlLoopback.to_string(),
                )),
            ),
            Err(err) => (
                false,
                false,
                None,
                Some((
                    "oauth_callback_base_url_https_required".to_owned(),
                    err.to_string(),
                )),
            ),
        };

    let http = oauth::http_client().map_err(error_response)?;
    let options = OAuthDiscoveryOptions {
        endpoint: package.endpoint,
        ..Default::default()
    };
    let response = match oauth::discover(&http, &options, OAuthFlow::AuthorizationCode).await {
        Ok(provider) if provider.supports_authorization_code_gui() => {
            let supported = callback_configured;
            let (unavailable_code, unavailable_reason) = if supported {
                (None, None)
            } else if let Some((code, reason)) = callback_issue {
                (Some(code), Some(reason))
            } else {
                (None, None)
            };
            PackageOAuthAuthCodeCapabilitiesResponse {
                supported,
                provider_supported: true,
                callback_configured,
                callback_base_url_is_loopback,
                redirect_uri,
                unavailable_code,
                unavailable_reason,
                issuer: provider.issuer,
                scopes_supported: provider.scopes_supported,
            }
        }
        Ok(_) | Err(_) => PackageOAuthAuthCodeCapabilitiesResponse {
            supported: false,
            provider_supported: false,
            callback_configured,
            callback_base_url_is_loopback,
            redirect_uri,
            unavailable_code: Some("oauth_authorization_code_unsupported".into()),
            unavailable_reason: Some(
                "OAuth authorization server does not support Authorization Code + PKCE S256 with public dynamic client registration"
                    .into(),
            ),
            issuer: None,
            scopes_supported: None,
        },
    };
    Ok(Json(response))
}

/// `POST /control/connector-packages/{source}/{id}/{version}/oauth/authorization-code/start`:
/// start a headless Authorization Code + PKCE S256 login session using the
/// host's fixed deployer-configured HTTPS `callback_base_url` + `/oauth/callback`,
/// persist the 15-minute session under `$HOLON_HOME/oauth_sessions`, and return
/// the authorization URL, session handle, expiry, and fixed redirect URI.
pub(crate) async fn oauth_auth_code_start(
    State(state): State<Arc<AppState>>,
    Path((source_raw, id, version)): Path<(String, String, String)>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<PackageOAuthAuthCodeStartRequest>,
) -> HttpResult<impl IntoResponse> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let package = load_oauth_package_context(
        &state,
        &source_raw,
        &id,
        &version,
        "OAuth authorization code login",
    )
    .await?;
    let profile = normalize_credential_profile_id(&request.profile)
        .map_err(|error| bad_request(error.to_string()))?;
    let explicit_scopes =
        oauth::parse_scopes(&request.scopes).map_err(|error| bad_request(error.to_string()))?;

    // Enforce the fixed remote HTTPS callback_base_url rule before any
    // outbound discovery or dynamic client registration.
    let redirect_uri = resolve_remote_oauth_redirect_uri(&state.host.config().callback_base_url)
        .map_err(map_auth_code_error)?;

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
            http_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                HttpErrorEnvelope::new(
                    "oauth_credential_store_failed",
                    "could not read Holon credential store to check profile availability",
                ),
            )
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

    let http = oauth::http_client().map_err(error_response)?;
    let discovery_options = OAuthDiscoveryOptions {
        endpoint: package.endpoint,
        ..Default::default()
    };
    let provider = oauth::discover(&http, &discovery_options, OAuthFlow::AuthorizationCode)
        .await
        .map_err(|error| {
            let message = error.to_string();
            if message.contains("PKCE S256") {
                http_error(
                    StatusCode::BAD_REQUEST,
                    HttpErrorEnvelope::new("oauth_authorization_code_unsupported", message),
                )
            } else {
                http_error(
                    StatusCode::BAD_GATEWAY,
                    HttpErrorEnvelope::new("oauth_discovery_failed", message),
                )
            }
        })?;
    if !provider.supports_authorization_code_gui() {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new(
                "oauth_authorization_code_unsupported",
                "OAuth authorization server does not support Authorization Code + PKCE S256 with public dynamic client registration",
            ),
        ));
    }
    let scopes = resolve_scopes(&request.scopes, explicit_scopes, &provider)
        .map_err(|error| bad_request(error.to_string()))?;
    let identity = provider
        .identity(
            &http,
            None,
            None,
            OAuthFlow::AuthorizationCode,
            Some(&redirect_uri),
        )
        .await
        .map_err(|error| {
            http_error(
                StatusCode::BAD_GATEWAY,
                HttpErrorEnvelope::new("oauth_registration_failed", error.to_string()),
            )
        })?;
    let (session, authorize) =
        build_authorization_code_session(profile.clone(), provider, scopes, identity, redirect_uri)
            .map_err(|error| {
                http_error(
                    StatusCode::BAD_GATEWAY,
                    HttpErrorEnvelope::new("oauth_authorization_start_failed", error.to_string()),
                )
            })?;

    let response = PackageOAuthAuthCodeStartResponse {
        ok: true,
        session_id: session.id.clone(),
        profile: session.profile.clone(),
        authorization_url: authorize.to_string(),
        redirect_uri: session.redirect.clone(),
        scopes: session.scopes.clone(),
        expires_at: DateTime::<Utc>::from_timestamp(session.expires_at, 0).ok_or_else(|| {
            error_response(anyhow::anyhow!("invalid OAuth session expiry timestamp"))
        })?,
    };

    let save_path = credential_path.clone();
    let save_profile = profile.clone();
    tokio::task::spawn_blocking(move || -> Result<(), OAuthAuthCodeError> {
        let _lock =
            CredentialStoreLock::acquire_blocking(&save_path, CREDENTIAL_STORE_LOCK_TIMEOUT)
                .map_err(|_| {
                    OAuthAuthCodeError::CredentialStoreFailed(
                        "could not lock Holon credential store".into(),
                    )
                })?;
        let store = load_credential_store_at(&save_path).map_err(|_| {
            OAuthAuthCodeError::CredentialStoreFailed(
                "could not read Holon credential store".into(),
            )
        })?;
        if store.profiles.contains_key(&save_profile) {
            return Err(OAuthAuthCodeError::ProfileAlreadyExists(save_profile));
        }
        OAuthSessions::new(&save_path)?.save(&session)?;
        Ok(())
    })
    .await
    .map_err(|error| error_response(anyhow::anyhow!("OAuth session save task failed: {error}")))?
    .map_err(map_auth_code_error)?;

    Ok((
        StatusCode::OK,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(response),
    ))
}

/// `POST /control/connector-packages/{source}/{id}/{version}/oauth/authorization-code/complete`:
/// validate a pasted callback URL (or raw authorization code) against the
/// persisted single-use PKCE session, consume the session atomically under the
/// shared credential store lock before token exchange, exchange the code with
/// the PKCE verifier, persist the new OAuth profile, and schedule config reload.
pub(crate) async fn oauth_auth_code_complete(
    State(state): State<Arc<AppState>>,
    Path((source_raw, id, version)): Path<(String, String, String)>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<PackageOAuthAuthCodeCompleteRequest>,
) -> HttpResult<impl IntoResponse> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let package = load_oauth_package_context(
        &state,
        &source_raw,
        &id,
        &version,
        "OAuth authorization code login",
    )
    .await?;
    let expected_resource =
        oauth::validate_url(&package.endpoint, "MCP resource").map_err(error_response)?;
    let profile = normalize_credential_profile_id(&request.profile)
        .map_err(|error| bad_request(error.to_string()))?;
    let http = oauth::http_client().map_err(error_response)?;
    let credential_path = credential_store_path(&state.host.config().home_dir);
    let authorization_response = request.authorization_response;

    let completed = complete_authorization_code_session(
        &credential_path,
        &profile,
        &request.session_id,
        Some(&expected_resource),
        false,
        CREDENTIAL_STORE_LOCK_TIMEOUT,
        &http,
        move |session| session.authorization_code(&authorization_response, true),
    )
    .await
    .map_err(map_auth_code_error)?;

    let reload_generation = state
        .host
        .schedule_config_reload()
        .map_err(error_response)?;
    let expires_at = completed
        .expires_at
        .and_then(|timestamp| DateTime::<Utc>::from_timestamp(timestamp, 0));

    Ok((
        StatusCode::OK,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(PackageOAuthAuthCodeCompleteResponse {
            ok: true,
            profile: completed.profile,
            kind: "oauth".into(),
            configured: true,
            scopes: completed.scopes,
            expires_at,
            reload_generation,
        }),
    ))
}
