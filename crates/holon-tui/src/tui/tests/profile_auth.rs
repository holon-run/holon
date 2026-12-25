use super::*;
use crate::client::{
    profile_auth::{RemoteProfileAuthConfig, RemoteProfileClientConfig},
    session_store::{ProfileSessionStore, SessionLookupKey, StoredProfileSession},
    transport_security::SystemHostResolver,
};
use axum::{
    extract::State,
    http::{header::AUTHORIZATION, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use holon_config::{normalize_profile_origin, SessionStoreBackendMode};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use tokio::net::TcpListener;

struct AuthControlledNode {
    valid_credential: String,
    revoked: AtomicBool,
    db_busy: AtomicBool,
    roster_requests: AtomicUsize,
}

async fn spawn_auth_controlled_node(
    valid_credential: &str,
) -> (
    std::net::SocketAddr,
    Arc<AuthControlledNode>,
    tokio::task::JoinHandle<()>,
) {
    let state = Arc::new(AuthControlledNode {
        valid_credential: valid_credential.to_string(),
        revoked: AtomicBool::new(false),
        db_busy: AtomicBool::new(false),
        roster_requests: AtomicUsize::new(0),
    });
    let router = Router::new()
        .route(
            "/api/agents/snapshot",
            get(
                |State(s): State<Arc<AuthControlledNode>>, headers: HeaderMap| async move {
                    s.roster_requests.fetch_add(1, Ordering::SeqCst);
                    if s.db_busy.load(Ordering::SeqCst) {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({
                                "ok": false,
                                "error": "reader pool busy",
                                "code": "runtime_db_busy",
                                "domain": "storage",
                                "retryable": true,
                            })),
                        )
                            .into_response();
                    }
                    let bearer = headers
                        .get(AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("Bearer "));
                    if s.revoked.load(Ordering::SeqCst)
                        || bearer != Some(s.valid_credential.as_str())
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({
                                "ok": false,
                                "error": "session expired or revoked",
                                "code": "auth_required",
                            })),
                        )
                            .into_response();
                    }
                    Json(json!({
                        "contract_version": 1,
                        "runtime_id": "remote-node",
                        "event_log_epoch": "epoch-1",
                        "visibility_scope_id": "public",
                        "agents": [{
                            "agent": AgentListEntry::from_summary(&sample_agent_summary("default")),
                            "event_window": {"event_head_seq": 0, "oldest_retained_seq": 0},
                            "latest_brief": null,
                        }],
                    }))
                    .into_response()
                },
            ),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (addr, state, handle)
}

#[test]
fn tui_state_path_isolates_local_legacy_and_dual_profiles_on_same_origin() {
    let cfg = test_config();
    let origin = normalize_profile_origin("https://node.example:7878").unwrap();
    let resolver = Arc::new(SystemHostResolver);

    let local = LocalClient::new(cfg.clone()).unwrap();
    let legacy = LocalClient::remote(cfg.clone(), origin.canonical.clone(), "tok").unwrap();
    let p1 = LocalClient::remote_profile(
        cfg.clone(),
        RemoteProfileClientConfig::with_default_network(
            "lab1".into(),
            origin.clone(),
            false,
            RemoteProfileAuthConfig::StaticToken("tok1".into()),
            resolver.clone(),
        ),
    )
    .unwrap();
    let p2 = LocalClient::remote_profile(
        cfg,
        RemoteProfileClientConfig::with_default_network(
            "lab2".into(),
            origin,
            false,
            RemoteProfileAuthConfig::StaticToken("tok2".into()),
            resolver,
        ),
    )
    .unwrap();

    let path_local = tui_state_path(&local);
    let path_legacy = tui_state_path(&legacy);
    let path_p1 = tui_state_path(&p1);
    let path_p2 = tui_state_path(&p2);

    assert_ne!(path_local, path_legacy);
    assert_ne!(path_local, path_p1);
    assert_ne!(path_legacy, path_p1);
    assert_ne!(path_p1, path_p2);
    assert!(p1.connection_summary().contains("profile lab1"));
    assert!(!p1.connection_summary().contains("tok1"));
}

#[tokio::test]
async fn tui_halts_reconnects_on_session_logout_or_401_and_does_not_halt_on_503_db_busy() {
    let (addr, node, server) = spawn_auth_controlled_node("session-secret-1").await;
    let cfg = test_config();
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();
    let store = ProfileSessionStore::open(&cfg.home_dir, SessionStoreBackendMode::File);
    let key = SessionLookupKey {
        profile: "lab".into(),
        origin: origin.canonical.clone(),
        profile_instance_id: "inst-1".into(),
    };
    store
        .save(&StoredProfileSession {
            profile: "lab".into(),
            origin: origin.canonical.clone(),
            profile_instance_id: "inst-1".into(),
            credential: "session-secret-1".into(),
            user_id: "control".into(),
            display_name: None,
            auth_method: "pairing_ticket".into(),
            created_at: Utc::now(),
            expires_at: None,
        })
        .unwrap();

    let client = LocalClient::remote_profile(
        cfg.clone(),
        RemoteProfileClientConfig::with_default_network(
            "lab".into(),
            origin.clone(),
            false,
            RemoteProfileAuthConfig::Session {
                home_dir: cfg.home_dir.clone(),
                mode: SessionStoreBackendMode::File,
                store: Some(store.clone()),
                key: key.clone(),
                credential: "session-secret-1".into(),
            },
            Arc::new(SystemHostResolver),
        ),
    )
    .unwrap();

    // 1. Temporary 503 runtime_db_busy must NOT halt auth or stop retries.
    node.db_busy.store(true, Ordering::SeqCst);
    let mut app = TuiApp::new(
        client.clone(),
        crate::tui::logging::TuiLogWriter::new_temp().unwrap(),
    );
    app.begin_load_agents();
    for _ in 0..50 {
        app.tick().await.unwrap();
        if !app.agent_list_refresh_in_flight {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!app.auth_halted);
    assert!(app.agent_list_refresh_deadline.is_some());

    // 2. Clearing local session (simulating `holon --profile lab logout` even when remote revoke
    // failed) causes the next refresh to halt immediately without contacting the server or reconnecting.
    node.db_busy.store(false, Ordering::SeqCst);
    let requests_before_logout = node.roster_requests.load(Ordering::SeqCst);
    store.delete("lab", &origin.canonical).unwrap();
    app.agent_list_refresh_deadline = Some(Instant::now());
    app.tick().await.unwrap();
    for _ in 0..50 {
        app.tick().await.unwrap();
        if app.auth_halted {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(app.auth_halted);
    assert!(app.agent_list_refresh_deadline.is_none());
    assert!(app.reconnect_deadline.is_none());
    assert!(matches!(
        app.connection_state,
        TuiConnectionState::Disconnected { ref reason }
            if reason.contains("re-authenticate") && reason.contains("lab")
    ));
    // ZERO additional requests sent to server after local logout!
    assert_eq!(
        node.roster_requests.load(Ordering::SeqCst),
        requests_before_logout
    );

    // Subsequent ticks must NOT trigger any reconnect or refresh.
    app.tick().await.unwrap();
    assert!(!app.agent_list_refresh_in_flight);
    assert!(app.agent_list_refresh_deadline.is_none());

    // 3. Server-side 401 revocation on token/session also halts without auto-reconnect.
    node.revoked.store(true, Ordering::SeqCst);
    let tok_client = LocalClient::remote_profile(
        cfg,
        RemoteProfileClientConfig::with_default_network(
            "lab-tok".into(),
            origin,
            false,
            RemoteProfileAuthConfig::StaticToken("session-secret-1".into()),
            Arc::new(SystemHostResolver),
        ),
    )
    .unwrap();
    let mut tok_app = TuiApp::new(
        tok_client,
        crate::tui::logging::TuiLogWriter::new_temp().unwrap(),
    );
    tok_app.begin_load_agents();
    for _ in 0..50 {
        tok_app.tick().await.unwrap();
        if tok_app.auth_halted {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(tok_app.auth_halted);
    assert!(tok_app.agent_list_refresh_deadline.is_none());
    assert!(tok_app.reconnect_deadline.is_none());
    assert!(matches!(
        tok_app.connection_state,
        TuiConnectionState::Disconnected { ref reason } if reason.contains("lab-tok")
    ));

    server.abort();
}

#[tokio::test]
async fn conversation_observer_stops_immediately_on_401_without_reconnecting() {
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let router = Router::new().fallback(move || {
        count.fetch_add(1, Ordering::SeqCst);
        async move {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "error": "session revoked",
                    "code": "auth_required",
                })),
            )
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let cfg = test_config();
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();
    let client = LocalClient::remote_profile(
        cfg,
        RemoteProfileClientConfig::with_default_network(
            "lab".into(),
            origin,
            false,
            RemoteProfileAuthConfig::StaticToken("expired-tok".into()),
            Arc::new(SystemHostResolver),
        ),
    )
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_hist_tx, hist_rx) = tokio::sync::mpsc::channel(4);

    let handle = tokio::spawn(crate::tui::conversation::observe(
        client,
        "default".into(),
        7,
        tx,
        hist_rx,
    ));

    let msg = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("observer must emit auth expiry promptly")
        .expect("channel should receive ConversationAuthExpired");
    assert!(matches!(
        msg,
        TuiRuntimeMessage::ConversationAuthExpired { generation: 7, .. }
    ));

    // Observer task must exit immediately instead of sleeping and reconnecting.
    tokio::time::timeout(std::time::Duration::from_secs(2), handle)
        .await
        .expect("observer must exit immediately on terminal 401")
        .unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    server.abort();
}

#[tokio::test]
async fn tui_uses_oidc_cli_session_and_halts_on_expiry_without_auto_login_or_token_fallback() {
    let (addr, node, server) = spawn_auth_controlled_node("oidc-cli-session-secret").await;
    let cfg = test_config();
    let origin = normalize_profile_origin(&format!("http://{addr}")).unwrap();
    let store = ProfileSessionStore::open(&cfg.home_dir, SessionStoreBackendMode::File);
    let key = SessionLookupKey {
        profile: "cloud".into(),
        origin: origin.canonical.clone(),
        profile_instance_id: "inst-oidc".into(),
    };
    store
        .save(&StoredProfileSession {
            profile: "cloud".into(),
            origin: origin.canonical.clone(),
            profile_instance_id: "inst-oidc".into(),
            credential: "oidc-cli-session-secret".into(),
            user_id: "oidc-alice".into(),
            display_name: Some("Alice".into()),
            auth_method: "oidc_native_cli".into(),
            created_at: Utc::now(),
            expires_at: Some(Utc::now() + chrono::Duration::hours(1)),
        })
        .unwrap();

    let client = LocalClient::remote_profile(
        cfg.clone(),
        RemoteProfileClientConfig::with_default_network(
            "cloud".into(),
            origin.clone(),
            false,
            RemoteProfileAuthConfig::Session {
                home_dir: cfg.home_dir.clone(),
                mode: SessionStoreBackendMode::File,
                store: Some(store.clone()),
                key,
                credential: "oidc-cli-session-secret".into(),
            },
            Arc::new(SystemHostResolver),
        ),
    )
    .unwrap();

    // 1. Active OIDC CLI session loads agents in TUI.
    let mut app = TuiApp::new(
        client,
        crate::tui::logging::TuiLogWriter::new_temp().unwrap(),
    );
    app.begin_load_agents();
    for _ in 0..50 {
        app.tick().await.unwrap();
        if !app.agent_list_refresh_in_flight {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!app.auth_halted);
    assert_eq!(app.agents.len(), 1);

    // 2. Server-side session expiry/revocation (401) halts TUI cleanly without auto-login or fallback.
    node.revoked.store(true, Ordering::SeqCst);
    let requests_before_expiry = node.roster_requests.load(Ordering::SeqCst);
    app.agent_list_refresh_deadline = Some(Instant::now());
    app.tick().await.unwrap();
    for _ in 0..50 {
        app.tick().await.unwrap();
        if app.auth_halted {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(app.auth_halted);
    assert!(app.agent_list_refresh_deadline.is_none());
    assert!(app.reconnect_deadline.is_none());
    assert_eq!(
        node.roster_requests.load(Ordering::SeqCst),
        requests_before_expiry + 1
    );

    server.abort();
}
