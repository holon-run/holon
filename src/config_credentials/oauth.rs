mod protocol;

use anyhow::{anyhow, bail, Result};
use axum::{extract::OriginalUri, http::StatusCode, routing::get, Router};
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
use holon_runtime::mcp::oauth::session::{
    build_authorization_code_session, complete_authorization_code_session, resolve_scopes,
    OAuthAuthCodeError, OAuthSession as Session, OAuthSessions as Sessions,
    OAUTH_CALLBACK_PATH as CALLBACK_PATH, OAUTH_SESSION_TTL_SECONDS as TTL_SECONDS,
};
use protocol::{Identity, Provider, Token, TokenResult};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{
    io::{BufRead, IsTerminal, Read},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc, time::Instant};

const LOCK_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_INPUT: usize = 16 * 1024;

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
            complete(path, &profile, &session_id, &http, move |session| {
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

async fn start(
    http: &Client,
    profile: String,
    mut options: Options,
    redirect: Url,
) -> Result<(Session, Url)> {
    let explicit_scopes = scopes(&options.scope)?;
    let provider = protocol::discover(http, &options, Flow::AuthorizationCode).await?;
    let scopes = resolve_scopes(&options.scope, explicit_scopes, &provider)?;
    if provider.authorize.is_none() {
        bail!("OAuth authorization endpoint not found");
    }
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
    build_authorization_code_session(profile, provider, scopes, identity, redirect)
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
    select_code: impl FnOnce(&Session) -> Result<String, OAuthAuthCodeError> + Send + 'static,
) -> Result<Value> {
    let completed = complete_authorization_code_session(
        path,
        profile,
        id,
        None,
        true,
        LOCK_TIMEOUT,
        http,
        select_code,
    )
    .await?;
    Ok(json!({
        "profile": completed.profile,
        "kind": "oauth",
        "configured": true,
        "scopes": completed.scopes,
        "expires_at": completed.expires_at,
    }))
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
        complete(path, &profile, &session.id, http, move |_| Ok(code)).await
    } else {
        eprintln!("Paste the full callback URL on stdin and press Enter.");
        let input = read_line()?;
        complete(path, &profile, &session.id, http, move |session| {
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
