use super::*;
use std::collections::HashMap;
use url::Url;

const PAIRING_TTL: chrono::Duration = chrono::Duration::minutes(2);
const MAX_PAIRING_TICKETS: usize = 128;
const ANDROID_OIDC_REDIRECT_URI: &str = "run.holon.android://oidc/callback";
const IOS_OIDC_REDIRECT_URI: &str = "run.holon.ios://oidc/callback";

#[derive(Debug, Deserialize)]
pub struct NativeOidcStartQuery {
    pub client: Option<String>,
    pub state: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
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
mod oauth_device_login_tests {
    use super::*;

    #[test]
    fn oauth_device_login_config_resolves_profiles_and_rejects_unsupported_providers() {
        for (case, provider, profile, client_id, expected_client_id, expected_profile) in [
            (
                "copilot_custom",
                "github-copilot",
                Some("copilot-work"),
                Some("own-oauth-app"),
                Some("own-oauth-app"),
                Some("copilot-work"),
            ),
            (
                "copilot_client_only",
                "github-copilot",
                None,
                Some("own-oauth-app"),
                Some("own-oauth-app"),
                None,
            ),
            (
                "copilot_default",
                "github-copilot",
                None,
                None,
                None,
                Some("github-copilot"),
            ),
            (
                "codex_custom",
                "openai-codex",
                Some("codex-work"),
                None,
                None,
                Some("codex-work"),
            ),
            ("codex_default", "openai-codex", None, None, None, None),
        ] {
            let auth = (profile.is_some() || client_id.is_some()).then(|| {
                crate::config::ProviderAuthConfig {
                    profile: profile.map(str::to_string),
                    client_id: client_id.map(str::to_string),
                    ..Default::default()
                }
            });
            let (config, resolved_profile) = oauth_device_login_config(provider, auth.as_ref())
                .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err}"));
            assert!(!config.client_id.is_empty(), "case={case}");
            if let Some(expected) = expected_client_id {
                assert_eq!(config.client_id, expected, "case={case}");
            }
            assert_eq!(
                resolved_profile,
                expected_profile.unwrap_or(config.profile_name),
                "case={case}"
            );
        }

        let err = oauth_device_login_config("anthropic", None)
            .expect_err("case=unsupported_provider: expected rejection");
        assert!(
            err.to_string()
                .contains("does not support OAuth device login"),
            "case=unsupported_provider: {err}"
        );
    }

    #[test]
    fn resolved_default_endpoint_auth_is_used_for_device_login() {
        for provider in ["github-copilot", "openai-codex"] {
            for root_override in [false, true] {
                let mut stored = crate::config::HolonConfigFile::default();
                crate::config::set_config_key(
                    &mut stored,
                    &format!("providers.{provider}.auth.client_id"),
                    "root-client",
                )
                .unwrap();
                let id = crate::config::ProviderId::parse(provider).unwrap();
                let configured = stored.providers.get_mut(&id).unwrap();
                if root_override {
                    configured.auth.profile = Some("root-profile".into());
                } else {
                    configured.auth.client_id = None;
                }
                let mut endpoint_auth = configured.auth.clone();
                endpoint_auth.client_id = Some("endpoint-client".into());
                endpoint_auth.profile = Some("endpoint-profile".into());
                configured.endpoints.insert(
                    crate::config::ProviderEndpointId::default_endpoint(),
                    crate::config::ProviderEndpointConfigFile {
                        auth: Some(endpoint_auth),
                        ..Default::default()
                    },
                );
                let registry = crate::config::resolve_provider_registry(
                    &stored,
                    &HashMap::new(),
                    &crate::config::CredentialStoreFile::default(),
                )
                .unwrap();
                let (config, profile) =
                    oauth_device_login_config(provider, Some(&registry[&id].auth)).unwrap();
                assert_eq!(profile, "endpoint-profile");
                if provider == "github-copilot" {
                    assert_eq!(config.client_id, "endpoint-client");
                }
            }
        }
    }
}

fn validate_native_pkce_method(method: Option<&str>) -> Result<(), (StatusCode, Json<Value>)> {
    if method.is_some_and(|method| method != "S256") {
        return Err(bad_request("native login only supports S256"));
    }
    Ok(())
}

#[cfg(test)]
mod native_oidc_tests {
    use super::*;

    #[test]
    fn native_oidc_clients_use_only_fixed_callback_uris() {
        for (client, expected) in [
            (None, "run.holon.android://oidc/callback"),
            (Some("android"), "run.holon.android://oidc/callback"),
            (Some("ios"), "run.holon.ios://oidc/callback"),
        ] {
            assert_eq!(native_oidc_redirect_uri(client).unwrap(), expected);
        }
        for client in ["unknown", "", "IOS", "https://example.com/callback"] {
            assert_eq!(
                native_oidc_redirect_uri(Some(client)).unwrap_err().0,
                StatusCode::BAD_REQUEST
            );
        }
    }
}

fn native_oidc_redirect_uri(
    client: Option<&str>,
) -> Result<&'static str, (StatusCode, Json<Value>)> {
    match client {
        None | Some("android") => Ok(ANDROID_OIDC_REDIRECT_URI),
        Some("ios") => Ok(IOS_OIDC_REDIRECT_URI),
        Some(_) => Err(bad_request("unsupported native OIDC client")),
    }
}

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
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SessionResponse {
    ok: bool,
    expires_at: Option<chrono::DateTime<Utc>>,
    user_id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct NativeSessionResponse {
    credential: String,
    ok: bool,
    expires_at: Option<chrono::DateTime<Utc>>,
    user_id: String,
}

#[derive(Debug, Serialize)]
pub struct AuthMethodResponse {
    mode: crate::authentication::AuthenticationMode,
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
    Json(AuthMethodResponse {
        mode: state.host.config().auth.mode,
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
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let config = state.host.config().auth.clone();
    let client = crate::oidc::OidcClient::new(config).map_err(error_response)?;
    let login = client
        .begin_login(state.host.runtime_db(), Utc::now())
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
    Query(query): Query<NativeOidcStartQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let redirect_uri = native_oidc_redirect_uri(query.client.as_deref())?;
    validate_native_pkce_method(query.code_challenge_method.as_deref())?;
    let challenge = query
        .code_challenge
        .filter(|value| {
            value.len() == 43
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
        .ok_or_else(|| {
            bad_request("native login requires an S256 code_challenge; update the app")
        })?;
    let app_state = query
        .state
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .ok_or_else(|| bad_request("native login requires state"))?;
    let config = state.host.config().auth.clone();
    let client = crate::oidc::OidcClient::new(config).map_err(error_response)?;
    let mut redirect =
        Url::parse(redirect_uri).expect("static native OIDC redirect URI must be valid");
    redirect
        .query_pairs_mut()
        .append_pair("state", &app_state)
        .append_pair("code_challenge", &challenge);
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
    if let Some(native_redirect_uri) = completed.native_redirect_uri {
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
                scope: format!("native-session:{challenge}"),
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
    }
    let session = completed.session;
    let cookie = session_cookie(&state, &session.credential);
    let mut response = axum::http::Response::new(axum::body::Body::empty());
    *response.status_mut() = axum::http::StatusCode::FOUND;
    response.headers_mut().insert(
        axum::http::header::LOCATION,
        axum::http::HeaderValue::from_static("/"),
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
            auth_required("bootstrap credential or native login proof is invalid or expired")
        })?
    };
    Ok(session)
}

pub async fn exchange_session(
    State(state): State<Arc<AppState>>,
    ApiJson(request): ApiJson<SessionExchangeRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    if request.native_verifier.is_some() {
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
mod pairing_tests {
    use super::*;

    #[test]
    fn native_pkce_rejects_explicit_downgrade() {
        assert!(validate_native_pkce_method(None).is_ok());
        assert!(validate_native_pkce_method(Some("S256")).is_ok());
        for method in ["plain", "", "s256", "unknown"] {
            assert_eq!(
                validate_native_pkce_method(Some(method)).unwrap_err().0,
                StatusCode::BAD_REQUEST
            );
        }
    }

    #[test]
    fn ticket_is_single_use_expires_and_is_bounded() {
        let mut tickets = PairingTickets::default();
        let now = Utc::now();
        let (ticket, expiry) = tickets.issue(now).unwrap();
        assert_eq!(expiry, now + PAIRING_TTL);
        assert!(!tickets.expires.contains_key(&ticket));
        assert!(tickets.consume(&ticket, now));
        assert!(!tickets.consume(&ticket, now));

        let (expired, _) = tickets.issue(now).unwrap();
        assert!(!tickets.consume(&expired, now + PAIRING_TTL));
        for _ in 0..MAX_PAIRING_TICKETS {
            assert!(tickets.issue(now).is_some());
        }
        assert!(tickets.issue(now).is_none());
        assert!(tickets.issue(now + PAIRING_TTL).is_some());
    }

    #[test]
    fn concurrent_redemption_has_only_one_winner() {
        let now = Utc::now();
        let mut tickets = PairingTickets::default();
        let (ticket, _) = tickets.issue(now).unwrap();
        let tickets = std::sync::Arc::new(std::sync::Mutex::new(tickets));
        let results = std::thread::scope(|scope| {
            let left = {
                let tickets = tickets.clone();
                let ticket = ticket.clone();
                scope.spawn(move || tickets.lock().unwrap().consume(&ticket, now))
            };
            let right = {
                let tickets = tickets.clone();
                scope.spawn(move || tickets.lock().unwrap().consume(&ticket, now))
            };
            (left.join().unwrap(), right.join().unwrap())
        });
        assert_ne!(results.0, results.1);
    }
}

#[cfg(test)]
mod oidc_tests {
    use super::*;

    #[test]
    fn oidc_state_cookie_extracts_present_and_rejects_missing() {
        for (case, cookie_header, expected) in [
            (
                "present_browser_state_cookie",
                Some("other=value; holon_oidc_state=opaque-state"),
                Some("opaque-state"),
            ),
            ("missing_cookie_header", None, None),
        ] {
            let mut headers = HeaderMap::new();
            if let Some(value) = cookie_header {
                headers.insert(COOKIE, value.parse().unwrap());
            }
            assert_eq!(oidc_state_cookie(&headers), expected, "case={case}");
        }
    }
}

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
