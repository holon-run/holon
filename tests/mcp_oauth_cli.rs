use anyhow::{anyhow, ensure, Result};
use axum::{
    extract::{Form, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::Url;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};
use uuid::Uuid;

const CLIENT: &str = "local-mock";
const LIMIT: Duration = Duration::from_secs(30);
const REDIRECT: &str = "https://callback.invalid/complete";

type FormFields = HashMap<String, String>;

struct Mock {
    base: String,
    access: String,
    rotated_access: String,
    refresh: String,
    client_secret: String,
    device_code: String,
    expected: Mutex<Option<ExpectedCode>>,
    registrations: AtomicUsize,
    registration_attempts: AtomicUsize,
    exchanges: AtomicUsize,
    device_polls: AtomicUsize,
    device_requests: AtomicUsize,
    device_forms: Mutex<Vec<FormFields>>,
    token_forms: Mutex<Vec<FormFields>>,
    issued_tokens: Mutex<HashMap<String, Vec<String>>>,
    last_registration: Mutex<Option<Value>>,
    well_known: bool,
    advertise_device: bool,
    registration: RegistrationPolicy,
    resource_scopes_supported: Option<Vec<String>>,
    server_scopes_supported: Option<Vec<String>>,
    server_response_types_supported: Option<Vec<String>>,
    require_openid_for_mcp: bool,
}

/// How the mock answers a dynamic registration request.
#[derive(Default)]
enum RegistrationPolicy {
    /// Register every client.
    #[default]
    Accept,
    /// Reject a request without a non-empty `redirect_uris`, as some providers
    /// do, with a description that echoes a device secret.
    RequireRedirect,
    /// Require both non-empty `redirect_uris` and `response_types: ["code"]`
    /// (Weibo-like DCR server), rejecting empty arrays with a secret-bearing
    /// error description.
    RequireRedirectAndCode,
    /// Reject any registration carrying `response_types: ["code"]` with a
    /// secret-bearing error description to prove single-attempt no-retry.
    RejectCodeResponseType,
    /// Reject every request with only the `invalid_redirect_uri` code.
    RejectRedirect,
}

#[derive(Default)]
struct MockOptions {
    well_known: bool,
    /// Whether server metadata advertises the device authorization endpoint.
    advertise_device: bool,
    registration: RegistrationPolicy,
    resource_scopes_supported: Option<Vec<String>>,
    server_scopes_supported: Option<Vec<String>>,
    server_response_types_supported: Option<Vec<String>>,
    require_openid_for_mcp: bool,
}

struct ExpectedCode {
    challenge: String,
    redirect: String,
    code: String,
    scope: Option<String>,
}

impl Mock {
    fn issuer(&self) -> String {
        format!("{}/auth", self.base)
    }

    fn resource(&self) -> String {
        format!("{}/mcp", self.base)
    }

    fn reject(&self) -> Response {
        // A provider can echo credentials in an error body. The CLI must not.
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": self.access })),
        )
            .into_response()
    }

    fn token_with_scope(&self, refresh: bool, scope: Option<&str>) -> Response {
        let access_token = if refresh {
            &self.rotated_access
        } else {
            &self.access
        };
        let mut body = json!({
            "access_token": access_token,
            "refresh_token": if refresh { None } else { Some(&self.refresh) },
            "token_type": "Bearer",
            "expires_in": 3600,
        });
        if let Some(scope) = scope {
            body["scope"] = json!(scope);
        }
        let granted = scope
            .map(|s| s.split_ascii_whitespace().map(str::to_owned).collect())
            .unwrap_or_default();
        self.issued_tokens
            .lock()
            .unwrap()
            .insert(access_token.clone(), granted);
        Json(body).into_response()
    }

    fn token(&self, refresh: bool) -> Response {
        self.token_with_scope(refresh, Some("read"))
    }
}

async fn mcp_initialize(
    State(mock): State<Arc<Mock>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if body.get("method").and_then(Value::as_str) != Some("initialize") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "unsupported_method" })),
        )
            .into_response();
    }
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let authorized = token.is_some_and(|token| {
        mock.issued_tokens
            .lock()
            .unwrap()
            .get(token)
            .is_some_and(|scopes| {
                !mock.require_openid_for_mcp || scopes.iter().any(|scope| scope == "openid")
            })
    });
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "invalid_token",
                "error_description": "Authentication failed. The provided bearer token is invalid, expired, or no longer recognized by the server.",
            })),
        )
            .into_response();
    }
    Json(json!({
        "jsonrpc": "2.0",
        "id": body.get("id").cloned().unwrap_or_else(|| json!(1)),
        "result": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "serverInfo": { "name": "mock-mcp", "version": "0.1.0" },
        },
    }))
    .into_response()
}

async fn probe(State(mock): State<Arc<Mock>>) -> Response {
    if mock.well_known {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let challenge = format!(
        "Bearer realm=\"mock\", resource_metadata=\"{}/resource-meta\"",
        mock.base
    );
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, challenge)],
    )
        .into_response()
}

async fn resource(State(mock): State<Arc<Mock>>) -> Json<Value> {
    let mut body = json!({
        "resource": mock.resource(),
        "authorization_servers": [mock.issuer()],
    });
    if let Some(scopes) = &mock.resource_scopes_supported {
        body["scopes_supported"] = json!(scopes);
    }
    Json(body)
}

async fn metadata(State(mock): State<Arc<Mock>>) -> Json<Value> {
    let mut metadata = json!({
        "issuer": mock.issuer(),
        "authorization_endpoint": format!("{}/authorize", mock.base),
        "token_endpoint": format!("{}/token", mock.base),
        "registration_endpoint": format!("{}/register", mock.base),
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_basic"],
        "authorization_response_iss_parameter_supported": true,
    });
    if mock.advertise_device {
        metadata["device_authorization_endpoint"] = json!(format!("{}/device", mock.base));
    }
    if let Some(scopes) = &mock.server_scopes_supported {
        metadata["scopes_supported"] = json!(scopes);
    }
    if let Some(response_types) = &mock.server_response_types_supported {
        metadata["response_types_supported"] = json!(response_types);
    }
    Json(metadata)
}

async fn register(State(mock): State<Arc<Mock>>, Json(body): Json<Value>) -> Response {
    mock.registration_attempts.fetch_add(1, SeqCst);
    let redirect_uris = body["redirect_uris"]
        .as_array()
        .is_some_and(|uris| !uris.is_empty() && uris.iter().all(Value::is_string));
    *mock.last_registration.lock().unwrap() = Some(body.clone());
    // The description echoes a device secret; the CLI must not repeat server text.
    let rejection = match mock.registration {
        RegistrationPolicy::Accept => None,
        RegistrationPolicy::RequireRedirect if redirect_uris => None,
        RegistrationPolicy::RequireRedirect => Some(json!({
            "error": "invalid_client_metadata",
            "error_description": format!(
                "redirect_uris must be a non-empty string array. request {}",
                mock.device_code
            ),
        })),
        RegistrationPolicy::RequireRedirectAndCode => {
            if !redirect_uris {
                Some(json!({
                    "error": "invalid_client_metadata",
                    "error_description": format!(
                        "redirect_uris must be a non-empty string array. request {}",
                        mock.device_code
                    ),
                }))
            } else if body["response_types"] != json!(["code"]) {
                Some(json!({
                    "error": "invalid_client_metadata",
                    "error_description": format!(
                        "response_types must be a non-empty string array. request {}",
                        mock.device_code
                    ),
                }))
            } else {
                None
            }
        }
        RegistrationPolicy::RejectCodeResponseType if body["response_types"] == json!(["code"]) => {
            Some(json!({
                "error": "invalid_client_metadata",
                "error_description": format!(
                    "response_types code rejected for device client. secret={}",
                    mock.device_code
                ),
            }))
        }
        RegistrationPolicy::RejectCodeResponseType => None,
        RegistrationPolicy::RejectRedirect => Some(json!({ "error": "invalid_redirect_uri" })),
    };
    if let Some(error) = rejection {
        return (StatusCode::BAD_REQUEST, Json(error)).into_response();
    }
    let authorization_code = body["response_types"] == json!(["code"])
        && body["grant_types"] == json!(["authorization_code", "refresh_token"])
        && body["token_endpoint_auth_method"] == "none"
        && redirect_uris;
    let allowed_device_response_types = matches!(
        mock.registration,
        RegistrationPolicy::RequireRedirectAndCode
    ) && body["response_types"] == json!(["code"])
        && redirect_uris
        || body["response_types"] == json!([]);
    let device_code = allowed_device_response_types
        && body["grant_types"]
            == json!([
                "urn:ietf:params:oauth:grant-type:device_code",
                "refresh_token"
            ])
        && body["token_endpoint_auth_method"] == "none";
    if !authorization_code && !device_code {
        return mock.reject();
    }
    mock.registrations.fetch_add(1, SeqCst);
    (
        StatusCode::CREATED,
        Json(json!({ "client_id": CLIENT, "token_endpoint_auth_method": "none" })),
    )
        .into_response()
}

async fn device(State(mock): State<Arc<Mock>>, Form(form): Form<FormFields>) -> Response {
    mock.device_requests.fetch_add(1, SeqCst);
    mock.device_forms.lock().unwrap().push(form.clone());
    if !has(&form, "client_id", CLIENT)
        || !has(&form, "resource", &mock.resource())
        || form.contains_key("redirect_uri")
    {
        return mock.reject();
    }
    Json(json!({
        "device_code": mock.device_code, "user_code": "USER-CODE",
        "verification_uri": format!("{}/verify", mock.base), "expires_in": 25, "interval": 1,
    }))
    .into_response()
}

fn has(form: &FormFields, key: &str, value: &str) -> bool {
    form.get(key).map(String::as_str) == Some(value)
}

async fn token(
    State(mock): State<Arc<Mock>>,
    headers: HeaderMap,
    Form(form): Form<FormFields>,
) -> Response {
    mock.token_forms.lock().unwrap().push(form.clone());
    if !has(&form, "resource", &mock.resource()) {
        return mock.reject();
    }
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            mock.exchanges.fetch_add(1, SeqCst);
            let expected = mock.expected.lock().unwrap();
            if let (Some(expected), Some(verifier)) = (&*expected, form.get("code_verifier")) {
                if has(&form, "client_id", CLIENT)
                    && has(&form, "redirect_uri", &expected.redirect)
                    && has(&form, "code", &expected.code)
                    && verifier.len() >= 43
                    && URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
                        == expected.challenge
                {
                    return mock.token_with_scope(false, expected.scope.as_deref());
                }
            }
        }
        Some("refresh_token") if has(&form, "refresh_token", &mock.refresh) => {
            return mock.token(true);
        }
        Some("urn:ietf:params:oauth:grant-type:device_code")
            if has(&form, "device_code", &mock.device_code) =>
        {
            if mock.device_polls.fetch_add(1, SeqCst) == 0 {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "authorization_pending"})),
                )
                    .into_response();
            }
            let scope = mock
                .device_forms
                .lock()
                .unwrap()
                .last()
                .and_then(|device_form| device_form.get("scope").cloned());
            return mock.token_with_scope(false, scope.as_deref());
        }
        Some("client_credentials") => {
            use base64::engine::general_purpose::STANDARD;
            let basic = format!(
                "Basic {}",
                STANDARD.encode(format!("{CLIENT}:{}", mock.client_secret))
            );
            if headers
                .get(header::AUTHORIZATION)
                .and_then(|h| h.to_str().ok())
                == Some(basic.as_str())
                && !form.contains_key("client_secret")
            {
                return mock.token_with_scope(false, form.get("scope").map(String::as_str));
            }
        }
        _ => {}
    }
    mock.reject()
}

async fn server(well_known: bool) -> Result<(Arc<Mock>, tokio::task::JoinHandle<()>)> {
    start_mock(MockOptions {
        well_known,
        advertise_device: true,
        registration: RegistrationPolicy::Accept,
        ..Default::default()
    })
    .await
}

async fn start_mock(options: MockOptions) -> Result<(Arc<Mock>, tokio::task::JoinHandle<()>)> {
    let MockOptions {
        well_known,
        advertise_device,
        registration,
        resource_scopes_supported,
        server_scopes_supported,
        server_response_types_supported,
        require_openid_for_mcp,
    } = options;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let mock = Arc::new(Mock {
        base: format!("http://{}", listener.local_addr()?),
        access: random(),
        rotated_access: random(),
        refresh: random(),
        client_secret: random(),
        device_code: random(),
        expected: Mutex::new(None),
        registrations: AtomicUsize::new(0),
        registration_attempts: AtomicUsize::new(0),
        exchanges: AtomicUsize::new(0),
        device_polls: AtomicUsize::new(0),
        device_requests: AtomicUsize::new(0),
        device_forms: Mutex::new(Vec::new()),
        token_forms: Mutex::new(Vec::new()),
        issued_tokens: Mutex::new(HashMap::new()),
        last_registration: Mutex::new(None),
        well_known,
        advertise_device,
        registration,
        resource_scopes_supported,
        server_scopes_supported,
        server_response_types_supported,
        require_openid_for_mcp,
    });
    let app = Router::new()
        .route("/mcp", get(probe).post(mcp_initialize))
        .route("/resource-meta", get(resource))
        .route("/.well-known/oauth-protected-resource/mcp", get(resource))
        .route(
            "/.well-known/oauth-authorization-server/auth",
            get(metadata),
        )
        .route("/register", post(register))
        .route("/device", post(device))
        .route("/token", post(token))
        .with_state(mock.clone());
    Ok((
        mock,
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        }),
    ))
}

fn random() -> String {
    Uuid::new_v4().simple().to_string()
}

fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_holon"));
    // The test subprocess is a context-free operator in an isolated home.
    // Empty PATH prevents launching the developer's desktop browser.
    command
        .env_clear()
        .env("HOME", home)
        .env("HOLON_HOME", home.join("holon"))
        .env("USERPROFILE", home)
        .env("PATH", home)
        .args(["config", "credentials", "oauth"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn run(home: &Path, args: &[&str], input: Option<&str>) -> Result<Output> {
    let mut cmd = cli(home);
    cmd.args(args);
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn()?;
    if let Some(input) = input {
        child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("stdin missing"))?
            .write_all(format!("{input}\n").as_bytes())
            .await?;
    }
    Ok(timeout(LIMIT, child.wait_with_output()).await??)
}

fn redacted(output: &Output, mock: &Mock, extra: &[&str]) -> Result<()> {
    for data in [&output.stdout, &output.stderr] {
        let text = std::str::from_utf8(data)?;
        for secret in [
            &mock.access,
            &mock.rotated_access,
            &mock.refresh,
            &mock.client_secret,
            &mock.device_code,
        ]
        .into_iter()
        .map(String::as_str)
        .chain(extra.iter().copied())
        {
            ensure!(
                !text.contains(secret),
                "OAuth command output exposed a secret"
            );
        }
    }
    Ok(())
}

fn success(output: &Output, mock: &Mock) -> Result<Value> {
    redacted(output, mock, &[])?;
    ensure!(
        output.status.success(),
        "OAuth command unexpectedly failed ({})",
        output.status
    );
    serde_json::from_slice(&output.stdout).map_err(|_| anyhow!("invalid CLI result JSON"))
}

fn callback(authorize: &Url, mock: &Mock) -> Result<Url> {
    let params: FormFields = authorize.query_pairs().into_owned().collect();
    ensure!(
        has(&params, "resource", &mock.resource()) && has(&params, "code_challenge_method", "S256"),
        "incorrect authorization parameters"
    );
    let mut redirect = Url::parse(&params["redirect_uri"])?;
    let code = random();
    *mock.expected.lock().unwrap() = Some(ExpectedCode {
        challenge: params["code_challenge"].clone(),
        redirect: redirect.to_string(),
        code: code.clone(),
        scope: params.get("scope").cloned(),
    });
    redirect
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &params["state"])
        .append_pair("iss", &mock.issuer());
    Ok(redirect)
}

fn session_file(home: &Path, id: &str) -> PathBuf {
    home.join("holon/oauth_sessions").join(format!("{id}.json"))
}

fn private(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            fs::metadata(path)?.permissions().mode() & 0o777 == 0o600,
            "credential file is not mode 0600"
        );
    }
    #[cfg(not(unix))]
    ensure!(path.is_file(), "credential file missing");
    Ok(())
}

#[tokio::test]
async fn headless_discovery_dcr_pkce_and_lifecycle() -> Result<()> {
    let (mock, _server) = server(false).await?;
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let endpoint = mock.resource();
    let start = [
        "start",
        "local",
        "--endpoint",
        &endpoint,
        "--redirect-uri",
        REDIRECT,
        "--scope",
        "read",
    ];
    let output = run(home, &start, None).await?;
    let pending = success(&output, &mock)?;
    let id = pending["session_id"]
        .as_str()
        .ok_or_else(|| anyhow!("missing session ID"))?;
    let path = session_file(home, id);
    private(&path)?;
    let stored: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let verifier = stored["verifier"]
        .as_str()
        .ok_or_else(|| anyhow!("missing PKCE verifier"))?;
    redacted(&output, &mock, &[verifier])?;
    let good = callback(
        &Url::parse(pending["authorization_url"].as_str().unwrap_or_default())?,
        &mock,
    )?;
    let complete = ["complete", "local", "--session-id", id];
    for (field, wrong, expected) in [
        ("state", "bad-state", "state"),
        ("iss", "https://different.invalid", "issuer"),
    ] {
        let mut bad = good.clone();
        let pairs = good
            .query_pairs()
            .into_owned()
            .filter(|(k, _)| k != field)
            .collect::<Vec<_>>();
        bad.query_pairs_mut()
            .clear()
            .extend_pairs(pairs)
            .append_pair(field, wrong);
        let output = run(home, &complete, Some(bad.as_str())).await?;
        redacted(&output, &mock, &[verifier])?;
        ensure!(
            !output.status.success() && String::from_utf8_lossy(&output.stderr).contains(expected),
            "mismatched callback was not rejected"
        );
    }
    ensure!(
        mock.exchanges.load(SeqCst) == 0,
        "invalid response attempted token exchange"
    );
    let (first, second) = tokio::join!(
        run(home, &complete, Some(good.as_str())),
        run(home, &complete, Some(good.as_str()))
    );
    let (first, second) = (first?, second?);
    redacted(&first, &mock, &[verifier])?;
    redacted(&second, &mock, &[verifier])?;
    ensure!(
        first.status.success() != second.status.success() && mock.exchanges.load(SeqCst) == 1,
        "OAuth session was not single use"
    );
    ensure!(
        !path.exists() && mock.registrations.load(SeqCst) == 1,
        "DCR or session consumption failed"
    );
    let credentials = home.join("holon/credentials.json");
    private(&credentials)?;
    success(&run(home, &["refresh", "local"], None).await?, &mock)?;
    let stored: Value = serde_json::from_slice(&fs::read(&credentials)?)?;
    ensure!(
        stored["profiles"]["local"]["oauth"]["access_token"].as_str() == Some(&mock.rotated_access),
        "refresh did not update stored access token"
    );
    ensure!(
        stored["profiles"]["local"]["oauth"]["refresh_token"].as_str() == Some(&mock.refresh),
        "refresh did not preserve the refresh token"
    );

    let pending = success(&run(home, &start, None).await?, &mock)?;
    let id = pending["session_id"].as_str().unwrap_or_default();
    let path = session_file(home, id);
    let mut expired: Value = serde_json::from_slice(&fs::read(&path)?)?;
    expired["created_at"] = json!(1);
    expired["expires_at"] = json!(901);
    fs::write(&path, serde_json::to_vec(&expired)?)?;
    let output = run(
        home,
        &["complete", "local", "--session-id", id],
        Some(good.as_str()),
    )
    .await?;
    redacted(&output, &mock, &[verifier])?;
    ensure!(
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr).contains("expired")
            && !path.exists(),
        "expired session was not rejected and removed"
    );

    let pending = success(&run(home, &start, None).await?, &mock)?;
    let id = pending["session_id"].as_str().unwrap_or_default();
    // The mock rejects this exchange with an error body containing a token.
    let output = run(
        home,
        &["complete", "local", "--session-id", id],
        Some("incorrect-opaque-code"),
    )
    .await?;
    redacted(&output, &mock, &[verifier])?;
    ensure!(
        !output.status.success() && !session_file(home, id).exists(),
        "failed exchange did not consume the session"
    );

    let pending = success(&run(home, &start, None).await?, &mock)?;
    let id = pending["session_id"].as_str().unwrap_or_default();
    let status = success(&run(home, &["logout", "local"], None).await?, &mock)?;
    ensure!(
        status["configured"] == false && !session_file(home, id).exists(),
        "logout did not remove local sessions"
    );
    let stored: Value = serde_json::from_slice(&fs::read(&credentials)?)?;
    ensure!(
        stored["profiles"]["local"].is_null() && !home.join(".uxc").exists(),
        "logout retained a profile or accessed a legacy store"
    );
    Ok(())
}

#[tokio::test]
async fn browser_loopback_accepts_only_the_bound_callback() -> Result<()> {
    let (mock, _server) = server(true).await?;
    let home = tempfile::tempdir()?;
    let mut process = cli(home.path())
        .args(["login", "local", "--endpoint", &mock.resource()])
        .spawn()?;
    let mut stderr = BufReader::new(
        process
            .stderr
            .take()
            .ok_or_else(|| anyhow!("missing CLI stderr"))?,
    )
    .lines();
    let authorize = timeout(LIMIT, async {
        while let Some(line) = stderr.next_line().await? {
            if line.starts_with(&mock.base) {
                return Ok::<_, anyhow::Error>(Url::parse(&line)?);
            }
        }
        Err(anyhow!("CLI did not announce an authorization URL"))
    })
    .await??;
    let valid = callback(&authorize, &mock)?;
    ensure!(
        valid.host_str() == Some("127.0.0.1"),
        "OAuth callback is not loopback"
    );
    let mut invalid = valid.clone();
    invalid.query_pairs_mut().append_pair("state", "duplicate");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(LIMIT)
        .build()?;
    let response = client
        .get(invalid)
        .send()
        .await
        .map_err(|_| anyhow!("could not reach local callback"))?;
    ensure!(
        response.status() == StatusCode::BAD_REQUEST,
        "duplicate state was accepted"
    );
    let response = client
        .get(valid)
        .send()
        .await
        .map_err(|_| anyhow!("could not reach local callback"))?;
    ensure!(
        response.status().is_success(),
        "valid loopback callback rejected"
    );
    success(&timeout(LIMIT, process.wait_with_output()).await??, &mock)?;
    ensure!(
        mock.exchanges.load(SeqCst) == 1 && !home.path().join(".uxc").exists(),
        "unexpected token exchange or legacy store"
    );
    Ok(())
}

#[tokio::test]
async fn device_code_and_client_credentials_use_isolated_profiles() -> Result<()> {
    let (mock, _server) = server(true).await?;
    let home = tempfile::tempdir()?;
    let resource = mock.resource();
    let device = run(
        home.path(),
        &[
            "login",
            "device",
            "--endpoint",
            &resource,
            "--flow",
            "device_code",
            "--client-id",
            CLIENT,
        ],
        None,
    )
    .await?;
    success(&device, &mock)?;
    ensure!(
        mock.device_polls.load(SeqCst) == 2,
        "device authorization did not wait for approval"
    );
    ensure!(
        mock.registrations.load(SeqCst) == 0,
        "explicit --client-id must skip client registration"
    );
    let machine = run(
        home.path(),
        &[
            "login",
            "machine",
            "--endpoint",
            &resource,
            "--flow",
            "client_credentials",
            "--client-id",
            CLIENT,
            "--client-secret-stdin",
        ],
        Some(&mock.client_secret),
    )
    .await?;
    success(&machine, &mock)?;
    ensure!(
        !home.path().join(".uxc").exists(),
        "legacy credential store created"
    );
    Ok(())
}

#[tokio::test]
async fn device_code_registration_omits_redirect_uris_by_default() -> Result<()> {
    let (mock, _server) = server(true).await?;
    let home = tempfile::tempdir()?;
    let resource = mock.resource();
    let output = run(
        home.path(),
        &[
            "login",
            "device",
            "--endpoint",
            &resource,
            "--flow",
            "device_code",
        ],
        None,
    )
    .await?;
    success(&output, &mock)?;
    let registered = mock
        .last_registration
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| anyhow!("no registration request"))?;
    ensure!(
        registered.get("redirect_uris").is_none()
            && registered["grant_types"]
                == json!([
                    "urn:ietf:params:oauth:grant-type:device_code",
                    "refresh_token"
                ])
            && registered["response_types"] == json!([]),
        "default device code registration changed: {registered}"
    );
    ensure!(
        mock.registrations.load(SeqCst) == 1 && mock.device_requests.load(SeqCst) == 1,
        "device code login did not register once before requesting a device code"
    );
    Ok(())
}

#[tokio::test]
async fn device_code_registration_redirect_uri_is_diagnosed_then_accepted() -> Result<()> {
    // The server omits the device endpoint from metadata and, like some
    // providers, rejects dynamic registration without a non-empty `redirect_uris`.
    let (mock, _server) = start_mock(MockOptions {
        well_known: true,
        registration: RegistrationPolicy::RequireRedirect,
        ..Default::default()
    })
    .await?;
    let home = tempfile::tempdir()?;
    let resource = mock.resource();
    let device_endpoint = format!("{}/device", mock.base);
    let credentials = home.path().join("holon/credentials.json");
    let mut login = vec![
        "login",
        "weibo",
        "--endpoint",
        &resource,
        "--flow",
        "device_code",
        "--scope",
        "mcp",
        "--device-authorization-endpoint",
        &device_endpoint,
    ];

    let rejected = run(home.path(), &login, None).await?;
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    redacted(&rejected, &mock, &[])?;
    ensure!(
        !rejected.status.success()
            && [
                "OAuth client registration",
                "HTTP 400",
                "invalid_client_metadata",
                "non-empty `redirect_uris`",
                "--registration-redirect-uri",
            ]
            .iter()
            .all(|expected| stderr.contains(expected)),
        "missing registration redirect URI was not diagnosed: {stderr}"
    );
    ensure!(
        mock.device_requests.load(SeqCst) == 0,
        "device authorization was requested after a rejected registration"
    );
    let stored = match fs::read(&credentials) {
        Ok(bytes) => Some(serde_json::from_slice::<Value>(&bytes)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    ensure!(
        stored.is_none_or(|stored| stored["profiles"]["weibo"].is_null()),
        "rejected registration left a credential profile behind"
    );

    const REGISTRATION_REDIRECT: &str = "http://127.0.0.1:8765/callback";
    login.extend(["--registration-redirect-uri", REGISTRATION_REDIRECT]);
    let output = run(home.path(), &login, None).await?;
    success(&output, &mock)?;
    let registered = mock
        .last_registration
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| anyhow!("no registration request"))?;
    ensure!(
        registered["redirect_uris"] == json!([REGISTRATION_REDIRECT])
            && registered["grant_types"]
                == json!([
                    "urn:ietf:params:oauth:grant-type:device_code",
                    "refresh_token"
                ])
            && registered["response_types"] == json!([]),
        "unexpected device code registration metadata: {registered}"
    );
    let forms = mock.device_forms.lock().unwrap().clone();
    ensure!(
        forms.len() == 1
            && has(&forms[0], "client_id", CLIENT)
            && has(&forms[0], "scope", "mcp")
            && !forms[0].contains_key("redirect_uri"),
        "device authorization did not use the registered client without a callback: {forms:?}"
    );
    ensure!(
        mock.device_polls.load(SeqCst) == 2,
        "device authorization did not wait for approval"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        stderr.contains(&format!("{}/verify", mock.base)) && stderr.contains("USER-CODE"),
        "device verification instructions were not shown"
    );
    let stored: Value = serde_json::from_slice(&fs::read(&credentials)?)?;
    ensure!(
        stored["profiles"]["weibo"]["oauth"]["access_token"].as_str() == Some(&mock.access),
        "device code login did not store credentials for MCP use"
    );

    // Registration-only and flow callback URIs stay tied to their own flow.
    for (args, expected) in [
        (
            vec![
                "login",
                "weibo",
                "--endpoint",
                &resource,
                "--registration-redirect-uri",
                REGISTRATION_REDIRECT,
            ],
            "--registration-redirect-uri",
        ),
        (
            vec![
                "login",
                "weibo",
                "--endpoint",
                &resource,
                "--flow",
                "device_code",
                "--redirect-uri",
                REDIRECT,
            ],
            "--redirect-uri",
        ),
    ] {
        let output = run(home.path(), &args, None).await?;
        ensure!(
            !output.status.success() && String::from_utf8_lossy(&output.stderr).contains(expected),
            "mismatched redirect option was accepted"
        );
    }
    ensure!(
        mock.registrations.load(SeqCst) == 1,
        "a mismatched redirect option reached client registration"
    );
    Ok(())
}

#[tokio::test]
async fn device_code_registration_rejection_without_description_follows_the_request() -> Result<()>
{
    // Some servers reject a registration with only the `invalid_redirect_uri`
    // code, so the hint has to come from what the CLI sent, not server text.
    let (mock, _server) = start_mock(MockOptions {
        well_known: true,
        registration: RegistrationPolicy::RejectRedirect,
        ..Default::default()
    })
    .await?;
    let home = tempfile::tempdir()?;
    let resource = mock.resource();
    let device_endpoint = format!("{}/device", mock.base);
    let mut login = vec![
        "login",
        "weibo",
        "--endpoint",
        &resource,
        "--flow",
        "device_code",
        "--scope",
        "mcp",
        "--device-authorization-endpoint",
        &device_endpoint,
    ];

    let rejected = run(home.path(), &login, None).await?;
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    redacted(&rejected, &mock, &[])?;
    ensure!(
        !rejected.status.success()
            && [
                "OAuth client registration",
                "HTTP 400",
                "invalid_redirect_uri",
                "pass --registration-redirect-uri",
            ]
            .iter()
            .all(|expected| stderr.contains(expected))
            && !stderr.contains("registered for this client"),
        "an undescribed registration rejection was not diagnosed: {stderr}"
    );
    ensure!(
        mock.device_requests.load(SeqCst) == 0,
        "device authorization was requested after a rejected registration"
    );

    // The same code after a registration-only URI was sent rejects that URI.
    login.extend([
        "--registration-redirect-uri",
        "http://127.0.0.1:8765/callback",
    ]);
    let rejected = run(home.path(), &login, None).await?;
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    ensure!(
        !rejected.status.success()
            && stderr.contains("rejected the redirect URI registered for this client")
            && !stderr.contains("pass --registration-redirect-uri"),
        "a rejected registration-only redirect URI was not diagnosed: {stderr}"
    );
    Ok(())
}

#[tokio::test]
async fn oauth_family_matches_across_callers_with_provenance_and_redaction() -> Result<()> {
    use holon::types::{HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AUTHORITY_CLASS_ENV};

    let (mock, _server) = server(false).await?;
    let resource = mock.resource();

    // Malformed caller context fails closed without touching local state.
    let bad_home = tempfile::tempdir()?;
    let mut bad = cli(bad_home.path());
    bad.env(HOLON_CALLER_AGENT_ID_ENV, "bad/id")
        .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction")
        .args(["logout", "demo"]);
    let bad_out = timeout(LIMIT, bad.output()).await??;
    ensure!(!bad_out.status.success(), "malformed caller must fail");
    ensure!(
        String::from_utf8_lossy(&bad_out.stderr).contains(HOLON_CALLER_AGENT_ID_ENV),
        "malformed caller error must mention {HOLON_CALLER_AGENT_ID_ENV}"
    );

    let run_with_caller =
        |home: &Path, caller: Option<&str>, args: &[&str], input: Option<&str>| {
            let home = home.to_path_buf();
            let caller = caller.map(str::to_owned);
            let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            let input = input.map(str::to_owned);
            async move {
                let mut cmd = cli(&home);
                cmd.env("RUST_LOG", "debug");
                if let Some(id) = caller {
                    cmd.env(HOLON_CALLER_AGENT_ID_ENV, id)
                        .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
                }
                cmd.args(&args);
                if input.is_some() {
                    cmd.stdin(Stdio::piped());
                }
                let mut child = cmd.spawn()?;
                if let Some(input) = input {
                    child
                        .stdin
                        .take()
                        .ok_or_else(|| anyhow!("stdin missing"))?
                        .write_all(format!("{input}\n").as_bytes())
                        .await?;
                }
                Ok::<Output, anyhow::Error>(timeout(LIMIT, child.wait_with_output()).await??)
            }
        };

    for caller in [None, Some("peer-a"), Some("peer-b")] {
        let dir = tempfile::tempdir()?;
        let home = dir.path();

        // --offline remains rejected identically across all callers.
        let mut offline_cmd = Command::new(env!("CARGO_BIN_EXE_holon"));
        offline_cmd
            .env_clear()
            .env("HOME", home)
            .env("HOLON_HOME", home.join("holon"))
            .env("PATH", home)
            .args([
                "config",
                "credentials",
                "--offline",
                "oauth",
                "logout",
                "demo",
            ]);
        if let Some(id) = caller {
            offline_cmd
                .env(HOLON_CALLER_AGENT_ID_ENV, id)
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
        }
        let offline_out = timeout(LIMIT, offline_cmd.output()).await??;
        ensure!(
            !offline_out.status.success(),
            "--offline must fail for oauth"
        );
        ensure!(
            String::from_utf8_lossy(&offline_out.stderr).contains("--offline is not supported"),
            "unexpected offline oauth diagnostic"
        );

        let start_args = [
            "start",
            "local",
            "--endpoint",
            &resource,
            "--redirect-uri",
            REDIRECT,
            "--scope",
            "read",
        ];

        // 1. Success flow: start -> complete -> refresh -> logout
        let start_out = run_with_caller(home, caller, &start_args, None).await?;
        let pending = success(&start_out, &mock)?;
        ensure!(
            String::from_utf8_lossy(&start_out.stderr).contains(&format!("caller={caller:?}")),
            "start did not record caller provenance"
        );
        let id = pending["session_id"]
            .as_str()
            .ok_or_else(|| anyhow!("missing session ID"))?;
        let good = callback(
            &Url::parse(pending["authorization_url"].as_str().unwrap_or_default())?,
            &mock,
        )?;
        let complete_out = run_with_caller(
            home,
            caller,
            &["complete", "local", "--session-id", id],
            Some(good.as_str()),
        )
        .await?;
        let completed = success(&complete_out, &mock)?;
        ensure!(completed["configured"] == true && completed["kind"] == "oauth");
        ensure!(
            String::from_utf8_lossy(&complete_out.stderr).contains(&format!("caller={caller:?}")),
            "complete did not record caller provenance"
        );

        let refresh_out = run_with_caller(home, caller, &["refresh", "local"], None).await?;
        let refreshed = success(&refresh_out, &mock)?;
        ensure!(refreshed["configured"] == true && refreshed["kind"] == "oauth");
        ensure!(
            String::from_utf8_lossy(&refresh_out.stderr).contains(&format!("caller={caller:?}")),
            "refresh did not record caller provenance"
        );

        // 2. Provider rejection (failed token exchange consumes session & redacts secret).
        let reject_start = run_with_caller(home, caller, &start_args, None).await?;
        let reject_id = success(&reject_start, &mock)?["session_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let reject_out = run_with_caller(
            home,
            caller,
            &["complete", "local", "--session-id", &reject_id],
            Some("denied-code"),
        )
        .await?;
        redacted(&reject_out, &mock, &[])?;
        ensure!(
            !reject_out.status.success() && !session_file(home, &reject_id).exists(),
            "provider rejection failed or left session behind for caller={caller:?}"
        );

        // 3. Expired session rejection (consumes expired session & redacts secret).
        let exp_start = run_with_caller(home, caller, &start_args, None).await?;
        let exp_id = success(&exp_start, &mock)?["session_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let exp_path = session_file(home, &exp_id);
        let mut expired: Value = serde_json::from_slice(&fs::read(&exp_path)?)?;
        expired["created_at"] = json!(1);
        expired["expires_at"] = json!(901);
        fs::write(&exp_path, serde_json::to_vec(&expired)?)?;
        let exp_out = run_with_caller(
            home,
            caller,
            &["complete", "local", "--session-id", &exp_id],
            Some(good.as_str()),
        )
        .await?;
        redacted(&exp_out, &mock, &[])?;
        ensure!(
            !exp_out.status.success()
                && String::from_utf8_lossy(&exp_out.stderr).contains("expired")
                && !exp_path.exists(),
            "expired session was not rejected for caller={caller:?}"
        );

        // 4. Logout removes local OAuth profile and logs caller provenance.
        let logout_out = run_with_caller(home, caller, &["logout", "local"], None).await?;
        let logged_out = success(&logout_out, &mock)?;
        ensure!(logged_out["configured"] == false && logged_out["kind"] == "oauth");
        ensure!(
            String::from_utf8_lossy(&logout_out.stderr).contains(&format!("caller={caller:?}")),
            "logout did not record caller provenance"
        );

        // 5. Non-browser login (--flow client_credentials) works identically across callers.
        let login_out = run_with_caller(
            home,
            caller,
            &[
                "login",
                "machine",
                "--endpoint",
                &resource,
                "--flow",
                "client_credentials",
                "--client-id",
                CLIENT,
                "--client-secret-stdin",
            ],
            Some(&mock.client_secret),
        )
        .await?;
        let logged_in = success(&login_out, &mock)?;
        ensure!(logged_in["configured"] == true && logged_in["kind"] == "oauth");
        ensure!(
            String::from_utf8_lossy(&login_out.stderr).contains(&format!("caller={caller:?}")),
            "login did not record caller provenance"
        );
    }
    Ok(())
}

async fn send_mcp_initialize(resource: &str, access_token: &str) -> Result<reqwest::Response> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(LIMIT)
        .build()?;
    client
        .post(resource)
        .bearer_auth(access_token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "holon-test", "version": "0.1.0" },
            },
        }))
        .send()
        .await
        .map_err(|err| anyhow!("mock MCP initialize request failed: {err}"))
}

#[tokio::test]
async fn prm_scopes_supported_defaults_and_explicit_scope_override() -> Result<()> {
    // PRM advertises openid + read + write, AS advertises a narrower list,
    // and the mock MCP endpoint requires a token issued with `openid`.
    let (mock, _server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: true,
        resource_scopes_supported: Some(vec!["openid".into(), "read".into(), "write".into()]),
        server_scopes_supported: Some(vec!["read".into()]),
        require_openid_for_mcp: true,
        ..Default::default()
    })
    .await?;
    let home = tempfile::tempdir()?;
    let resource = mock.resource();
    let credentials = home.path().join("holon/credentials.json");

    // 1. Omitting --scope on `oauth start` requests all PRM scopes_supported
    //    and yields a token accepted by MCP `initialize`.
    let pending = success(
        &run(
            home.path(),
            &[
                "start",
                "reader",
                "--endpoint",
                &resource,
                "--redirect-uri",
                REDIRECT,
            ],
            None,
        )
        .await?,
        &mock,
    )?;
    ensure!(
        pending["scopes"] == json!(["openid", "read", "write"]),
        "unexpected default start scopes: {pending}"
    );
    let authorize = Url::parse(pending["authorization_url"].as_str().unwrap_or_default())?;
    let params: FormFields = authorize.query_pairs().into_owned().collect();
    ensure!(
        has(&params, "scope", "openid read write"),
        "authorization URL did not request PRM scopes_supported: {params:?}"
    );
    let good = callback(&authorize, &mock)?;
    let id = pending["session_id"]
        .as_str()
        .ok_or_else(|| anyhow!("missing session ID"))?;
    let completed = success(
        &run(
            home.path(),
            &["complete", "reader", "--session-id", id],
            Some(good.as_str()),
        )
        .await?,
        &mock,
    )?;
    ensure!(
        completed["scopes"] == json!(["openid", "read", "write"]),
        "completed profile did not retain PRM scopes: {completed}"
    );
    let stored: Value = serde_json::from_slice(&fs::read(&credentials)?)?;
    let access_token = stored["profiles"]["reader"]["oauth"]["access_token"]
        .as_str()
        .ok_or_else(|| anyhow!("missing stored access token"))?;
    let init_resp = send_mcp_initialize(&resource, access_token).await?;
    ensure!(
        init_resp.status().is_success(),
        "MCP initialize rejected token issued with default PRM scopes ({})",
        init_resp.status()
    );
    let init_body: Value = init_resp.json().await?;
    ensure!(
        init_body["result"]["serverInfo"]["name"] == "mock-mcp",
        "unexpected MCP initialize response: {init_body}"
    );

    // 2. Omitting --scope on loopback `oauth login` uses the same PRM defaults.
    let mut process = cli(home.path())
        .args(["login", "reader-loopback", "--endpoint", &resource])
        .spawn()?;
    let mut stderr = BufReader::new(
        process
            .stderr
            .take()
            .ok_or_else(|| anyhow!("missing CLI stderr"))?,
    )
    .lines();
    let loopback_authorize = timeout(LIMIT, async {
        while let Some(line) = stderr.next_line().await? {
            if line.starts_with(&mock.base) {
                return Ok::<_, anyhow::Error>(Url::parse(&line)?);
            }
        }
        Err(anyhow!("CLI did not announce an authorization URL"))
    })
    .await??;
    let loopback_params: FormFields = loopback_authorize.query_pairs().into_owned().collect();
    ensure!(
        has(&loopback_params, "scope", "openid read write"),
        "loopback login authorization URL did not request PRM scopes_supported: {loopback_params:?}"
    );
    let loopback_valid = callback(&loopback_authorize, &mock)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(LIMIT)
        .build()?;
    let cb_resp = client.get(loopback_valid).send().await?;
    ensure!(
        cb_resp.status().is_success(),
        "valid loopback callback rejected"
    );
    let loopback_done = success(&timeout(LIMIT, process.wait_with_output()).await??, &mock)?;
    ensure!(
        loopback_done["scopes"] == json!(["openid", "read", "write"]),
        "loopback login did not retain PRM scopes: {loopback_done}"
    );
    let stored: Value = serde_json::from_slice(&fs::read(&credentials)?)?;
    let loopback_token = stored["profiles"]["reader-loopback"]["oauth"]["access_token"]
        .as_str()
        .ok_or_else(|| anyhow!("missing loopback access token"))?;
    let loopback_init = send_mcp_initialize(&resource, loopback_token).await?;
    ensure!(
        loopback_init.status().is_success(),
        "MCP initialize rejected loopback token issued with default PRM scopes"
    );

    // 3. Explicit --scope read --scope write requests only those two scopes
    //    without merging PRM scopes, so the openid-gated MCP endpoint rejects it.
    let restricted = success(
        &run(
            home.path(),
            &[
                "start",
                "reader-explicit",
                "--endpoint",
                &resource,
                "--redirect-uri",
                REDIRECT,
                "--scope",
                "read",
                "--scope",
                "write",
            ],
            None,
        )
        .await?,
        &mock,
    )?;
    ensure!(
        restricted["scopes"] == json!(["read", "write"]),
        "explicit --scope was merged with metadata scopes: {restricted}"
    );
    let restricted_authorize =
        Url::parse(restricted["authorization_url"].as_str().unwrap_or_default())?;
    let restricted_params: FormFields = restricted_authorize.query_pairs().into_owned().collect();
    ensure!(
        has(&restricted_params, "scope", "read write"),
        "explicit --scope authorization URL unexpected: {restricted_params:?}"
    );
    let restricted_cb = callback(&restricted_authorize, &mock)?;
    let restricted_id = restricted["session_id"]
        .as_str()
        .ok_or_else(|| anyhow!("missing session ID"))?;
    let restricted_done = success(
        &run(
            home.path(),
            &["complete", "reader-explicit", "--session-id", restricted_id],
            Some(restricted_cb.as_str()),
        )
        .await?,
        &mock,
    )?;
    ensure!(
        restricted_done["scopes"] == json!(["read", "write"]),
        "explicit --scope completed profile unexpected: {restricted_done}"
    );
    let stored: Value = serde_json::from_slice(&fs::read(&credentials)?)?;
    let restricted_token = stored["profiles"]["reader-explicit"]["oauth"]["access_token"]
        .as_str()
        .ok_or_else(|| anyhow!("missing restricted access token"))?;
    let rejected_init = send_mcp_initialize(&resource, restricted_token).await?;
    ensure!(
        rejected_init.status() == StatusCode::UNAUTHORIZED,
        "mock MCP initialize should reject token without openid scope, got {}",
        rejected_init.status()
    );
    Ok(())
}

#[tokio::test]
async fn scopes_supported_fallback_and_non_pkce_flows() -> Result<()> {
    // 1. PRM omits scopes_supported -> falls back to AS metadata scopes_supported
    //    (deduplicated) across start, device_code, and client_credentials;
    //    explicit --scope overrides without merging.
    let (as_mock, _as_server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: true,
        resource_scopes_supported: None,
        server_scopes_supported: Some(vec!["openid".into(), "read".into(), "read".into()]),
        ..Default::default()
    })
    .await?;
    let home = tempfile::tempdir()?;
    let as_resource = as_mock.resource();

    let pending = success(
        &run(
            home.path(),
            &[
                "start",
                "as-start",
                "--endpoint",
                &as_resource,
                "--redirect-uri",
                REDIRECT,
            ],
            None,
        )
        .await?,
        &as_mock,
    )?;
    ensure!(pending["scopes"] == json!(["openid", "read"]));
    let params: FormFields = Url::parse(pending["authorization_url"].as_str().unwrap_or_default())?
        .query_pairs()
        .into_owned()
        .collect();
    ensure!(has(&params, "scope", "openid read"));

    let device_out = success(
        &run(
            home.path(),
            &[
                "login",
                "as-device",
                "--endpoint",
                &as_resource,
                "--flow",
                "device_code",
                "--client-id",
                CLIENT,
            ],
            None,
        )
        .await?,
        &as_mock,
    )?;
    ensure!(device_out["scopes"] == json!(["openid", "read"]));
    {
        let device_forms = as_mock.device_forms.lock().unwrap();
        ensure!(
            device_forms.len() == 1 && has(&device_forms[0], "scope", "openid read"),
            "device_code did not fall back to AS scopes_supported: {device_forms:?}"
        );
    }

    let cc_out = success(
        &run(
            home.path(),
            &[
                "login",
                "as-cc",
                "--endpoint",
                &as_resource,
                "--flow",
                "client_credentials",
                "--client-id",
                CLIENT,
                "--client-secret-stdin",
            ],
            Some(&as_mock.client_secret),
        )
        .await?,
        &as_mock,
    )?;
    ensure!(cc_out["scopes"] == json!(["openid", "read"]));
    {
        let token_forms = as_mock.token_forms.lock().unwrap();
        let cc_form = token_forms
            .iter()
            .rev()
            .find(|form| has(form, "grant_type", "client_credentials"))
            .ok_or_else(|| anyhow!("missing client_credentials token request"))?;
        ensure!(
            has(cc_form, "scope", "openid read"),
            "client_credentials did not fall back to AS scopes_supported: {cc_form:?}"
        );
    }

    // Explicit --scope overrides metadata on non-PKCE flows without merging.
    let explicit_device = success(
        &run(
            home.path(),
            &[
                "login",
                "as-device-explicit",
                "--endpoint",
                &as_resource,
                "--flow",
                "device_code",
                "--client-id",
                CLIENT,
                "--scope",
                "write",
            ],
            None,
        )
        .await?,
        &as_mock,
    )?;
    ensure!(explicit_device["scopes"] == json!(["write"]));
    {
        let device_forms = as_mock.device_forms.lock().unwrap();
        ensure!(
            device_forms
                .last()
                .is_some_and(|form| has(form, "scope", "write")),
            "explicit --scope on device_code was merged with metadata: {device_forms:?}"
        );
    }

    let explicit_cc = success(
        &run(
            home.path(),
            &[
                "login",
                "as-cc-explicit",
                "--endpoint",
                &as_resource,
                "--flow",
                "client_credentials",
                "--client-id",
                CLIENT,
                "--client-secret-stdin",
                "--scope",
                "write",
            ],
            Some(&as_mock.client_secret),
        )
        .await?,
        &as_mock,
    )?;
    ensure!(explicit_cc["scopes"] == json!(["write"]));
    {
        let token_forms = as_mock.token_forms.lock().unwrap();
        let cc_form = token_forms
            .iter()
            .rev()
            .find(|form| has(form, "grant_type", "client_credentials"))
            .ok_or_else(|| anyhow!("missing explicit client_credentials token request"))?;
        ensure!(
            has(cc_form, "scope", "write"),
            "explicit --scope on client_credentials was merged with metadata: {cc_form:?}"
        );
    }

    // 2. PRM scopes_supported applies to device_code and client_credentials as well.
    let (prm_mock, _prm_server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: true,
        resource_scopes_supported: Some(vec!["openid".into(), "read".into(), "write".into()]),
        server_scopes_supported: Some(vec!["read".into()]),
        ..Default::default()
    })
    .await?;
    let prm_resource = prm_mock.resource();
    let prm_device = success(
        &run(
            home.path(),
            &[
                "login",
                "prm-device",
                "--endpoint",
                &prm_resource,
                "--flow",
                "device_code",
                "--client-id",
                CLIENT,
            ],
            None,
        )
        .await?,
        &prm_mock,
    )?;
    ensure!(prm_device["scopes"] == json!(["openid", "read", "write"]));
    ensure!(
        prm_mock
            .device_forms
            .lock()
            .unwrap()
            .last()
            .is_some_and(|form| has(form, "scope", "openid read write")),
        "device_code did not prefer PRM scopes_supported"
    );

    let prm_cc = success(
        &run(
            home.path(),
            &[
                "login",
                "prm-cc",
                "--endpoint",
                &prm_resource,
                "--flow",
                "client_credentials",
                "--client-id",
                CLIENT,
                "--client-secret-stdin",
            ],
            Some(&prm_mock.client_secret),
        )
        .await?,
        &prm_mock,
    )?;
    ensure!(prm_cc["scopes"] == json!(["openid", "read", "write"]));
    ensure!(
        prm_mock
            .token_forms
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|form| has(form, "grant_type", "client_credentials"))
            .is_some_and(|form| has(form, "scope", "openid read write")),
        "client_credentials did not prefer PRM scopes_supported"
    );

    // 3. Neither PRM nor AS declares scopes_supported -> omit `scope` parameter.
    let (none_mock, _none_server) = server(true).await?;
    let none_resource = none_mock.resource();
    let none_start = success(
        &run(
            home.path(),
            &[
                "start",
                "none-start",
                "--endpoint",
                &none_resource,
                "--redirect-uri",
                REDIRECT,
            ],
            None,
        )
        .await?,
        &none_mock,
    )?;
    ensure!(none_start["scopes"] == json!([]));
    let none_params: FormFields =
        Url::parse(none_start["authorization_url"].as_str().unwrap_or_default())?
            .query_pairs()
            .into_owned()
            .collect();
    ensure!(
        !none_params.contains_key("scope"),
        "start sent scope parameter when neither PRM nor AS advertised scopes_supported: {none_params:?}"
    );

    success(
        &run(
            home.path(),
            &[
                "login",
                "none-device",
                "--endpoint",
                &none_resource,
                "--flow",
                "device_code",
                "--client-id",
                CLIENT,
            ],
            None,
        )
        .await?,
        &none_mock,
    )?;
    ensure!(
        none_mock
            .device_forms
            .lock()
            .unwrap()
            .last()
            .is_some_and(|form| !form.contains_key("scope")),
        "device_code sent scope parameter when neither metadata advertised scopes_supported"
    );

    success(
        &run(
            home.path(),
            &[
                "login",
                "none-cc",
                "--endpoint",
                &none_resource,
                "--flow",
                "client_credentials",
                "--client-id",
                CLIENT,
                "--client-secret-stdin",
            ],
            Some(&none_mock.client_secret),
        )
        .await?,
        &none_mock,
    )?;
    ensure!(
        none_mock
            .token_forms
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|form| has(form, "grant_type", "client_credentials"))
            .is_some_and(|form| !form.contains_key("scope")),
        "client_credentials sent scope parameter when neither metadata advertised scopes_supported"
    );

    Ok(())
}

#[tokio::test]
async fn device_code_dcr_response_types_matrix_and_guardrails() -> Result<()> {
    const REGISTRATION_REDIRECT: &str = "http://127.0.0.1:8765/callback";
    let home = tempfile::tempdir()?;

    // 1. registration_redirect_uri present + response_types_supported contains "code"
    //    -> sends response_types: ["code"], keeps device_code + refresh_token public client.
    let (weibo_mock, _weibo_server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: false,
        registration: RegistrationPolicy::RequireRedirectAndCode,
        resource_scopes_supported: Some(vec!["mcp".into()]),
        server_response_types_supported: Some(vec!["code".into()]),
        ..Default::default()
    })
    .await?;
    let weibo_resource = weibo_mock.resource();
    let weibo_device = format!("{}/device", weibo_mock.base);
    let output = run(
        home.path(),
        &[
            "login",
            "weibo-dcr-code",
            "--endpoint",
            &weibo_resource,
            "--flow",
            "device_code",
            "--device-authorization-endpoint",
            &weibo_device,
            "--registration-redirect-uri",
            REGISTRATION_REDIRECT,
        ],
        None,
    )
    .await?;
    success(&output, &weibo_mock)?;
    let registered = weibo_mock
        .last_registration
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| anyhow!("no registration request"))?;
    ensure!(
        registered["response_types"] == json!(["code"])
            && registered["redirect_uris"] == json!([REGISTRATION_REDIRECT])
            && registered["grant_types"]
                == json!([
                    "urn:ietf:params:oauth:grant-type:device_code",
                    "refresh_token"
                ])
            && registered["token_endpoint_auth_method"] == "none",
        "unexpected Weibo-like device code DCR payload: {registered}"
    );
    ensure!(
        weibo_mock.registration_attempts.load(SeqCst) == 1
            && weibo_mock.registrations.load(SeqCst) == 1
            && weibo_mock.device_requests.load(SeqCst) == 1,
        "expected exactly one registration and one device request"
    );

    // 2. response_types_supported contains "code" WITHOUT registration_redirect_uri
    //    -> keeps response_types: [] and omits redirect_uris.
    let (no_uri_mock, _no_uri_server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: true,
        registration: RegistrationPolicy::Accept,
        server_response_types_supported: Some(vec!["code".into()]),
        ..Default::default()
    })
    .await?;
    let no_uri_resource = no_uri_mock.resource();
    success(
        &run(
            home.path(),
            &[
                "login",
                "device-no-uri",
                "--endpoint",
                &no_uri_resource,
                "--flow",
                "device_code",
            ],
            None,
        )
        .await?,
        &no_uri_mock,
    )?;
    let no_uri_reg = no_uri_mock
        .last_registration
        .lock()
        .unwrap()
        .clone()
        .unwrap();
    ensure!(
        no_uri_reg["response_types"] == json!([]) && no_uri_reg.get("redirect_uris").is_none(),
        "device_code without registration_redirect_uri must keep empty response_types: {no_uri_reg}"
    );

    // 3. registration_redirect_uri present + response_types_supported missing -> keeps [].
    let (missing_rt_mock, _missing_rt_server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: true,
        registration: RegistrationPolicy::Accept,
        server_response_types_supported: None,
        ..Default::default()
    })
    .await?;
    let missing_rt_resource = missing_rt_mock.resource();
    success(
        &run(
            home.path(),
            &[
                "login",
                "device-missing-rt",
                "--endpoint",
                &missing_rt_resource,
                "--flow",
                "device_code",
                "--registration-redirect-uri",
                REGISTRATION_REDIRECT,
            ],
            None,
        )
        .await?,
        &missing_rt_mock,
    )?;
    let missing_rt_reg = missing_rt_mock
        .last_registration
        .lock()
        .unwrap()
        .clone()
        .unwrap();
    ensure!(
        missing_rt_reg["response_types"] == json!([])
            && missing_rt_reg["redirect_uris"] == json!([REGISTRATION_REDIRECT]),
        "missing response_types_supported must keep response_types []: {missing_rt_reg}"
    );

    // 4. registration_redirect_uri present + response_types_supported does not include exact "code"
    //    (e.g. ["token", "code token"]) -> keeps [].
    let (mismatch_rt_mock, _mismatch_rt_server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: true,
        registration: RegistrationPolicy::Accept,
        server_response_types_supported: Some(vec!["token".into(), "code token".into()]),
        ..Default::default()
    })
    .await?;
    let mismatch_rt_resource = mismatch_rt_mock.resource();
    success(
        &run(
            home.path(),
            &[
                "login",
                "device-mismatch-rt",
                "--endpoint",
                &mismatch_rt_resource,
                "--flow",
                "device_code",
                "--registration-redirect-uri",
                REGISTRATION_REDIRECT,
            ],
            None,
        )
        .await?,
        &mismatch_rt_mock,
    )?;
    let mismatch_rt_reg = mismatch_rt_mock
        .last_registration
        .lock()
        .unwrap()
        .clone()
        .unwrap();
    ensure!(
        mismatch_rt_reg["response_types"] == json!([])
            && mismatch_rt_reg["redirect_uris"] == json!([REGISTRATION_REDIRECT]),
        "mismatched response_types_supported must keep response_types []: {mismatch_rt_reg}"
    );

    // 5. Invalid registration_redirect_uri is rejected before any registration attempt.
    let (invalid_uri_mock, _invalid_uri_server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: true,
        registration: RegistrationPolicy::Accept,
        server_response_types_supported: Some(vec!["code".into()]),
        ..Default::default()
    })
    .await?;
    let invalid_uri_resource = invalid_uri_mock.resource();
    for bad_uri in [
        "http://example.com/callback",
        "https://example.com/callback?foo=bar",
        "https://example.com/callback#frag",
        "https://user:pass@example.com/callback",
    ] {
        let rejected = run(
            home.path(),
            &[
                "login",
                "device-bad-uri",
                "--endpoint",
                &invalid_uri_resource,
                "--flow",
                "device_code",
                "--registration-redirect-uri",
                bad_uri,
            ],
            None,
        )
        .await?;
        ensure!(
            !rejected.status.success(),
            "invalid registration redirect URI {bad_uri} was accepted"
        );
    }
    ensure!(
        invalid_uri_mock.registration_attempts.load(SeqCst) == 0,
        "invalid registration redirect URI must trigger zero registration attempts"
    );

    // 6. Registration rejection sends exactly once (no retry) and redacts provider error text.
    let (reject_mock, _reject_server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: true,
        registration: RegistrationPolicy::RejectCodeResponseType,
        server_response_types_supported: Some(vec!["code".into()]),
        ..Default::default()
    })
    .await?;
    let reject_resource = reject_mock.resource();
    let rejected = run(
        home.path(),
        &[
            "login",
            "device-rejected-once",
            "--endpoint",
            &reject_resource,
            "--flow",
            "device_code",
            "--registration-redirect-uri",
            REGISTRATION_REDIRECT,
        ],
        None,
    )
    .await?;
    redacted(&rejected, &reject_mock, &[])?;
    ensure!(
        !rejected.status.success(),
        "rejected registration unexpectedly succeeded"
    );
    ensure!(
        reject_mock.registration_attempts.load(SeqCst) == 1,
        "rejected registration must not retry; got {} attempts",
        reject_mock.registration_attempts.load(SeqCst)
    );
    ensure!(
        reject_mock.device_requests.load(SeqCst) == 0,
        "device endpoint must not be called after registration rejection"
    );

    // 7. CLI explicit --client-id skips DCR completely (0 registration attempts).
    let (prereg_mock, _prereg_server) = start_mock(MockOptions {
        well_known: true,
        advertise_device: false,
        registration: RegistrationPolicy::RequireRedirectAndCode,
        resource_scopes_supported: Some(vec!["mcp".into()]),
        server_response_types_supported: Some(vec!["code".into()]),
        ..Default::default()
    })
    .await?;
    let prereg_resource = prereg_mock.resource();
    let prereg_device = format!("{}/device", prereg_mock.base);
    success(
        &run(
            home.path(),
            &[
                "login",
                "device-prereg",
                "--endpoint",
                &prereg_resource,
                "--flow",
                "device_code",
                "--client-id",
                CLIENT,
                "--device-authorization-endpoint",
                &prereg_device,
            ],
            None,
        )
        .await?,
        &prereg_mock,
    )?;
    ensure!(
        prereg_mock.registration_attempts.load(SeqCst) == 0
            && prereg_mock.device_requests.load(SeqCst) == 1,
        "CLI --client-id must skip dynamic registration completely"
    );

    Ok(())
}
