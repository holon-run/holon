use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    extract::State,
    http::{header::LOCATION, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use holon_config::{normalize_profile_origin, parse_pairing_link, SessionStoreBackendMode};
use serde_json::json;
use tokio::net::TcpListener;

use super::*;
use crate::transport_security::SystemHostResolver;

#[derive(Default)]
struct RecordedServerState {
    requests: Mutex<Vec<(String, Option<String>)>>,
    auth_mode: String,
    expose_auth_method: bool,
    expose_handshake: bool,
    handshake_status: u16,
    capabilities: Vec<String>,
    expected_token: Option<String>,
    redirect_location: Option<String>,
    logout_status: u16,
    valid_ticket: Option<String>,
}

async fn spawn_mock_node(
    state: Arc<RecordedServerState>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/health",
            get(|State(s): State<Arc<RecordedServerState>>, headers: HeaderMap| async move {
                record(&s, "/health", &headers);
                if let Some(loc) = &s.redirect_location {
                    return (StatusCode::FOUND, [(LOCATION, loc.clone())], "").into_response();
                }
                (StatusCode::OK, "ok").into_response()
            }),
        )
        .route(
            "/api/auth/method",
            get(|State(s): State<Arc<RecordedServerState>>, headers: HeaderMap| async move {
                record(&s, "/api/auth/method", &headers);
                if !s.expose_auth_method {
                    return StatusCode::NOT_FOUND.into_response();
                }
                Json(json!({ "mode": s.auth_mode })).into_response()
            }),
        )
        .route(
            "/api/handshake",
            get(|State(s): State<Arc<RecordedServerState>>, headers: HeaderMap| async move {
                record(&s, "/api/handshake", &headers);
                if !s.expose_handshake {
                    return StatusCode::NOT_FOUND.into_response();
                }
                if s.handshake_status != 200 {
                    return (
                        StatusCode::from_u16(s.handshake_status).unwrap(),
                        Json(json!({ "error": "rejected", "code": "auth_required" })),
                    )
                        .into_response();
                }
                if let Some(expected) = &s.expected_token {
                    let provided = headers
                        .get(AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("Bearer "));
                    if provided != Some(expected.as_str()) {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({ "error": "invalid token", "code": "auth_required" })),
                        )
                            .into_response();
                    }
                }
                Json(json!({
                    "ok": true,
                    "protocol": { "name": "holon-control", "version": 1 },
                    "auth": { "mode": "bearer", "required": true },
                    "capabilities": s.capabilities,
                }))
                .into_response()
            }),
        )
        .route(
            "/api/auth/session/me",
            get(|State(s): State<Arc<RecordedServerState>>, headers: HeaderMap| async move {
                record(&s, "/api/auth/session/me", &headers);
                Json(json!({
                    "ok": true,
                    "user_id": if s.auth_mode == "oidc" { "user_oidc_1" } else { "control" },
                    "display_name": if s.auth_mode == "oidc" { json!("Alice") } else { json!(null) },
                    "auth_method": if s.auth_mode == "oidc" { "oidc" } else { "local_control" },
                }))
                .into_response()
            }),
        )
        .route(
            "/api/auth/session/logout",
            post(|State(s): State<Arc<RecordedServerState>>, headers: HeaderMap| async move {
                record(&s, "/api/auth/session/logout", &headers);
                StatusCode::from_u16(s.logout_status).unwrap().into_response()
            }),
        )
        .route(
            "/api/auth/pairing/redeem/native",
            post(|State(s): State<Arc<RecordedServerState>>, headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
                record(&s, "/api/auth/pairing/redeem/native", &headers);
                if s.auth_mode == "oidc" {
                    return (StatusCode::FORBIDDEN, Json(json!({ "error": "pairing requires local authentication" }))).into_response();
                }
                let ticket = body.get("ticket").and_then(|v| v.as_str()).unwrap_or("");
                if s.valid_ticket.as_deref() == Some(ticket) {
                    Json(json!({
                        "ok": true,
                        "credential": "issued-session-secret",
                        "user_id": "local-static-token",
                        "expires_at": null,
                    })).into_response()
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({ "error": "invalid or expired pairing ticket" }))).into_response()
                }
            }),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

fn record(state: &RecordedServerState, path: &str, headers: &HeaderMap) {
    let auth = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    state
        .requests
        .lock()
        .unwrap()
        .push((path.to_string(), auth));
}

#[tokio::test]
async fn check_refuses_static_token_on_oidc_only_server_without_sending_secret() {
    let state = Arc::new(RecordedServerState {
        auth_mode: "oidc".into(),
        expose_auth_method: true,
        expose_handshake: true,
        handshake_status: 200,
        capabilities: REQUIRED_REMOTE_CAPABILITIES
            .iter()
            .map(|c| (*c).to_string())
            .collect(),
        ..Default::default()
    });
    let (addr, handle) = spawn_mock_node(state.clone()).await;
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();

    let report = check_remote_profile(
        "cloud",
        &origin,
        false,
        &ProfileCredentialInput::StaticToken {
            credential_profile: "tok".into(),
            token: "super-secret-token".into(),
        },
        &SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();

    assert!(!report.ok);
    assert_eq!(report.connectivity.status, CheckState::Ok);
    assert_eq!(report.auth_discovery.state, AuthDiscoveryState::Oidc);
    assert_eq!(report.auth.status, CheckState::Failed);
    assert_eq!(report.capabilities.status, CheckState::Unknown);
    // Verify ZERO requests ever carried Authorization header!
    let reqs = state.requests.lock().unwrap();
    assert!(reqs.iter().all(|(_, auth)| auth.is_none()));
    assert!(!reqs.iter().any(|(path, _)| path == "/api/handshake"));

    handle.abort();
}

#[tokio::test]
async fn check_distinguishes_health_only_legacy_no_discovery_auth_rejected_and_missing_capabilities(
) {
    // 1. Health-only server (no auth discovery, no handshake) with explicit token
    let health_only = Arc::new(RecordedServerState {
        expose_auth_method: false,
        expose_handshake: false,
        ..Default::default()
    });
    let (addr, handle) = spawn_mock_node(health_only).await;
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();
    let report = check_remote_profile(
        "legacy",
        &origin,
        false,
        &ProfileCredentialInput::StaticToken {
            credential_profile: "tok".into(),
            token: "t".into(),
        },
        &SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();
    assert!(!report.ok);
    assert_eq!(report.connectivity.status, CheckState::Ok);
    assert_eq!(report.auth_discovery.state, AuthDiscoveryState::Missing);
    assert_eq!(report.auth.status, CheckState::Unknown);
    assert_eq!(report.capabilities.status, CheckState::Unknown);
    handle.abort();

    // 2. Legacy no-discovery server WITH handshake succeeds ONLY for explicit token, not anonymous
    let legacy = Arc::new(RecordedServerState {
        expose_auth_method: false,
        expose_handshake: true,
        handshake_status: 200,
        expected_token: Some("legacy-secret".into()),
        capabilities: REQUIRED_REMOTE_CAPABILITIES
            .iter()
            .map(|c| (*c).to_string())
            .collect(),
        ..Default::default()
    });
    let (addr, handle) = spawn_mock_node(legacy).await;
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();

    let anon = check_remote_profile(
        "legacy",
        &origin,
        false,
        &ProfileCredentialInput::None,
        &SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();
    assert!(!anon.ok);
    assert_eq!(anon.auth.status, CheckState::Failed);

    let with_tok = check_remote_profile(
        "legacy",
        &origin,
        false,
        &ProfileCredentialInput::StaticToken {
            credential_profile: "tok".into(),
            token: "legacy-secret".into(),
        },
        &SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();
    assert!(with_tok.ok);
    assert_eq!(with_tok.auth_discovery.state, AuthDiscoveryState::Missing);
    assert_eq!(with_tok.auth.status, CheckState::Ok);
    assert_eq!(with_tok.capabilities.status, CheckState::Ok);
    handle.abort();

    // 3. Auth rejected (401)
    let rejected = Arc::new(RecordedServerState {
        auth_mode: "local".into(),
        expose_auth_method: true,
        expose_handshake: true,
        handshake_status: 401,
        ..Default::default()
    });
    let (addr, handle) = spawn_mock_node(rejected).await;
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();
    let report = check_remote_profile(
        "lab",
        &origin,
        false,
        &ProfileCredentialInput::StaticToken {
            credential_profile: "tok".into(),
            token: "wrong".into(),
        },
        &SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();
    assert!(!report.ok);
    assert_eq!(report.connectivity.status, CheckState::Ok);
    assert_eq!(report.auth.status, CheckState::Failed);
    assert_eq!(report.capabilities.status, CheckState::Unknown);
    handle.abort();

    // 4. Missing required capability
    let missing_cap = Arc::new(RecordedServerState {
        auth_mode: "local".into(),
        expose_auth_method: true,
        expose_handshake: true,
        handshake_status: 200,
        capabilities: vec!["agents.list".into()],
        ..Default::default()
    });
    let (addr, handle) = spawn_mock_node(missing_cap).await;
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();
    let report = check_remote_profile(
        "lab",
        &origin,
        false,
        &ProfileCredentialInput::None,
        &SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();
    assert!(!report.ok);
    assert_eq!(report.connectivity.status, CheckState::Ok);
    assert_eq!(report.auth.status, CheckState::Ok);
    assert_eq!(report.capabilities.status, CheckState::Failed);
    assert!(report
        .capabilities
        .missing_required
        .contains(&"tui.remote".to_string()));
    handle.abort();
}

#[tokio::test]
async fn logout_clears_local_session_even_when_remote_revoke_fails_and_pairing_rejects_oidc() {
    let dir = tempfile::tempdir().unwrap();
    let store = ProfileSessionStore::open(dir.path(), SessionStoreBackendMode::File);

    let state = Arc::new(RecordedServerState {
        auth_mode: "oidc".into(),
        expose_auth_method: true,
        logout_status: 500,
        ..Default::default()
    });
    let (addr, handle) = spawn_mock_node(state.clone()).await;
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();

    // OIDC node rejects pairing before sending ticket.
    let ticket = "f0e1d2c3".repeat(8);
    let parsed = parse_pairing_link(&format!("{origin}/login#pair={ticket}")).unwrap();
    let err = redeem_pairing_ticket_native(
        &parsed.origin,
        &parsed.ticket,
        false,
        &SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("OIDC"));
    assert!(!err.to_string().contains(&ticket));
    assert!(!state
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(p, _)| p == "/api/auth/pairing/redeem/native"));

    // Save two sessions for two profiles on the same node, then logout only lab1 with failing 500 remote revoke.
    let s1 = StoredProfileSession {
        profile: "lab1".into(),
        origin: origin.canonical.clone(),
        profile_instance_id: "i1".into(),
        credential: "sess-1".into(),
        user_id: "u1".into(),
        display_name: None,
        auth_method: "oidc".into(),
        created_at: Utc::now(),
        expires_at: None,
    };
    let s2 = StoredProfileSession {
        profile: "lab2".into(),
        origin: origin.canonical.clone(),
        profile_instance_id: "i2".into(),
        credential: "sess-2".into(),
        user_id: "u2".into(),
        display_name: None,
        auth_method: "oidc".into(),
        created_at: Utc::now(),
        expires_at: None,
    };
    store.save(&s1).unwrap();
    store.save(&s2).unwrap();

    let report = logout_remote_session(
        "lab1",
        &origin,
        "i1",
        false,
        &store,
        &SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();
    assert_eq!(report.remote_revoke.status, LogoutStepState::Failed);
    assert_eq!(report.local_clear.status, LogoutStepState::Ok);
    assert!(report.warning.is_some());

    // lab1 cleared, lab2 untouched.
    assert!(store
        .load_matching(&SessionLookupKey {
            profile: "lab1".into(),
            origin: origin.canonical.clone(),
            profile_instance_id: "i1".into(),
        })
        .unwrap()
        .is_none());
    assert!(store
        .load_matching(&SessionLookupKey {
            profile: "lab2".into(),
            origin: origin.canonical.clone(),
            profile_instance_id: "i2".into(),
        })
        .unwrap()
        .is_some());

    handle.abort();
}

#[tokio::test]
async fn cross_origin_redirect_refused_without_forwarding_credentials() {
    let target_state = Arc::new(RecordedServerState::default());
    let (evil_addr, evil_handle) = spawn_mock_node(target_state.clone()).await;

    let origin_state = Arc::new(RecordedServerState {
        redirect_location: Some(format!("http://{evil_addr}/api/handshake")),
        ..Default::default()
    });
    let (addr, handle) = spawn_mock_node(origin_state).await;
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();

    let report = check_remote_profile(
        "lab",
        &origin,
        false,
        &ProfileCredentialInput::StaticToken {
            credential_profile: "tok".into(),
            token: "secret-should-not-leak".into(),
        },
        &SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();
    assert!(!report.ok);
    assert!(report.connectivity.detail.contains("cross-origin redirect"));
    assert!(target_state.requests.lock().unwrap().is_empty());

    handle.abort();
    evil_handle.abort();
}
