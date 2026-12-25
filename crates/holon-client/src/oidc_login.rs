//! CLI OIDC login protocol clients:
//! 1. Native OIDC loopback callback (`holon --profile <NAME> login`)
//! 2. Holon cross-device browser authorization (`holon --profile <NAME> login --device`)
//!
//! Both flows enforce capability discovery (`GET /api/auth/method`), transport
//! security, and secret hygiene, and return an independent revocable Holon
//! Session (`NativeSessionResponse`) for the shared profile session store.

use std::{collections::HashSet, fmt, future::Future, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use holon_config::NormalizedOrigin;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::Instant,
};
use url::Url;
use uuid::Uuid;

use crate::{
    profile_auth::{
        discover_auth_method_details, extract_safe_error_message, send_validated_request,
        AuthDiscoveryResult, AuthMethodDiscovery, CurrentUserResponse, NativeSessionResponse,
    },
    transport_security::{
        enforce_lan_http_confirmation, evaluate_origin_transport, HostResolver, ValidatedTarget,
    },
    TuiNetworkPolicy,
};

const MAX_LOOPBACK_REQUEST_BYTES: usize = 16 * 1024;
const LOOPBACK_CONNECTION_READ_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_SLOW_DOWN_INCREMENT_SECS: u64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliOidcLoginMode {
    NativeLoopback,
    Device,
}

/// Wrapper keeping private OIDC verifier, callback ticket, and device_code
/// redacted in `Debug` and `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Completed CLI OIDC login ready to persist into `ProfileSessionStore`.
#[derive(Debug, Clone)]
pub struct CompletedCliOidcLogin {
    pub session: NativeSessionResponse,
    pub display_name: Option<String>,
    pub auth_method: String,
}

/// Non-secret user prompt shown during `holon --profile <NAME> login --device`.
/// Never contains the private `device_code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceLoginPrompt {
    pub verification_uri: String,
    pub user_code: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Enforce that `GET /api/auth/method` explicitly reports `mode == "oidc"` and
/// `true` for the exact selected login capability. Never guesses by version,
/// switches modes, or falls back to local/pairing/token.
pub fn require_oidc_login_capability(
    discovery: &AuthMethodDiscovery,
    mode: CliOidcLoginMode,
    origin: &NormalizedOrigin,
) -> Result<()> {
    match &discovery.result {
        AuthDiscoveryResult::Local => {
            bail!(
                "server {} uses local authentication mode; OIDC login is unavailable \
                 (will not attempt pairing, static token exchange, or local fallback)",
                origin
            );
        }
        AuthDiscoveryResult::Missing => {
            bail!(
                "server {} does not expose /api/auth/method capability discovery (legacy node); \
                 selected OIDC login method is unavailable",
                origin
            );
        }
        AuthDiscoveryResult::Unknown(detail) => {
            bail!(
                "cannot determine server {} authentication mode ({detail}); \
                 selected OIDC login method is unavailable",
                origin
            );
        }
        AuthDiscoveryResult::Oidc => {}
    }

    match mode {
        CliOidcLoginMode::NativeLoopback => {
            if discovery.capabilities.native_oidc_loopback != Some(true) {
                bail!(
                    "native OIDC loopback login is unavailable on {} \
                     (server did not advertise native_oidc_loopback=true; \
                     will not automatically switch to another login method)",
                    origin
                );
            }
        }
        CliOidcLoginMode::Device => {
            if discovery.capabilities.device_login != Some(true) {
                bail!(
                    "cross-device CLI login is unavailable on {} \
                     (server did not advertise device_login=true; \
                     will not automatically switch to another login method)",
                    origin
                );
            }
        }
    }
    Ok(())
}

pub fn generate_pkce_secret() -> RedactedSecret {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    RedactedSecret::new(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn pkce_s256_challenge(verifier: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest.finalize())
}

pub fn build_cli_native_start_url(
    origin: &NormalizedOrigin,
    callback_port: u16,
    state: &str,
    code_challenge: &str,
) -> Result<String> {
    if callback_port == 0 {
        bail!("callback_port must be non-zero");
    }
    let mut url = Url::parse(&format!("{}/api/auth/oidc/native/start", origin.as_str()))
        .context("failed to build native OIDC start URL")?;
    url.query_pairs_mut()
        .append_pair("client", "cli")
        .append_pair("callback_port", &callback_port.to_string())
        .append_pair("state", state)
        .append_pair("code_challenge", code_challenge)
        .append_pair("code_challenge_method", "S256");
    Ok(url.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopbackCallbackDecision {
    Accepted { ticket: RedactedSecret },
    IgnoreNotFound,
    RejectBadRequest(&'static str),
}

/// Strictly validate an incoming HTTP/1.x request on the ephemeral loopback listener.
/// Checks method, exact `Host: 127.0.0.1:<port>`, exact path `/oidc/callback`,
/// non-duplicate query parameters, matching `state`, explicit `code_challenge_method=S256`,
/// and non-empty `ticket`. Never returns or logs the full callback URL or ticket.
pub fn validate_loopback_callback_request(
    raw_request: &[u8],
    expected_port: u16,
    expected_state: &str,
) -> LoopbackCallbackDecision {
    let Ok(text) = std::str::from_utf8(raw_request) else {
        return LoopbackCallbackDecision::RejectBadRequest("malformed callback request");
    };
    let Some(header_block) = text.split("\r\n\r\n").next() else {
        return LoopbackCallbackDecision::RejectBadRequest("incomplete HTTP request");
    };
    let mut lines = header_block.split("\r\n");
    let Some(request_line) = lines.next() else {
        return LoopbackCallbackDecision::RejectBadRequest("missing HTTP request line");
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return LoopbackCallbackDecision::RejectBadRequest("invalid HTTP request line");
    };
    if !version.starts_with("HTTP/1.") {
        return LoopbackCallbackDecision::RejectBadRequest("unsupported HTTP version");
    }
    if method != "GET" {
        return LoopbackCallbackDecision::RejectBadRequest("callback requires GET");
    }

    // Parse and verify single exact Host header (`127.0.0.1:<expected_port>`).
    let expected_host = format!("127.0.0.1:{expected_port}");
    let mut host_value: Option<&str> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return LoopbackCallbackDecision::RejectBadRequest("malformed HTTP header");
        };
        if name.trim().eq_ignore_ascii_case("host") {
            if host_value.is_some() {
                return LoopbackCallbackDecision::RejectBadRequest("duplicate Host header");
            }
            host_value = Some(value.trim());
        }
    }
    if host_value != Some(expected_host.as_str()) {
        return LoopbackCallbackDecision::RejectBadRequest("invalid callback Host header");
    }

    // Target must be origin-form (starting with `/`, never `//`, never absolute URI or fragment).
    if !target.starts_with('/') || target.starts_with("//") || target.contains('#') {
        return LoopbackCallbackDecision::RejectBadRequest("invalid callback request target");
    }
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };
    if path == "/favicon.ico" {
        return LoopbackCallbackDecision::IgnoreNotFound;
    }
    if path != "/oidc/callback" {
        return LoopbackCallbackDecision::RejectBadRequest("invalid callback path");
    }
    let Some(query) = query else {
        return LoopbackCallbackDecision::RejectBadRequest("callback missing query parameters");
    };

    let mut seen_keys = HashSet::new();
    let mut state: Option<String> = None;
    let mut ticket: Option<String> = None;
    let mut method_marker: Option<String> = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let key = key.into_owned();
        if !seen_keys.insert(key.clone()) {
            return LoopbackCallbackDecision::RejectBadRequest("duplicate callback parameter");
        }
        match key.as_str() {
            "state" => state = Some(value.into_owned()),
            "ticket" => ticket = Some(value.into_owned()),
            "code_challenge_method" => method_marker = Some(value.into_owned()),
            _ => {
                return LoopbackCallbackDecision::RejectBadRequest(
                    "unexpected callback query parameter",
                );
            }
        }
    }

    if state.as_deref() != Some(expected_state) {
        return LoopbackCallbackDecision::RejectBadRequest("callback state mismatch");
    }
    if method_marker.as_deref() != Some("S256") {
        return LoopbackCallbackDecision::RejectBadRequest(
            "callback missing code_challenge_method=S256",
        );
    }
    let Some(ticket) = ticket.filter(|value| !value.trim().is_empty()) else {
        return LoopbackCallbackDecision::RejectBadRequest("callback missing ticket");
    };

    LoopbackCallbackDecision::Accepted {
        ticket: RedactedSecret::new(ticket),
    }
}

/// Validate `verification_uri` returned by `POST /api/auth/device/start`:
/// must be exact same-origin as the selected profile and have path `/device`
/// with no query, fragment, or userinfo.
pub fn validate_device_verification_uri(
    raw: &str,
    expected_origin: &NormalizedOrigin,
) -> Result<String> {
    let parsed = Url::parse(raw.trim())
        .map_err(|_| anyhow!("server returned an invalid device verification_uri"))?;
    let expected = Url::parse(expected_origin.as_str()).context("profile origin is invalid")?;
    if parsed.scheme() != expected.scheme()
        || !parsed
            .host_str()
            .zip(expected.host_str())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        || parsed.port_or_known_default() != expected.port_or_known_default()
    {
        bail!(
            "server returned cross-origin verification_uri (expected same origin as {})",
            expected_origin
        );
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/device"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        bail!(
            "server returned unexpected verification_uri path or parameters (expected `/device`)"
        );
    }
    Ok(format!("{}/device", expected_origin.as_str()))
}

#[derive(Serialize)]
struct CliNativeSessionExchangeRequest<'a> {
    credential: &'a str,
    native_verifier: &'a str,
    client: &'static str,
    callback_port: u16,
}

async fn exchange_cli_native_ticket(
    target: &ValidatedTarget,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
    ticket: &RedactedSecret,
    native_verifier: &RedactedSecret,
    callback_port: u16,
) -> Result<NativeSessionResponse> {
    let payload = serde_json::to_vec(&CliNativeSessionExchangeRequest {
        credential: ticket.as_str(),
        native_verifier: native_verifier.as_str(),
        client: "cli",
        callback_port,
    })
    .context("failed to encode CLI native session exchange request")?;
    let (status, body) = send_validated_request(
        target,
        policy,
        reqwest::Method::POST,
        "/api/auth/session/exchange/native",
        None,
        caller_agent_id,
        Some(payload),
    )
    .await?;
    if !(200..300).contains(&status) {
        let detail = extract_safe_error_message(&body, "native session exchange failed");
        bail!(
            "native session exchange failed on {} (HTTP {}): {}",
            target.origin,
            status,
            detail
        );
    }
    let session: NativeSessionResponse = serde_json::from_slice(&body).map_err(|_| {
        anyhow!(
            "remote server {} returned an invalid native session response",
            target.origin
        )
    })?;
    if !session.ok || session.credential.trim().is_empty() {
        bail!(
            "remote server {} returned an incomplete native session response",
            target.origin
        );
    }
    Ok(session)
}

async fn verify_issued_session_identity(
    target: &ValidatedTarget,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
    session: &NativeSessionResponse,
    fallback_auth_method: &str,
) -> Result<(Option<String>, String)> {
    let (status, body) = send_validated_request(
        target,
        policy,
        reqwest::Method::GET,
        "/api/auth/session/me",
        Some(session.credential.as_str()),
        caller_agent_id,
        None,
    )
    .await?;
    if (200..300).contains(&status) {
        let me: CurrentUserResponse = serde_json::from_slice(&body).map_err(|_| {
            anyhow!(
                "remote server {} returned invalid /api/auth/session/me JSON",
                target.origin
            )
        })?;
        if me.user_id != session.user_id {
            bail!(
                "session identity mismatch on {}: /api/auth/session/me user_id did not match issued session",
                target.origin
            );
        }
        return Ok((me.display_name, me.auth_method));
    }
    if matches!(status, 401 | 403) {
        let detail = extract_safe_error_message(&body, "issued session was rejected");
        bail!(
            "newly issued session was rejected by {} (HTTP {}): {}",
            target.origin,
            status,
            detail
        );
    }
    Ok((None, fallback_auth_method.to_string()))
}

async fn write_http_response(stream: &mut tokio::net::TcpStream, status_line: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn read_loopback_http_headers(stream: &mut tokio::net::TcpStream) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let read_result = tokio::time::timeout(LOOPBACK_CONNECTION_READ_TIMEOUT, async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            if buf.len() + n > MAX_LOOPBACK_REQUEST_BYTES {
                bail!("loopback callback request headers exceeded limit");
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    match read_result {
        Ok(Ok(())) => Ok(buf),
        Ok(Err(err)) => Err(err),
        Err(_) => bail!("timed out reading loopback callback request"),
    }
}

/// Run the full CLI Native OIDC Loopback login flow against a remote Holon node.
pub async fn run_cli_native_loopback_login<F, C>(
    origin: &NormalizedOrigin,
    lan_http_confirmed: bool,
    resolver: &dyn HostResolver,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
    timeout: Duration,
    cancel: C,
    mut on_start_url: F,
) -> Result<CompletedCliOidcLogin>
where
    F: FnMut(&str) -> Result<()>,
    C: Future<Output = ()>,
{
    let target = evaluate_origin_transport(origin, resolver).await?;
    enforce_lan_http_confirmation(&target, lan_http_confirmed)?;

    let discovery = discover_auth_method_details(&target, policy, caller_agent_id).await?;
    require_oidc_login_capability(&discovery, CliOidcLoginMode::NativeLoopback, origin)?;

    // Exclusively bind an OS-assigned ephemeral loopback port on 127.0.0.1.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("failed to bind exclusive 127.0.0.1 loopback callback listener")?;
    let callback_port = listener
        .local_addr()
        .context("failed to inspect bound loopback listener port")?
        .port();

    let state = generate_pkce_secret();
    let native_verifier = generate_pkce_secret();
    let code_challenge = pkce_s256_challenge(native_verifier.as_str());
    let start_url =
        build_cli_native_start_url(origin, callback_port, state.as_str(), &code_challenge)?;

    on_start_url(&start_url)?;

    let deadline = Instant::now() + timeout;
    let ticket = {
        tokio::pin!(cancel);
        loop {
            let now = Instant::now();
            if now >= deadline {
                drop(listener);
                bail!(
                    "OIDC loopback login timed out after {} seconds waiting for callback",
                    timeout.as_secs()
                );
            }
            let remaining = deadline.saturating_duration_since(now);
            tokio::select! {
                _ = &mut cancel => {
                    drop(listener);
                    bail!("OIDC loopback login cancelled");
                }
                _ = tokio::time::sleep(remaining) => {
                    drop(listener);
                    bail!(
                        "OIDC loopback login timed out after {} seconds waiting for callback",
                        timeout.as_secs()
                    );
                }
                accepted = listener.accept() => {
                    let (mut stream, _) = match accepted {
                        Ok(pair) => pair,
                        Err(err) => {
                            drop(listener);
                            return Err(anyhow!("loopback callback listener failed: {err}"));
                        }
                    };
                    let raw = match read_loopback_http_headers(&mut stream).await {
                        Ok(raw) => raw,
                        Err(_) => {
                            write_http_response(
                                &mut stream,
                                "400 Bad Request",
                                "<!doctype html><html><body><h1>Invalid callback</h1></body></html>",
                            )
                            .await;
                            continue;
                        }
                    };
                    match validate_loopback_callback_request(&raw, callback_port, state.as_str()) {
                        LoopbackCallbackDecision::Accepted { ticket } => {
                            write_http_response(
                                &mut stream,
                                "200 OK",
                                "<!doctype html><html><body><h1>Holon CLI login complete</h1><p>You can close this window and return to your terminal.</p></body></html>",
                            )
                            .await;
                            // Release the loopback listener immediately upon valid callback.
                            drop(listener);
                            break ticket;
                        }
                        LoopbackCallbackDecision::IgnoreNotFound => {
                            write_http_response(
                                &mut stream,
                                "404 Not Found",
                                "<!doctype html><html><body>Not Found</body></html>",
                            )
                            .await;
                        }
                        LoopbackCallbackDecision::RejectBadRequest(reason) => {
                            write_http_response(
                                &mut stream,
                                "400 Bad Request",
                                &format!("<!doctype html><html><body><h1>Invalid callback</h1><p>{reason}</p></body></html>"),
                            )
                            .await;
                        }
                    }
                }
            }
        }
    };

    let session = exchange_cli_native_ticket(
        &target,
        policy,
        caller_agent_id,
        &ticket,
        &native_verifier,
        callback_port,
    )
    .await?;
    let (display_name, auth_method) = verify_issued_session_identity(
        &target,
        policy,
        caller_agent_id,
        &session,
        "oidc_native_cli",
    )
    .await?;

    Ok(CompletedCliOidcLogin {
        session,
        display_name,
        auth_method,
    })
}

#[derive(Serialize)]
struct DeviceStartRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    client_name: Option<&'a str>,
}

#[derive(Deserialize)]
struct DeviceStartResponseDto {
    verification_uri: String,
    user_code: String,
    device_code: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Serialize)]
struct DeviceCodeBody<'a> {
    device_code: &'a str,
}

#[derive(Deserialize)]
struct DeviceCancelResponseDto {
    #[serde(default)]
    cancelled: bool,
}

#[derive(Deserialize)]
struct DevicePollStatusDto {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    interval: Option<u64>,
    #[serde(default)]
    credential: Option<String>,
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

async fn send_device_cancel(
    target: &ValidatedTarget,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
    device_code: &RedactedSecret,
) -> Result<bool> {
    let payload = serde_json::to_vec(&DeviceCodeBody {
        device_code: device_code.as_str(),
    })
    .context("failed to encode device cancel request")?;
    let (status, body) = send_validated_request(
        target,
        policy,
        reqwest::Method::POST,
        "/api/auth/device/cancel",
        None,
        caller_agent_id,
        Some(payload),
    )
    .await?;
    if !(200..300).contains(&status) {
        let detail = extract_safe_error_message(&body, "device cancel request rejected");
        bail!("cancel endpoint returned HTTP {status}: {detail}");
    }
    let parsed: DeviceCancelResponseDto =
        serde_json::from_slice(&body).unwrap_or(DeviceCancelResponseDto { cancelled: false });
    Ok(parsed.cancelled)
}

/// Run the Holon cross-device browser authorization flow (`holon --profile <NAME> login --device`).
/// Never opens a browser, never binds a local port, and keeps `device_code` strictly in memory.
pub async fn run_cli_device_login<F, C>(
    origin: &NormalizedOrigin,
    lan_http_confirmed: bool,
    client_name: Option<&str>,
    resolver: &dyn HostResolver,
    policy: TuiNetworkPolicy,
    caller_agent_id: Option<&str>,
    poll_interval_override: Option<Duration>,
    cancel: C,
    mut on_prompt: F,
) -> Result<CompletedCliOidcLogin>
where
    F: FnMut(&DeviceLoginPrompt) -> Result<()>,
    C: Future<Output = ()>,
{
    let target = evaluate_origin_transport(origin, resolver).await?;
    enforce_lan_http_confirmation(&target, lan_http_confirmed)?;

    let discovery = discover_auth_method_details(&target, policy, caller_agent_id).await?;
    require_oidc_login_capability(&discovery, CliOidcLoginMode::Device, origin)?;

    let start_payload = serde_json::to_vec(&DeviceStartRequest { client_name })
        .context("failed to encode device login start request")?;
    let (start_status, start_body) = send_validated_request(
        &target,
        policy,
        reqwest::Method::POST,
        "/api/auth/device/start",
        None,
        caller_agent_id,
        Some(start_payload),
    )
    .await?;
    if !(200..300).contains(&start_status) {
        let detail = extract_safe_error_message(&start_body, "device login start failed");
        bail!(
            "device login start failed on {} (HTTP {}): {}",
            origin,
            start_status,
            detail
        );
    }

    let started: DeviceStartResponseDto = serde_json::from_slice(&start_body).map_err(|_| {
        anyhow!(
            "remote server {} returned an invalid device login start response",
            origin
        )
    })?;
    let device_code = RedactedSecret::new(started.device_code);
    if started.user_code.trim().is_empty()
        || device_code.as_str().trim().is_empty()
        || started.expires_in == 0
        || started.interval == 0
    {
        bail!(
            "remote server {} returned an incomplete device login start response",
            origin
        );
    }

    // Validate verification_uri before showing anything to the user.
    let verification_uri = match validate_device_verification_uri(&started.verification_uri, origin)
    {
        Ok(uri) => uri,
        Err(err) => {
            let _ = send_device_cancel(&target, policy, caller_agent_id, &device_code).await;
            return Err(err);
        }
    };

    let prompt = DeviceLoginPrompt {
        verification_uri,
        user_code: started.user_code,
        expires_in: started.expires_in,
        interval: started.interval,
    };
    on_prompt(&prompt)?;

    let mut current_interval_secs = started.interval.max(1);
    let deadline = Instant::now() + Duration::from_secs(started.expires_in);
    tokio::pin!(cancel);

    let session = loop {
        let wait_duration =
            poll_interval_override.unwrap_or_else(|| Duration::from_secs(current_interval_secs));
        let now = Instant::now();
        if now >= deadline {
            let cancel_note =
                match send_device_cancel(&target, policy, caller_agent_id, &device_code).await {
                    Ok(true) => "server authorization request was cancelled",
                    Ok(false) | Err(_) => {
                        "pending verification code will expire automatically on the server"
                    }
                };
            bail!(
                "device login timed out after {}s ({cancel_note})",
                started.expires_in
            );
        }
        let sleep_for = wait_duration.min(deadline.saturating_duration_since(now));

        tokio::select! {
            _ = &mut cancel => {
                match send_device_cancel(&target, policy, caller_agent_id, &device_code).await {
                    Ok(true) => bail!("device login cancelled; server authorization request revoked"),
                    Ok(false) => bail!("device login cancelled; no active pending request remained on the server"),
                    Err(_) => bail!(
                        "device login cancelled locally; could not reach server to revoke request \
                         (the pending verification code will expire automatically)"
                    ),
                }
            }
            _ = tokio::time::sleep(sleep_for) => {}
        }

        let poll_payload = serde_json::to_vec(&DeviceCodeBody {
            device_code: device_code.as_str(),
        })
        .context("failed to encode device poll request")?;
        let (poll_status, poll_body) = send_validated_request(
            &target,
            policy,
            reqwest::Method::POST,
            "/api/auth/device/poll",
            None,
            caller_agent_id,
            Some(poll_payload),
        )
        .await?;

        let parsed: DevicePollStatusDto = serde_json::from_slice(&poll_body).map_err(|_| {
            anyhow!(
                "remote server {} returned an invalid device poll response (HTTP {})",
                origin,
                poll_status
            )
        })?;

        if (200..300).contains(&poll_status) {
            if parsed.ok {
                let credential = parsed
                    .credential
                    .filter(|c| !c.trim().is_empty())
                    .ok_or_else(|| {
                        anyhow!("remote server {} returned an approved response without a session credential", origin)
                    })?;
                let user_id = parsed
                    .user_id
                    .filter(|u| !u.trim().is_empty())
                    .ok_or_else(|| {
                        anyhow!(
                            "remote server {} returned an approved response without user_id",
                            origin
                        )
                    })?;
                break NativeSessionResponse {
                    credential,
                    ok: true,
                    expires_at: parsed.expires_at,
                    user_id,
                };
            }
            match parsed.status.as_deref() {
                Some("pending") => {
                    if let Some(server_interval) = parsed.interval.filter(|v| *v > 0) {
                        current_interval_secs = current_interval_secs.max(server_interval);
                    }
                    continue;
                }
                Some("slow_down") => {
                    let server_floor = parsed
                        .interval
                        .filter(|v| *v > 0)
                        .unwrap_or(current_interval_secs + DEFAULT_SLOW_DOWN_INCREMENT_SECS);
                    current_interval_secs = (current_interval_secs
                        + DEFAULT_SLOW_DOWN_INCREMENT_SECS)
                        .max(server_floor);
                    continue;
                }
                other => {
                    bail!(
                        "device login stopped due to unexpected server status {:?}",
                        other
                    );
                }
            }
        }

        match parsed.status.as_deref() {
            Some("denied") => bail!("device login was denied in the browser"),
            Some("expired") => bail!("device login expired before completion"),
            Some("cancelled") => bail!("device login was cancelled"),
            Some("invalid") => {
                bail!("device login request is invalid, expired, or already consumed")
            }
            _ => {
                let detail = parsed
                    .error
                    .filter(|msg| !msg.trim().is_empty())
                    .unwrap_or_else(|| {
                        extract_safe_error_message(&poll_body, "device login failed")
                    });
                bail!(
                    "device login failed on {} (HTTP {}): {}",
                    origin,
                    poll_status,
                    detail
                );
            }
        }
    };

    let (display_name, auth_method) =
        verify_issued_session_identity(&target, policy, caller_agent_id, &session, "oidc_device")
            .await?;

    Ok(CompletedCliOidcLogin {
        session,
        display_name,
        auth_method,
    })
}

#[cfg(test)]
mod tests;
