use super::tests::{
    lock_origin, request_json as raw_request_json, serve_catalog, sha256_hex, test_state,
    OriginGuard,
};
use crate::config::{credential_store_path, load_credential_store_at, ConnectorPackageSource};
use crate::http::router;
use axum::{
    extract::{Form, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use holon_runtime::mcp::oauth::{TestDnsOverrideGuard, TestLoopbackDeviceCodeGuard};
use holon_runtime::mcp::packages::{load_package, package_dir, RemoteMcpOAuthDeviceCodeConfig};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tempfile::tempdir;

async fn request_json(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let serialized = body.map(|value| value.to_string());
    raw_request_json(app, method, uri, serialized.as_deref()).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenPollBehavior {
    ApproveAfterPending,
    ApproveImmediately,
    AlwaysPending,
    Deny,
    Expire,
}

struct MockOAuthServer {
    base: String,
    access_token: String,
    refresh_token: String,
    device_code: String,
    user_code: String,
    advertise_device: AtomicBool,
    require_registration_redirect: AtomicBool,
    require_registration_code: AtomicBool,
    fail_discovery: AtomicBool,
    response_types_supported: Mutex<Option<Vec<String>>>,
    grant_types_supported: Mutex<Option<Vec<String>>>,
    resource_scopes_supported: Mutex<Option<Vec<String>>>,
    poll_behavior: Mutex<TokenPollBehavior>,
    poll_count: AtomicUsize,
    registrations: AtomicUsize,
    registration_attempts: AtomicUsize,
    device_requests: AtomicUsize,
    last_registration: Mutex<Option<Value>>,
    device_forms: Mutex<Vec<HashMap<String, String>>>,
    expires_in: Mutex<u64>,
}

impl MockOAuthServer {
    fn resource(&self) -> String {
        format!("{}/mcp", self.base)
    }

    fn issuer(&self) -> String {
        format!("{}/auth", self.base)
    }

    fn set_poll_behavior(&self, behavior: TokenPollBehavior) {
        *self.poll_behavior.lock().unwrap() = behavior;
        self.poll_count.store(0, Ordering::SeqCst);
    }
}

async fn start_mock_oauth_server(
    advertise_device: bool,
    poll_behavior: TokenPollBehavior,
) -> (Arc<MockOAuthServer>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let state = Arc::new(MockOAuthServer {
        base,
        access_token: "mock-oauth-access-token-secret".into(),
        refresh_token: "mock-oauth-refresh-token-secret".into(),
        device_code: "mock-private-device-code-secret".into(),
        user_code: "WXYZ-1234".into(),
        advertise_device: AtomicBool::new(advertise_device),
        require_registration_redirect: AtomicBool::new(false),
        require_registration_code: AtomicBool::new(false),
        fail_discovery: AtomicBool::new(false),
        response_types_supported: Mutex::new(None),
        grant_types_supported: Mutex::new(None),
        resource_scopes_supported: Mutex::new(None),
        poll_behavior: Mutex::new(poll_behavior),
        poll_count: AtomicUsize::new(0),
        registrations: AtomicUsize::new(0),
        registration_attempts: AtomicUsize::new(0),
        device_requests: AtomicUsize::new(0),
        last_registration: Mutex::new(None),
        device_forms: Mutex::new(Vec::new()),
        expires_in: Mutex::new(60),
    });

    let app = Router::new()
        .route(
            "/mcp",
            get(|State(mock): State<Arc<MockOAuthServer>>| async move {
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
                |State(mock): State<Arc<MockOAuthServer>>,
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
                                "serverInfo": { "name": "mock-weibo-mcp", "version": "0.1.0" },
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
                                    "name": "search_weibo",
                                    "description": "Search public Weibo posts",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": {
                                            "query": { "type": "string" }
                                        }
                                    }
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
            get(|State(mock): State<Arc<MockOAuthServer>>| async move {
                if mock.fail_discovery.load(Ordering::SeqCst) {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                let mut body = json!({
                    "resource": mock.resource(),
                    "authorization_servers": [mock.issuer()],
                });
                if let Some(scopes) = mock.resource_scopes_supported.lock().unwrap().clone() {
                    body["scopes_supported"] = json!(scopes);
                }
                Json(body).into_response()
            }),
        )
        .route(
            "/.well-known/oauth-authorization-server/auth",
            get(|State(mock): State<Arc<MockOAuthServer>>| async move {
                if mock.fail_discovery.load(Ordering::SeqCst) {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                let mut metadata = json!({
                    "issuer": mock.issuer(),
                    "authorization_endpoint": format!("{}/authorize", mock.base),
                    "token_endpoint": format!("{}/token", mock.base),
                    "registration_endpoint": format!("{}/register", mock.base),
                    "code_challenge_methods_supported": ["S256"],
                    "token_endpoint_auth_methods_supported": ["none"],
                    "scopes_supported": ["mcp", "read"],
                });
                if mock.advertise_device.load(Ordering::SeqCst) {
                    metadata["device_authorization_endpoint"] =
                        json!(format!("{}/device", mock.base));
                }
                if let Some(response_types) =
                    mock.response_types_supported.lock().unwrap().clone()
                {
                    metadata["response_types_supported"] = json!(response_types);
                }
                if let Some(grant_types) = mock.grant_types_supported.lock().unwrap().clone() {
                    metadata["grant_types_supported"] = json!(grant_types);
                }
                Json(metadata).into_response()
            }),
        )
        .route(
            "/register",
            post(
                |State(mock): State<Arc<MockOAuthServer>>, Json(body): Json<Value>| async move {
                    mock.registration_attempts.fetch_add(1, Ordering::SeqCst);
                    *mock.last_registration.lock().unwrap() = Some(body.clone());
                    let has_redirect = body["redirect_uris"]
                        .as_array()
                        .is_some_and(|uris| !uris.is_empty() && uris.iter().all(Value::is_string));
                    if mock.require_registration_redirect.load(Ordering::SeqCst) && !has_redirect {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": "invalid_client_metadata",
                                "error_description": format!(
                                    "redirect_uris required; secret={}",
                                    mock.device_code
                                ),
                            })),
                        )
                            .into_response();
                    }
                    if mock.require_registration_code.load(Ordering::SeqCst)
                        && body["response_types"] != json!(["code"])
                    {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": "invalid_client_metadata",
                                "error_description": format!(
                                    "response_types must be a non-empty string array; secret={}",
                                    mock.device_code
                                ),
                            })),
                        )
                            .into_response();
                    }
                    mock.registrations.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::CREATED,
                        Json(json!({
                            "client_id": "mock-dcr-client",
                            "token_endpoint_auth_method": "none",
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/device",
            post(
                |State(mock): State<Arc<MockOAuthServer>>,
                 Form(form): Form<HashMap<String, String>>| async move {
                    mock.device_requests.fetch_add(1, Ordering::SeqCst);
                    mock.device_forms.lock().unwrap().push(form);
                    let expires_in = *mock.expires_in.lock().unwrap();
                    Json(json!({
                        "device_code": mock.device_code,
                        "user_code": mock.user_code,
                        "verification_uri": format!("{}/verify", mock.base),
                        "verification_uri_complete": format!("{}/verify?code={}", mock.base, mock.user_code),
                        "expires_in": expires_in,
                        "interval": 1,
                    }))
                },
            ),
        )
        .route(
            "/token",
            post(
                |State(mock): State<Arc<MockOAuthServer>>,
                 Form(form): Form<HashMap<String, String>>| async move {
                    if form.get("grant_type").map(String::as_str)
                        != Some("urn:ietf:params:oauth:grant-type:device_code")
                        || form.get("device_code").map(String::as_str)
                            != Some(mock.device_code.as_str())
                    {
                        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_grant" })))
                            .into_response();
                    }
                    let count = mock.poll_count.fetch_add(1, Ordering::SeqCst);
                    let behavior = *mock.poll_behavior.lock().unwrap();
                    match behavior {
                        TokenPollBehavior::ApproveAfterPending if count == 0 => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "authorization_pending" })),
                        )
                            .into_response(),
                        TokenPollBehavior::ApproveAfterPending
                        | TokenPollBehavior::ApproveImmediately => Json(json!({
                            "access_token": mock.access_token,
                            "refresh_token": mock.refresh_token,
                            "token_type": "Bearer",
                            "expires_in": 3600,
                            "scope": "mcp",
                        }))
                        .into_response(),
                        TokenPollBehavior::AlwaysPending => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "authorization_pending" })),
                        )
                            .into_response(),
                        TokenPollBehavior::Deny => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "access_denied" })),
                        )
                            .into_response(),
                        TokenPollBehavior::Expire => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "expired_token" })),
                        )
                            .into_response(),
                    }
                },
            ),
        )
        .with_state(state.clone());

    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (state, handle)
}

async fn install_remote_mcp_oauth_package_with_device_code(
    app: &Router,
    id: &'static str,
    manifest_path: &'static str,
    readme_path: &'static str,
    base_url: &str,
    auth_type: &str,
    device_code: Option<(&str, &str)>,
) -> (StatusCode, Value) {
    let auth_block = match device_code {
        Some((issuer, endpoint)) => format!(
            "auth:\n  type: {auth_type}\n  deviceCode:\n    issuer: {issuer}\n    deviceAuthorizationEndpoint: {endpoint}"
        ),
        None => format!("auth:\n  type: {auth_type}"),
    };
    let manifest = format!(
        r#"formatVersion: 1
id: {id}
version: 1.0.0
name: OAuth Remote MCP
summary: OAuth remote MCP test fixture.
description: README.md
protocol: mcp
transport: streamable_http
baseUrl: {base_url}
{auth_block}
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-streamable-http
"#
    );
    let readme = b"# OAuth Remote MCP\n".to_vec();
    let files = vec![
        (manifest_path, manifest.into_bytes()),
        (readme_path, readme),
    ];
    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": { "repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40) },
        "connectors": [{
            "id": id,
            "name": "OAuth Remote MCP",
            "summary": "OAuth remote MCP test fixture.",
            "protocol": "mcp",
            "versions": [{
                "version": "1.0.0",
                "transport": "streamable_http",
                "baseUrl": base_url,
                "auth": { "type": auth_type },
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
    let (origin, _hits, _catalog_handle) = serve_catalog(index, files).await;
    let _origin = OriginGuard::new(&origin);
    request_json(
        app,
        "POST",
        "/api/control/connector-packages/install",
        Some(json!({ "id": id, "version": "1.0.0" })),
    )
    .await
}

async fn install_remote_mcp_oauth_package(
    app: &Router,
    id: &'static str,
    manifest_path: &'static str,
    readme_path: &'static str,
    base_url: &str,
    auth_type: &str,
) {
    let (status, body) = install_remote_mcp_oauth_package_with_device_code(
        app,
        id,
        manifest_path,
        readme_path,
        base_url,
        auth_type,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "install failed: {body}");
}

async fn wait_for_terminal_job(app: &Router, job_id: &str) -> Value {
    for _ in 0..80 {
        let (status, body) = request_json(app, "GET", &format!("/api/jobs/{job_id}"), None).await;
        assert_eq!(status, StatusCode::OK, "job status failed: {body}");
        let job_status = body["job"]["status"].as_str().unwrap_or_default();
        if matches!(job_status, "completed" | "failed") {
            return body["job"].clone();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("job {job_id} did not reach terminal state in time");
}

#[tokio::test]
async fn oauth_device_capabilities_and_start_gate_on_device_endpoint() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let app = router(test_state(home.path()));
    let (mock, _server) =
        start_mock_oauth_server(false, TokenPollBehavior::ApproveImmediately).await;
    install_remote_mcp_oauth_package(
        &app,
        "oauth-remote",
        "oauth-remote/1.0.0/connector.yaml",
        "oauth-remote/1.0.0/README.md",
        &mock.resource(),
        "oauth",
    )
    .await;
    install_remote_mcp_oauth_package(
        &app,
        "bearer-remote",
        "bearer-remote/1.0.0/connector.yaml",
        "bearer-remote/1.0.0/README.md",
        &mock.resource(),
        "bearer",
    )
    .await;

    // Server without device_authorization_endpoint reports supported=false.
    let (status, body) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/oauth-remote/1.0.0/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "capabilities response: {body}");
    assert_eq!(body["supported"], json!(false));

    // Starting device login against a server without device_authorization_endpoint fails cleanly.
    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/oauth-remote/1.0.0/oauth/device/start",
        Some(json!({ "profile": "no-device" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "start response: {body}");
    assert_eq!(body["code"], json!("oauth_device_code_unsupported"));
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(!store.profiles.contains_key("no-device"));

    // Non-OAuth packages reject the OAuth device capability probe.
    let (status, _) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/bearer-remote/1.0.0/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Once the server advertises device_authorization_endpoint, supported=true.
    mock.advertise_device.store(true, Ordering::SeqCst);
    let (status, body) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/oauth-remote/1.0.0/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "capabilities response: {body}");
    assert_eq!(body["supported"], json!(true));
    assert_eq!(body["issuer"], json!(mock.issuer()));
}

#[tokio::test]
async fn oauth_device_login_persists_profile_and_binds_connector_instance() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let app = router(test_state(home.path()));
    let (mock, _server) =
        start_mock_oauth_server(true, TokenPollBehavior::ApproveAfterPending).await;
    install_remote_mcp_oauth_package(
        &app,
        "weibo-mcp",
        "weibo-mcp/1.0.0/connector.yaml",
        "weibo-mcp/1.0.0/README.md",
        &mock.resource(),
        "oauth",
    )
    .await;

    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo-mcp/1.0.0/oauth/device/start",
        Some(json!({ "profile": "weibo-oauth", "scopes": ["mcp"] })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "start response: {start_body}");
    assert_eq!(start_body["profile"], json!("weibo-oauth"));
    assert_eq!(start_body["user_code"], json!("WXYZ-1234"));
    assert_eq!(
        start_body["verification_uri"],
        json!(format!("{}/verify", mock.base))
    );
    assert!(
        !start_body.to_string().contains(&mock.device_code),
        "private device_code must never be exposed in HTTP response"
    );

    let job_id = start_body["job"]["id"].as_str().unwrap();
    let job = wait_for_terminal_job(&app, job_id).await;
    assert_eq!(job["status"], json!("completed"), "job: {job}");
    assert_eq!(job["phase"], json!("completed"));
    assert_eq!(job["result"]["profile"], json!("weibo-oauth"));
    assert_eq!(job["result"]["kind"], json!("oauth"));
    assert_eq!(job["result"]["configured"], json!(true));

    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    let saved = store
        .profiles
        .get("weibo-oauth")
        .expect("saved oauth profile");
    assert_eq!(saved.kind, crate::config::CredentialKind::OAuth);
    let oauth = saved.oauth.as_ref().expect("oauth state");
    assert_eq!(
        oauth.access_token.as_deref(),
        Some(mock.access_token.as_str())
    );
    assert_eq!(
        oauth.refresh_token.as_deref(),
        Some(mock.refresh_token.as_str())
    );
    assert_eq!(oauth.resource.as_deref(), Some(mock.resource().as_str()));

    // Registering the connector instance with the new profile succeeds.
    let (status, put_body) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/weibo",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "weibo-mcp",
            "version": "1.0.0",
            "protocol": "mcp",
            "mcp_transport": "streamable_http",
            "credential_profile": "weibo-oauth",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "put connector failed: {put_body}");

    // Starting again with an existing profile is rejected cleanly.
    let (status, conflict_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo-mcp/1.0.0/oauth/device/start",
        Some(json!({ "profile": "weibo-oauth" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "conflict: {conflict_body}");
    assert_eq!(conflict_body["code"], json!("credential_profile_exists"));
}

#[tokio::test]
async fn oauth_device_login_cancel_denied_expired_leave_no_profile_and_allow_retry() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let app = router(test_state(home.path()));
    let (mock, _server) = start_mock_oauth_server(true, TokenPollBehavior::AlwaysPending).await;
    install_remote_mcp_oauth_package(
        &app,
        "weibo-mcp",
        "weibo-mcp/1.0.0/connector.yaml",
        "weibo-mcp/1.0.0/README.md",
        &mock.resource(),
        "oauth",
    )
    .await;

    // 1. Cancel leaves no profile and frees the profile name for retry.
    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo-mcp/1.0.0/oauth/device/start",
        Some(json!({ "profile": "retry-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let job_id = start_body["job"]["id"].as_str().unwrap();

    let (status, cancel_body) = request_json(
        &app,
        "POST",
        &format!("/api/control/connector-packages/oauth/device/{job_id}/cancel"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cancel response: {cancel_body}");
    assert_eq!(cancel_body["cancelled"], json!(true));
    assert_eq!(cancel_body["job"]["status"], json!("failed"));
    assert_eq!(cancel_body["job"]["phase"], json!("cancelled"));

    // Even if the upstream switches to approving, the cancelled job must not write credentials.
    mock.set_poll_behavior(TokenPollBehavior::ApproveImmediately);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(!store.profiles.contains_key("retry-profile"));

    // 2. Denied leaves no profile and reports phase="denied".
    mock.set_poll_behavior(TokenPollBehavior::Deny);
    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo-mcp/1.0.0/oauth/device/start",
        Some(json!({ "profile": "retry-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let denied_job = wait_for_terminal_job(&app, start_body["job"]["id"].as_str().unwrap()).await;
    assert_eq!(denied_job["status"], json!("failed"));
    assert_eq!(denied_job["phase"], json!("denied"));
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(!store.profiles.contains_key("retry-profile"));

    // 3. Expired leaves no profile and reports phase="expired".
    mock.set_poll_behavior(TokenPollBehavior::Expire);
    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo-mcp/1.0.0/oauth/device/start",
        Some(json!({ "profile": "retry-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let expired_job = wait_for_terminal_job(&app, start_body["job"]["id"].as_str().unwrap()).await;
    assert_eq!(expired_job["status"], json!("failed"));
    assert_eq!(expired_job["phase"], json!("expired"));
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(!store.profiles.contains_key("retry-profile"));

    // 4. Retry with the exact same profile ID succeeds after cancel/deny/expire.
    mock.set_poll_behavior(TokenPollBehavior::ApproveImmediately);
    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo-mcp/1.0.0/oauth/device/start",
        Some(json!({ "profile": "retry-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let final_job = wait_for_terminal_job(&app, start_body["job"]["id"].as_str().unwrap()).await;
    assert_eq!(final_job["status"], json!("completed"));
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(store.profiles.contains_key("retry-profile"));
}

#[tokio::test]
async fn oauth_device_login_supports_registration_redirect_uri_and_redacts_dcr_error() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let app = router(test_state(home.path()));
    let (mock, _server) =
        start_mock_oauth_server(true, TokenPollBehavior::ApproveImmediately).await;
    mock.require_registration_redirect
        .store(true, Ordering::SeqCst);
    install_remote_mcp_oauth_package(
        &app,
        "weibo-mcp",
        "weibo-mcp/1.0.0/connector.yaml",
        "weibo-mcp/1.0.0/README.md",
        &mock.resource(),
        "oauth",
    )
    .await;

    let (status, rejected_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo-mcp/1.0.0/oauth/device/start",
        Some(json!({ "profile": "weibo-dcr" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "rejected: {rejected_body}");
    assert_eq!(rejected_body["code"], json!("oauth_registration_failed"));
    assert!(
        !rejected_body.to_string().contains(&mock.device_code),
        "DCR rejection must never echo provider error_description secrets"
    );
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(!store.profiles.contains_key("weibo-dcr"));

    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo-mcp/1.0.0/oauth/device/start",
        Some(json!({
            "profile": "weibo-dcr",
            "registration_redirect_uri": "http://127.0.0.1:8765/callback"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "start: {start_body}");
    let registered = mock.last_registration.lock().unwrap().clone().unwrap();
    assert_eq!(
        registered["redirect_uris"],
        json!(["http://127.0.0.1:8765/callback"])
    );
    assert_eq!(registered["response_types"], json!([]));
    let job = wait_for_terminal_job(&app, start_body["job"]["id"].as_str().unwrap()).await;
    assert_eq!(job["status"], json!("completed"));
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(store.profiles.contains_key("weibo-dcr"));
}

async fn start_fallback_device_server(
    device_code: String,
    user_code: String,
    verify_base: String,
    redirect_to: Option<String>,
) -> (
    String,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<HashMap<String, String>>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}/cli/api/oauth/device/code");
    let hits = Arc::new(AtomicUsize::new(0));
    let forms = Arc::new(Mutex::new(Vec::new()));
    let route_hits = hits.clone();
    let route_forms = forms.clone();
    let app = Router::new().route(
        "/cli/api/oauth/device/code",
        post(move |Form(form): Form<HashMap<String, String>>| {
            let route_hits = route_hits.clone();
            let route_forms = route_forms.clone();
            let device_code = device_code.clone();
            let user_code = user_code.clone();
            let verify_base = verify_base.clone();
            let redirect_to = redirect_to.clone();
            async move {
                route_hits.fetch_add(1, Ordering::SeqCst);
                route_forms.lock().unwrap().push(form);
                if let Some(location) = redirect_to {
                    return (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
                }
                Json(json!({
                    "device_code": device_code,
                    "user_code": user_code,
                    "verification_uri": format!("{verify_base}/verify"),
                    "verification_uri_complete": format!("{verify_base}/verify?code={user_code}"),
                    "expires_in": 60,
                    "interval": 1,
                }))
                .into_response()
            }
        }),
    );
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (endpoint, hits, forms, handle)
}

#[tokio::test]
async fn weibo_like_official_package_device_code_end_to_end_to_list_tools() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let state = test_state(home.path());
    let default_agent = state.host.ensure_default_agent_identity().unwrap().agent_id;
    let app = router(state);

    // Simulate Weibo: omits device_authorization_endpoint from discovery,
    // advertises grant_types_supported with device_code, response_types_supported=["code"],
    // PRM scopes_supported=["mcp"], and rejects DCR without redirect_uris or with response_types:[].
    let (mock, _server) =
        start_mock_oauth_server(false, TokenPollBehavior::ApproveAfterPending).await;
    mock.require_registration_redirect
        .store(true, Ordering::SeqCst);
    mock.require_registration_code.store(true, Ordering::SeqCst);
    *mock.response_types_supported.lock().unwrap() = Some(vec!["code".into()]);
    *mock.grant_types_supported.lock().unwrap() = Some(vec![
        "urn:ietf:params:oauth:grant-type:device_code".into(),
        "refresh_token".into(),
    ]);
    *mock.resource_scopes_supported.lock().unwrap() = Some(vec!["mcp".into()]);

    let (fallback_endpoint, fallback_hits, fallback_forms, _fallback_server) =
        start_fallback_device_server(
            mock.device_code.clone(),
            mock.user_code.clone(),
            mock.base.clone(),
            None,
        )
        .await;
    let _loopback_guard =
        TestLoopbackDeviceCodeGuard::allow([mock.issuer(), fallback_endpoint.clone()]);

    let (status, install_body) = install_remote_mcp_oauth_package_with_device_code(
        &app,
        "weibo-fallback",
        "weibo-fallback/1.0.0/connector.yaml",
        "weibo-fallback/1.0.0/README.md",
        &mock.resource(),
        "oauth",
        Some((&mock.issuer(), &fallback_endpoint)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "install failed: {install_body}");

    // 1. GET capabilities discovers support via verified official package fallback,
    //    exposes scoped defaults, performs ZERO registrations and ZERO fallback requests.
    let (status, caps_body) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/weibo-fallback/1.0.0/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "caps: {caps_body}");
    assert_eq!(caps_body["supported"], json!(true));
    assert_eq!(caps_body["issuer"], json!(mock.issuer()));
    assert_eq!(caps_body["scopes_supported"], json!(["mcp"]));
    assert_eq!(caps_body["default_scopes"], json!(["mcp"]));
    assert_eq!(
        caps_body["default_registration_redirect_uri"],
        json!("http://127.0.0.1:8765/callback")
    );
    assert_eq!(mock.registration_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 0);

    // 2. POST start from fresh profile with NO manual scopes or redirect URI:
    //    performs exactly ONE auto-DCR with response_types:["code"] + loopback redirect_uris,
    //    requests device code on fallback endpoint with scope=mcp, polls, and persists profile.
    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo-fallback/1.0.0/oauth/device/start",
        Some(json!({ "profile": "weibo-fresh" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "start: {start_body}");
    assert_eq!(mock.registration_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(mock.registrations.load(Ordering::SeqCst), 1);
    let registered = mock.last_registration.lock().unwrap().clone().unwrap();
    assert_eq!(registered["response_types"], json!(["code"]));
    assert_eq!(
        registered["redirect_uris"],
        json!(["http://127.0.0.1:8765/callback"])
    );
    assert_eq!(
        registered["grant_types"],
        json!([
            "urn:ietf:params:oauth:grant-type:device_code",
            "refresh_token"
        ])
    );
    assert_eq!(registered["token_endpoint_auth_method"], json!("none"));
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 1);
    assert_eq!(mock.device_requests.load(Ordering::SeqCst), 0);
    let device_forms = fallback_forms.lock().unwrap().clone();
    assert_eq!(device_forms.len(), 1);
    assert_eq!(
        device_forms[0].get("scope").map(String::as_str),
        Some("mcp")
    );
    assert_eq!(
        device_forms[0].get("client_id").map(String::as_str),
        Some("mock-dcr-client")
    );
    assert!(!device_forms[0].contains_key("redirect_uri"));
    assert!(!start_body.to_string().contains(&mock.device_code));

    let job_id = start_body["job"]["id"].as_str().unwrap();
    let job = wait_for_terminal_job(&app, job_id).await;
    assert_eq!(job["status"], json!("completed"), "job: {job}");
    assert!(!job.to_string().contains(&mock.access_token));
    assert!(!job.to_string().contains(&mock.refresh_token));
    assert!(!job.to_string().contains(&mock.device_code));

    // 3. Register connector instance, bind default agent, and list tools over Streamable HTTP.
    let (status, put_body) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/weibo",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "weibo-fallback",
            "version": "1.0.0",
            "protocol": "mcp",
            "mcp_transport": "streamable_http",
            "credential_profile": "weibo-fresh",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "put connector: {put_body}");

    let (status, bind_body) = request_json(
        &app,
        "PUT",
        &format!("/api/control/agents/{default_agent}/connectors/weibo/binding"),
        Some(json!({
            "tools": ["*"],
            "events": [],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bind connector: {bind_body}");

    let (status, tools_body) = request_json(
        &app,
        "GET",
        &format!("/api/control/agents/{default_agent}/connectors/weibo/tools"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list tools: {tools_body}");
    let tools = tools_body["tools"].as_array().expect("tools array");
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == json!("search_weibo")),
        "expected search_weibo tool in list response: {tools_body}"
    );
}

#[tokio::test]
async fn discovered_device_endpoint_takes_precedence_over_package_fallback_and_keeps_other_packages_unchanged(
) {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let app = router(test_state(home.path()));

    // Discovery advertises a valid device_authorization_endpoint, while the package
    // also declares auth.deviceCode pointing to a separate fallback server.
    let (mock, _server) =
        start_mock_oauth_server(true, TokenPollBehavior::ApproveImmediately).await;
    *mock.response_types_supported.lock().unwrap() = Some(vec!["code".into()]);
    *mock.resource_scopes_supported.lock().unwrap() = Some(vec!["mcp".into(), "admin".into()]);

    let (fallback_endpoint, fallback_hits, _fallback_forms, _fallback_server) =
        start_fallback_device_server(
            mock.device_code.clone(),
            mock.user_code.clone(),
            mock.base.clone(),
            None,
        )
        .await;
    let _loopback_guard =
        TestLoopbackDeviceCodeGuard::allow([mock.issuer(), fallback_endpoint.clone()]);

    let (status, body) = install_remote_mcp_oauth_package_with_device_code(
        &app,
        "precedence-pkg",
        "precedence-pkg/1.0.0/connector.yaml",
        "precedence-pkg/1.0.0/README.md",
        &mock.resource(),
        "oauth",
        Some((&mock.issuer(), &fallback_endpoint)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "install: {body}");

    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/precedence-pkg/1.0.0/oauth/device/start",
        Some(json!({ "profile": "precedence-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "start: {start_body}");
    assert_eq!(
        fallback_hits.load(Ordering::SeqCst),
        0,
        "discovered endpoint must take precedence; fallback must receive zero requests"
    );
    assert_eq!(mock.device_requests.load(Ordering::SeqCst), 1);
    let job = wait_for_terminal_job(&app, start_body["job"]["id"].as_str().unwrap()).await;
    assert_eq!(job["status"], json!("completed"));

    // Ordinary package without auth.deviceCode must NOT get automatic scopes or redirect URI.
    install_remote_mcp_oauth_package(
        &app,
        "plain-oauth",
        "plain-oauth/1.0.0/connector.yaml",
        "plain-oauth/1.0.0/README.md",
        &mock.resource(),
        "oauth",
    )
    .await;
    let (status, caps_body) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/plain-oauth/1.0.0/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps_body["supported"], json!(true));
    assert!(caps_body.get("default_scopes").is_none());
    assert!(caps_body.get("default_registration_redirect_uri").is_none());

    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/plain-oauth/1.0.0/oauth/device/start",
        Some(json!({ "profile": "plain-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "plain start: {start_body}");
    let registered = mock.last_registration.lock().unwrap().clone().unwrap();
    assert!(registered.get("redirect_uris").is_none());
    assert_eq!(registered["response_types"], json!([]));
    let last_form = mock.device_forms.lock().unwrap().last().cloned().unwrap();
    assert!(
        !last_form.contains_key("scope"),
        "other packages must not have scopes automatically expanded: {last_form:?}"
    );
    let job = wait_for_terminal_job(&app, start_body["job"]["id"].as_str().unwrap()).await;
    assert_eq!(job["status"], json!("completed"));
}

#[tokio::test]
async fn package_device_code_security_rejections_send_zero_fallback_requests() {
    let _lock = lock_origin().await;
    let home = tempdir().unwrap();
    let app = router(test_state(home.path()));

    let (mock, _server) =
        start_mock_oauth_server(false, TokenPollBehavior::ApproveImmediately).await;
    *mock.response_types_supported.lock().unwrap() = Some(vec!["code".into()]);
    *mock.resource_scopes_supported.lock().unwrap() = Some(vec!["mcp".into()]);

    // 1. Production validator rejects unsafe/non-public auth.deviceCode URLs at install time.
    for bad_endpoint in [
        "http://open.weibo.example/device",
        "https://127.0.0.1/device",
        "https://localhost/device",
        "https://10.0.0.1/device",
        "https://169.254.169.254/latest",
        "https://user:pass@open.weibo.example/device",
        "https://open.weibo.example/device?x=1",
        "https://open.weibo.example/device#frag",
    ] {
        let (status, body) = install_remote_mcp_oauth_package_with_device_code(
            &app,
            "bad-endpoint",
            "bad-endpoint/1.0.0/connector.yaml",
            "bad-endpoint/1.0.0/README.md",
            &mock.resource(),
            "oauth",
            Some(("https://cli.weibo.example", bad_endpoint)),
        )
        .await;
        assert!(
            status.is_client_error() || status.is_server_error(),
            "unsafe deviceAuthorizationEndpoint {bad_endpoint} must fail install: {body}"
        );
    }

    // 2. Issuer mismatch, metadata excluding device_code, discovery failure,
    //    tampered manifest, and custom source must send ZERO requests to fallback.
    let (fallback_endpoint, fallback_hits, _fallback_forms, _fallback_server) =
        start_fallback_device_server(
            mock.device_code.clone(),
            mock.user_code.clone(),
            mock.base.clone(),
            None,
        )
        .await;
    let wrong_issuer = format!("{}/other-issuer", mock.base);
    let _loopback_guard = TestLoopbackDeviceCodeGuard::allow([
        mock.issuer(),
        wrong_issuer.clone(),
        fallback_endpoint.clone(),
    ]);

    // 2a. Issuer mismatch.
    let (status, body) = install_remote_mcp_oauth_package_with_device_code(
        &app,
        "issuer-mismatch",
        "issuer-mismatch/1.0.0/connector.yaml",
        "issuer-mismatch/1.0.0/README.md",
        &mock.resource(),
        "oauth",
        Some((&wrong_issuer, &fallback_endpoint)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "install: {body}");
    let (status, caps) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/issuer-mismatch/1.0.0/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps["supported"], json!(false));
    let (status, start_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/issuer-mismatch/1.0.0/oauth/device/start",
        Some(json!({ "profile": "mismatch-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "mismatch: {start_err}");
    assert_eq!(start_err["code"], json!("oauth_device_code_unsupported"));
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 0);
    assert_eq!(mock.registration_attempts.load(Ordering::SeqCst), 0);

    // 2b. Metadata explicitly excludes device_code grant type.
    let (status, body) = install_remote_mcp_oauth_package_with_device_code(
        &app,
        "excluded-grant",
        "excluded-grant/1.0.0/connector.yaml",
        "excluded-grant/1.0.0/README.md",
        &mock.resource(),
        "oauth",
        Some((&mock.issuer(), &fallback_endpoint)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "install: {body}");
    *mock.grant_types_supported.lock().unwrap() =
        Some(vec!["authorization_code".into(), "refresh_token".into()]);
    let (status, caps) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/excluded-grant/1.0.0/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps["supported"], json!(false));
    let (status, start_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/excluded-grant/1.0.0/oauth/device/start",
        Some(json!({ "profile": "excluded-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "excluded: {start_err}");
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 0);
    assert_eq!(mock.registration_attempts.load(Ordering::SeqCst), 0);
    *mock.grant_types_supported.lock().unwrap() = None;

    // 2c. Discovery failure -> supported=false on GET, 502 on POST, zero fallback requests.
    mock.fail_discovery.store(true, Ordering::SeqCst);
    let (status, caps) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/excluded-grant/1.0.0/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps["supported"], json!(false));
    let (status, start_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/excluded-grant/1.0.0/oauth/device/start",
        Some(json!({ "profile": "discovery-fail-profile" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_GATEWAY,
        "discovery fail: {start_err}"
    );
    assert_eq!(start_err["code"], json!("oauth_discovery_failed"));
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 0);
    mock.fail_discovery.store(false, Ordering::SeqCst);

    // 2d. Tampering connector.yaml on disk breaks lock verification -> zero fallback requests.
    let pkg_dir = package_dir(
        home.path(),
        ConnectorPackageSource::Official,
        "excluded-grant",
        "1.0.0",
    );
    let manifest_file = pkg_dir.join("connector.yaml");
    let original_manifest = std::fs::read_to_string(&manifest_file).unwrap();
    std::fs::write(&manifest_file, format!("{original_manifest}\n# tampered\n")).unwrap();
    let (status, tamper_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/excluded-grant/1.0.0/oauth/device/start",
        Some(json!({ "profile": "tampered-profile" })),
    )
    .await;
    assert!(
        status.is_client_error() || status.is_server_error(),
        "tamper: {tamper_err}"
    );
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 0);

    // 2e. Connect-time DNS resolution to loopback/private IP is blocked before DCR or dialing.
    let dns_public_fallback = "https://open.weibo-dns-test.example/cli/api/oauth/device/code";
    let _dns_guard = TestDnsOverrideGuard::new(
        "open.weibo-dns-test.example",
        vec![IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))],
    );
    let (status, body) = install_remote_mcp_oauth_package_with_device_code(
        &app,
        "dns-ssrf",
        "dns-ssrf/1.0.0/connector.yaml",
        "dns-ssrf/1.0.0/README.md",
        &mock.resource(),
        "oauth",
        Some((&mock.issuer(), dns_public_fallback)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "install dns-ssrf: {body}");
    let (status, ssrf_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/dns-ssrf/1.0.0/oauth/device/start",
        Some(json!({ "profile": "dns-ssrf-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "dns ssrf: {ssrf_err}");
    assert_eq!(ssrf_err["code"], json!("oauth_device_endpoint_rejected"));
    assert_eq!(mock.registration_attempts.load(Ordering::SeqCst), 0);

    // 2f. Redirect from fallback endpoint is never followed.
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_hits_route = trap_hits.clone();
    let trap_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_addr = trap_listener.local_addr().unwrap();
    let trap_url = format!("http://{trap_addr}/trap");
    let _trap_handle = tokio::spawn(async move {
        let trap_app = Router::new().route(
            "/trap",
            post(move || {
                let trap_hits_route = trap_hits_route.clone();
                async move {
                    trap_hits_route.fetch_add(1, Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        );
        axum::serve(trap_listener, trap_app).await.unwrap();
    });
    let (redirect_endpoint, redirect_hits, _, _redirect_server) = start_fallback_device_server(
        mock.device_code.clone(),
        mock.user_code.clone(),
        mock.base.clone(),
        Some(trap_url),
    )
    .await;
    let _redirect_guard = TestLoopbackDeviceCodeGuard::allow([redirect_endpoint.clone()]);
    let (status, body) = install_remote_mcp_oauth_package_with_device_code(
        &app,
        "redirect-fallback",
        "redirect-fallback/1.0.0/connector.yaml",
        "redirect-fallback/1.0.0/README.md",
        &mock.resource(),
        "oauth",
        Some((&mock.issuer(), &redirect_endpoint)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "install redirect: {body}");
    let (status, redir_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/redirect-fallback/1.0.0/oauth/device/start",
        Some(json!({ "profile": "redirect-profile" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "redirect: {redir_err}");
    assert_eq!(redir_err["code"], json!("oauth_device_start_failed"));
    assert_eq!(redirect_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "redirect target must never be contacted"
    );

    // 2g. Custom source cannot impersonate an official package with auth.deviceCode.
    let custom_dir = package_dir(
        home.path(),
        ConnectorPackageSource::Custom,
        "spoofed-official",
        "1.0.0",
    );
    std::fs::create_dir_all(&custom_dir).unwrap();
    let custom_manifest = format!(
        "formatVersion: 1\nid: spoofed-official\nversion: 1.0.0\nname: Spoofed\nsummary: Spoofed.\ndescription: README.md\nprotocol: mcp\ntransport: streamable_http\nbaseUrl: {}\nauth:\n  type: oauth\n  deviceCode:\n    issuer: {}\n    deviceAuthorizationEndpoint: {}\npermissions:\n  - tools\nrequires:\n  capabilities:\n    - mcp\n    - mcp-streamable-http\n",
        mock.resource(),
        mock.issuer(),
        fallback_endpoint,
    );
    let readme = b"# Spoofed\n";
    std::fs::write(custom_dir.join("connector.yaml"), &custom_manifest).unwrap();
    std::fs::write(custom_dir.join("README.md"), readme).unwrap();
    let lock = json!({
        "schema": 1,
        "source": "custom",
        "origin": "custom:paste",
        "id": "spoofed-official",
        "version": "1.0.0",
        "name": "Spoofed",
        "summary": "Spoofed.",
        "protocol": "mcp",
        "base_url": mock.resource(),
        "auth_type": "oauth",
        "auth": { "type": "oauth" },
        "remote_mcp": { "transport": "streamable_http", "permissions": ["tools"] },
        "capabilities": ["mcp", "mcp-streamable-http"],
        "files": [
            {
                "path": "spoofed-official/1.0.0/connector.yaml",
                "bytes": custom_manifest.len(),
                "sha256": sha256_hex(custom_manifest.as_bytes()),
            },
            {
                "path": "spoofed-official/1.0.0/README.md",
                "bytes": readme.len(),
                "sha256": sha256_hex(readme),
            }
        ],
        "installed_at": "2026-12-29T00:00:00Z",
    });
    std::fs::write(
        custom_dir.join("package-lock.json"),
        serde_json::to_vec_pretty(&lock).unwrap(),
    )
    .unwrap();
    let (status, custom_err) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/custom/spoofed-official/1.0.0/oauth/device/start",
        Some(json!({ "profile": "spoofed-profile" })),
    )
    .await;
    assert!(
        status.is_client_error() || status.is_server_error(),
        "custom spoof: {custom_err}"
    );
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 0);
}

const CHECKED_IN_WEIBO_0_1_0_MANIFEST: &str =
    include_str!("../../../../../connectors/weibo/0.1.0/connector.yaml");
const CHECKED_IN_WEIBO_0_1_0_README: &str =
    include_str!("../../../../../connectors/weibo/0.1.0/README.md");
const CHECKED_IN_WEIBO_0_1_1_MANIFEST: &str =
    include_str!("../../../../../connectors/weibo/0.1.1/connector.yaml");
const CHECKED_IN_WEIBO_0_1_1_README: &str =
    include_str!("../../../../../connectors/weibo/0.1.1/README.md");

async fn install_weibo_official_versions(
    app: &Router,
    base_url: &str,
    v010_manifest: &str,
    v011_manifest: &str,
) {
    let files = vec![
        (
            "weibo/0.1.0/connector.yaml",
            v010_manifest.as_bytes().to_vec(),
        ),
        (
            "weibo/0.1.0/README.md",
            CHECKED_IN_WEIBO_0_1_0_README.as_bytes().to_vec(),
        ),
        (
            "weibo/0.1.1/connector.yaml",
            v011_manifest.as_bytes().to_vec(),
        ),
        (
            "weibo/0.1.1/README.md",
            CHECKED_IN_WEIBO_0_1_1_README.as_bytes().to_vec(),
        ),
    ];
    let version_entry = |version: &str, start: usize| {
        json!({
            "version": version,
            "transport": "streamable_http",
            "baseUrl": base_url,
            "auth": { "type": "oauth" },
            "permissions": ["tools"],
            "requires": { "capabilities": ["mcp", "mcp-streamable-http"] },
            "description": "README.md",
            "files": files[start..start + 2].iter().map(|(path, bytes)| json!({
                "path": path,
                "bytes": bytes.len(),
                "sha256": sha256_hex(bytes),
            })).collect::<Vec<_>>(),
        })
    };
    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": { "repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40) },
        "connectors": [{
            "id": "weibo",
            "name": "Weibo",
            "summary": "Public Weibo posts, long-form content, and user information through the official Weibo remote MCP server.",
            "protocol": "mcp",
            "versions": [
                version_entry("0.1.0", 0),
                version_entry("0.1.1", 2),
            ],
        }],
    });
    let (origin, _hits, _catalog_handle) = serve_catalog(index, files).await;
    let _origin = OriginGuard::new(&origin);
    for version in ["0.1.0", "0.1.1"] {
        let (status, body) = request_json(
            app,
            "POST",
            "/api/control/connector-packages/install",
            Some(json!({ "id": "weibo", "version": version })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "install weibo@{version}: {body}");
    }
}

#[tokio::test]
async fn checked_in_weibo_0_1_1_package_enables_device_code_end_to_end_to_list_tools() {
    let _lock = lock_origin().await;

    // 1. Verify the unmodified checked-in weibo 0.1.0 and 0.1.1 packages install cleanly
    //    and parse the expected auth.deviceCode fallback metadata through holon-runtime.
    let real_home = tempdir().unwrap();
    let real_app = router(test_state(real_home.path()));
    install_weibo_official_versions(
        &real_app,
        "https://cli.weibo.com/mcp",
        CHECKED_IN_WEIBO_0_1_0_MANIFEST,
        CHECKED_IN_WEIBO_0_1_1_MANIFEST,
    )
    .await;

    let verified_010 = load_package(
        real_home.path(),
        ConnectorPackageSource::Official,
        "weibo",
        "0.1.0",
    )
    .expect("load checked-in weibo 0.1.0");
    assert_eq!(verified_010.lock.base_url, "https://cli.weibo.com/mcp");
    assert_eq!(verified_010.oauth_device_code, None);

    let verified_011 = load_package(
        real_home.path(),
        ConnectorPackageSource::Official,
        "weibo",
        "0.1.1",
    )
    .expect("load checked-in weibo 0.1.1");
    assert_eq!(verified_011.lock.base_url, "https://cli.weibo.com/mcp");
    assert_eq!(
        verified_011.oauth_device_code,
        Some(RemoteMcpOAuthDeviceCodeConfig {
            issuer: "https://cli.weibo.com".into(),
            device_authorization_endpoint: "https://open.weibo.com/cli/api/oauth/device/code"
                .into(),
        })
    );

    // 2. Drive the full HTTP/GUI flow with the checked-in manifests rewritten only to the
    //    local Weibo-like mock servers: 0.1.0 stays unsupported, 0.1.1 returns supported:true,
    //    auto-registers with response_types:["code"], saves credentials, and lists tools.
    let home = tempdir().unwrap();
    let state = test_state(home.path());
    let default_agent = state.host.ensure_default_agent_identity().unwrap().agent_id;
    let app = router(state);

    let (mock, _server) =
        start_mock_oauth_server(false, TokenPollBehavior::ApproveAfterPending).await;
    mock.require_registration_redirect
        .store(true, Ordering::SeqCst);
    mock.require_registration_code.store(true, Ordering::SeqCst);
    *mock.response_types_supported.lock().unwrap() = Some(vec!["code".into()]);
    *mock.grant_types_supported.lock().unwrap() = Some(vec![
        "urn:ietf:params:oauth:grant-type:device_code".into(),
        "refresh_token".into(),
    ]);
    *mock.resource_scopes_supported.lock().unwrap() = Some(vec!["mcp".into()]);

    let (fallback_endpoint, fallback_hits, fallback_forms, _fallback_server) =
        start_fallback_device_server(
            mock.device_code.clone(),
            mock.user_code.clone(),
            mock.base.clone(),
            None,
        )
        .await;
    let _loopback_guard =
        TestLoopbackDeviceCodeGuard::allow([mock.issuer(), fallback_endpoint.clone()]);

    assert!(
        !CHECKED_IN_WEIBO_0_1_0_MANIFEST.contains("deviceCode:"),
        "weibo 0.1.0 must remain unchanged without auth.deviceCode"
    );
    let sim_v010_manifest = CHECKED_IN_WEIBO_0_1_0_MANIFEST.replacen(
        "baseUrl: https://cli.weibo.com/mcp",
        &format!("baseUrl: {}", mock.resource()),
        1,
    );
    assert_ne!(sim_v010_manifest, CHECKED_IN_WEIBO_0_1_0_MANIFEST);

    let sim_v011_manifest = CHECKED_IN_WEIBO_0_1_1_MANIFEST
        .replacen(
            "baseUrl: https://cli.weibo.com/mcp",
            &format!("baseUrl: {}", mock.resource()),
            1,
        )
        .replacen(
            "issuer: https://cli.weibo.com",
            &format!("issuer: {}", mock.issuer()),
            1,
        )
        .replacen(
            "deviceAuthorizationEndpoint: https://open.weibo.com/cli/api/oauth/device/code",
            &format!("deviceAuthorizationEndpoint: {fallback_endpoint}"),
            1,
        );
    assert!(sim_v011_manifest.contains(&format!("baseUrl: {}", mock.resource())));
    assert!(sim_v011_manifest.contains(&format!("issuer: {}", mock.issuer())));
    assert!(
        sim_v011_manifest.contains(&format!("deviceAuthorizationEndpoint: {fallback_endpoint}"))
    );

    install_weibo_official_versions(
        &app,
        &mock.resource(),
        &sim_v010_manifest,
        &sim_v011_manifest,
    )
    .await;

    let (status, v010_caps) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/weibo/0.1.0/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "weibo 0.1.0 caps: {v010_caps}");
    assert_eq!(v010_caps["supported"], json!(false));

    let (status, v011_caps) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/official/weibo/0.1.1/oauth/device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "weibo 0.1.1 caps: {v011_caps}");
    assert_eq!(v011_caps["supported"], json!(true));
    assert_eq!(v011_caps["issuer"], json!(mock.issuer()));
    assert_eq!(v011_caps["scopes_supported"], json!(["mcp"]));
    assert_eq!(v011_caps["default_scopes"], json!(["mcp"]));
    assert_eq!(
        v011_caps["default_registration_redirect_uri"],
        json!("http://127.0.0.1:8765/callback")
    );
    assert_eq!(mock.registration_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 0);

    let (status, start_body) = request_json(
        &app,
        "POST",
        "/api/control/connector-packages/official/weibo/0.1.1/oauth/device/start",
        Some(json!({ "profile": "weibo-011" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "start: {start_body}");
    assert_eq!(mock.registration_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(mock.registrations.load(Ordering::SeqCst), 1);
    let registered = mock.last_registration.lock().unwrap().clone().unwrap();
    assert_eq!(registered["response_types"], json!(["code"]));
    assert_eq!(
        registered["redirect_uris"],
        json!(["http://127.0.0.1:8765/callback"])
    );
    assert_eq!(
        registered["grant_types"],
        json!([
            "urn:ietf:params:oauth:grant-type:device_code",
            "refresh_token"
        ])
    );
    assert_eq!(registered["token_endpoint_auth_method"], json!("none"));
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 1);
    assert_eq!(mock.device_requests.load(Ordering::SeqCst), 0);
    let device_forms = fallback_forms.lock().unwrap().clone();
    assert_eq!(device_forms.len(), 1);
    assert_eq!(
        device_forms[0].get("scope").map(String::as_str),
        Some("mcp")
    );
    assert_eq!(
        device_forms[0].get("client_id").map(String::as_str),
        Some("mock-dcr-client")
    );

    let job_id = start_body["job"]["id"].as_str().unwrap();
    let job = wait_for_terminal_job(&app, job_id).await;
    assert_eq!(job["status"], json!("completed"), "job: {job}");
    let store = load_credential_store_at(&credential_store_path(home.path())).unwrap();
    assert!(store.profiles.contains_key("weibo-011"));

    let (status, put_body) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/weibo",
        Some(json!({
            "transport": "package",
            "source": "official",
            "id": "weibo",
            "version": "0.1.1",
            "protocol": "mcp",
            "mcp_transport": "streamable_http",
            "credential_profile": "weibo-011",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "put connector: {put_body}");

    let (status, bind_body) = request_json(
        &app,
        "PUT",
        &format!("/api/control/agents/{default_agent}/connectors/weibo/binding"),
        Some(json!({
            "tools": ["*"],
            "events": [],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bind connector: {bind_body}");

    let (status, tools_body) = request_json(
        &app,
        "GET",
        &format!("/api/control/agents/{default_agent}/connectors/weibo/tools"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list tools: {tools_body}");
    let tools = tools_body["tools"].as_array().expect("tools array");
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == json!("search_weibo")),
        "expected search_weibo tool in list response: {tools_body}"
    );
}
