//! Remote profile authentication, auth discovery, native device pairing,
//! `profile check`, `whoami`, and `logout` protocol operations.

use std::{fmt, path::PathBuf, sync::Arc};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use holon_config::{NormalizedOrigin, RedactedPairingTicket, SessionStoreBackendMode};
use holon_domain::HOLON_CALLER_AGENT_ID_HEADER;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};

use crate::{
    decode_or_error, read_http_response_body,
    session_store::{ProfileSessionStore, SessionLookupKey, StoredProfileSession},
    transport_security::{
        build_pinned_http_client, enforce_lan_http_confirmation, evaluate_origin_transport,
        reject_redirect_if_present, HostResolver, ValidatedTarget,
    },
    LocalClient, LocalHttpError, TuiNetworkPolicy, TUI_REMOTE_NETWORK_POLICY,
};

/// Minimum handshake capabilities required for a remote profile check to report capability readiness.
pub const REQUIRED_REMOTE_CAPABILITIES: &[&str] = &["agents.list", "agents.state", "tui.remote"];

/// Typed error raised when a profile's local session has been cleared or replaced (for example
/// after `holon --profile <NAME> logout`) so callers stop immediately without auto-reconnecting.
#[derive(Debug, Clone)]
pub struct SessionRevokedError {
    pub profile: String,
    pub reason: String,
}

impl fmt::Display for SessionRevokedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "session for profile {:?} is no longer active: {}",
            self.profile, self.reason
        )
    }
}

impl std::error::Error for SessionRevokedError {}

/// Returns true for terminal authentication rejections (401/403 or local session revocation).
/// Explicitly returns false for temporary infrastructure/storage errors like `503 runtime_db_busy`.
pub fn is_terminal_auth_error(error: &anyhow::Error) -> bool {
    if error.downcast_ref::<SessionRevokedError>().is_some() {
        return true;
    }
    if let Some(http_error) = error.downcast_ref::<LocalHttpError>() {
        return matches!(http_error.status_code, 401 | 403) || http_error.has_code("auth_required");
    }
    false
}

/// Auth mode reported by `GET /api/auth/method`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthDiscoveryState {
    Local,
    Oidc,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthDiscoveryResult {
    Local,
    Oidc,
    Missing,
    Unknown(String),
}

impl AuthDiscoveryResult {
    pub fn state(&self) -> AuthDiscoveryState {
        match self {
            Self::Local => AuthDiscoveryState::Local,
            Self::Oidc => AuthDiscoveryState::Oidc,
            Self::Missing => AuthDiscoveryState::Missing,
            Self::Unknown(_) => AuthDiscoveryState::Unknown,
        }
    }
}

/// Independent CLI OIDC login capabilities returned incrementally by `GET /api/auth/method`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OidcLoginCapabilities {
    pub native_oidc_loopback: Option<bool>,
    pub device_login: Option<bool>,
}

/// Full result of `GET /api/auth/method`, including mode and independent boolean capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthMethodDiscovery {
    pub result: AuthDiscoveryResult,
    pub capabilities: OidcLoginCapabilities,
}

#[derive(Debug, Clone, Deserialize)]
struct AuthMethodResponseDto {
    mode: String,
    #[serde(default)]
    native_oidc_loopback: Option<serde_json::Value>,
    #[serde(default)]
    device_login: Option<serde_json::Value>,
}

fn parse_strict_bool(value: Option<&serde_json::Value>) -> Option<bool> {
    match value {
        Some(serde_json::Value::Bool(flag)) => Some(*flag),
        _ => None,
    }
}

#[derive(Debug, Serialize)]
struct NativePairingRedeemRequest<'a> {
    ticket: &'a str,
}

/// Response from `POST /api/auth/pairing/redeem/native`.
#[derive(Clone, Deserialize)]
pub struct NativeSessionResponse {
    pub credential: String,
    pub ok: bool,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    pub user_id: String,
}

impl fmt::Debug for NativeSessionResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeSessionResponse")
            .field("credential", &"[REDACTED]")
            .field("ok", &self.ok)
            .field("expires_at", &self.expires_at)
            .field("user_id", &self.user_id)
            .finish()
    }
}

/// Response from `GET /api/auth/session/me`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CurrentUserResponse {
    pub ok: bool,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub auth_method: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HandshakeProtocolDto {
    pub name: String,
    pub version: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HandshakeAuthDto {
    pub mode: String,
    pub required: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HandshakeResponseDto {
    pub ok: bool,
    pub protocol: HandshakeProtocolDto,
    pub auth: HandshakeAuthDto,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Credential chosen for a remote profile operation (never leaks secret in `Debug`).
#[derive(Clone)]
pub enum ProfileCredentialInput {
    None,
    StaticToken {
        credential_profile: String,
        token: String,
    },
    Session(StoredProfileSession),
    /// Configured credential profile could not be resolved before contacting auth endpoints.
    MissingCredential(String),
    /// Session store failed while resolving a session (no silent downgrade).
    SessionStoreError(String),
}

impl fmt::Debug for ProfileCredentialInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::StaticToken {
                credential_profile, ..
            } => f
                .debug_struct("StaticToken")
                .field("credential_profile", credential_profile)
                .field("token", &"[REDACTED]")
                .finish(),
            Self::Session(session) => f.debug_tuple("Session").field(session).finish(),
            Self::MissingCredential(reason) => {
                f.debug_tuple("MissingCredential").field(reason).finish()
            }
            Self::SessionStoreError(reason) => {
                f.debug_tuple("SessionStoreError").field(reason).finish()
            }
        }
    }
}

impl ProfileCredentialInput {
    pub fn source_label(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::StaticToken { .. } => "token",
            Self::Session(_) => "session",
            Self::MissingCredential(_) => "token",
            Self::SessionStoreError(_) => "session",
        }
    }

    fn bearer_secret(&self) -> Option<&str> {
        match self {
            Self::StaticToken { token, .. } => Some(token.as_str()),
            Self::Session(session) => Some(session.credential.as_str()),
            Self::None | Self::MissingCredential(_) | Self::SessionStoreError(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Ok,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectivityCheck {
    pub status: CheckState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthDiscoveryCheck {
    pub state: AuthDiscoveryState,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthCheck {
    pub status: CheckState,
    pub credential_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitiesCheck {
    pub status: CheckState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_required: Vec<String>,
    pub detail: String,
}

/// Structured result of `holon profile check <NAME>`.
/// `ok` is true ONLY when connectivity, auth, and capabilities are all explicitly `Ok`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCheckReport {
    pub ok: bool,
    pub profile: String,
    pub target: String,
    pub connectivity: ConnectivityCheck,
    pub auth_discovery: AuthDiscoveryCheck,
    pub auth: AuthCheck,
    pub capabilities: CapabilitiesCheck,
}

/// Structured result of `holon [--profile NAME] whoami`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoamiReport {
    pub ok: bool,
    pub profile: String,
    pub target: String,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub auth_method: String,
    pub credential_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_agent_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogoutStepState {
    Ok,
    Failed,
    Skipped,
    AlreadyAbsent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogoutStepReport {
    pub status: LogoutStepState,
    pub detail: String,
}

/// Structured result of `holon [--profile NAME] logout`.
/// Reports remote revocation and local cleanup independently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogoutReport {
    pub ok: bool,
    pub profile: String,
    pub target: String,
    pub remote_revoke: LogoutStepReport,
    pub local_clear: LogoutStepReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Low-level validated HTTP request helper used by profile operations.
pub(crate) async fn send_validated_request(
    target: &ValidatedTarget,
    policy: TuiNetworkPolicy,
    method: reqwest::Method,
    path: &str,
    bearer: Option<&str>,
    caller_agent_id: Option<&str>,
    json_body: Option<Vec<u8>>,
) -> Result<(u16, Vec<u8>)> {
    let http = build_pinned_http_client(target, policy)?;
    let url = format!("{}{}", target.origin.as_str(), path);
    let mut builder = http.request(method, url).header(ACCEPT, "application/json");
    if let Some(secret) = bearer {
        builder = builder.header(AUTHORIZATION, format!("Bearer {secret}"));
    }
    if let Some(caller) = caller_agent_id {
        builder = builder.header(HOLON_CALLER_AGENT_ID_HEADER, caller);
    }
    if let Some(body) = json_body {
        builder = builder.header(CONTENT_TYPE, "application/json").body(body);
    }
    let response = tokio::time::timeout(policy.read_idle_timeout, builder.send())
        .await
        .map_err(|_| anyhow!("timed out waiting for response from {path}"))?
        .map_err(|error| {
            anyhow!(
                "request to {} failed: {}",
                path,
                sanitize_reqwest_error(&error)
            )
        })?;
    let status = response.status();
    reject_redirect_if_present(&target.origin, status, response.headers())?;
    let body = read_http_response_body(response, path, policy).await?;
    Ok((status.as_u16(), body))
}

fn sanitize_reqwest_error(error: &reqwest::Error) -> String {
    // Strip URL query/fragment if reqwest includes a URL in its error display.
    let raw = error.to_string();
    raw.split(['?', '#']).next().unwrap_or(&raw).to_string()
}

/// Discover remote authentication mode and independent CLI OIDC capabilities
/// via unauthenticated `GET /api/auth/method`.
pub async fn discover_auth_method_details(
    target: &ValidatedTarget,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
) -> Result<AuthMethodDiscovery> {
    let (status, body) = send_validated_request(
        target,
        policy,
        reqwest::Method::GET,
        "/api/auth/method",
        None,
        caller_agent_id,
        None,
    )
    .await?;
    if status == 404 {
        return Ok(AuthMethodDiscovery {
            result: AuthDiscoveryResult::Missing,
            capabilities: OidcLoginCapabilities::default(),
        });
    }
    if !(200..300).contains(&status) {
        return Ok(AuthMethodDiscovery {
            result: AuthDiscoveryResult::Unknown(format!(
                "/api/auth/method returned HTTP {status}"
            )),
            capabilities: OidcLoginCapabilities::default(),
        });
    }
    let parsed: AuthMethodResponseDto = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return Ok(AuthMethodDiscovery {
                result: AuthDiscoveryResult::Unknown(
                    "/api/auth/method returned invalid JSON".to_string(),
                ),
                capabilities: OidcLoginCapabilities::default(),
            });
        }
    };
    let capabilities = OidcLoginCapabilities {
        native_oidc_loopback: parse_strict_bool(parsed.native_oidc_loopback.as_ref()),
        device_login: parse_strict_bool(parsed.device_login.as_ref()),
    };
    let result = match parsed.mode.trim().to_ascii_lowercase().as_str() {
        "local" => AuthDiscoveryResult::Local,
        "oidc" => AuthDiscoveryResult::Oidc,
        other => {
            AuthDiscoveryResult::Unknown(format!("unrecognized authentication mode {other:?}"))
        }
    };
    Ok(AuthMethodDiscovery {
        result,
        capabilities,
    })
}

/// Discover remote authentication mode via unauthenticated `GET /api/auth/method`.
pub async fn discover_auth_method(
    target: &ValidatedTarget,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
) -> Result<AuthDiscoveryResult> {
    Ok(
        discover_auth_method_details(target, policy, caller_agent_id)
            .await?
            .result,
    )
}

/// Redeem a one-time pairing ticket via `POST /api/auth/pairing/redeem/native`.
/// Never leaks the ticket or resulting credential in errors.
pub async fn redeem_pairing_ticket_native(
    origin: &NormalizedOrigin,
    ticket: &RedactedPairingTicket,
    lan_http_confirmed: bool,
    resolver: &dyn HostResolver,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
) -> Result<NativeSessionResponse> {
    let target = evaluate_origin_transport(origin, resolver).await?;
    enforce_lan_http_confirmation(&target, lan_http_confirmed)?;

    // Check auth discovery before submitting the ticket so OIDC-only nodes are rejected cleanly
    // without attempting local-mode pairing.
    match discover_auth_method(&target, policy, caller_agent_id).await? {
        AuthDiscoveryResult::Oidc => {
            bail!(
                "remote server {} requires OIDC authentication; device pairing is disabled and cannot bypass OIDC",
                origin
            );
        }
        AuthDiscoveryResult::Local
        | AuthDiscoveryResult::Missing
        | AuthDiscoveryResult::Unknown(_) => {}
    }

    let payload = serde_json::to_vec(&NativePairingRedeemRequest {
        ticket: ticket.as_str(),
    })
    .context("failed to encode pairing redemption request")?;

    let (status, body) = send_validated_request(
        &target,
        policy,
        reqwest::Method::POST,
        "/api/auth/pairing/redeem/native",
        None,
        caller_agent_id,
        Some(payload),
    )
    .await?;

    if status == 403 {
        let detail = extract_safe_error_message(&body, "pairing is disabled on this server");
        bail!("pairing rejected by {}: {}", origin, detail);
    }
    if status == 401 {
        let detail =
            extract_safe_error_message(&body, "invalid, expired, or already used pairing ticket");
        bail!("pairing failed for {}: {}", origin, detail);
    }
    if !(200..300).contains(&status) {
        let detail = extract_safe_error_message(&body, "pairing redemption failed");
        bail!(
            "pairing endpoint on {} returned HTTP {}: {}",
            origin,
            status,
            detail
        );
    }

    let session: NativeSessionResponse = serde_json::from_slice(&body).map_err(|_| {
        anyhow!(
            "remote server {} returned an invalid native session response",
            origin
        )
    })?;
    if !session.ok || session.credential.trim().is_empty() {
        bail!(
            "remote server {} returned an incomplete native session response",
            origin
        );
    }
    Ok(session)
}

pub(crate) fn extract_safe_error_message(body: &[u8], fallback: &str) -> String {
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(msg) = value
            .get("error")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("message").and_then(|v| v.as_str()))
        {
            let trimmed = msg.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    fallback.to_string()
}

/// Validate that a credential input is permitted under the discovered server auth mode BEFORE
/// sending any Authorization header.
pub fn validate_credential_against_discovery(
    discovery: &AuthDiscoveryResult,
    credential: &ProfileCredentialInput,
    origin: &NormalizedOrigin,
) -> Result<()> {
    match credential {
        ProfileCredentialInput::MissingCredential(reason) => bail!("{reason}"),
        ProfileCredentialInput::SessionStoreError(reason) => bail!("{reason}"),
        _ => {}
    }
    match discovery {
        AuthDiscoveryResult::Oidc => match credential {
            ProfileCredentialInput::StaticToken { .. } => {
                bail!(
                    "server {} is OIDC-only; static token credentials are forbidden and were not sent",
                    origin
                );
            }
            ProfileCredentialInput::Session(_) => Ok(()),
            ProfileCredentialInput::None => {
                bail!(
                    "server {} requires OIDC authentication; no active session found for this profile",
                    origin
                );
            }
            ProfileCredentialInput::MissingCredential(_)
            | ProfileCredentialInput::SessionStoreError(_) => unreachable!(),
        },
        AuthDiscoveryResult::Missing => match credential {
            ProfileCredentialInput::StaticToken { .. } => Ok(()),
            ProfileCredentialInput::Session(_) => {
                bail!(
                    "server {} lacks /api/auth/method discovery (legacy endpoint); only an explicitly configured static token is permitted",
                    origin
                );
            }
            ProfileCredentialInput::None => {
                bail!(
                    "server {} lacks /api/auth/method discovery (legacy endpoint); configure an explicit static token credential to probe it",
                    origin
                );
            }
            ProfileCredentialInput::MissingCredential(_)
            | ProfileCredentialInput::SessionStoreError(_) => unreachable!(),
        },
        AuthDiscoveryResult::Unknown(detail) => {
            bail!(
                "cannot determine server {} authentication mode ({detail}); refusing to send credentials",
                origin
            );
        }
        AuthDiscoveryResult::Local => Ok(()),
    }
}

/// Probe a remote profile and report connectivity, auth discovery, auth, and capabilities separately.
/// Unknown results never report `ok: true`.
pub async fn check_remote_profile(
    profile_name: &str,
    origin: &NormalizedOrigin,
    lan_http_confirmed: bool,
    credential: &ProfileCredentialInput,
    resolver: &dyn HostResolver,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
) -> Result<ProfileCheckReport> {
    // Transport security is enforced BEFORE any network call or secret transmission.
    let target = evaluate_origin_transport(origin, resolver).await?;
    enforce_lan_http_confirmation(&target, lan_http_confirmed)?;

    let cred_source = credential.source_label().to_string();

    // 1. Connectivity probe (`GET /health`, unauthenticated).
    let health = send_validated_request(
        &target,
        policy,
        reqwest::Method::GET,
        "/health",
        None,
        caller_agent_id,
        None,
    )
    .await;
    let connectivity = match health {
        Ok((status, _)) if (200..300).contains(&status) => ConnectivityCheck {
            status: CheckState::Ok,
            http_status: Some(status),
            detail: format!("GET /health reachable (HTTP {status})"),
        },
        Ok((status, _)) => {
            return Ok(ProfileCheckReport {
                ok: false,
                profile: profile_name.to_string(),
                target: origin.canonical.clone(),
                connectivity: ConnectivityCheck {
                    status: CheckState::Failed,
                    http_status: Some(status),
                    detail: format!("GET /health returned HTTP {status}"),
                },
                auth_discovery: AuthDiscoveryCheck {
                    state: AuthDiscoveryState::Unknown,
                    detail: "skipped because connectivity probe failed".into(),
                },
                auth: AuthCheck {
                    status: CheckState::Unknown,
                    credential_source: cred_source,
                    user_id: None,
                    display_name: None,
                    auth_method: None,
                    detail: "skipped because connectivity probe failed".into(),
                },
                capabilities: CapabilitiesCheck {
                    status: CheckState::Unknown,
                    protocol: None,
                    capabilities: Vec::new(),
                    missing_required: Vec::new(),
                    detail: "skipped because connectivity probe failed".into(),
                },
            });
        }
        Err(error) => {
            return Ok(ProfileCheckReport {
                ok: false,
                profile: profile_name.to_string(),
                target: origin.canonical.clone(),
                connectivity: ConnectivityCheck {
                    status: CheckState::Failed,
                    http_status: None,
                    detail: error.to_string(),
                },
                auth_discovery: AuthDiscoveryCheck {
                    state: AuthDiscoveryState::Unknown,
                    detail: "skipped because connectivity probe failed".into(),
                },
                auth: AuthCheck {
                    status: CheckState::Unknown,
                    credential_source: cred_source,
                    user_id: None,
                    display_name: None,
                    auth_method: None,
                    detail: "skipped because connectivity probe failed".into(),
                },
                capabilities: CapabilitiesCheck {
                    status: CheckState::Unknown,
                    protocol: None,
                    capabilities: Vec::new(),
                    missing_required: Vec::new(),
                    detail: "skipped because connectivity probe failed".into(),
                },
            });
        }
    };

    // 2. Auth discovery (`GET /api/auth/method`, unauthenticated).
    let discovery = match discover_auth_method(&target, policy, caller_agent_id).await {
        Ok(discovery) => discovery,
        Err(error) => {
            return Ok(ProfileCheckReport {
                ok: false,
                profile: profile_name.to_string(),
                target: origin.canonical.clone(),
                connectivity,
                auth_discovery: AuthDiscoveryCheck {
                    state: AuthDiscoveryState::Unknown,
                    detail: error.to_string(),
                },
                auth: AuthCheck {
                    status: CheckState::Failed,
                    credential_source: cred_source,
                    user_id: None,
                    display_name: None,
                    auth_method: None,
                    detail: format!("auth discovery failed: {error}"),
                },
                capabilities: CapabilitiesCheck {
                    status: CheckState::Unknown,
                    protocol: None,
                    capabilities: Vec::new(),
                    missing_required: Vec::new(),
                    detail: "cannot inspect capabilities without valid auth discovery".into(),
                },
            });
        }
    };

    let auth_discovery_check = match &discovery {
        AuthDiscoveryResult::Local => AuthDiscoveryCheck {
            state: AuthDiscoveryState::Local,
            detail: "server advertises local authentication mode".into(),
        },
        AuthDiscoveryResult::Oidc => AuthDiscoveryCheck {
            state: AuthDiscoveryState::Oidc,
            detail: "server advertises OIDC-only authentication mode".into(),
        },
        AuthDiscoveryResult::Missing => AuthDiscoveryCheck {
            state: AuthDiscoveryState::Missing,
            detail: "/api/auth/method returned 404 (legacy endpoint without auth discovery)".into(),
        },
        AuthDiscoveryResult::Unknown(detail) => AuthDiscoveryCheck {
            state: AuthDiscoveryState::Unknown,
            detail: detail.clone(),
        },
    };

    // Enforce credential policy BEFORE sending any credential header!
    if let Err(policy_error) = validate_credential_against_discovery(&discovery, credential, origin)
    {
        let auth_status = match discovery {
            AuthDiscoveryResult::Unknown(_) => CheckState::Unknown,
            _ => CheckState::Failed,
        };
        return Ok(ProfileCheckReport {
            ok: false,
            profile: profile_name.to_string(),
            target: origin.canonical.clone(),
            connectivity,
            auth_discovery: auth_discovery_check,
            auth: AuthCheck {
                status: auth_status,
                credential_source: cred_source,
                user_id: None,
                display_name: None,
                auth_method: None,
                detail: policy_error.to_string(),
            },
            capabilities: CapabilitiesCheck {
                status: CheckState::Unknown,
                protocol: None,
                capabilities: Vec::new(),
                missing_required: Vec::new(),
                detail: "skipped because authentication policy rejected credential".into(),
            },
        });
    }

    // 3. Handshake (`GET /api/handshake`) with allowed credential.
    let handshake_raw = send_validated_request(
        &target,
        policy,
        reqwest::Method::GET,
        "/api/handshake",
        credential.bearer_secret(),
        caller_agent_id,
        None,
    )
    .await;

    let (handshake_status, handshake_body) = match handshake_raw {
        Ok(pair) => pair,
        Err(error) => {
            return Ok(ProfileCheckReport {
                ok: false,
                profile: profile_name.to_string(),
                target: origin.canonical.clone(),
                connectivity,
                auth_discovery: auth_discovery_check,
                auth: AuthCheck {
                    status: CheckState::Failed,
                    credential_source: cred_source,
                    user_id: None,
                    display_name: None,
                    auth_method: None,
                    detail: format!("handshake request failed: {error}"),
                },
                capabilities: CapabilitiesCheck {
                    status: CheckState::Unknown,
                    protocol: None,
                    capabilities: Vec::new(),
                    missing_required: Vec::new(),
                    detail: "handshake did not complete".into(),
                },
            });
        }
    };

    if matches!(handshake_status, 401 | 403) {
        let detail = extract_safe_error_message(&handshake_body, "authentication rejected");
        return Ok(ProfileCheckReport {
            ok: false,
            profile: profile_name.to_string(),
            target: origin.canonical.clone(),
            connectivity,
            auth_discovery: auth_discovery_check,
            auth: AuthCheck {
                status: CheckState::Failed,
                credential_source: cred_source,
                user_id: None,
                display_name: None,
                auth_method: None,
                detail: format!("HTTP {handshake_status}: {detail}"),
            },
            capabilities: CapabilitiesCheck {
                status: CheckState::Unknown,
                protocol: None,
                capabilities: Vec::new(),
                missing_required: Vec::new(),
                detail: "capabilities unknown because authentication was rejected".into(),
            },
        });
    }

    if handshake_status == 404 {
        return Ok(ProfileCheckReport {
            ok: false,
            profile: profile_name.to_string(),
            target: origin.canonical.clone(),
            connectivity,
            auth_discovery: auth_discovery_check,
            auth: AuthCheck {
                status: CheckState::Unknown,
                credential_source: cred_source,
                user_id: None,
                display_name: None,
                auth_method: None,
                detail: "target does not expose /api/handshake (health-only or non-Holon endpoint)"
                    .into(),
            },
            capabilities: CapabilitiesCheck {
                status: CheckState::Unknown,
                protocol: None,
                capabilities: Vec::new(),
                missing_required: REQUIRED_REMOTE_CAPABILITIES
                    .iter()
                    .map(|c| (*c).to_string())
                    .collect(),
                detail: "/api/handshake returned HTTP 404; capabilities unknown".into(),
            },
        });
    }

    if !(200..300).contains(&handshake_status) {
        let detail = extract_safe_error_message(&handshake_body, "handshake failed");
        return Ok(ProfileCheckReport {
            ok: false,
            profile: profile_name.to_string(),
            target: origin.canonical.clone(),
            connectivity,
            auth_discovery: auth_discovery_check,
            auth: AuthCheck {
                status: CheckState::Unknown,
                credential_source: cred_source,
                user_id: None,
                display_name: None,
                auth_method: None,
                detail: format!("/api/handshake returned HTTP {handshake_status}: {detail}"),
            },
            capabilities: CapabilitiesCheck {
                status: CheckState::Unknown,
                protocol: None,
                capabilities: Vec::new(),
                missing_required: Vec::new(),
                detail: format!("/api/handshake returned HTTP {handshake_status}"),
            },
        });
    }

    let handshake: HandshakeResponseDto = match serde_json::from_slice(&handshake_body) {
        Ok(dto) => dto,
        Err(_) => {
            return Ok(ProfileCheckReport {
                ok: false,
                profile: profile_name.to_string(),
                target: origin.canonical.clone(),
                connectivity,
                auth_discovery: auth_discovery_check,
                auth: AuthCheck {
                    status: CheckState::Unknown,
                    credential_source: cred_source,
                    user_id: None,
                    display_name: None,
                    auth_method: None,
                    detail: "/api/handshake returned invalid JSON".into(),
                },
                capabilities: CapabilitiesCheck {
                    status: CheckState::Unknown,
                    protocol: None,
                    capabilities: Vec::new(),
                    missing_required: Vec::new(),
                    detail: "invalid handshake payload".into(),
                },
            });
        }
    };

    // 4. Optional identity verification via `GET /api/auth/session/me` when auth discovery exists.
    let mut user_id = None;
    let mut display_name = None;
    let mut auth_method = None;
    let mut auth_status = CheckState::Ok;
    let mut auth_detail = format!(
        "authenticated via {} (handshake auth mode={}, required={})",
        cred_source, handshake.auth.mode, handshake.auth.required
    );

    if !matches!(discovery, AuthDiscoveryResult::Missing) {
        match send_validated_request(
            &target,
            policy,
            reqwest::Method::GET,
            "/api/auth/session/me",
            credential.bearer_secret(),
            caller_agent_id,
            None,
        )
        .await
        {
            Ok((status, body)) if (200..300).contains(&status) => {
                if let Ok(me) = serde_json::from_slice::<CurrentUserResponse>(&body) {
                    user_id = Some(me.user_id);
                    display_name = me.display_name;
                    auth_method = Some(me.auth_method);
                }
            }
            Ok((status, body)) if matches!(status, 401 | 403) => {
                let detail = extract_safe_error_message(&body, "authentication rejected");
                auth_status = CheckState::Failed;
                auth_detail =
                    format!("/api/auth/session/me rejected credential (HTTP {status}): {detail}");
            }
            Ok((404, _)) => {}
            Ok((status, _)) => {
                auth_status = CheckState::Unknown;
                auth_detail = format!("/api/auth/session/me returned HTTP {status}");
            }
            Err(error) => {
                auth_status = CheckState::Failed;
                auth_detail = format!("/api/auth/session/me failed: {error}");
            }
        }
    }

    let capabilities = evaluate_handshake_capabilities(&handshake);
    let ok = connectivity.status == CheckState::Ok
        && auth_status == CheckState::Ok
        && capabilities.status == CheckState::Ok;

    Ok(ProfileCheckReport {
        ok,
        profile: profile_name.to_string(),
        target: origin.canonical.clone(),
        connectivity,
        auth_discovery: auth_discovery_check,
        auth: AuthCheck {
            status: auth_status,
            credential_source: cred_source,
            user_id,
            display_name,
            auth_method,
            detail: auth_detail,
        },
        capabilities,
    })
}

/// Probe the built-in `local` daemon without starting it.
pub async fn check_local_profile(client: &LocalClient) -> ProfileCheckReport {
    let target_label = client.connection_summary();
    let connectivity = match client.health().await {
        Ok(()) => ConnectivityCheck {
            status: CheckState::Ok,
            http_status: Some(200),
            detail: "local daemon /health reachable".into(),
        },
        Err(error) => {
            return ProfileCheckReport {
                ok: false,
                profile: holon_config::LOCAL_PROFILE_NAME.to_string(),
                target: target_label,
                connectivity: ConnectivityCheck {
                    status: CheckState::Failed,
                    http_status: error
                        .downcast_ref::<LocalHttpError>()
                        .map(|err| err.status_code),
                    detail: format!(
                        "local daemon is not reachable ({error}); `profile check` does not start the daemon"
                    ),
                },
                auth_discovery: AuthDiscoveryCheck {
                    state: AuthDiscoveryState::Unknown,
                    detail: "skipped because local daemon is unreachable".into(),
                },
                auth: AuthCheck {
                    status: CheckState::Unknown,
                    credential_source: "local".into(),
                    user_id: None,
                    display_name: None,
                    auth_method: None,
                    detail: "skipped because local daemon is unreachable".into(),
                },
                capabilities: CapabilitiesCheck {
                    status: CheckState::Unknown,
                    protocol: None,
                    capabilities: Vec::new(),
                    missing_required: Vec::new(),
                    detail: "skipped because local daemon is unreachable".into(),
                },
            };
        }
    };

    let auth_discovery = match client.auth_method().await {
        Ok(mode) => match mode.trim().to_ascii_lowercase().as_str() {
            "local" => AuthDiscoveryCheck {
                state: AuthDiscoveryState::Local,
                detail: "local daemon advertises local authentication mode".into(),
            },
            "oidc" => AuthDiscoveryCheck {
                state: AuthDiscoveryState::Oidc,
                detail: "local daemon advertises OIDC authentication mode".into(),
            },
            other => AuthDiscoveryCheck {
                state: AuthDiscoveryState::Unknown,
                detail: format!("unrecognized authentication mode {other:?}"),
            },
        },
        Err(error)
            if error
                .downcast_ref::<LocalHttpError>()
                .is_some_and(|err| err.status_code == 404) =>
        {
            AuthDiscoveryCheck {
                state: AuthDiscoveryState::Missing,
                detail: "/api/auth/method returned 404".into(),
            }
        }
        Err(error) => AuthDiscoveryCheck {
            state: AuthDiscoveryState::Unknown,
            detail: error.to_string(),
        },
    };

    let handshake_dto = match client.handshake().await {
        Ok(value) => match serde_json::from_value::<HandshakeResponseDto>(value) {
            Ok(dto) => Ok(dto),
            Err(_) => Err(anyhow!("local /api/handshake returned invalid JSON")),
        },
        Err(error) => Err(error),
    };

    let (auth, capabilities) = match handshake_dto {
        Ok(dto) => {
            let me = client.current_user().await.ok();
            let auth = AuthCheck {
                status: CheckState::Ok,
                credential_source: "local".into(),
                user_id: me.as_ref().map(|user| user.user_id.clone()),
                display_name: me.as_ref().and_then(|user| user.display_name.clone()),
                auth_method: me.as_ref().map(|user| user.auth_method.clone()),
                detail: format!(
                    "local control admission succeeded (handshake auth mode={})",
                    dto.auth.mode
                ),
            };
            let capabilities = evaluate_handshake_capabilities(&dto);
            (auth, capabilities)
        }
        Err(error) => {
            let status = if is_terminal_auth_error(&error) {
                CheckState::Failed
            } else {
                CheckState::Unknown
            };
            (
                AuthCheck {
                    status,
                    credential_source: "local".into(),
                    user_id: None,
                    display_name: None,
                    auth_method: None,
                    detail: error.to_string(),
                },
                CapabilitiesCheck {
                    status: CheckState::Unknown,
                    protocol: None,
                    capabilities: Vec::new(),
                    missing_required: Vec::new(),
                    detail: "handshake did not complete".into(),
                },
            )
        }
    };

    let ok = connectivity.status == CheckState::Ok
        && auth.status == CheckState::Ok
        && capabilities.status == CheckState::Ok;

    ProfileCheckReport {
        ok,
        profile: holon_config::LOCAL_PROFILE_NAME.to_string(),
        target: target_label,
        connectivity,
        auth_discovery,
        auth,
        capabilities,
    }
}

fn evaluate_handshake_capabilities(dto: &HandshakeResponseDto) -> CapabilitiesCheck {
    if !dto.ok || dto.protocol.name != "holon-control" || dto.protocol.version == 0 {
        return CapabilitiesCheck {
            status: CheckState::Failed,
            protocol: Some(format!("{} v{}", dto.protocol.name, dto.protocol.version)),
            capabilities: dto.capabilities.clone(),
            missing_required: Vec::new(),
            detail: format!(
                "unsupported handshake protocol {} v{}",
                dto.protocol.name, dto.protocol.version
            ),
        };
    }
    let missing_required: Vec<String> = REQUIRED_REMOTE_CAPABILITIES
        .iter()
        .filter(|required| !dto.capabilities.iter().any(|cap| cap == **required))
        .map(|required| (*required).to_string())
        .collect();
    if !missing_required.is_empty() {
        return CapabilitiesCheck {
            status: CheckState::Failed,
            protocol: Some(format!("{} v{}", dto.protocol.name, dto.protocol.version)),
            capabilities: dto.capabilities.clone(),
            missing_required: missing_required.clone(),
            detail: format!(
                "missing required capabilities: {}",
                missing_required.join(", ")
            ),
        };
    }
    CapabilitiesCheck {
        status: CheckState::Ok,
        protocol: Some(format!("{} v{}", dto.protocol.name, dto.protocol.version)),
        capabilities: dto.capabilities.clone(),
        missing_required: Vec::new(),
        detail: format!(
            "protocol {} v{} with {} advertised capabilities",
            dto.protocol.name,
            dto.protocol.version,
            dto.capabilities.len()
        ),
    }
}

/// Query real server-side identity (`whoami`) for a remote profile.
/// Enforces transport security and auth discovery policy before sending credentials.
pub async fn fetch_remote_whoami(
    profile_name: &str,
    origin: &NormalizedOrigin,
    lan_http_confirmed: bool,
    credential: &ProfileCredentialInput,
    resolver: &dyn HostResolver,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
) -> Result<WhoamiReport> {
    let target = evaluate_origin_transport(origin, resolver).await?;
    enforce_lan_http_confirmation(&target, lan_http_confirmed)?;

    let discovery = discover_auth_method(&target, policy, caller_agent_id).await?;
    validate_credential_against_discovery(&discovery, credential, origin)?;

    // First verify admission via `/api/handshake` so unauthenticated probes on token-required
    // local-mode servers fail cleanly with 401 instead of relying on `/api/auth/session/me`.
    let (hs_status, hs_body) = send_validated_request(
        &target,
        policy,
        reqwest::Method::GET,
        "/api/handshake",
        credential.bearer_secret(),
        caller_agent_id,
        None,
    )
    .await?;
    let _ = decode_or_error(hs_status, hs_body, "/api/handshake")?;

    let (me_status, me_body) = send_validated_request(
        &target,
        policy,
        reqwest::Method::GET,
        "/api/auth/session/me",
        credential.bearer_secret(),
        caller_agent_id,
        None,
    )
    .await?;
    if me_status == 404 {
        bail!(
            "remote server {} does not expose /api/auth/session/me; cannot confirm server identity",
            origin
        );
    }
    let bytes = decode_or_error(me_status, me_body, "/api/auth/session/me")?;
    let me: CurrentUserResponse = serde_json::from_slice(&bytes).map_err(|_| {
        anyhow!(
            "remote server {} returned invalid /api/auth/session/me JSON",
            origin
        )
    })?;

    Ok(WhoamiReport {
        ok: me.ok,
        profile: profile_name.to_string(),
        target: origin.canonical.clone(),
        user_id: me.user_id,
        display_name: me.display_name,
        auth_method: me.auth_method,
        credential_source: credential.source_label().to_string(),
        caller_agent_id: caller_agent_id.map(ToOwned::to_owned),
    })
}

/// Revoke a remote profile's Holon Session on the server and always clear the local copy.
/// Never touches shared `credentials.json` or other profiles.
pub async fn logout_remote_session(
    profile_name: &str,
    origin: &NormalizedOrigin,
    profile_instance_id: &str,
    lan_http_confirmed: bool,
    store: &ProfileSessionStore,
    resolver: &dyn HostResolver,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
) -> Result<LogoutReport> {
    let key = SessionLookupKey {
        profile: profile_name.to_string(),
        origin: origin.canonical.clone(),
        profile_instance_id: profile_instance_id.to_string(),
    };
    let existing = store.load_matching(&key)?;
    let Some(session) = existing else {
        return Ok(LogoutReport {
            ok: true,
            profile: profile_name.to_string(),
            target: origin.canonical.clone(),
            remote_revoke: LogoutStepReport {
                status: LogoutStepState::Skipped,
                detail: "no local session exists for this profile".into(),
            },
            local_clear: LogoutStepReport {
                status: LogoutStepState::AlreadyAbsent,
                detail: "no local session to remove".into(),
            },
            warning: None,
        });
    };

    // 1. Attempt remote revocation via `POST /api/auth/session/logout`.
    let remote_revoke = match evaluate_origin_transport(origin, resolver).await {
        Ok(target) => match enforce_lan_http_confirmation(&target, lan_http_confirmed) {
            Ok(()) => match send_validated_request(
                &target,
                policy,
                reqwest::Method::POST,
                "/api/auth/session/logout",
                Some(session.credential.as_str()),
                caller_agent_id,
                None,
            )
            .await
            {
                Ok((status, _)) if (200..300).contains(&status) => LogoutStepReport {
                    status: LogoutStepState::Ok,
                    detail: format!("remote session revoked (HTTP {status})"),
                },
                Ok((status, body)) => {
                    let msg = extract_safe_error_message(&body, "remote revocation rejected");
                    LogoutStepReport {
                        status: LogoutStepState::Failed,
                        detail: format!("remote revoke returned HTTP {status}: {msg}"),
                    }
                }
                Err(error) => LogoutStepReport {
                    status: LogoutStepState::Failed,
                    detail: format!("remote revoke request failed: {error}"),
                },
            },
            Err(error) => LogoutStepReport {
                status: LogoutStepState::Failed,
                detail: format!("remote revoke skipped due to transport policy: {error}"),
            },
        },
        Err(error) => LogoutStepReport {
            status: LogoutStepState::Failed,
            detail: format!("remote revoke skipped due to transport security: {error}"),
        },
    };

    // 2. ALWAYS clear local session copy even if remote revocation failed.
    let local_clear = match store.delete(profile_name, &origin.canonical) {
        Ok(true) => LogoutStepReport {
            status: LogoutStepState::Ok,
            detail: format!(
                "cleared local session for profile {:?} from {} store",
                profile_name,
                store.backend_name()
            ),
        },
        Ok(false) => LogoutStepReport {
            status: LogoutStepState::AlreadyAbsent,
            detail: "local session entry was already absent".into(),
        },
        Err(error) => {
            return Err(anyhow!(
                "failed to clear local session for profile {:?}: {error}",
                profile_name
            ));
        }
    };

    let warning = if remote_revoke.status == LogoutStepState::Failed {
        Some(format!(
            "remote session revocation failed ({}); local session was still cleared",
            remote_revoke.detail
        ))
    } else {
        None
    };

    Ok(LogoutReport {
        ok: true,
        profile: profile_name.to_string(),
        target: origin.canonical.clone(),
        remote_revoke,
        local_clear,
        warning,
    })
}

/// Parameters required to construct a profile-bound `LocalClient`.
#[derive(Clone)]
pub struct RemoteProfileClientConfig {
    pub profile_name: String,
    pub origin: NormalizedOrigin,
    pub lan_http_confirmed: bool,
    pub auth: RemoteProfileAuthConfig,
    pub resolver: Arc<dyn HostResolver>,
    pub network: TuiNetworkPolicy,
}

impl RemoteProfileClientConfig {
    pub fn with_default_network(
        profile_name: String,
        origin: NormalizedOrigin,
        lan_http_confirmed: bool,
        auth: RemoteProfileAuthConfig,
        resolver: Arc<dyn HostResolver>,
    ) -> Self {
        Self {
            profile_name,
            origin,
            lan_http_confirmed,
            auth,
            resolver,
            network: TUI_REMOTE_NETWORK_POLICY,
        }
    }
}

#[derive(Clone)]
pub enum RemoteProfileAuthConfig {
    Anonymous,
    StaticToken(String),
    Session {
        home_dir: PathBuf,
        mode: SessionStoreBackendMode,
        store: Option<ProfileSessionStore>,
        key: SessionLookupKey,
        credential: String,
    },
}

impl fmt::Debug for RemoteProfileAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Anonymous => f.write_str("Anonymous"),
            Self::StaticToken(_) => f.write_str("StaticToken([REDACTED])"),
            Self::Session { key, mode, .. } => f
                .debug_struct("Session")
                .field("mode", mode)
                .field("key", key)
                .field("credential", &"[REDACTED]")
                .finish(),
        }
    }
}

#[cfg(test)]
mod tests;
