use super::*;
use axum::extract::RawQuery;
use std::collections::{HashMap, HashSet};
use url::Url;

mod device;
pub(crate) use device::DeviceLoginStore;
pub use device::{
    cancel_device_login, decide_device_login, lookup_device_login, poll_device_login,
    start_device_login, DeviceLoginCancelRequest, DeviceLoginCancelResponse, DeviceLoginDecision,
    DeviceLoginDecisionRequest, DeviceLoginDecisionResponse, DeviceLoginLookupRequest,
    DeviceLoginLookupResponse, DeviceLoginPollPendingResponse, DeviceLoginPollRequest,
    DeviceLoginStartRequest, DeviceLoginStartResponse,
};

const PAIRING_TTL: chrono::Duration = chrono::Duration::minutes(2);
const MAX_PAIRING_TICKETS: usize = 128;
const ANDROID_OIDC_REDIRECT_URI: &str = "run.holon.android://oidc/callback";
const IOS_OIDC_REDIRECT_URI: &str = "run.holon.ios://oidc/callback";
const FIXED_DEVICE_RETURN_PATH: &str = "/device";

#[derive(Debug, Deserialize)]
pub struct OidcStartQuery {
    pub return_to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedNativeOidcStart {
    client: NativeOidcClientKind,
    redirect_uri: String,
    state: String,
    code_challenge: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeOidcClientKind {
    Android,
    Ios,
    Cli(u16),
}

fn parse_cli_callback_port(raw: &str) -> Result<u16, (StatusCode, Json<Value>)> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(bad_request(
            "callback_port must be a valid non-zero decimal TCP port",
        ));
    }
    let port: u16 = raw
        .parse()
        .map_err(|_| bad_request("callback_port must be a valid non-zero decimal TCP port"))?;
    if port == 0 {
        return Err(bad_request(
            "callback_port must be a valid non-zero decimal TCP port",
        ));
    }
    Ok(port)
}

fn parse_native_oidc_start_query(
    raw_query: Option<&str>,
) -> Result<ParsedNativeOidcStart, (StatusCode, Json<Value>)> {
    let mut seen_keys = HashSet::new();
    let mut client: Option<String> = None;
    let mut callback_port: Option<String> = None;
    let mut state: Option<String> = None;
    let mut code_challenge: Option<String> = None;
    let mut code_challenge_method: Option<String> = None;

    for (key, value) in url::form_urlencoded::parse(raw_query.unwrap_or("").as_bytes()) {
        let key = key.into_owned();
        if !seen_keys.insert(key.clone()) {
            return Err(bad_request(format!(
                "duplicate query parameter `{key}` is not allowed"
            )));
        }
        let value = value.into_owned();
        match key.as_str() {
            "client" => client = Some(value),
            "callback_port" => callback_port = Some(value),
            "state" => state = Some(value),
            "code_challenge" => code_challenge = Some(value),
            "code_challenge_method" => code_challenge_method = Some(value),
            _ => {
                return Err(bad_request(
                    "custom callback URLs or unsupported query parameters are not allowed",
                ));
            }
        }
    }

    let (client_kind, redirect_uri) = match client.as_deref() {
        None | Some("android") => {
            if callback_port.is_some() {
                return Err(bad_request(
                    "mobile native OIDC clients cannot override callback with callback_port",
                ));
            }
            validate_native_pkce_method(code_challenge_method.as_deref())?;
            (
                NativeOidcClientKind::Android,
                ANDROID_OIDC_REDIRECT_URI.to_string(),
            )
        }
        Some("ios") => {
            if callback_port.is_some() {
                return Err(bad_request(
                    "mobile native OIDC clients cannot override callback with callback_port",
                ));
            }
            validate_native_pkce_method(code_challenge_method.as_deref())?;
            (NativeOidcClientKind::Ios, IOS_OIDC_REDIRECT_URI.to_string())
        }
        Some("cli") => {
            let port_raw = callback_port
                .as_deref()
                .ok_or_else(|| bad_request("CLI native OIDC login requires callback_port"))?;
            let port = parse_cli_callback_port(port_raw)?;
            if code_challenge_method.as_deref() != Some("S256") {
                return Err(bad_request(
                    "CLI native OIDC login requires code_challenge_method=S256",
                ));
            }
            (
                NativeOidcClientKind::Cli(port),
                format!("http://127.0.0.1:{port}/oidc/callback"),
            )
        }
        Some(_) => return Err(bad_request("unsupported native OIDC client")),
    };

    let challenge = code_challenge
        .filter(|value| {
            value.len() == 43
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
        .ok_or_else(|| {
            bad_request("native login requires an S256 code_challenge; update the app")
        })?;
    let app_state = state
        .filter(|value| {
            !value.is_empty() && value.len() <= 128 && !value.chars().any(|ch| ch.is_control())
        })
        .ok_or_else(|| bad_request("native login requires state"))?;

    Ok(ParsedNativeOidcStart {
        client: client_kind,
        redirect_uri,
        state: app_state,
        code_challenge: challenge,
    })
}

fn oauth_device_login_config(
    provider: &str,
    auth: Option<&crate::config::ProviderAuthConfig>,
) -> anyhow::Result<(holon_provider::auth::OAuthProviderConfig, String)> {
    let config = holon_provider::auth::resolve_oauth_provider_config(
        provider,
        auth.and_then(|auth| auth.client_id.as_deref()),
    )?
    .ok_or_else(|| anyhow::anyhow!("provider {provider} does not support OAuth device login"))?;
    let profile = auth
        .and_then(|auth| auth.profile.clone())
        .unwrap_or_else(|| config.profile_name.to_string());
    Ok((config, profile))
}

#[cfg(test)]
mod oauth_device_login_tests;

fn validate_native_pkce_method(method: Option<&str>) -> Result<(), (StatusCode, Json<Value>)> {
    if method.is_some_and(|method| method != "S256") {
        return Err(bad_request("native login only supports S256"));
    }
    Ok(())
}

#[cfg(test)]
mod native_oidc_tests;

#[derive(Default)]
pub(crate) struct PairingTickets {
    // Only digests are kept in memory; a restart invalidates outstanding tickets.
    expires: HashMap<String, chrono::DateTime<Utc>>,
}

fn oidc_state_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value.split(';').find_map(|part| {
                let (name, value) = part.trim().split_once('=')?;
                (name == "holon_oidc_state").then_some(value)
            })
        })
}

fn issue_local_session(
    state: &AppState,
    auth_method: &str,
    now: chrono::DateTime<Utc>,
) -> Result<crate::oidc::IssuedSession, (StatusCode, Json<Value>)> {
    let user_id = "local-static-token";
    state
        .host
        .runtime_db()
        .authentication()
        .upsert_user(&crate::authentication::AuthUserRecord {
            user_id: user_id.to_string(),
            issuer: "local".to_string(),
            subject: "static-token".to_string(),
            display_name: Some("Local token user".to_string()),
            email: None,
            created_at: now,
            updated_at: now,
            disabled_at: None,
        })
        .map_err(error_response)?;
    crate::oidc::issue_session(
        state.host.runtime_db(),
        &state.host.config().auth,
        user_id,
        auth_method,
        now,
    )
    .map_err(error_response)
}

impl PairingTickets {
    fn issue(&mut self, now: chrono::DateTime<Utc>) -> Option<(String, chrono::DateTime<Utc>)> {
        self.expires.retain(|_, expiry| *expiry > now);
        if self.expires.len() >= MAX_PAIRING_TICKETS {
            return None;
        }
        let ticket = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let expires_at = now + PAIRING_TTL;
        self.expires
            .insert(crate::authentication::digest_secret(&ticket), expires_at);
        Some((ticket, expires_at))
    }

    fn consume(&mut self, ticket: &str, now: chrono::DateTime<Utc>) -> bool {
        self.expires
            .remove(&crate::authentication::digest_secret(ticket))
            .is_some_and(|expiry| expiry > now)
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PairingRedeemRequest {
    ticket: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PairingIssueResponse {
    ticket: String,
    expires_at: chrono::DateTime<Utc>,
}

pub async fn issue_pairing_ticket(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    if state.host.config().auth.mode != crate::authentication::AuthenticationMode::Local {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error": "pairing requires local authentication"})),
        ));
    }
    let has_valid_token = state
        .host
        .config()
        .control_token
        .as_deref()
        .is_some_and(|expected| {
            headers
                .get(AUTHORIZATION)
                .and_then(|header| header.to_str().ok())
                .and_then(|header| header.strip_prefix("Bearer "))
                == Some(expected)
        });
    if !state.uses_trusted_local_admission() && !has_valid_token {
        match authenticate_session(&headers, &state) {
            Ok(_) => {}
            Err(AuthenticationError::Rejected(_)) => {
                return Err(auth_required("authentication required"));
            }
            Err(error @ AuthenticationError::Infrastructure(_)) => {
                return Err(authentication_error_response(error));
            }
        }
    }
    let (ticket, expires_at) = state
        .pairing_tickets
        .lock()
        .map_err(|_| error_response(anyhow!("pairing ticket store unavailable")))?
        .issue(Utc::now())
        .ok_or_else(|| {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error": "too many active pairing tickets"})),
            )
        })?;
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(PairingIssueResponse { ticket, expires_at }),
    ))
}

async fn redeem_ticket(
    state: &AppState,
    ticket: &str,
) -> Result<crate::oidc::IssuedSession, (StatusCode, Json<Value>)> {
    if state.host.config().auth.mode != crate::authentication::AuthenticationMode::Local {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error": "pairing requires local authentication"})),
        ));
    }
    if ticket.len() != 64 || !ticket.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(auth_required("invalid or expired pairing ticket"));
    }
    let consumed = state
        .pairing_tickets
        .lock()
        .map_err(|_| error_response(anyhow!("pairing ticket store unavailable")))?
        .consume(ticket, Utc::now());
    if !consumed {
        return Err(auth_required("invalid or expired pairing ticket"));
    }
    let session = issue_local_session(state, "pairing_ticket", Utc::now())?;
    Ok(session)
}

pub async fn redeem_pairing_ticket(
    State(state): State<Arc<AppState>>,
    ApiJson(request): ApiJson<PairingRedeemRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let session = redeem_ticket(&state, &request.ticket).await?;
    let cookie = session_cookie(&state, &session.credential);
    Ok((
        [
            (
                SET_COOKIE,
                HeaderValue::from_str(&cookie).map_err(|error| error_response(anyhow!(error)))?,
            ),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        Json(SessionResponse {
            ok: true,
            expires_at: session.record.expires_at,
            user_id: session.record.user_id,
        }),
    ))
}

pub async fn redeem_pairing_ticket_native(
    State(state): State<Arc<AppState>>,
    ApiJson(request): ApiJson<PairingRedeemRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let session = redeem_ticket(&state, &request.ticket).await?;
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(NativeSessionResponse {
            credential: session.credential,
            ok: true,
            expires_at: session.record.expires_at,
            user_id: session.record.user_id,
        }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct OidcCallbackQuery {
    pub state: String,
    pub code: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SessionExchangeRequest {
    pub credential: String,
    #[serde(default)]
    pub native_verifier: Option<String>,
    #[serde(default)]
    pub client: Option<String>,
    #[serde(default)]
    pub callback_port: Option<u16>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SessionResponse {
    ok: bool,
    expires_at: Option<chrono::DateTime<Utc>>,
    user_id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct NativeSessionResponse {
    pub(crate) credential: String,
    pub(crate) ok: bool,
    pub(crate) expires_at: Option<chrono::DateTime<Utc>>,
    pub(crate) user_id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AuthMethodResponse {
    #[schemars(with = "String")]
    mode: crate::authentication::AuthenticationMode,
    native_oidc_loopback: bool,
    device_login: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CurrentUserResponse {
    ok: bool,
    user_id: String,
    display_name: Option<String>,
    auth_method: String,
}

pub async fn session_me(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let actor = control_actor(&headers, &state).map_err(authentication_error_response)?;
    let (user_id, display_name, auth_method) = match &actor {
        ControlActor::User {
            user_id,
            auth_method,
            ..
        } => (
            user_id.clone(),
            actor.display_name_or_fallback(),
            auth_method.clone(),
        ),
        ControlActor::LocalControl => ("control".to_string(), None, "local_control".to_string()),
    };
    Ok(Json(CurrentUserResponse {
        ok: true,
        user_id,
        display_name,
        auth_method,
    }))
}

pub async fn auth_method(State(state): State<Arc<AppState>>) -> Json<AuthMethodResponse> {
    let auth = &state.host.config().auth;
    let oidc_ready = auth.mode == crate::authentication::AuthenticationMode::Oidc
        && auth.oidc.as_ref().is_some_and(|oidc| {
            oidc.redirect_uri
                .as_deref()
                .is_some_and(|uri| !uri.trim().is_empty())
        });
    Json(AuthMethodResponse {
        mode: auth.mode,
        native_oidc_loopback: oidc_ready,
        device_login: oidc_ready,
    })
}

fn session_cookie(state: &AppState, credential: &str) -> String {
    let secure = state
        .host
        .config()
        .auth
        .oidc
        .as_ref()
        .and_then(|oidc| oidc.redirect_uri.as_deref())
        .and_then(|redirect_uri| Url::parse(redirect_uri).ok())
        .is_some_and(|redirect_uri| redirect_uri.scheme() == "https");
    let secure_attribute = if secure { "; Secure" } else { "" };
    format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax{}",
        SESSION_COOKIE_NAME, credential, secure_attribute
    )
}

pub async fn start_oidc_login(
    State(state): State<Arc<AppState>>,
    Query(query): Query<OidcStartQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let config = state.host.config().auth.clone();
    let client = crate::oidc::OidcClient::new(config).map_err(error_response)?;
    // Preserve only the fixed same-origin `/device` return target; ignore all other values.
    let fixed_return_target = (query.return_to.as_deref() == Some(FIXED_DEVICE_RETURN_PATH))
        .then(|| FIXED_DEVICE_RETURN_PATH.to_string());
    let login = client
        .begin_login_with_native_redirect(state.host.runtime_db(), Utc::now(), fixed_return_target)
        .await
        .map_err(error_response)?;
    let location = HeaderValue::from_str(&login.authorization_url)
        .map_err(|error| error_response(anyhow!("invalid OIDC authorization URL: {error}")))?;
    let state_cookie = HeaderValue::from_str(&format!(
        "holon_oidc_state={}; Path=/; HttpOnly; SameSite=Lax",
        login.state
    ))
    .map_err(|error| error_response(anyhow!("invalid OIDC state cookie: {error}")))?;
    Ok((
        StatusCode::FOUND,
        [(LOCATION, location), (SET_COOKIE, state_cookie)],
    ))
}

pub async fn start_native_oidc_login(
    State(state): State<Arc<AppState>>,
    RawQuery(raw_query): RawQuery,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let parsed = parse_native_oidc_start_query(raw_query.as_deref())?;
    if state.host.config().auth.mode != crate::authentication::AuthenticationMode::Oidc {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error": "native OIDC login requires OIDC authentication"})),
        ));
    }
    let config = state.host.config().auth.clone();
    let client = crate::oidc::OidcClient::new(config).map_err(error_response)?;
    let mut redirect =
        Url::parse(&parsed.redirect_uri).expect("validated native OIDC redirect URI must be valid");
    redirect
        .query_pairs_mut()
        .append_pair("state", &parsed.state)
        .append_pair("code_challenge", &parsed.code_challenge);
    let native_redirect_uri = redirect.to_string();
    let login = client
        .begin_login_with_native_redirect(
            state.host.runtime_db(),
            Utc::now(),
            Some(native_redirect_uri),
        )
        .await
        .map_err(error_response)?;
    let location = HeaderValue::from_str(&login.authorization_url)
        .map_err(|error| error_response(anyhow!("invalid OIDC authorization URL: {error}")))?;
    let state_cookie = HeaderValue::from_str(&format!(
        "holon_oidc_state={}; Path=/; HttpOnly; SameSite=Lax",
        login.state
    ))
    .map_err(|error| error_response(anyhow!("invalid OIDC state cookie: {error}")))?;
    Ok((
        StatusCode::FOUND,
        [(LOCATION, location), (SET_COOKIE, state_cookie)],
    ))
}

/// Maps `complete_login` failures to HTTP responses: deterministic,
/// client-caused rejections become 4xx; infrastructure faults stay 5xx.
fn oidc_callback_error_response(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    if let Some(invalid) = error.downcast_ref::<crate::oidc::InvalidOidcCallback>() {
        return bad_request(invalid.reason.clone());
    }
    error_response(error)
}

fn parse_validated_native_callback_scope(
    redirect: &Url,
    challenge: &str,
) -> Result<String, (StatusCode, Json<Value>)> {
    let base_without_query = {
        let mut copy = redirect.clone();
        copy.set_query(None);
        copy.set_fragment(None);
        copy.to_string()
    };
    if base_without_query == ANDROID_OIDC_REDIRECT_URI
        || base_without_query == IOS_OIDC_REDIRECT_URI
    {
        return Ok(format!("native-session:{challenge}"));
    }
    if redirect.scheme() == "http"
        && redirect.host_str() == Some("127.0.0.1")
        && redirect.path() == "/oidc/callback"
        && redirect.username().is_empty()
        && redirect.password().is_none()
    {
        if let Some(port) = redirect.port().filter(|port| *port > 0) {
            return Ok(crate::oidc::cli_native_ticket_scope(port, challenge));
        }
    }
    Err(bad_request("invalid native OIDC callback destination"))
}

pub async fn complete_oidc_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<OidcCallbackQuery>,
) -> Result<axum::http::Response<axum::body::Body>, (StatusCode, Json<Value>)> {
    let browser_state = oidc_state_cookie(&headers);
    if browser_state != Some(query.state.as_str()) {
        return Err(bad_request("OIDC login browser session does not match"));
    }
    let config = state.host.config().auth.clone();
    let client = crate::oidc::OidcClient::new(config).map_err(error_response)?;
    let completed = client
        .complete_login(
            state.host.runtime_db(),
            &query.state,
            &query.code,
            Utc::now(),
        )
        .await
        .map_err(oidc_callback_error_response)?;
    let web_return_location = if completed.native_redirect_uri.as_deref()
        == Some(FIXED_DEVICE_RETURN_PATH)
    {
        Some(FIXED_DEVICE_RETURN_PATH)
    } else if let Some(native_redirect_uri) = completed.native_redirect_uri {
        let mut redirect = Url::parse(&native_redirect_uri).map_err(|error| {
            error_response(anyhow!("invalid native OIDC redirect URL: {error}"))
        })?;
        let pairs: Vec<(String, String)> = redirect
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        let challenge = pairs
            .iter()
            .find(|(key, _)| key == "code_challenge")
            .map(|(_, value)| value.clone())
            .ok_or_else(|| bad_request("restart native login with the updated app"))?;
        let ticket_scope = parse_validated_native_callback_scope(&redirect, &challenge)?;
        let ticket = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let now = Utc::now();
        state
            .host
            .runtime_db()
            .authentication()
            .insert_bootstrap_credential(&crate::authentication::BootstrapCredentialRecord {
                credential_digest: crate::authentication::digest_secret(&ticket),
                user_id: Some(completed.session.record.user_id),
                scope: ticket_scope,
                created_at: now,
                expires_at: now + PAIRING_TTL,
                consumed_at: None,
                revoked_at: None,
            })
            .map_err(error_response)?;
        redirect.set_query(None);
        for (key, value) in pairs.iter().filter(|(key, _)| key != "code_challenge") {
            redirect.query_pairs_mut().append_pair(key, value);
        }
        redirect.query_pairs_mut().append_pair("ticket", &ticket);
        redirect
            .query_pairs_mut()
            .append_pair("code_challenge_method", "S256");
        let location = axum::http::HeaderValue::from_str(redirect.as_str())
            .map_err(|error| error_response(anyhow!("invalid native OIDC redirect: {error}")))?;
        let mut response = axum::http::Response::new(axum::body::Body::empty());
        *response.status_mut() = axum::http::StatusCode::FOUND;
        response
            .headers_mut()
            .insert(axum::http::header::LOCATION, location);
        response.headers_mut().insert(
            axum::http::header::SET_COOKIE,
            axum::http::HeaderValue::from_static(
                "holon_oidc_state=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax",
            ),
        );
        return Ok(response);
    } else {
        None
    };
    let session = completed.session;
    let cookie = session_cookie(&state, &session.credential);
    let mut response = axum::http::Response::new(axum::body::Body::empty());
    *response.status_mut() = axum::http::StatusCode::FOUND;
    response.headers_mut().insert(
        axum::http::header::LOCATION,
        axum::http::HeaderValue::from_static(web_return_location.unwrap_or("/")),
    );
    response.headers_mut().append(
        axum::http::header::SET_COOKIE,
        axum::http::HeaderValue::from_str(&cookie)
            .map_err(|error| error_response(anyhow!("invalid session cookie: {error}")))?,
    );
    response.headers_mut().append(
        axum::http::header::SET_COOKIE,
        axum::http::HeaderValue::from_static(
            "holon_oidc_state=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax",
        ),
    );
    Ok(response)
}

async fn exchange_session_credential(
    State(state): State<Arc<AppState>>,
    ApiJson(request): ApiJson<SessionExchangeRequest>,
) -> Result<crate::oidc::IssuedSession, (StatusCode, Json<Value>)> {
    if request.credential.trim().is_empty() {
        return Err(bad_request("credential must not be empty"));
    }
    let config = state.host.config();
    let now = Utc::now();
    match request.client.as_deref() {
        Some("cli") => {
            if config.auth.mode != crate::authentication::AuthenticationMode::Oidc {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(json!({"error": "CLI native exchange requires OIDC authentication"})),
                ));
            }
            let callback_port =
                request
                    .callback_port
                    .filter(|port| *port > 0)
                    .ok_or_else(|| {
                        bad_request("CLI native exchange requires a non-zero callback_port")
                    })?;
            let verifier = request
                .native_verifier
                .as_deref()
                .ok_or_else(|| bad_request("CLI native exchange requires native_verifier"))?;
            crate::oidc::exchange_cli_native_bootstrap(
                state.host.runtime_db(),
                &config.auth,
                &request.credential,
                callback_port,
                verifier,
                now,
            )
            .map_err(|_| auth_required("CLI native login ticket or proof is invalid or expired"))
        }
        None | Some("android") | Some("ios") => {
            if request.callback_port.is_some() {
                return Err(bad_request(
                    "callback_port is only supported for client=cli",
                ));
            }
            let session = if config.auth.mode == crate::authentication::AuthenticationMode::Local {
                let expected = config
                    .control_token
                    .as_deref()
                    .ok_or_else(|| bad_request("static token authentication is not configured"))?;
                if request.credential != expected {
                    return Err(auth_required("invalid static token"));
                }
                issue_local_session(&state, "static_token", now)?
            } else {
                crate::oidc::exchange_bootstrap_with_native_verifier(
                    state.host.runtime_db(),
                    &config.auth,
                    &request.credential,
                    request.native_verifier.as_deref(),
                    now,
                )
                .map_err(|_| {
                    auth_required(
                        "bootstrap credential or native login proof is invalid or expired",
                    )
                })?
            };
            Ok(session)
        }
        Some(_) => Err(bad_request("unsupported native OIDC client")),
    }
}

pub async fn exchange_session(
    State(state): State<Arc<AppState>>,
    ApiJson(request): ApiJson<SessionExchangeRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    if request.native_verifier.is_some()
        || request.client.is_some()
        || request.callback_port.is_some()
    {
        return Err(auth_required(
            "native login proof requires the native exchange endpoint",
        ));
    }
    let session = exchange_session_credential(State(state.clone()), ApiJson(request)).await?;
    let cookie = session_cookie(&state, &session.credential);
    Ok((
        StatusCode::OK,
        [(
            SET_COOKIE,
            HeaderValue::from_str(&cookie)
                .map_err(|error| error_response(anyhow!("invalid session cookie: {error}")))?,
        )],
        Json(SessionResponse {
            ok: true,
            expires_at: session.record.expires_at,
            user_id: session.record.user_id,
        }),
    ))
}

pub async fn exchange_session_native(
    State(state): State<Arc<AppState>>,
    ApiJson(request): ApiJson<SessionExchangeRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let session = exchange_session_credential(State(state), ApiJson(request)).await?;
    Ok((
        StatusCode::OK,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(NativeSessionResponse {
            credential: session.credential,
            ok: true,
            expires_at: session.record.expires_at,
            user_id: session.record.user_id,
        }),
    ))
}

pub async fn logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let session = authenticate_session(&headers, &state).map_err(authentication_error_response)?;
    state
        .host
        .runtime_db()
        .authentication()
        .revoke_session(&session.session_digest, Utc::now())
        .map_err(error_response)?;
    Ok((
        StatusCode::NO_CONTENT,
        [(
            SET_COOKIE,
            HeaderValue::from_static("holon_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"),
        )],
    ))
}

#[derive(Debug, Serialize)]
struct OAuthDeviceStartResponse {
    ok: bool,
    login_id: String,
    verification_url: String,
    user_code: String,
    interval: u64,
    expires_at: chrono::DateTime<Utc>,
    job: jobs::JobSnapshot,
}

pub async fn start_codex_device_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let app_config = state.host.config();
    let auth = app_config
        .providers
        .get(&crate::config::ProviderId::openai_codex())
        .map(|provider| &provider.auth);
    let (config, profile) =
        oauth_device_login_config(crate::config::ProviderId::OPENAI_CODEX, auth)
            .map_err(error_response)?;
    let device_code = holon_provider::auth::request_codex_device_code()
        .await
        .map_err(error_response)?;
    let job = jobs::create_oauth_device_login_job(state, config, profile, device_code.clone());
    Ok((
        StatusCode::ACCEPTED,
        Json(OAuthDeviceStartResponse {
            ok: true,
            login_id: job.id.clone(),
            verification_url: device_code.verification_url,
            user_code: device_code.user_code,
            interval: device_code.interval,
            expires_at: device_code.expires_at,
            job,
        }),
    ))
}

#[cfg(test)]
mod pairing_tests;

#[cfg(test)]
mod oidc_tests;

pub async fn start_oauth_device_login(
    State(state): State<Arc<AppState>>,
    Path(provider): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    // Use the same resolved default-endpoint auth as onboarding, including
    // the selected endpoint's override of provider-level configuration.
    let app_config = state.host.config();
    let auth = crate::config::ProviderId::parse(&provider)
        .ok()
        .and_then(|provider_id| app_config.providers.get(&provider_id))
        .map(|provider| &provider.auth);
    let (config, profile) = oauth_device_login_config(&provider, auth).map_err(error_response)?;
    let device_code = holon_provider::auth::request_oauth_device_code(&config)
        .await
        .map_err(error_response)?;
    let job = jobs::create_oauth_device_login_job(state, config, profile, device_code.clone());
    Ok((
        StatusCode::ACCEPTED,
        Json(OAuthDeviceStartResponse {
            ok: true,
            login_id: job.id.clone(),
            verification_url: device_code.verification_url,
            user_code: device_code.user_code,
            interval: device_code.interval,
            expires_at: device_code.expires_at,
            job,
        }),
    ))
}
