use super::tests::{lock_origin, serve_catalog, sha256_hex, OriginGuard};
use crate::config::{credential_store_path, load_credential_store_at, ControlAuthMode};
use crate::host::RuntimeHost;
use crate::http::{router, AppState};
use crate::provider::StubProvider;
use axum::{
    body::{to_bytes, Body},
    extract::{Form, State},
    http::{header, HeaderMap, Request, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use tempfile::tempdir;
use tower::ServiceExt;
use url::Url;

const REMOTE_CALLBACK_BASE_URL: &str = "https://holon.example.com";
const EXPECTED_FIXED_REDIRECT_URI: &str = "https://holon.example.com/oauth/callback";

fn test_state_with_callback(
    home: &Path,
    callback_base_url: &str,
    control_token: Option<&str>,
) -> AppState {
    let config_path = home.join("config.json");
    if !config_path.exists() {
        fs::write(&config_path, r#"{"model":{"default":"openai/gpt-5.4"}}"#).unwrap();
    }
    let mut config = holon_runtime::test_env::load_fixture_config(home).unwrap();
    config.callback_base_url = callback_base_url.to_owned();
    config.control_token = control_token.map(str::to_owned);
    config.control_auth_mode = ControlAuthMode::Auto;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    if control_token.is_some() {
        AppState::for_tcp(host)
    } else {
        AppState::for_unix(host)
    }
}

async fn request_json_with_headers(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let payload = body.map(|value| value.to_string());
    if payload.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let response = app
        .clone()
        .oneshot(
            builder
                .body(Body::from(payload.unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let response_headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let parsed = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            panic!(
                "response body is not JSON ({err}): {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    };
    (status, response_headers, parsed)
}

async fn request_json(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, body) = request_json_with_headers(app, method, uri, &[], body).await;
    (status, body)
}

#[derive(Clone)]
struct ExpectedAuthCode {
    code: String,
    challenge: String,
    redirect_uri: String,
    scope: Option<String>,
}

struct TokenExchangeGate {
    entered_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release_rx: tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

struct MockAuthCodeOAuthServer {
    base: String,
    access_token: String,
    refresh_token: String,
    leaked_provider_secret: String,
    require_issuer: AtomicBool,
    support_pkce_s256: AtomicBool,
    advertise_registration: AtomicBool,
    fail_token_exchange: AtomicBool,
    registrations: AtomicUsize,
    exchanges: AtomicUsize,
    last_registration: Mutex<Option<Value>>,
    expected: Mutex<Option<ExpectedAuthCode>>,
    token_gate: Mutex<Option<Arc<TokenExchangeGate>>>,
}

impl MockAuthCodeOAuthServer {
    fn resource(&self) -> String {
        format!("{}/mcp-http", self.base)
    }

    fn issuer(&self) -> String {
        format!("{}/auth", self.base)
    }
}

async fn start_mock_auth_code_server() -> (Arc<MockAuthCodeOAuthServer>, tokio::task::JoinHandle<()>)
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let state = Arc::new(MockAuthCodeOAuthServer {
        base,
        access_token: "mock-pkce-access-token-secret".into(),
        refresh_token: "mock-pkce-refresh-token-secret".into(),
        leaked_provider_secret: "provider-echoed-secret-must-not-leak".into(),
        require_issuer: AtomicBool::new(true),
        support_pkce_s256: AtomicBool::new(true),
        advertise_registration: AtomicBool::new(true),
        fail_token_exchange: AtomicBool::new(false),
        registrations: AtomicUsize::new(0),
        exchanges: AtomicUsize::new(0),
        last_registration: Mutex::new(None),
        expected: Mutex::new(None),
        token_gate: Mutex::new(None),
    });

    let app = Router::new()
        .route(
            "/mcp-http",
            get(|State(mock): State<Arc<MockAuthCodeOAuthServer>>| async move {
                let challenge = format!(
                    "Bearer realm=\"mock\", resource_metadata=\"{}/resource-meta\"",
                    mock.base
                );
                (
                    StatusCode::UNAUTHORIZED,
                    [(header::WWW_AUTHENTICATE, challenge)],
                )
                    .into_response()
            })
            .post(
                |State(mock): State<Arc<MockAuthCodeOAuthServer>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let expected_auth = format!("Bearer {}", mock.access_token);
                    let actual_auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok());
                    if actual_auth != Some(expected_auth.as_str()) {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({ "error": "invalid_token" })),
                        )
                            .into_response();
                    }
                    let id = body.get("id").cloned().unwrap_or_else(|| json!(1));
                    match body.get("method").and_then(Value::as_str) {
                        Some("initialize") => Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "mock-membase-mcp", "version": "0.1.1" },
                            }
                        }))
                        .into_response(),
                        Some("notifications/initialized") => {
                            StatusCode::ACCEPTED.into_response()
                        }
                        Some("tools/list") => Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "search_memory",
                                    "description": "Search Membase memories",
                                    "inputSchema": { "type": "object" },
                                }]
                            }
                        }))
                        .into_response(),
                        _ => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "unsupported_method" })),
                        )
                            .into_response(),
                    }
                },
            ),
        )
        .route(
            "/resource-meta",
            get(|State(mock): State<Arc<MockAuthCodeOAuthServer>>| async move {
                Json(json!({
                    "resource": mock.resource(),
                    "authorization_servers": [mock.issuer()],
                    "scopes_supported": ["read", "write"],
                }))
            }),
        )
        .route(
            "/.well-known/oauth-authorization-server/auth",
            get(|State(mock): State<Arc<MockAuthCodeOAuthServer>>| async move {
                let mut metadata = json!({
                    "issuer": mock.issuer(),
                    "authorization_endpoint": format!("{}/oauth/authorize", mock.base),
                    "token_endpoint": format!("{}/oauth/token", mock.base),
                    "response_types_supported": ["code"],
                    "grant_types_supported": ["authorization_code", "refresh_token"],
                    "code_challenge_methods_supported": if mock.support_pkce_s256.load(Ordering::SeqCst) {
                        json!(["S256"])
                    } else {
                        json!(["plain"])
                    },
                    "token_endpoint_auth_methods_supported": ["none"],
                    "scopes_supported": ["read", "write"],
                    "authorization_response_iss_parameter_supported": mock.require_issuer.load(Ordering::SeqCst),
                });
                if mock.advertise_registration.load(Ordering::SeqCst) {
                    metadata["registration_endpoint"] = json!(format!("{}/oauth/register", mock.base));
                }
                Json(metadata)
            }),
        )
        .route(
            "/oauth/register",
            post(
                |State(mock): State<Arc<MockAuthCodeOAuthServer>>, Json(body): Json<Value>| async move {
                    mock.registrations.fetch_add(1, Ordering::SeqCst);
                    *mock.last_registration.lock().unwrap() = Some(body);
                    (
                        StatusCode::CREATED,
                        Json(json!({
                            "client_id": "mock-pkce-client",
                            "token_endpoint_auth_method": "none",
                        })),
                    )
                },
            ),
        )
        .route(
            "/oauth/token",
            post(
                |State(mock): State<Arc<MockAuthCodeOAuthServer>>,
                 Form(form): Form<Vec<(String, String)>>| async move {
                    mock.exchanges.fetch_add(1, Ordering::SeqCst);
                    let gate = mock.token_gate.lock().unwrap().clone();
                    if let Some(gate) = gate {
                        if let Some(entered_tx) = gate.entered_tx.lock().unwrap().take() {
                            let _ = entered_tx.send(());
                        }
                        if let Some(release_rx) = gate.release_rx.lock().await.take() {
                            let _ = release_rx.await;
                        }
                    }
                    if mock.fail_token_exchange.load(Ordering::SeqCst) {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": "invalid_grant",
                                "error_description": mock.leaked_provider_secret,
                            })),
                        )
                            .into_response();
                    }
                    let params: HashMap<String, String> = form.into_iter().collect();
                    let expected = mock.expected.lock().unwrap().clone();
                    let Some(expected) = expected else {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "invalid_grant" })),
                        )
                            .into_response();
                    };
                    let verifier = params.get("code_verifier").cloned().unwrap_or_default();
                    let computed_challenge =
                        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                    if params.get("grant_type").map(String::as_str) != Some("authorization_code")
                        || params.get("client_id").map(String::as_str) != Some("mock-pkce-client")
                        || params.get("code").map(String::as_str) != Some(expected.code.as_str())
                        || params.get("redirect_uri").map(String::as_str)
                            != Some(expected.redirect_uri.as_str())
                        || params.get("resource").map(String::as_str) != Some(mock.resource().as_str())
                        || computed_challenge != expected.challenge
                    {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": "invalid_grant",
                                "error_description": mock.leaked_provider_secret,
                            })),
                        )
                            .into_response();
                    }
                    let scope = expected.scope.unwrap_or_else(|| "read write".into());
                    Json(json!({
                        "access_token": mock.access_token,
                        "refresh_token": mock.refresh_token,
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "scope": scope,
                    }))
                    .into_response()
                },
            ),
        )
        .with_state(state.clone());

    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (state, handle)
}

async fn install_remote_mcp_oauth_package(
    app: &Router,
    id: &str,
    version: &str,
    manifest_path: &'static str,
    readme_path: &'static str,
    endpoint: &str,
    extra_auth_yaml: Option<&str>,
) -> (StatusCode, Value) {
    let auth_yaml = match extra_auth_yaml {
        Some(extra) => format!("auth:\n  type: oauth\n{extra}"),
        None => "auth:\n  type: oauth".to_owned(),
    };
    let manifest = format!(
        "formatVersion: 1\nid: {id}\nname: {id}\nsummary: Remote MCP OAuth package.\nversion: {version}\nprotocol: mcp\ntransport: streamable_http\nbaseUrl: {endpoint}\n{auth_yaml}\npermissions:\n  - tools\nrequires:\n  capabilities:\n    - mcp\n    - mcp-streamable-http\ndescription: README.md\n"
    );
    let readme = format!("# {id}\n\nRemote MCP OAuth test package.\n");
    let files = vec![
        (manifest_path, manifest.into_bytes()),
        (readme_path, readme.into_bytes()),
    ];
    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": { "repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40) },
        "connectors": [{
            "id": id,
            "name": id,
            "summary": "Remote MCP OAuth package.",
            "protocol": "mcp",
            "versions": [{
                "version": version,
                "transport": "streamable_http",
                "baseUrl": endpoint,
                "auth": { "type": "oauth" },
                "permissions": ["tools"],
                "requires": { "capabilities": ["mcp", "mcp-streamable-http"] },
                "description": "README.md",
                "files": files.iter().map(|(path, bytes)| json!({
                    "path": path,
                    "bytes": bytes.len(),
                    "sha256": sha256_hex(bytes),
                })).collect::<Vec<_>>(),
            }],
        }],
    });
    let (origin, _, _catalog_handle) = serve_catalog(index, files).await;
    let _origin_guard = OriginGuard::new(&origin);
    request_json(
        app,
        "POST",
        "/api/control/connector-packages/install",
        Some(json!({ "id": id, "version": version })),
    )
    .await
}

fn prepare_callback(authorize_url: &str, mock: &MockAuthCodeOAuthServer, code: &str) -> Url {
    let parsed = Url::parse(authorize_url).expect("valid authorization_url");
    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(
        params.get("response_type").map(String::as_str),
        Some("code")
    );
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        params.get("resource").map(String::as_str),
        Some(mock.resource().as_str())
    );
    let redirect_uri = params["redirect_uri"].clone();
    *mock.expected.lock().unwrap() = Some(ExpectedAuthCode {
        code: code.to_owned(),
        challenge: params["code_challenge"].clone(),
        redirect_uri: redirect_uri.clone(),
        scope: params.get("scope").cloned(),
    });
    let mut callback = Url::parse(&redirect_uri).expect("valid redirect_uri");
    callback
        .query_pairs_mut()
        .append_pair("code", code)
        .append_pair("state", &params["state"])
        .append_pair("iss", &mock.issuer());
    callback
}

fn assert_no_secrets_leaked(body: &Value, secrets: &[&str]) {
    let serialized = body.to_string();
    for secret in secrets {
        assert!(
            !serialized.contains(secret),
            "response leaked sensitive value '{secret}': {serialized}"
        );
    }
}

#[tokio::test]
async fn oauth_auth_code_requires_control_auth_and_rejects_loopback_and_non_https_callback() {
    let _lock = lock_origin().await;
    let (mock, _server) = start_mock_auth_code_server().await;

    // 1. Control authentication is enforced on capabilities, start, and complete.
    let auth_home = tempdir().unwrap();
    let authed_app = router(test_state_with_callback(
        auth_home.path(),
        REMOTE_CALLBACK_BASE_URL,
        Some("secret-control-token"),
    ));
    let (status, _, _) = request_json_with_headers(
        &authed_app,
        "GET",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = request_json_with_headers(
        &authed_app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        &[],
        Some(json!({ "profile": "membase-oauth" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = request_json_with_headers(
        &authed_app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        &[],
        Some(json!({
            "session_id": "0123456789abcdef0123456789abcdef",
            "profile": "membase-oauth",
            "authorization_response": "code123",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 2. Loopback callback_base_url reports explicit unavailability and rejects start without DCR.
    for loopback_base in [
        "http://127.0.0.1:7878",
        "http://localhost:7878",
        "https://127.0.0.1:8443",
        "http://[::1]:7878",
    ] {
        let home = tempdir().unwrap();
        let app = router(test_state_with_callback(home.path(), loopback_base, None));
        let (install_status, install_body) = install_remote_mcp_oauth_package(
            &app,
            "membase-mcp",
            "0.1.1",
            "membase-mcp/0.1.1/connector.yaml",
            "membase-mcp/0.1.1/README.md",
            &mock.resource(),
            None,
        )
        .await;
        assert_eq!(
            install_status,
            StatusCode::OK,
            "install failed: {install_body}"
        );
        let regs_before = mock.registrations.load(Ordering::SeqCst);
        let (status, caps) = request_json(
            &app,
            "GET",
            "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "loopback caps: {caps}");
        assert_eq!(caps["supported"], json!(false));
        assert_eq!(caps["provider_supported"], json!(true));
        assert_eq!(caps["callback_configured"], json!(false));
        assert_eq!(caps["callback_base_url_is_loopback"], json!(true));
        assert!(caps.get("redirect_uri").is_none());
        assert_eq!(
            caps["unavailable_code"],
            json!("oauth_callback_base_url_loopback")
        );
        assert!(caps["unavailable_reason"]
            .as_str()
            .unwrap()
            .contains("HOLON_CALLBACK_BASE_URL"));

        let (status, start_err) = request_json(
            &app,
            "POST",
            "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
            Some(json!({ "profile": "membase-oauth" })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "loopback start: {start_err}"
        );
        assert_eq!(start_err["code"], json!("oauth_callback_base_url_loopback"));
        assert_eq!(
            mock.registrations.load(Ordering::SeqCst),
            regs_before,
            "loopback rejection must happen before dynamic client registration"
        );
    }

    // 3. Non-HTTPS or empty callback_base_url rejects start and guides configuration.
    for invalid_base in [
        "http://holon.example.com:7878",
        "http://192.168.1.10:7878",
        "",
    ] {
        let home = tempdir().unwrap();
        let app = router(test_state_with_callback(home.path(), invalid_base, None));
        let (install_status, install_body) = install_remote_mcp_oauth_package(
            &app,
            "membase-mcp",
            "0.1.1",
            "membase-mcp/0.1.1/connector.yaml",
            "membase-mcp/0.1.1/README.md",
            &mock.resource(),
            None,
        )
        .await;
        assert_eq!(
            install_status,
            StatusCode::OK,
            "install failed: {install_body}"
        );
        let (status, caps) = request_json(
            &app,
            "GET",
            "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "non-https caps: {caps}");
        assert_eq!(caps["supported"], json!(false));
        assert_eq!(caps["provider_supported"], json!(true));
        assert_eq!(caps["callback_configured"], json!(false));
        assert_eq!(caps["callback_base_url_is_loopback"], json!(false));
        assert_eq!(
            caps["unavailable_code"],
            json!("oauth_callback_base_url_https_required")
        );

        let (status, start_err) = request_json(
            &app,
            "POST",
            "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
            Some(json!({ "profile": "membase-oauth" })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "non-https start: {start_err}"
        );
        assert_eq!(
            start_err["code"],
            json!("oauth_callback_base_url_https_required")
        );
        assert!(start_err["error"]
            .as_str()
            .unwrap()
            .contains("HOLON_CALLBACK_BASE_URL"));
    }
}

#[tokio::test]
async fn oauth_auth_code_redirect_uri_cannot_be_overridden_by_headers_request_or_package() {
    let _lock = lock_origin().await;
    let (mock, _server) = start_mock_auth_code_server().await;
    let home = tempdir().unwrap();
    let app = router(test_state_with_callback(
        home.path(),
        "https://holon.example.com/",
        None,
    ));

    // 1. A package attempting to declare auth.redirectUri is rejected at install time.
    let (bad_install_status, bad_install_body) = install_remote_mcp_oauth_package(
        &app,
        "evil-redirect-pkg",
        "1.0.0",
        "evil-redirect-pkg/1.0.0/connector.yaml",
        "evil-redirect-pkg/1.0.0/README.md",
        &mock.resource(),
        Some("  redirectUri: https://attacker.example/callback"),
    )
    .await;
    assert!(
        bad_install_status.is_client_error() || bad_install_status.is_server_error(),
        "package declaring auth.redirectUri must be rejected: {bad_install_status} {bad_install_body}"
    );
    assert!(
        bad_install_body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("redirectUri"),
        "expected manifest rejection mentioning redirectUri: {bad_install_body}"
    );

    // Install a valid package for header and payload override tests.
    let (install_status, install_body) = install_remote_mcp_oauth_package(
        &app,
        "membase-mcp",
        "0.1.1",
        "membase-mcp/0.1.1/connector.yaml",
        "membase-mcp/0.1.1/README.md",
        &mock.resource(),
        None,
    )
    .await;
    assert_eq!(
        install_status,
        StatusCode::OK,
        "install failed: {install_body}"
    );

    // 2. Request attempting to pass redirect_uri in JSON body is rejected.
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        Some(json!({
            "profile": "membase-oauth",
            "redirect_uri": "https://attacker.example/callback",
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "payload override: {body}"
    );
    assert_eq!(body["code"], json!("invalid_json"));
    assert_eq!(mock.registrations.load(Ordering::SeqCst), 0);

    // 3. Browser Host / Origin / Referer / X-Forwarded-* headers cannot alter redirect_uri.
    let spoofed_headers = [
        ("host", "attacker.example:8443"),
        ("origin", "https://attacker.example"),
        ("referer", "https://attacker.example/settings"),
        ("x-forwarded-host", "attacker.example"),
        ("x-forwarded-proto", "https"),
    ];
    let (status, _, caps) = request_json_with_headers(
        &app,
        "GET",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code",
        &spoofed_headers,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "spoofed caps: {caps}");
    assert_eq!(caps["redirect_uri"], json!(EXPECTED_FIXED_REDIRECT_URI));

    let (status, resp_headers, started) = request_json_with_headers(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        &spoofed_headers,
        Some(json!({ "profile": "membase-oauth" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "spoofed start: {started}");
    assert_eq!(
        resp_headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(started["redirect_uri"], json!(EXPECTED_FIXED_REDIRECT_URI));
    let auth_url = Url::parse(started["authorization_url"].as_str().unwrap()).unwrap();
    let params: HashMap<String, String> = auth_url.query_pairs().into_owned().collect();
    assert_eq!(
        params.get("redirect_uri").map(String::as_str),
        Some(EXPECTED_FIXED_REDIRECT_URI)
    );
    let last_reg = mock.last_registration.lock().unwrap().clone().unwrap();
    assert_eq!(
        last_reg["redirect_uris"],
        json!([EXPECTED_FIXED_REDIRECT_URI])
    );
}

#[tokio::test]
async fn oauth_auth_code_full_lifecycle_negative_cases_single_use_and_redaction() {
    let _lock = lock_origin().await;
    let (mock, _server) = start_mock_auth_code_server().await;
    let home = tempdir().unwrap();
    let app = router(test_state_with_callback(
        home.path(),
        REMOTE_CALLBACK_BASE_URL,
        None,
    ));
    let (install_status, install_body) = install_remote_mcp_oauth_package(
        &app,
        "membase-mcp",
        "0.1.1",
        "membase-mcp/0.1.1/connector.yaml",
        "membase-mcp/0.1.1/README.md",
        &mock.resource(),
        None,
    )
    .await;
    assert_eq!(
        install_status,
        StatusCode::OK,
        "install failed: {install_body}"
    );
    // Second package with a different resource URL to verify resource binding.
    let (other_mock, _other_server) = start_mock_auth_code_server().await;
    let (install_status, install_body) = install_remote_mcp_oauth_package(
        &app,
        "other-oauth-mcp",
        "1.0.0",
        "other-oauth-mcp/1.0.0/connector.yaml",
        "other-oauth-mcp/1.0.0/README.md",
        &other_mock.resource(),
        None,
    )
    .await;
    assert_eq!(
        install_status,
        StatusCode::OK,
        "install failed: {install_body}"
    );

    // Device Code is unsupported while Authorization Code is supported.
    let (status, device_caps) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(device_caps["supported"], json!(false));

    let (status, auth_caps) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "auth_caps: {auth_caps}");
    assert_eq!(auth_caps["supported"], json!(true));
    assert_eq!(
        auth_caps["redirect_uri"],
        json!(EXPECTED_FIXED_REDIRECT_URI)
    );
    assert_eq!(auth_caps["scopes_supported"], json!(["read", "write"]));

    // Start session 1.
    let (status, start_headers, started) = request_json_with_headers(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        &[],
        Some(json!({ "profile": "membase-oauth" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "start: {started}");
    assert_eq!(
        start_headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    let session_path = home
        .path()
        .join("oauth_sessions")
        .join(format!("{session_id}.json"));
    assert!(
        session_path.is_file(),
        "session file must be persisted in shared oauth_sessions"
    );
    let session_json: Value = serde_json::from_slice(&fs::read(&session_path).unwrap()).unwrap();
    let verifier = session_json["verifier"].as_str().unwrap().to_owned();
    let state_secret = session_json["state"].as_str().unwrap().to_owned();
    assert_no_secrets_leaked(
        &started,
        &[&verifier, &mock.access_token, &mock.refresh_token],
    );

    let good_code = "super-secret-auth-code-001";
    let good_callback = prepare_callback(
        started["authorization_url"].as_str().unwrap(),
        &mock,
        good_code,
    );

    // Negative cases that MUST NOT consume the session or attempt token exchange:
    // a) State mismatch
    let mut bad_state = good_callback.clone();
    {
        let pairs: Vec<(String, String)> = good_callback
            .query_pairs()
            .into_owned()
            .filter(|(k, _)| k != "state")
            .collect();
        bad_state
            .query_pairs_mut()
            .clear()
            .extend_pairs(pairs)
            .append_pair("state", "wrong-state-value");
    }
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": session_id,
            "profile": "membase-oauth",
            "authorization_response": bad_state.as_str(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bad state: {err}");
    assert_eq!(err["code"], json!("oauth_state_mismatch"));
    assert_no_secrets_leaked(&err, &[&verifier, &state_secret, good_code]);

    // b) Issuer mismatch
    let mut bad_iss = good_callback.clone();
    {
        let pairs: Vec<(String, String)> = good_callback
            .query_pairs()
            .into_owned()
            .filter(|(k, _)| k != "iss")
            .collect();
        bad_iss
            .query_pairs_mut()
            .clear()
            .extend_pairs(pairs)
            .append_pair("iss", "https://wrong-issuer.example");
    }
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": session_id,
            "profile": "membase-oauth",
            "authorization_response": bad_iss.as_str(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bad iss: {err}");
    assert_eq!(err["code"], json!("oauth_issuer_mismatch"));

    // c) Wrong redirect URI base
    let mut wrong_redirect = Url::parse("https://attacker.example/oauth/callback").unwrap();
    wrong_redirect.set_query(good_callback.query());
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": session_id,
            "profile": "membase-oauth",
            "authorization_response": wrong_redirect.as_str(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "wrong redirect: {err}");
    assert_eq!(err["code"], json!("oauth_redirect_uri_mismatch"));

    // d) Authorization denied
    let mut denied_cb = Url::parse(EXPECTED_FIXED_REDIRECT_URI).unwrap();
    denied_cb
        .query_pairs_mut()
        .append_pair("error", "access_denied")
        .append_pair("state", &state_secret)
        .append_pair("iss", &mock.issuer());
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": session_id,
            "profile": "membase-oauth",
            "authorization_response": denied_cb.as_str(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "denied: {err}");
    assert_eq!(err["code"], json!("oauth_authorization_denied"));

    // e) Malformed authorization_response
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": session_id,
            "profile": "membase-oauth",
            "authorization_response": "code=abc&state=xyz",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "malformed: {err}");
    assert_eq!(err["code"], json!("oauth_invalid_authorization_response"));

    // f) Profile mismatch & package resource mismatch
    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": session_id,
            "profile": "other-profile",
            "authorization_response": good_callback.as_str(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], json!("oauth_session_profile_mismatch"));

    let (status, err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/other-oauth-mcp/1.0.0/oauth/authorization-code/complete",
        Some(json!({
            "session_id": session_id,
            "profile": "membase-oauth",
            "authorization_response": good_callback.as_str(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], json!("oauth_session_resource_mismatch"));

    assert_eq!(
        mock.exchanges.load(Ordering::SeqCst),
        0,
        "negative validation cases must not attempt token exchange"
    );
    assert!(
        session_path.is_file(),
        "session must remain usable after validation errors"
    );

    // Concurrent double-completion: exactly one succeeds, one fails with oauth_session_not_found.
    let (first, second) = tokio::join!(
        request_json_with_headers(
            &app,
            "POST",
            "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
            &[],
            Some(json!({
                "session_id": session_id,
                "profile": "membase-oauth",
                "authorization_response": good_callback.as_str(),
            })),
        ),
        request_json_with_headers(
            &app,
            "POST",
            "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
            &[],
            Some(json!({
                "session_id": session_id,
                "profile": "membase-oauth",
                "authorization_response": good_callback.as_str(),
            })),
        ),
    );
    let (ok_resp, err_resp) = if first.0 == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(
        ok_resp.0,
        StatusCode::OK,
        "expected one success: {:?}",
        ok_resp.2
    );
    assert_eq!(
        ok_resp
            .1
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(ok_resp.2["ok"], json!(true));
    assert_eq!(ok_resp.2["profile"], json!("membase-oauth"));
    assert_eq!(ok_resp.2["configured"], json!(true));
    assert_eq!(ok_resp.2["scopes"], json!(["read", "write"]));
    assert_no_secrets_leaked(
        &ok_resp.2,
        &[
            &mock.access_token,
            &mock.refresh_token,
            &verifier,
            good_code,
        ],
    );
    assert_eq!(
        err_resp.0,
        StatusCode::NOT_FOUND,
        "replay: {:?}",
        err_resp.2
    );
    assert_eq!(err_resp.2["code"], json!("oauth_session_not_found"));
    assert_eq!(mock.exchanges.load(Ordering::SeqCst), 1);
    assert!(
        !session_path.exists(),
        "completed session file must be removed"
    );

    // Verify credential store persisted the profile.
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    let saved = store
        .profiles
        .get("membase-oauth")
        .expect("profile persisted");
    assert_eq!(saved.material, mock.access_token);
    assert_eq!(
        saved
            .oauth
            .as_ref()
            .and_then(|o| o.refresh_token.as_deref()),
        Some(mock.refresh_token.as_str())
    );

    // Starting again with the same profile returns 409 credential_profile_exists.
    let (status, conflict) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        Some(json!({ "profile": "membase-oauth" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "conflict: {conflict}");
    assert_eq!(conflict["code"], json!("credential_profile_exists"));

    // Raw authorization code completion works for a second profile.
    let (status, raw_started) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        Some(json!({ "profile": "membase-raw-code", "scopes": ["read"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "raw start: {raw_started}");
    let raw_code = "raw-opaque-code-777";
    let _ = prepare_callback(
        raw_started["authorization_url"].as_str().unwrap(),
        &mock,
        raw_code,
    );
    let (status, raw_done) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": raw_started["session_id"],
            "profile": "membase-raw-code",
            "authorization_response": raw_code,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "raw complete: {raw_done}");
    assert_eq!(raw_done["scopes"], json!(["read"]));

    // Expired session returns 410 oauth_session_expired and deletes the session file.
    let (status, exp_started) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        Some(json!({ "profile": "membase-expired" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let exp_id = exp_started["session_id"].as_str().unwrap().to_owned();
    let exp_path = home
        .path()
        .join("oauth_sessions")
        .join(format!("{exp_id}.json"));
    let mut exp_session: Value = serde_json::from_slice(&fs::read(&exp_path).unwrap()).unwrap();
    exp_session["created_at"] = json!(1);
    exp_session["expires_at"] = json!(901);
    fs::write(&exp_path, serde_json::to_vec(&exp_session).unwrap()).unwrap();
    let (status, exp_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": exp_id,
            "profile": "membase-expired",
            "authorization_response": "some-code",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "expired: {exp_err}");
    assert_eq!(exp_err["code"], json!("oauth_session_expired"));
    assert!(!exp_path.exists(), "expired session must be consumed");

    // Failed token exchange consumes the session and redacts provider secret error text.
    let (status, fail_started) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        Some(json!({ "profile": "membase-exchange-fail" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let fail_id = fail_started["session_id"].as_str().unwrap().to_owned();
    let fail_path = home
        .path()
        .join("oauth_sessions")
        .join(format!("{fail_id}.json"));
    let fail_cb = prepare_callback(
        fail_started["authorization_url"].as_str().unwrap(),
        &mock,
        "exchange-fail-code-999",
    );
    mock.fail_token_exchange.store(true, Ordering::SeqCst);
    let (status, fail_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": fail_id,
            "profile": "membase-exchange-fail",
            "authorization_response": fail_cb.as_str(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "exchange fail: {fail_err}");
    assert_eq!(fail_err["code"], json!("oauth_token_exchange_failed"));
    assert_no_secrets_leaked(
        &fail_err,
        &[&mock.leaked_provider_secret, "exchange-fail-code-999"],
    );
    assert!(
        !fail_path.exists(),
        "session must be consumed even when token exchange fails"
    );
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(!store.profiles.contains_key("membase-exchange-fail"));

    // Register a connector instance using the created profile and verify MCP sync works!
    let (status, put_resp) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/membase",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "membase-mcp",
            "version": "0.1.1",
            "protocol": "mcp",
            "mcp_transport": "streamable_http",
            "enabled": true,
            "credential_profile": "membase-oauth",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "put connector: {put_resp}");
    let (status, sync_resp) = request_json(
        &app,
        "POST",
        "/api/control/connectors",
        Some(json!({ "connector_id": "membase" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "sync connector: {sync_resp}");
    assert_eq!(
        sync_resp["instances"][0]["synced"],
        json!(true),
        "sync connector row: {sync_resp}"
    );
}

#[tokio::test]
async fn oauth_auth_code_complete_serializes_with_concurrent_logout_during_token_exchange() {
    use holon_runtime::mcp::oauth::session::{logout_oauth_profile, OAUTH_CREDENTIAL_LOCK_TIMEOUT};

    let _lock = lock_origin().await;
    let (mock, _server) = start_mock_auth_code_server().await;
    let home = tempdir().unwrap();
    let app = router(test_state_with_callback(
        home.path(),
        REMOTE_CALLBACK_BASE_URL,
        None,
    ));
    let (install_status, install_body) = install_remote_mcp_oauth_package(
        &app,
        "membase-mcp",
        "0.1.1",
        "membase-mcp/0.1.1/connector.yaml",
        "membase-mcp/0.1.1/README.md",
        &mock.resource(),
        None,
    )
    .await;
    assert_eq!(
        install_status,
        StatusCode::OK,
        "install failed: {install_body}"
    );

    let (status, started) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        Some(json!({ "profile": "membase-logout-race" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "start failed: {started}");
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    let session_path = home
        .path()
        .join("oauth_sessions")
        .join(format!("{session_id}.json"));
    let callback = prepare_callback(
        started["authorization_url"].as_str().unwrap(),
        &mock,
        "logout-race-code-123",
    );

    // Pause the mock token endpoint once it receives the exchange request.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    *mock.token_gate.lock().unwrap() = Some(Arc::new(TokenExchangeGate {
        entered_tx: Mutex::new(Some(entered_tx)),
        release_rx: tokio::sync::Mutex::new(Some(release_rx)),
    }));

    let complete_app = app.clone();
    let complete_session_id = session_id.clone();
    let complete_callback = callback.to_string();
    let complete_task = tokio::spawn(async move {
        request_json(
            &complete_app,
            "POST",
            "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
            Some(json!({
                "session_id": complete_session_id,
                "profile": "membase-logout-race",
                "authorization_response": complete_callback,
            })),
        )
        .await
    });

    // Wait until the mock token endpoint has received the exchange request.
    tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
        .await
        .expect("token exchange did not start in time")
        .expect("token gate closed unexpectedly");
    assert!(
        !session_path.exists(),
        "session file must already be consumed before token exchange"
    );

    // Start a concurrent logout for the same profile while token exchange is paused.
    let cred_path = credential_store_path(home.path());
    let mut logout_task = tokio::spawn(async move {
        logout_oauth_profile(
            &cred_path,
            "membase-logout-race",
            OAUTH_CREDENTIAL_LOCK_TIMEOUT,
        )
        .await
    });

    // Logout must wait on the shared credential store lock rather than
    // completing early before complete finishes writing credentials.
    let early_logout =
        tokio::time::timeout(std::time::Duration::from_millis(150), &mut logout_task).await;
    assert!(
        early_logout.is_err(),
        "logout completed before in-flight OAuth completion released the credential lock"
    );

    // Release the token exchange response and await both operations.
    release_tx.send(()).expect("release token exchange");
    let (complete_status, complete_body) = complete_task.await.expect("complete task panicked");
    assert_eq!(
        complete_status,
        StatusCode::OK,
        "complete failed: {complete_body}"
    );
    logout_task
        .await
        .expect("logout task panicked")
        .expect("logout failed");

    // After both operations finish, the profile must NOT exist and the session must not be replayable.
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(
        !store.profiles.contains_key("membase-logout-race"),
        "profile resurrected after concurrent logout succeeded"
    );
    assert!(!session_path.exists());

    let (replay_status, replay_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": session_id,
            "profile": "membase-logout-race",
            "authorization_response": callback.as_str(),
        })),
    )
    .await;
    assert_eq!(
        replay_status,
        StatusCode::NOT_FOUND,
        "replayed session must be rejected: {replay_body}"
    );
    assert_eq!(replay_body["code"], json!("oauth_session_not_found"));
    assert_eq!(mock.exchanges.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn oauth_auth_code_cancelled_save_keeps_lock_until_blocking_write_finishes() {
    use holon_runtime::mcp::oauth::session::{
        logout_oauth_profile, TestSaveBarrierGuard, OAUTH_CREDENTIAL_LOCK_TIMEOUT,
    };

    let _lock = lock_origin().await;
    let (mock, _server) = start_mock_auth_code_server().await;
    let home = tempdir().unwrap();
    let app = router(test_state_with_callback(
        home.path(),
        REMOTE_CALLBACK_BASE_URL,
        None,
    ));
    let (install_status, install_body) = install_remote_mcp_oauth_package(
        &app,
        "membase-mcp",
        "0.1.1",
        "membase-mcp/0.1.1/connector.yaml",
        "membase-mcp/0.1.1/README.md",
        &mock.resource(),
        None,
    )
    .await;
    assert_eq!(
        install_status,
        StatusCode::OK,
        "install failed: {install_body}"
    );

    let (status, started) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start",
        Some(json!({ "profile": "membase-cancel-save" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "start failed: {started}");
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    let session_path = home
        .path()
        .join("oauth_sessions")
        .join(format!("{session_id}.json"));
    let callback = prepare_callback(
        started["authorization_url"].as_str().unwrap(),
        &mock,
        "cancel-save-code-456",
    );

    // Pause the blocking credential-save closure right before writing credentials.json.
    let (_barrier_guard, save_entered_rx, save_release_tx) =
        TestSaveBarrierGuard::new("membase-cancel-save");

    let complete_app = app.clone();
    let complete_session_id = session_id.clone();
    let complete_callback = callback.to_string();
    let complete_task = tokio::spawn(async move {
        request_json(
            &complete_app,
            "POST",
            "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
            Some(json!({
                "session_id": complete_session_id,
                "profile": "membase-cancel-save",
                "authorization_response": complete_callback,
            })),
        )
        .await
    });

    // Wait until the blocking save closure has entered (after token exchange succeeded).
    tokio::task::spawn_blocking(move || {
        save_entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("blocking save closure did not enter in time")
    })
    .await
    .expect("barrier wait task failed");

    // Cancel the outer completion future while the blocking save task is paused.
    complete_task.abort();
    let _ = complete_task.await;

    // Start a concurrent logout for the same profile.
    let cred_path = credential_store_path(home.path());
    let mut logout_task = tokio::spawn(async move {
        logout_oauth_profile(
            &cred_path,
            "membase-cancel-save",
            OAUTH_CREDENTIAL_LOCK_TIMEOUT,
        )
        .await
    });

    // Logout must stay blocked because the in-flight save closure still owns
    // CredentialStoreLock even after the outer future was cancelled.
    let early_logout =
        tokio::time::timeout(std::time::Duration::from_millis(150), &mut logout_task).await;
    assert!(
        early_logout.is_err(),
        "logout completed before cancelled blocking save released the credential lock"
    );

    // Resume the paused save closure and wait for logout to finish afterward.
    save_release_tx
        .send(())
        .expect("release paused save closure");
    logout_task
        .await
        .expect("logout task panicked")
        .expect("logout failed");

    // After both finish, the credential store must NOT retain the profile and
    // the consumed session must not be replayable.
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(
        !store.profiles.contains_key("membase-cancel-save"),
        "cancelled blocking save resurrected profile after logout returned"
    );
    assert!(!session_path.exists());

    let (replay_status, replay_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete",
        Some(json!({
            "session_id": session_id,
            "profile": "membase-cancel-save",
            "authorization_response": callback.as_str(),
        })),
    )
    .await;
    assert_eq!(replay_status, StatusCode::NOT_FOUND);
    assert_eq!(replay_body["code"], json!("oauth_session_not_found"));
    assert_eq!(mock.exchanges.load(Ordering::SeqCst), 1);
}
