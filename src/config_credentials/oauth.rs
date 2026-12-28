mod protocol;
mod session;

use anyhow::{anyhow, bail, Result};
use axum::{extract::OriginalUri, http::StatusCode, routing::get, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use holon::{
    cli::{
        ConfigCredentialOauthCommands as Command, ConfigCredentialOauthFlow as Flow,
        ConfigCredentialOauthOptions as Options,
    },
    config::{
        load_credential_store_at, normalize_credential_profile_id, save_credential_store_at,
        CredentialKind, CredentialProfileFile, CredentialStoreLock, OAuthCredentialState,
        OAuthTokenAuthMethod,
    },
};
use protocol::{Identity, Provider, Token, TokenResult};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use session::{Session, Sessions, TTL_SECONDS};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, IsTerminal, Read},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc, time::Instant};
use uuid::Uuid;

const LOCK_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_INPUT: usize = 16 * 1024;
const CALLBACK_PATH: &str = "/oauth/callback";

pub(super) async fn handle(path: &Path, caller: Option<&str>, command: Command) -> Result<()> {
    let output = match command {
        Command::Start {
            profile,
            redirect_uri,
            options,
        } => {
            let profile = normalize_credential_profile_id(&profile)?;
            tracing::debug!(?caller, operation = "start", %profile, "oauth credential operation");
            let redirect = redirect(&redirect_uri)?;
            let http = protocol::http()?;
            let (session, authorize) = start(&http, profile, options, redirect).await?;
            let _lock = lock(path).await?;
            Sessions::new(path)?.save(&session)?;
            json!({
                "profile": session.profile, "kind": "oauth", "session_id": session.id,
                "authorization_url": authorize.as_str(), "scopes": session.scopes,
                "expires_at": session.expires_at,
            })
        }
        Command::Complete {
            profile,
            session_id,
            authorization_response,
        } => {
            let profile = normalize_credential_profile_id(&profile)?;
            tracing::debug!(?caller, operation = "complete", %profile, "oauth credential operation");
            let input = match authorization_response {
                Some(input) => input,
                None => read_line()?,
            };
            let http = protocol::http()?;
            complete(path, &profile, &session_id, &http, |session| {
                session.authorization_code(&input, true)
            })
            .await?
        }
        Command::Login {
            profile,
            flow,
            redirect_uri,
            registration_redirect_uri,
            mut options,
        } => {
            let profile = normalize_credential_profile_id(&profile)?;
            tracing::debug!(?caller, operation = "login", %profile, ?flow, "oauth credential operation");
            let http = protocol::http()?;
            if flow == Flow::AuthorizationCode {
                if registration_redirect_uri.is_some() {
                    bail!("--registration-redirect-uri is only supported with --flow device_code");
                }
                login_pkce(path, &http, profile, options, redirect_uri).await
            } else {
                if redirect_uri.is_some() {
                    bail!("--redirect-uri is only supported with authorization_code");
                }
                if registration_redirect_uri.is_some() && flow != Flow::DeviceCode {
                    bail!("--registration-redirect-uri is only supported with --flow device_code");
                }
                let registration_redirect = match registration_redirect_uri {
                    Some(value) => Some(registration_redirect(&value)?),
                    None => None,
                };
                let explicit_scopes = scopes(&options.scope)?;
                let provider = protocol::discover(&http, &options, flow).await?;
                let scopes = resolve_scopes(&options.scope, explicit_scopes, &provider)?;
                let secret = client_secret(&mut options)?;
                let identity = provider
                    .identity(
                        &http,
                        options.client_id,
                        secret,
                        protocol::map_flow(flow),
                        registration_redirect.as_ref(),
                    )
                    .await?;
                let issued = match flow {
                    Flow::DeviceCode => device_login(&http, &provider, &identity, &scopes).await?,
                    Flow::ClientCredentials => {
                        let scope = scopes.join(" ");
                        let mut form = vec![
                            ("grant_type", "client_credentials"),
                            ("resource", provider.resource.as_str()),
                        ];
                        if !scope.is_empty() {
                            form.push(("scope", &scope));
                        }
                        issued(
                            protocol::token(&http, &provider.token, &identity, form, false).await?,
                        )?
                    }
                    Flow::AuthorizationCode => unreachable!(),
                };
                let state = token_state(
                    &provider.token,
                    Some(provider.resource.as_str()),
                    identity,
                    scopes,
                    None,
                    issued,
                )?;
                let _lock = lock(path).await?;
                save(path, &profile, state)
            }?
        }
        Command::Refresh { profile } => {
            let profile = normalize_credential_profile_id(&profile)?;
            tracing::debug!(?caller, operation = "refresh", %profile, "oauth credential operation");
            refresh(path, &profile).await?
        }
        Command::Logout { profile } => {
            let profile = normalize_credential_profile_id(&profile)?;
            tracing::debug!(?caller, operation = "logout", %profile, "oauth credential operation");
            logout(path, &profile).await?
        }
    };
    println!("{output}");
    Ok(())
}

fn redirect(value: &str) -> Result<Url> {
    let redirect = protocol::url(value, "redirect URI")?;
    if redirect.query().is_some() {
        bail!("OAuth redirect URI must not include a query");
    }
    Ok(redirect)
}

fn registration_redirect(value: &str) -> Result<Url> {
    let redirect = protocol::url(value, "registration redirect URI")?;
    if redirect.query().is_some() {
        bail!("OAuth registration redirect URI must not include a query");
    }
    Ok(redirect)
}

fn read_line() -> Result<String> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take((MAX_INPUT + 1) as u64)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > MAX_INPUT || bytes.is_empty() {
        bail!("OAuth input missing or exceeds size limit");
    }
    String::from_utf8(bytes)
        .map(|s| s.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|_| anyhow!("OAuth input must be UTF-8"))
}

fn client_secret(options: &mut Options) -> Result<Option<String>> {
    if options.client_secret_stdin {
        if std::io::stdin().is_terminal() {
            bail!("provide --client-secret-stdin through redirected stdin, not an interactive terminal");
        }
        return read_line().map(Some);
    }
    Ok(options.client_secret.take())
}

fn scopes(values: &[String]) -> Result<Vec<String>> {
    let mut result = Vec::new();
    for token in values.iter().flat_map(|s| s.split_ascii_whitespace()) {
        if !token
            .bytes()
            .all(|b| matches!(b, b'!' | b'#'..=b'[' | b']'..=b'~'))
        {
            bail!("invalid OAuth scope");
        }
        if !result.iter().any(|existing| existing == token) {
            result.push(token.to_owned());
        }
    }
    Ok(result)
}

fn resolve_scopes(
    raw_explicit: &[String],
    explicit_scopes: Vec<String>,
    provider: &Provider,
) -> Result<Vec<String>> {
    if !raw_explicit.is_empty() {
        return Ok(explicit_scopes);
    }
    match provider.scopes_supported.as_deref() {
        Some(advertised) => scopes(advertised),
        None => Ok(Vec::new()),
    }
}

fn random() -> String {
    let mut bytes = [0; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

async fn start(
    http: &Client,
    profile: String,
    mut options: Options,
    redirect: Url,
) -> Result<(Session, Url)> {
    let explicit_scopes = scopes(&options.scope)?;
    let provider = protocol::discover(http, &options, Flow::AuthorizationCode).await?;
    let scopes = resolve_scopes(&options.scope, explicit_scopes, &provider)?;
    let mut authorize = provider
        .authorize
        .clone()
        .ok_or_else(|| anyhow!("OAuth authorization endpoint not found"))?;
    let secret = client_secret(&mut options)?;
    let identity = provider
        .identity(
            http,
            options.client_id,
            secret,
            protocol::map_flow(Flow::AuthorizationCode),
            Some(&redirect),
        )
        .await?;
    let verifier = random();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random();
    let scope = scopes.join(" ");
    const RESERVED: &[&str] = &[
        "response_type",
        "client_id",
        "redirect_uri",
        "state",
        "code_challenge",
        "code_challenge_method",
        "resource",
        "scope",
    ];
    if authorize
        .query_pairs()
        .any(|(name, _)| RESERVED.contains(&name.as_ref()))
    {
        bail!("OAuth authorization endpoint query collides with protocol parameters");
    }
    {
        let mut query = authorize.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &identity.id)
            .append_pair("redirect_uri", redirect.as_str())
            .append_pair("resource", provider.resource.as_str())
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        if !scope.is_empty() {
            query.append_pair("scope", &scope);
        }
    }
    let now = Utc::now().timestamp();
    Ok((
        Session {
            id: Uuid::new_v4().simple().to_string(),
            profile,
            redirect: redirect.to_string(),
            issuer: provider.issuer,
            require_issuer: provider.require_issuer,
            resource: provider.resource.to_string(),
            token_endpoint: provider.token.to_string(),
            scopes,
            identity,
            verifier,
            state,
            created_at: now,
            expires_at: now + TTL_SECONDS,
        },
        authorize,
    ))
}

async fn lock(path: &Path) -> Result<CredentialStoreLock> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || CredentialStoreLock::acquire_blocking(&path, LOCK_TIMEOUT))
        .await
        .map_err(|_| anyhow!("OAuth credential lock task failed"))?
}

async fn complete(
    path: &Path,
    profile: &str,
    id: &str,
    http: &Client,
    select_code: impl FnOnce(&Session) -> Result<String>,
) -> Result<Value> {
    let _lock = lock(path).await?;
    let sessions = Sessions::new(path)?;
    let session = sessions.load(id)?;
    if session.profile != profile {
        bail!("OAuth session does not match the requested profile");
    }
    if session.expired(Utc::now().timestamp()) {
        sessions.consume(id)?;
        bail!("OAuth session expired; start a new login");
    }
    let code = select_code(&session)?;
    let endpoint = protocol::url(&session.token_endpoint, "token endpoint")?;
    // A validated callback consumes the session before exchange, even when the
    // exchange fails, so a concurrent process can never replay it.
    sessions.consume(id)?;
    let token = issued(
        protocol::token(
            http,
            &endpoint,
            &session.identity,
            vec![
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &session.redirect),
                ("resource", &session.resource),
                ("code_verifier", &session.verifier),
            ],
            false,
        )
        .await?,
    )?;
    let state = token_state(
        &endpoint,
        Some(&session.resource),
        session.identity,
        session.scopes,
        None,
        token,
    )?;
    save(path, profile, state)
}

fn announce(authorize: &Url) {
    eprintln!("Open this OAuth authorization URL in your browser:\n{authorize}");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let launcher = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = std::process::Command::new(launcher)
            .arg(authorize.as_str())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

async fn login_pkce(
    path: &Path,
    http: &Client,
    profile: String,
    options: Options,
    redirect_uri: Option<String>,
) -> Result<Value> {
    let (listener, redirect) = match redirect_uri {
        Some(value) => (None, redirect(&value)?),
        None => {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
            let redirect = redirect(&format!("http://{}{CALLBACK_PATH}", listener.local_addr()?))?;
            (Some(listener), redirect)
        }
    };
    let (session, authorize) = start(http, profile.clone(), options, redirect).await?;
    {
        let _lock = lock(path).await?;
        Sessions::new(path)?.save(&session)?;
    }
    let session = Arc::new(session);
    announce(&authorize);
    if let Some(listener) = listener {
        let code = wait_for_callback(listener, session.clone()).await?;
        complete(path, &profile, &session.id, http, |_| Ok(code)).await
    } else {
        eprintln!("Paste the full callback URL on stdin and press Enter.");
        let input = read_line()?;
        complete(path, &profile, &session.id, http, |session| {
            session.authorization_code(&input, true)
        })
        .await
    }
}

async fn wait_for_callback(listener: TcpListener, session: Arc<Session>) -> Result<String> {
    let (tx, mut rx) = mpsc::channel(1);
    let router = Router::new().route(
        CALLBACK_PATH,
        get(move |OriginalUri(uri): OriginalUri| {
            let tx = tx.clone();
            let session = session.clone();
            async move {
                let Some(query) = uri.query() else {
                    return (
                        StatusCode::BAD_REQUEST,
                        "Missing OAuth callback parameters.",
                    );
                };
                match session.authorization_code(&format!("{}?{query}", session.redirect), false) {
                    Ok(code) if tx.try_send(code.clone()).is_ok() => {
                        (StatusCode::OK, "OAuth callback received. Return to Holon.")
                    }
                    _ => (
                        StatusCode::BAD_REQUEST,
                        "Invalid or duplicate OAuth callback.",
                    ),
                }
            }
        }),
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, router).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let mut server = Box::pin(std::future::IntoFuture::into_future(server));
    let remaining = session_ttl(); // the session's actual expiry is also checked in complete()
    let code = tokio::select! {
        result = &mut server => {
            result?;
            bail!("OAuth callback server stopped");
        }
        code = rx.recv() => code.ok_or_else(|| anyhow!("OAuth callback server stopped"))?,
        () = tokio::time::sleep(remaining) => bail!("OAuth browser login expired"),
    };
    let _ = stop.send(());
    let _ = tokio::time::timeout(Duration::from_secs(1), server).await;
    Ok(code)
}

fn session_ttl() -> Duration {
    Duration::from_secs(TTL_SECONDS as u64)
}

async fn device_login(
    http: &Client,
    provider: &Provider,
    identity: &Identity,
    scopes: &[String],
) -> Result<Token> {
    let endpoint = provider
        .device
        .as_ref()
        .ok_or_else(|| anyhow!("OAuth device authorization endpoint not found"))?;
    let device =
        protocol::device_code(http, endpoint, identity, &provider.resource, scopes).await?;
    let verification = protocol::url(&device.verification_uri, "device verification URI")?;
    let complete = device
        .verification_uri_complete
        .as_deref()
        .map(|value| protocol::url(value, "device verification URI"))
        .transpose()?;
    if device.device_code.trim().is_empty()
        || device.user_code.trim().is_empty()
        || device
            .user_code
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() && c != ' ')
        || device.expires_in == 0
    {
        bail!("invalid OAuth device authorization response");
    }
    eprintln!(
        "Open {verification} and enter device code {}.",
        device.user_code
    );
    if let Some(complete) = complete {
        announce(&complete);
    }
    let mut interval = Duration::from_secs(device.interval.clamp(1, TTL_SECONDS as u64));
    let deadline = Instant::now() + Duration::from_secs(device.expires_in.min(TTL_SECONDS as u64));
    tokio::time::timeout_at(deadline, async {
        loop {
            tokio::time::sleep(interval).await;
            match protocol::token(
                http,
                &provider.token,
                identity,
                vec![
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", &device.device_code),
                    ("resource", provider.resource.as_str()),
                ],
                true,
            )
            .await?
            {
                TokenResult::Issued(token) => return Ok(token),
                TokenResult::Pending => {}
                TokenResult::SlowDown => interval += Duration::from_secs(5),
                TokenResult::Denied => bail!("OAuth device authorization denied"),
                TokenResult::Expired => bail!("OAuth device code expired"),
            }
        }
    })
    .await
    .map_err(|_| anyhow!("OAuth device code expired"))?
}

fn issued(result: TokenResult) -> Result<Token> {
    match result {
        TokenResult::Issued(token) => Ok(token),
        _ => bail!("unexpected OAuth token response"),
    }
}

fn token_state(
    endpoint: &Url,
    resource: Option<&str>,
    identity: Identity,
    requested_scopes: Vec<String>,
    previous_refresh: Option<String>,
    token: Token,
) -> Result<OAuthCredentialState> {
    let actual_scopes = match token.scope {
        Some(scope) => scopes(&[scope])?,
        None => requested_scopes,
    };
    Ok(OAuthCredentialState {
        token_endpoint: Some(endpoint.to_string()),
        client_id: Some(identity.id),
        client_secret: identity.secret,
        token_endpoint_auth_method: Some(identity.method),
        resource: resource.map(str::to_owned),
        access_token: Some(token.access_token),
        refresh_token: token
            .refresh_token
            .filter(|s| !s.trim().is_empty())
            .or(previous_refresh),
        token_type: Some(token.token_type),
        scopes: actual_scopes,
        expires_at: token
            .expires_in
            .map(|seconds| Utc::now().timestamp().saturating_add(seconds)),
    })
}

fn save(path: &Path, profile: &str, state: OAuthCredentialState) -> Result<Value> {
    let status = json!({
        "profile": profile, "kind": "oauth", "configured": true,
        "scopes": state.scopes, "expires_at": state.expires_at,
    });
    let mut store = load_credential_store_at(path)
        .map_err(|_| anyhow!("could not read Holon credential store"))?;
    let mut entry = store
        .unbound_profile(profile)?
        .cloned()
        .filter(|entry| entry.kind == CredentialKind::OAuth)
        .unwrap_or_else(|| CredentialProfileFile::new(CredentialKind::OAuth, String::new()));
    entry.material = state
        .access_token
        .clone()
        .ok_or_else(|| anyhow!("OAuth access token missing"))?;
    entry.oauth = Some(state);
    store.profiles.insert(profile.to_owned(), entry);
    save_credential_store_at(path, &store)
        .map_err(|_| anyhow!("could not save Holon credential store"))?;
    Ok(status)
}

async fn refresh(path: &Path, profile: &str) -> Result<Value> {
    let _lock = lock(path).await?;
    let store = load_credential_store_at(path)
        .map_err(|_| anyhow!("could not read Holon credential store"))?;
    let state = store
        .unbound_profile(profile)?
        .filter(|entry| entry.kind == CredentialKind::OAuth)
        .and_then(|entry| entry.oauth.clone())
        .ok_or_else(|| anyhow!("OAuth profile is not configured"))?;
    let endpoint = protocol::url(
        state
            .token_endpoint
            .as_deref()
            .ok_or_else(|| anyhow!("OAuth token endpoint missing"))?,
        "token endpoint",
    )?;
    let refresh_token = state
        .refresh_token
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("OAuth profile has no refresh token; log in again"))?;
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", &refresh_token),
    ];
    let scope = state.scopes.join(" ");
    if !scope.is_empty() {
        form.push(("scope", &scope));
    }
    if let Some(resource) = &state.resource {
        form.push(("resource", resource));
    }
    let identity = Identity {
        id: state
            .client_id
            .ok_or_else(|| anyhow!("OAuth client ID missing"))?,
        secret: state.client_secret,
        method: state
            .token_endpoint_auth_method
            .unwrap_or(OAuthTokenAuthMethod::ClientSecretPost),
    };
    let token =
        issued(protocol::token(&protocol::http()?, &endpoint, &identity, form, false).await?)?;
    let updated = token_state(
        &endpoint,
        state.resource.as_deref(),
        identity,
        state.scopes,
        Some(refresh_token),
        token,
    )?;
    save(path, profile, updated)
}

async fn logout(path: &Path, profile: &str) -> Result<Value> {
    let _lock = lock(path).await?;
    let mut store = load_credential_store_at(path)
        .map_err(|_| anyhow!("could not read Holon credential store"))?;
    if store
        .unbound_profile(profile)?
        .is_some_and(|entry| entry.kind != CredentialKind::OAuth)
    {
        bail!("cannot log out a non-OAuth profile");
    }
    Sessions::new(path)?.purge(Some(profile))?;
    if store.profiles.remove(profile).is_some() {
        save_credential_store_at(path, &store)
            .map_err(|_| anyhow!("could not save Holon credential store"))?;
    }
    Ok(json!({"profile": profile, "kind": "oauth", "configured": false}))
}
