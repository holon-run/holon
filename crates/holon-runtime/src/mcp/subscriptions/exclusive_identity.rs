//! Host-side read-only upstream identity verification for exclusive Push
//! sources (`#5619`).
//!
//! Standard Push paths do NOT call `events/resolve`. Instead, before opening
//! any stream or acquiring an exclusive collector lease, Holon verifies the
//! actual upstream environment and principal directly using Holon's trusted
//! installation configuration and current-generation credentials from
//! `$HOLON_HOME/credentials.json`:
//! - Telegram: `POST <TELEGRAM_API_BASE>/bot<TOKEN>/getMe`, verifying
//!   `ok == true`, `is_bot == true`, and `result.id` matches the token prefix.
//! - Feishu / Lark: `POST <FEISHU_API_BASE>/open-apis/auth/v3/tenant_access_token/internal`
//!   followed by `GET <FEISHU_API_BASE>/open-apis/bot/v3/info`, verifying app
//!   credentials and `appId` without opening a WebSocket.
//!
//! Security invariants:
//! - Never trusts subscription arguments (`botUsername`, `openId`), connector
//!   aliases (`connector_id`), or command names as identity.
//! - Never reads ambient process environment variables for credentials.
//! - Never leaks tokens, app secrets, tenant tokens, or full Bot API URLs in
//!   errors, keys, or diagnostics.

use super::{
    exclusive_lease::ExclusivePushAdmissionPolicy,
    source_host::{self, ExclusiveHostKey},
};
use crate::mcp::{
    credentials::{build_connect_options_with_fingerprint, CredentialLock},
    McpHostError,
};
use holon_config::ConnectorInstanceConfigFile;
use holon_inbox::McpSubscriptionFailureKind;
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path, time::Duration};
use thiserror::Error;
use uxc_mcp::McpEndpoint;

const IDENTITY_VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_TELEGRAM_API_BASE: &str = "https://api.telegram.org";
const DEFAULT_FEISHU_API_BASE: &str = "https://open.feishu.cn/open-apis";

const FEISHU_AUTH_API_CODES: &[i64] = &[
    10003, 10014, 99991661, 99991663, 99991664, 99991668, 99991671, 99991677,
];
const FEISHU_PERMISSION_API_CODES: &[i64] = &[99991672, 99991679];

/// Known exclusive sources supported on the guarded standard Push path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusivePushSourceKind {
    Telegram,
    Feishu,
}

impl ExclusivePushSourceKind {
    pub const fn trusted_provider_id(self) -> &'static str {
        match self {
            Self::Telegram => "telegram-mcp",
            Self::Feishu => "feishu-mcp",
        }
    }

    pub const fn principal_kind(self) -> &'static str {
        match self {
            Self::Telegram => "telegram_bot",
            Self::Feishu => "feishu_app",
        }
    }

    pub const fn is_live_only(self) -> bool {
        matches!(self, Self::Feishu)
    }

    pub const fn recovery_mode_label(self) -> &'static str {
        match self {
            Self::Telegram => "offset",
            Self::Feishu => "live_only",
        }
    }

    pub const fn is_admitted(self, policy: ExclusivePushAdmissionPolicy) -> bool {
        match self {
            Self::Telegram => policy.allows_telegram(),
            Self::Feishu => policy.allows_feishu(),
        }
    }
}

/// Host-verified upstream identity for a known exclusive Push source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedExclusivePushIdentity {
    pub source: ExclusivePushSourceKind,
    pub trusted_provider_id: String,
    pub environment: String,
    pub principal_kind: String,
    pub principal_id: String,
    pub exclusive_host_key: ExclusiveHostKey,
    pub credential_revision: Option<String>,
}

/// Sanitized, secret-free errors from host-side exclusive identity verification.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExclusiveIdentityError {
    #[error("{0}")]
    AdmissionDisabled(&'static str),
    #[error("{0}")]
    InvalidConfiguration(&'static str),
    #[error("{0}")]
    CredentialsUnavailable(&'static str),
    #[error("{0}")]
    UpstreamUnavailable(&'static str),
    #[error("{0}")]
    IdentityMismatch(&'static str),
}

impl ExclusiveIdentityError {
    pub fn failure_kind(&self) -> McpSubscriptionFailureKind {
        match self {
            Self::AdmissionDisabled(_)
            | Self::InvalidConfiguration(_)
            | Self::IdentityMismatch(_) => McpSubscriptionFailureKind::InvalidConfiguration,
            Self::CredentialsUnavailable(_) => McpSubscriptionFailureKind::CredentialsUnavailable,
            Self::UpstreamUnavailable(_) => McpSubscriptionFailureKind::TemporaryNetworkFailure,
        }
    }

    pub fn into_host_error(self) -> McpHostError {
        match self {
            Self::AdmissionDisabled(msg) => McpHostError::UnsupportedCapability(msg.to_owned()),
            Self::InvalidConfiguration(msg) | Self::IdentityMismatch(msg) => {
                McpHostError::InvalidArguments(msg.to_owned())
            }
            Self::CredentialsUnavailable(msg) => McpHostError::GrantDenied(msg.to_owned()),
            Self::UpstreamUnavailable(msg) => McpHostError::SourceUnavailable(msg.to_owned()),
        }
    }
}

/// Classify whether `(trusted_provider_id, event_name)` belongs to a known
/// exclusive Push source, rejecting cross-provider mismatches and leaving
/// unknown sources out (`Ok(None)`).
pub fn classify_exclusive_push_source(
    trusted_provider_id: Option<&str>,
    event_name: &str,
) -> Result<Option<ExclusivePushSourceKind>, ExclusiveIdentityError> {
    let by_provider = match trusted_provider_id {
        Some("telegram-mcp") => Some(ExclusivePushSourceKind::Telegram),
        Some("feishu-mcp") => Some(ExclusivePushSourceKind::Feishu),
        _ => None,
    };
    let by_event = match event_name {
        "telegram.bot.updates" => Some(ExclusivePushSourceKind::Telegram),
        "feishu.chat.messages" | "feishu.mentions" => Some(ExclusivePushSourceKind::Feishu),
        _ => None,
    };
    match (by_provider, by_event) {
        (Some(p), Some(e)) if p != e => Err(ExclusiveIdentityError::IdentityMismatch(
            "exclusive event name does not match trusted connector provider",
        )),
        (Some(_), None) => Err(ExclusiveIdentityError::InvalidConfiguration(
            "known exclusive provider received an unrecognized event name",
        )),
        (Some(p), Some(_)) => Ok(Some(p)),
        // Never classify an installation as an exclusive Push source from an
        // untrusted event name alone when Holon's trusted installation config
        // does not identify `telegram-mcp` or `feishu-mcp`.
        (None, _) => Ok(None),
    }
}

/// Verify upstream environment and principal identity using Holon's trusted
/// installation config and current-generation credentials before opening any
/// exclusive Push stream.
pub(crate) async fn verify_exclusive_push_identity(
    home_dir: &Path,
    connector_id: &str,
    installation: &ConnectorInstanceConfigFile,
    credential_lock: CredentialLock,
    source: ExclusivePushSourceKind,
    policy: ExclusivePushAdmissionPolicy,
) -> Result<VerifiedExclusivePushIdentity, ExclusiveIdentityError> {
    if !source.is_admitted(policy) {
        return Err(ExclusiveIdentityError::AdmissionDisabled(
            "standard push admission is disabled for this exclusive source",
        ));
    }
    let (options, credential_revision) = build_connect_options_with_fingerprint(
        home_dir,
        connector_id,
        installation,
        credential_lock,
    )
    .await
    .map_err(|err| match err {
        McpHostError::Client(uxc_mcp::McpError::Authentication) => {
            ExclusiveIdentityError::CredentialsUnavailable(
                "exclusive source credentials are unavailable",
            )
        }
        _ => ExclusiveIdentityError::InvalidConfiguration(
            "exclusive source installation configuration is invalid",
        ),
    })?;

    let env_overrides = match &options.endpoint {
        McpEndpoint::Stdio { env_overrides, .. } => env_overrides,
        _ => {
            return Err(ExclusiveIdentityError::InvalidConfiguration(
                "exclusive push verification requires a stdio or MCP package installation",
            ));
        }
    };

    verify_exclusive_push_identity_from_env(source, env_overrides, credential_revision).await
}

/// Read-only upstream verification directly from trusted rendered `env_overrides`.
pub(crate) async fn verify_exclusive_push_identity_from_env(
    source: ExclusivePushSourceKind,
    env_overrides: &HashMap<String, String>,
    credential_revision: Option<String>,
) -> Result<VerifiedExclusivePushIdentity, ExclusiveIdentityError> {
    let http = reqwest::Client::builder()
        .timeout(IDENTITY_VERIFY_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| {
            ExclusiveIdentityError::InvalidConfiguration(
                "failed to initialize exclusive identity HTTP client",
            )
        })?;

    match source {
        ExclusivePushSourceKind::Telegram => {
            verify_telegram_identity(&http, env_overrides, credential_revision).await
        }
        ExclusivePushSourceKind::Feishu => {
            verify_feishu_identity(&http, env_overrides, credential_revision).await
        }
    }
}

async fn verify_telegram_identity(
    http: &reqwest::Client,
    env_overrides: &HashMap<String, String>,
    credential_revision: Option<String>,
) -> Result<VerifiedExclusivePushIdentity, ExclusiveIdentityError> {
    let token = env_overrides
        .get("TELEGRAM_BOT_TOKEN")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or(ExclusiveIdentityError::CredentialsUnavailable(
            "TELEGRAM_BOT_TOKEN is missing in trusted connector configuration",
        ))?;
    let token_bot_id = parse_telegram_bot_id(token).ok_or(
        ExclusiveIdentityError::CredentialsUnavailable("TELEGRAM_BOT_TOKEN format is invalid"),
    )?;
    let raw_base = env_overrides
        .get("TELEGRAM_API_BASE")
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_TELEGRAM_API_BASE);
    let (base_url, environment) = parse_telegram_api_base(raw_base)?;

    let endpoint = format!("{base_url}/bot{token}/getMe");
    let response = http
        .post(&endpoint)
        .json(&json!({}))
        .send()
        .await
        .map_err(|_| {
            ExclusiveIdentityError::UpstreamUnavailable(
                "Telegram getMe verification request failed",
            )
        })?;

    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(ExclusiveIdentityError::CredentialsUnavailable(
            "Telegram getMe rejected bot credentials",
        ));
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Err(ExclusiveIdentityError::UpstreamUnavailable(
            "Telegram getMe upstream temporarily unavailable",
        ));
    }
    if !status.is_success() {
        return Err(ExclusiveIdentityError::IdentityMismatch(
            "Telegram getMe failed to verify bot identity",
        ));
    }

    let body: Value = response.json().await.map_err(|_| {
        ExclusiveIdentityError::IdentityMismatch("Telegram getMe returned malformed JSON")
    })?;
    if body.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(ExclusiveIdentityError::IdentityMismatch(
            "Telegram getMe response was not ok",
        ));
    }
    let result = body.get("result").and_then(Value::as_object).ok_or(
        ExclusiveIdentityError::IdentityMismatch("Telegram getMe response omitted result object"),
    )?;
    if result.get("is_bot").and_then(Value::as_bool) != Some(true) {
        return Err(ExclusiveIdentityError::IdentityMismatch(
            "Telegram getMe principal is not a bot",
        ));
    }
    let verified_id = result
        .get("id")
        .and_then(Value::as_u64)
        .filter(|&id| id > 0)
        .ok_or(ExclusiveIdentityError::IdentityMismatch(
            "Telegram getMe returned an invalid bot id",
        ))?
        .to_string();
    if verified_id != token_bot_id {
        return Err(ExclusiveIdentityError::IdentityMismatch(
            "Telegram getMe bot id does not match configured bot token",
        ));
    }

    build_verified_identity(
        ExclusivePushSourceKind::Telegram,
        environment,
        verified_id,
        credential_revision,
    )
}

async fn verify_feishu_identity(
    http: &reqwest::Client,
    env_overrides: &HashMap<String, String>,
    credential_revision: Option<String>,
) -> Result<VerifiedExclusivePushIdentity, ExclusiveIdentityError> {
    if env_overrides
        .get("FEISHU_TENANT_ACCESS_TOKEN")
        .is_some_and(|v| !v.trim().is_empty())
    {
        return Err(ExclusiveIdentityError::CredentialsUnavailable(
            "Feishu live push requires app credentials, not FEISHU_TENANT_ACCESS_TOKEN",
        ));
    }
    let app_id = env_overrides
        .get("FEISHU_APP_ID")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or(ExclusiveIdentityError::CredentialsUnavailable(
            "FEISHU_APP_ID is missing in trusted connector configuration",
        ))?;
    let app_secret = env_overrides
        .get("FEISHU_APP_SECRET")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or(ExclusiveIdentityError::CredentialsUnavailable(
            "FEISHU_APP_SECRET is missing in trusted connector configuration",
        ))?;
    source_host::validate_identity_segment(app_id, "feishu.appId").map_err(|_| {
        ExclusiveIdentityError::InvalidConfiguration("FEISHU_APP_ID is not a valid principal id")
    })?;

    let raw_base = env_overrides
        .get("FEISHU_API_BASE")
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_FEISHU_API_BASE);
    let (origin, environment) = parse_feishu_api_base(raw_base)?;

    // Step 1: Exchange app_id + app_secret for tenant_access_token on the
    // configured Feishu/Lark environment.
    let token_url = format!("{origin}/open-apis/auth/v3/tenant_access_token/internal");
    let token_resp = http
        .post(&token_url)
        .json(&json!({
            "app_id": app_id,
            "app_secret": app_secret,
        }))
        .send()
        .await
        .map_err(|_| {
            ExclusiveIdentityError::UpstreamUnavailable(
                "Feishu tenant token verification request failed",
            )
        })?;
    let token_body = parse_feishu_json_response(token_resp, "tenant_access_token").await?;
    let tenant_token = token_body
        .get("tenant_access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ExclusiveIdentityError::CredentialsUnavailable(
            "Feishu tenant token response omitted tenant_access_token",
        ))?;

    // Step 2: Side-effect-free read-only `GET /open-apis/bot/v3/info` using
    // the freshly verified tenant token (never opens a WebSocket).
    let bot_info_url = format!("{origin}/open-apis/bot/v3/info");
    let info_resp = http
        .get(&bot_info_url)
        .bearer_auth(tenant_token)
        .send()
        .await
        .map_err(|_| {
            ExclusiveIdentityError::UpstreamUnavailable(
                "Feishu bot info verification request failed",
            )
        })?;
    let info_body = parse_feishu_json_response(info_resp, "bot/v3/info").await?;
    let bot_obj = info_body
        .get("bot")
        .or_else(|| info_body.get("data").and_then(|d| d.get("bot")))
        .and_then(Value::as_object)
        .ok_or(ExclusiveIdentityError::IdentityMismatch(
            "Feishu bot/v3/info response omitted bot identity",
        ))?;
    let bot_open_id = bot_obj
        .get("open_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ExclusiveIdentityError::IdentityMismatch(
            "Feishu bot/v3/info response omitted bot open_id",
        ))?;
    if source_host::validate_identity_segment(bot_open_id, "feishu.botOpenId").is_err() {
        return Err(ExclusiveIdentityError::IdentityMismatch(
            "Feishu bot/v3/info returned invalid bot open_id",
        ));
    }
    // Feishu's standard `/open-apis/bot/v3/info` schema returns `open_id` (while
    // `app_id` ownership is proven by the `tenant_access_token/internal` exchange
    // for `(app_id, app_secret)`). If an upstream response also includes `app_id`,
    // verify it matches `FEISHU_APP_ID`.
    if let Some(reported_app_id) = bot_obj
        .get("app_id")
        .and_then(Value::as_str)
        .or_else(|| info_body.get("app_id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if reported_app_id != app_id {
            return Err(ExclusiveIdentityError::IdentityMismatch(
                "Feishu bot/v3/info app_id does not match configured FEISHU_APP_ID",
            ));
        }
    }

    build_verified_identity(
        ExclusivePushSourceKind::Feishu,
        environment,
        app_id.to_owned(),
        credential_revision,
    )
}

async fn parse_feishu_json_response(
    response: reqwest::Response,
    op: &'static str,
) -> Result<Value, ExclusiveIdentityError> {
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(ExclusiveIdentityError::CredentialsUnavailable(
            "Feishu upstream rejected application credentials or permissions",
        ));
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Err(ExclusiveIdentityError::UpstreamUnavailable(
            "Feishu upstream temporarily unavailable",
        ));
    }
    let body: Value = response.json().await.map_err(|_| {
        ExclusiveIdentityError::IdentityMismatch("Feishu verification returned malformed JSON")
    })?;
    if let Some(code) = body.get("code").and_then(Value::as_i64) {
        if code != 0 {
            if FEISHU_AUTH_API_CODES.contains(&code) || FEISHU_PERMISSION_API_CODES.contains(&code)
            {
                return Err(ExclusiveIdentityError::CredentialsUnavailable(
                    "Feishu authentication or permission check failed",
                ));
            }
            let _ = op;
            return Err(ExclusiveIdentityError::IdentityMismatch(
                "Feishu verification returned non-zero error code",
            ));
        }
    } else if !status.is_success() {
        return Err(ExclusiveIdentityError::IdentityMismatch(
            "Feishu verification HTTP request failed",
        ));
    }
    if !status.is_success() {
        return Err(ExclusiveIdentityError::IdentityMismatch(
            "Feishu verification HTTP status was not successful",
        ));
    }
    Ok(body)
}

fn build_verified_identity(
    source: ExclusivePushSourceKind,
    environment: String,
    principal_id: String,
    credential_revision: Option<String>,
) -> Result<VerifiedExclusivePushIdentity, ExclusiveIdentityError> {
    let trusted_provider_id = source.trusted_provider_id().to_owned();
    let principal_kind = source.principal_kind().to_owned();
    let exclusive_host_key = ExclusiveHostKey::from_verified_parts(
        &trusted_provider_id,
        &environment,
        &principal_kind,
        &principal_id,
    )
    .map_err(|_| {
        ExclusiveIdentityError::IdentityMismatch(
            "verified exclusive identity failed key validation",
        )
    })?;

    Ok(VerifiedExclusivePushIdentity {
        source,
        trusted_provider_id,
        environment,
        principal_kind,
        principal_id,
        exclusive_host_key,
        credential_revision,
    })
}

pub(crate) fn parse_telegram_bot_id(token: &str) -> Option<&str> {
    let (prefix, suffix) = token.split_once(':')?;
    if prefix.is_empty()
        || prefix.starts_with('0')
        || !prefix.bytes().all(|b| b.is_ascii_digit())
        || suffix.is_empty()
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let id: u64 = prefix.parse().ok()?;
    (id > 0).then_some(prefix)
}

pub(crate) fn parse_telegram_api_base(
    raw: &str,
) -> Result<(String, String), ExclusiveIdentityError> {
    let parsed = url::Url::parse(raw).map_err(|_| {
        ExclusiveIdentityError::InvalidConfiguration("TELEGRAM_API_BASE is not a valid URL")
    })?;
    let host = parsed
        .host_str()
        .ok_or(ExclusiveIdentityError::InvalidConfiguration(
            "TELEGRAM_API_BASE is missing a host",
        ))?;
    let is_local_http =
        parsed.scheme() == "http" && matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    if (parsed.scheme() != "https" && !is_local_http)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ExclusiveIdentityError::InvalidConfiguration(
            "TELEGRAM_API_BASE must be an HTTPS URL (HTTP only allowed for loopback hosts) without credentials, query, or fragment",
        ));
    }
    let host_port = match parsed.port() {
        Some(port) => format!("{}:{port}", host.to_ascii_lowercase()),
        None => host.to_ascii_lowercase(),
    };
    let path = parsed.path().trim_end_matches('/');
    let scheme_prefix = if parsed.scheme() == "http" && parsed.port().is_none() {
        "http:"
    } else {
        ""
    };
    let environment = format!("{scheme_prefix}{host_port}{path}");
    source_host::validate_identity_segment(&environment, "telegram.environment").map_err(|_| {
        ExclusiveIdentityError::InvalidConfiguration(
            "TELEGRAM_API_BASE produced invalid environment",
        )
    })?;
    let base_url = parsed.as_str().trim_end_matches('/').to_owned();
    Ok((base_url, environment))
}

pub(crate) fn parse_feishu_api_base(raw: &str) -> Result<(String, String), ExclusiveIdentityError> {
    let parsed = url::Url::parse(raw).map_err(|_| {
        ExclusiveIdentityError::InvalidConfiguration("FEISHU_API_BASE is not a valid URL")
    })?;
    let host = parsed
        .host_str()
        .ok_or(ExclusiveIdentityError::InvalidConfiguration(
            "FEISHU_API_BASE is missing a host",
        ))?;
    let is_local_http =
        parsed.scheme() == "http" && matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    if (parsed.scheme() != "https" && !is_local_http)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "/" | "/open-apis" | "/open-apis/")
    {
        return Err(ExclusiveIdentityError::InvalidConfiguration(
            "FEISHU_API_BASE must be an HTTPS origin or /open-apis base (HTTP only for localhost)",
        ));
    }
    let host_port = match parsed.port() {
        Some(port) => format!("{}:{port}", host.to_ascii_lowercase()),
        None => host.to_ascii_lowercase(),
    };
    let scheme_prefix = if parsed.scheme() == "http" && parsed.port().is_none() {
        "http:"
    } else {
        ""
    };
    let environment = format!("{scheme_prefix}{host_port}");
    source_host::validate_identity_segment(&environment, "feishu.environment").map_err(|_| {
        ExclusiveIdentityError::InvalidConfiguration("FEISHU_API_BASE produced invalid environment")
    })?;
    let origin = parsed.origin().ascii_serialization();
    Ok((origin, environment))
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
