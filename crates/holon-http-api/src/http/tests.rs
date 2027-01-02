mod events_reconciliation;

use super::{
    auth_error_code, auth_required, authenticate_session, error_response, origin_guard_allows,
    projection_gate_error_response, router, session_credential, tailscale_serve, AppState,
    ProjectionGate, ProjectionGateError, STATE_BOOTSTRAP_WORK_ITEM_LIMIT,
};
use crate::{
    config::ControlAuthMode,
    host::RuntimeHost,
    observability::{completed_span, record_span, TraceAttributes, TraceContext, TraceSpanStatus},
    provider::StubProvider,
    runtime_db::RuntimeDbProtectionError,
    runtime_error::{RuntimeError, RuntimeErrorDomain},
    types::{
        AgentListEntry, AgentTreeProjection, AuthorityClass, ChildAgentWorkspaceMode,
        InvokeAgentRequest, InvokeAgentTarget,
    },
};
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, HeaderValue, Request, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use holon_server::add_retry_after_to_service_unavailable;
use std::{collections::BTreeMap, fs, path::Path, sync::Arc, time::Duration};
use tempfile::tempdir;
use tower::ServiceExt;

fn test_host() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempdir().unwrap();
    fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    (home, host)
}

#[tokio::test]
async fn curated_memory_get_missing_refs_are_not_server_errors() {
    let (_home, host) = control_token_test_host();
    host.ensure_default_agent_identity().unwrap();
    let app = router(AppState::for_tcp(host));
    for source_ref in [
        "agent_memory:Self",
        "agent_memory:missing",
        "agent_memory:self:body:part_999",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/memory/get")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"source_ref": source_ref}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{source_ref}");
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("MemorySearch"));
    }
}

#[tokio::test]
async fn status_default_reports_missing_default_agent() {
    let (_home, host) = test_host();
    let app = router(AppState::for_tcp(host));
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["code"], "not_found");
    assert_eq!(body["error"], "no default agent configured");
}

#[test]
fn origin_guard_is_disabled_by_default_for_cookie_writes() {
    let (_home, host) = test_host();
    let state = AppState::for_tcp(host);
    let request = |uri: &str, origin: Option<&str>| {
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::HOST, "holon.example:8443")
            .header(header::COOKIE, "holon_session=session");
        if let Some(origin) = origin {
            builder = builder.header(header::ORIGIN, origin);
        }
        builder.body(Body::empty()).unwrap()
    };

    assert!(origin_guard_allows(&request("/api/control/runtime/status", None), &state).unwrap());
    assert!(origin_guard_allows(
        &request(
            "/api/control/runtime/status",
            Some("https://attacker.example")
        ),
        &state
    )
    .unwrap());
    assert!(origin_guard_allows(
        &request("/apps/example", Some("https://holon.example")),
        &state
    )
    .unwrap());
    assert!(origin_guard_allows(
        &request(
            "/api/control/runtime/status",
            Some("https://holon.example:8443")
        ),
        &state
    )
    .unwrap());
    assert!(origin_guard_allows(
        &request(
            "/api/control/runtime/status",
            Some("http://holon.example:8443")
        ),
        &state
    )
    .unwrap());

    let same_origin_fetch = Request::builder()
        .method("POST")
        .uri("/api/control/runtime/status")
        .header(header::HOST, "holon.example:8443")
        .header(header::COOKIE, "holon_session=session")
        .header("sec-fetch-site", "same-origin")
        .body(Body::empty())
        .unwrap();
    assert!(origin_guard_allows(&same_origin_fetch, &state).unwrap());

    let same_origin_referer = Request::builder()
        .method("POST")
        .uri("/api/control/runtime/status")
        .header(header::HOST, "holon.example:8443")
        .header(header::COOKIE, "holon_session=session")
        .header(header::REFERER, "http://holon.example:8443/settings")
        .body(Body::empty())
        .unwrap();
    assert!(origin_guard_allows(&same_origin_referer, &state).unwrap());

    let browser_exchange_without_source = Request::builder()
        .method("POST")
        .uri("/api/auth/session/exchange")
        .header(header::AUTHORIZATION, "Bearer browser-credential")
        .body(Body::empty())
        .unwrap();
    assert!(origin_guard_allows(&browser_exchange_without_source, &state).unwrap());
}

#[test]
fn origin_guard_accepts_configured_origins_and_native_bearer_requests() {
    let home = tempdir().unwrap();
    fs::write(
        home.path().join("config.json"),
        r#"{
                "api": {
                    "csrf": {
                        "trusted_origins": ["https://admin.example:8443"]
                    }
                },
                "model": {"default": "openai/gpt-5.4"}
            }"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let state = AppState::for_tcp(host);

    let trusted_origin = Request::builder()
        .method("POST")
        .uri("/api/control/runtime/status")
        .header(header::HOST, "holon.example:7878")
        .header(header::COOKIE, "holon_session=session")
        .header(header::ORIGIN, "https://admin.example:8443")
        .body(Body::empty())
        .unwrap();
    assert!(origin_guard_allows(&trusted_origin, &state).unwrap());

    let untrusted_origin = Request::builder()
        .method("POST")
        .uri("/api/control/runtime/status")
        .header(header::HOST, "holon.example:7878")
        .header(header::COOKIE, "holon_session=session")
        .header(header::ORIGIN, "https://attacker.example")
        .body(Body::empty())
        .unwrap();
    assert!(!origin_guard_allows(&untrusted_origin, &state).unwrap());

    let browser_exchange_without_source = Request::builder()
        .method("POST")
        .uri("/api/auth/session/exchange")
        .header(header::AUTHORIZATION, "Bearer browser-credential")
        .body(Body::empty())
        .unwrap();
    assert!(!origin_guard_allows(&browser_exchange_without_source, &state).unwrap());

    let native_exchange = Request::builder()
        .method("POST")
        .uri("/api/auth/session/exchange/native")
        .header(header::AUTHORIZATION, "Bearer native-credential")
        .body(Body::empty())
        .unwrap();
    assert!(origin_guard_allows(&native_exchange, &state).unwrap());

    let bearer_write = Request::builder()
        .method("POST")
        .uri("/api/control/runtime/status")
        .header(header::AUTHORIZATION, "Bearer session-credential")
        .body(Body::empty())
        .unwrap();
    assert!(origin_guard_allows(&bearer_write, &state).unwrap());

    let (_home, host) = control_token_test_host_with_origin_guard();
    let state = AppState::for_tcp(host);
    let valid_bearer_with_cookie = Request::builder()
        .method("POST")
        .uri("/api/control/runtime/status")
        .header(header::AUTHORIZATION, "Bearer secret")
        .header(header::COOKIE, "holon_session=session")
        .body(Body::empty())
        .unwrap();
    assert!(origin_guard_allows(&valid_bearer_with_cookie, &state).unwrap());

    let invalid_bearer_with_cookie = Request::builder()
        .method("POST")
        .uri("/api/control/runtime/status")
        .header(header::AUTHORIZATION, "Bearer invalid")
        .header(header::COOKIE, "holon_session=session")
        .body(Body::empty())
        .unwrap();
    assert!(!origin_guard_allows(&invalid_bearer_with_cookie, &state).unwrap());
}

#[tokio::test]
async fn pairing_ticket_exchanges_once_for_a_session_cookie() {
    let (_home, host) = control_token_test_host();
    let app = router(AppState::for_tcp(host));
    let issue = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/pairing/issue")
                .header(header::AUTHORIZATION, "Bearer secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(issue.status(), StatusCode::OK);
    let body = to_bytes(issue.into_body(), 4096).await.unwrap();
    let ticket = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    for expected in [StatusCode::OK, StatusCode::UNAUTHORIZED] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/pairing/redeem")
                    .header(header::HOST, "localhost")
                    .header(header::ORIGIN, "http://localhost")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"ticket": ticket}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            assert!(response.headers().contains_key(header::SET_COOKIE));
        }
    }
}

#[tokio::test]
async fn native_auth_endpoints_do_not_set_browser_cookies() {
    let (_home, host) = control_token_test_host();
    let app = router(AppState::for_tcp(host));

    let exchange = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/session/exchange/native")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"credential": "secret"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(exchange.status(), StatusCode::OK);
    assert!(!exchange.headers().contains_key(header::SET_COOKIE));

    let issue = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/pairing/issue")
                .header(header::AUTHORIZATION, "Bearer secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(issue.status(), StatusCode::OK);
    let body = to_bytes(issue.into_body(), 4096).await.unwrap();
    let ticket = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();

    let redeem = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/pairing/redeem/native")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"ticket": ticket}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(redeem.status(), StatusCode::OK);
    assert!(!redeem.headers().contains_key(header::SET_COOKIE));
}

#[tokio::test]
async fn pairing_ticket_exchanges_across_tcp_and_unix_listeners_once() {
    let (_home, host) = control_token_test_host();
    let tcp_state = AppState::for_tcp(host.clone());
    let tcp = router(tcp_state.clone());
    let unix = router(AppState::for_unix(host).share_listener_state_from(&tcp_state));
    let issue = unix
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/pairing/issue")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(issue.status(), StatusCode::OK);
    let body = to_bytes(issue.into_body(), 4096).await.unwrap();
    let ticket = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    for expected in [StatusCode::OK, StatusCode::UNAUTHORIZED] {
        let response = tcp
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/pairing/redeem")
                    .header(header::HOST, "localhost")
                    .header(header::ORIGIN, "http://localhost")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"ticket": ticket}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}

#[test]
fn tailscale_changes_serialize_inspection_command_and_save() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct ServeRunner {
        serving: AtomicBool,
        active: AtomicUsize,
        overlap: AtomicBool,
    }

    impl tailscale_serve::Runner for ServeRunner {
        fn run(&self, args: &[&str]) -> anyhow::Result<serde_json::Value> {
            if args == ["status", "--json"] {
                return Ok(serde_json::json!({
                    "BackendState": "Running",
                    "Self": {"DNSName": "host.example.ts.net."}
                }));
            }
            let handlers = if self.serving.load(Ordering::SeqCst) {
                serde_json::json!({"/": {"Proxy": "http://127.0.0.1:7878"}})
            } else {
                serde_json::json!({})
            };
            Ok(serde_json::json!({"Web": {"host.example.ts.net:443": {"Handlers": handlers}}}))
        }

        fn command(&self, args: &[&str]) -> anyhow::Result<()> {
            if self.active.fetch_add(1, Ordering::SeqCst) != 0 {
                self.overlap.store(true, Ordering::SeqCst);
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
            self.serving
                .store(args.last() != Some(&"off"), Ordering::SeqCst);
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let (_home, host) = control_token_test_host();
    let state = AppState::for_tcp(host)
        .with_http_listener_addresses("127.0.0.1:7878".parse().unwrap(), None);
    let runner = ServeRunner {
        serving: AtomicBool::new(false),
        active: AtomicUsize::new(0),
        overlap: AtomicBool::new(false),
    };
    std::thread::scope(|scope| {
        scope.spawn(|| tailscale_serve::change(&state, &runner, true).unwrap());
        scope.spawn(|| tailscale_serve::change(&state, &runner, false).unwrap());
    });
    assert!(!runner.overlap.load(Ordering::SeqCst));
    let stored =
        crate::config::load_persisted_config_at(&state.host.config().config_file_path).unwrap();
    assert_eq!(
        stored.tailscale_serve_desired_enabled,
        Some(runner.serving.load(Ordering::SeqCst))
    );
}

#[tokio::test]
async fn pairing_issue_requires_control_admission() {
    let (_home, host) = control_token_test_host();
    let app = router(AppState::for_tcp(host));
    for (authorization, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("Bearer wrong"), StatusCode::UNAUTHORIZED),
        (Some("Bearer secret"), StatusCode::OK),
    ] {
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/auth/pairing/issue");
        if let Some(authorization) = authorization {
            request = request.header(header::AUTHORIZATION, authorization);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    let (_home, host) = test_host();
    let response = router(AppState::for_tcp(host))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/pairing/issue")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pairing_redeem_rejects_oidc_mode() {
    let (home, _) = test_host();
    let mut config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    config.auth.mode = crate::authentication::AuthenticationMode::Oidc;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let response = router(AppState::for_tcp(host.clone()))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/pairing/redeem")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"ticket": "0".repeat(64)}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = router(AppState::for_tcp(host.clone()))
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/auth/oidc/native/start")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::UNAUTHORIZED);

    let response = router(AppState::for_tcp(host))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/session/exchange/native")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"credential": ""}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn json_rejections_use_machine_error_envelope() {
    let (_home, host) = test_host();
    let app = router(AppState::for_tcp(host));
    let cases = [
        (
            "{",
            Some("application/json"),
            StatusCode::BAD_REQUEST,
            "invalid_json",
        ),
        (
            r#"{"credential":7}"#,
            Some("application/json"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_json",
        ),
        (
            r#"{"credential":"value"}"#,
            None,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "missing_json_content_type",
        ),
    ];

    for (body, content_type, expected_status, expected_code) in cases {
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/auth/session/exchange")
            .header(header::HOST, "localhost")
            .header(header::ORIGIN, "http://localhost");
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected_status);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(body["code"], expected_code);
    }
}

pub(super) async fn invoke_new_subagent(
    runtime: &crate::runtime::RuntimeHandle,
    message: String,
    authority_class: AuthorityClass,
    template: Option<String>,
    model_request: Option<crate::types::AgentModelRequest>,
) -> anyhow::Result<crate::types::AgentInvocationReceipt> {
    let model_resolution = runtime
        .resolve_agent_model_request("InvokeAgent", model_request)
        .await?;
    runtime
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(model_resolution),
            },
            message,
            authority_class,
        })
        .await
}

fn oidc_test_host() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempdir().unwrap();
    fs::write(
        home.path().join("config.json"),
        r#"{
                "auth": {
                    "mode": "oidc",
                    "oidc": {
                        "issuer_url": "https://issuer.example",
                        "client_id": "holon-test",
                        "redirect_uri": "https://holon.example/api/auth/oidc/callback"
                    }
                },
                "model": {"default": "openai/gpt-5.4"}
            }"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    (home, host)
}

pub(super) fn control_token_test_host() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempdir().unwrap();
    fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    config.control_token = Some("secret".into());
    config.control_auth_mode = ControlAuthMode::Required;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    (home, host)
}

#[tokio::test]
async fn workspace_repair_requires_control_and_does_not_attach() {
    use holon_client::wire::{WorkspaceRepairResponse, WorkspaceRepairStatus};

    let (home, host) = control_token_test_host();
    let id = "workspace-repair-test";
    host.create_named_agent(id, None).await.unwrap();
    let path = home.path().join("repo");
    let current = host.ensure_workspace_entry(path.clone()).unwrap();
    let db = host.runtime_db().clone();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE workspace_entries SET workspace_id = 'legacy-test-id',
                    payload_json = json_set(payload_json, '$.workspace_id', 'legacy-test-id')
                 WHERE workspace_id = ?1",
            [&current.workspace_id],
        )?;
        Ok(())
    })
    .unwrap();
    let agent_rows = || {
        db.connection()
            .unwrap()
            .query_row(
                "SELECT (SELECT payload_json FROM agent_states WHERE agent_id = ?1)",
                [id],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap()
    };
    let snapshot = agent_rows();
    let app = router(AppState::for_tcp(host));
    let request = |uri: &str, authorized: bool, path: &std::path::Path| {
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if authorized {
            builder = builder.header(header::AUTHORIZATION, "Bearer secret");
        }
        builder
            .body(Body::from(serde_json::json!({ "path": path }).to_string()))
            .unwrap()
    };
    let repair = "/api/control/workspaces/repair";
    let attach = format!("/api/control/agents/{id}/workspace/attach");
    let rejected = app
        .clone()
        .oneshot(request(repair, false, &path))
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
    let relative = app
        .clone()
        .oneshot(request(repair, true, std::path::Path::new(".")))
        .await
        .unwrap();
    assert_eq!(relative.status(), StatusCode::BAD_REQUEST);
    let legacy_attach = app
        .clone()
        .oneshot(request(&attach, true, &path))
        .await
        .unwrap();
    assert!(!legacy_attach.status().is_success());
    let error = to_bytes(legacy_attach.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&error).contains("holon workspace repair"));

    for (expected, changed) in [
        (WorkspaceRepairStatus::Repaired, 1),
        (WorkspaceRepairStatus::Unchanged, 0),
    ] {
        let response = app
            .clone()
            .oneshot(request(repair, true, &path))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let receipt: WorkspaceRepairResponse =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(receipt.status, expected);
        assert_eq!(receipt.changed_rows, changed);
        assert_eq!(agent_rows(), snapshot);
    }
    let attached = app.oneshot(request(&attach, true, &path)).await.unwrap();
    assert_eq!(attached.status(), StatusCode::OK);
}

#[tokio::test]
async fn queue_disposition_routes_require_operator_control() {
    let (_home, host) = control_token_test_host();
    let id = "queue-disposition-test";
    host.create_named_agent(id, None).await.unwrap();
    let app = router(AppState::for_tcp(host));
    for target in [id, "missing-agent"] {
        let list = format!("/api/control/agents/{target}/queue/dispositions");
        let ack = format!("/api/control/agents/{target}/queue/dead-letters/missing/ack");
        let request = |uri: &str, body: Option<&str>, authorized: bool| {
            let mut builder = Request::builder().uri(uri);
            if authorized {
                builder = builder.header(header::AUTHORIZATION, "Bearer secret");
            }
            if body.is_some() {
                builder = builder
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json");
            }
            builder
                .body(Body::from(body.unwrap_or("").to_owned()))
                .unwrap()
        };
        const ACK: &str = r#"{"identity_incarnation":1}"#;
        for req in [request(&list, None, false), request(&ack, Some(ACK), false)] {
            let response = app.clone().oneshot(req).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let response = app
            .clone()
            .oneshot(request(&list, None, true))
            .await
            .unwrap();
        if target == id {
            assert_eq!(response.status(), StatusCode::OK);
            let page: holon_client::wire::QueueDispositionsPage =
                serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            assert_eq!(page.agent_id, id);
            assert!(page.entries.is_empty());
            assert_eq!(page.counts, Default::default());
        } else {
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
        let response = app
            .clone()
            .oneshot(request(&ack, Some(ACK), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

pub(super) fn control_token_test_host_with_origin_guard() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempdir().unwrap();
    fs::write(
        home.path().join("config.json"),
        r#"{
                "api": {
                    "csrf": {
                        "trusted_origins": ["https://admin.example:8443"]
                    }
                },
                "model": {"default": "openai/gpt-5.4"}
            }"#,
    )
    .unwrap();
    let mut config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    config.control_token = Some("secret".into());
    config.control_auth_mode = ControlAuthMode::Required;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    (home, host)
}

#[test]
fn tailscale_serve_checks_tcp_auth_even_for_unix_control_requests() {
    let (_home, host) = control_token_test_host();
    let state = AppState::for_unix(host);
    assert!(!state.require_control_token);
    assert!(tailscale_serve::serve_authentication_available(&state));
}

#[tokio::test]
async fn runtime_trace_queries_require_control_auth_and_return_recent_trace() {
    let (_home, host) = control_token_test_host();
    let app = router(AppState::for_tcp(host));
    let context = TraceContext::new_root(true);
    let message_id = format!("message-{}", uuid::Uuid::new_v4());
    let started_at = chrono::Utc::now();
    record_span(
        &context,
        completed_span(
            "turn",
            &context,
            None,
            started_at,
            TraceSpanStatus::Ok,
            TraceAttributes {
                message_id: Some(message_id.clone()),
                ..Default::default()
            },
        ),
    );

    let unauthorized = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/control/runtime/traces")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let authorized = |uri: &str| {
        Request::builder()
            .method("GET")
            .uri(uri)
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::empty())
            .unwrap()
    };
    let list_response = app
        .clone()
        .oneshot(authorized("/api/control/runtime/traces"))
        .await
        .unwrap();
    assert_eq!(list_response.status(), StatusCode::OK);
    let list: serde_json::Value = serde_json::from_slice(
        &to_bytes(list_response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .any(|trace| trace["trace_id"].as_str() == Some(context.trace_id.as_str())));

    let trace_response = app
        .clone()
        .oneshot(authorized(&format!(
            "/api/control/runtime/traces/{}",
            context.trace_id
        )))
        .await
        .unwrap();
    assert_eq!(trace_response.status(), StatusCode::OK);
    let trace: serde_json::Value = serde_json::from_slice(
        &to_bytes(trace_response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(trace["trace_id"], context.trace_id);
    assert_eq!(trace["spans"][0]["attributes"]["message_id"], message_id);

    let search_response = app
        .oneshot(authorized(&format!(
            "/api/control/runtime/traces/search?query={message_id}"
        )))
        .await
        .unwrap();
    assert_eq!(search_response.status(), StatusCode::OK);
    let search: serde_json::Value = serde_json::from_slice(
        &to_bytes(search_response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(search
        .as_array()
        .unwrap()
        .iter()
        .any(|trace| trace["trace_id"].as_str() == Some(context.trace_id.as_str())));
}

#[test]
fn session_credential_extracts_valid_and_rejects_invalid_headers() {
    for (case, header_name, value, expected) in [
        (
            "bearer",
            header::AUTHORIZATION,
            "Bearer session-secret",
            Some("session-secret"),
        ),
        (
            "session_cookie",
            header::COOKIE,
            "theme=dark; holon_session=cookie-secret",
            Some("cookie-secret"),
        ),
        ("empty_bearer", header::AUTHORIZATION, "Bearer ", None),
        (
            "basic_auth",
            header::AUTHORIZATION,
            "Basic session-secret",
            None,
        ),
        (
            "empty_session_cookie",
            header::COOKIE,
            "holon_session=; theme=dark",
            None,
        ),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header_name, HeaderValue::from_static(value));
        assert_eq!(
            session_credential(&headers).as_deref(),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn auth_error_codes_and_response_preserve_stable_code_and_reason() {
    for (case, message, expected_code) in [
        (
            "invalid_or_expired",
            "invalid or expired session",
            "session_invalid_or_expired",
        ),
        (
            "expired_or_revoked",
            "session is expired or revoked",
            "session_expired_or_revoked",
        ),
        (
            "user_disabled",
            "session user is disabled",
            "session_user_disabled",
        ),
        (
            "fallback_control_token",
            "invalid control token",
            "auth_required",
        ),
    ] {
        assert_eq!(auth_error_code(message), expected_code, "case={case}");
    }
    let (status, Json(body)) = auth_required("invalid or expired session");
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "auth_required");
    assert_eq!(
        body["context"]["auth_reason_code"],
        "session_invalid_or_expired"
    );
}

pub(super) fn oidc_test_host_with_session() -> (tempfile::TempDir, RuntimeHost, String) {
    let (home, host) = oidc_test_host();
    let now = chrono::Utc::now();
    let authentication = host.runtime_db().authentication();
    authentication
        .upsert_user(&crate::authentication::AuthUserRecord {
            user_id: "user-1".to_string(),
            issuer: "https://issuer.example".to_string(),
            subject: "subject-1".to_string(),
            display_name: None,
            email: None,
            created_at: now,
            updated_at: now,
            disabled_at: None,
        })
        .unwrap();
    let session_secret = "cookie-session-secret".to_string();
    authentication
        .create_session(&crate::authentication::AuthSessionRecord {
            session_digest: crate::authentication::digest_secret(&session_secret),
            user_id: "user-1".to_string(),
            auth_method: "oidc".to_string(),
            created_at: now,
            expires_at: None,
            last_seen_at: now,
            revoked_at: None,
        })
        .unwrap();
    (home, host, session_secret)
}

#[test]
fn authenticate_session_prefers_bearer_falls_back_to_cookie_and_rejects_stale() {
    let (_home, host, session_secret) = oidc_test_host_with_session();
    let app = AppState::for_tcp(host);
    let valid_bearer = format!("Bearer {session_secret}");
    let valid_cookie = format!("theme=dark; holon_session={session_secret}");

    for (case, auth, cookie, expected_user) in [
        (
            "valid_bearer",
            Some(valid_bearer.as_str()),
            None,
            Some("user-1"),
        ),
        (
            "stale_bearer_falls_back_to_valid_cookie",
            Some("Bearer stale-static-token"),
            Some(valid_cookie.as_str()),
            Some("user-1"),
        ),
        (
            "stale_bearer_only",
            Some("Bearer stale-static-token"),
            None,
            None,
        ),
        (
            "stale_bearer_and_wrong_cookie",
            Some("Bearer stale-static-token"),
            Some("holon_session=wrong-cookie"),
            None,
        ),
        ("missing_credentials", None, None, None),
    ] {
        let mut headers = HeaderMap::new();
        if let Some(auth) = auth {
            headers.insert(header::AUTHORIZATION, HeaderValue::from_str(auth).unwrap());
        }
        if let Some(cookie) = cookie {
            headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
        }
        match expected_user {
            Some(user_id) => {
                let session = authenticate_session(&headers, &app)
                    .unwrap_or_else(|err| panic!("case={case}: expected ok, got {err:?}"));
                assert_eq!(session.user_id, user_id, "case={case}");
            }
            None => {
                authenticate_session(&headers, &app)
                    .expect_err(&format!("case={case}: expected auth rejection"));
            }
        }
    }
}

#[tokio::test]
async fn get_search_serves_web_app_instead_of_api_method_not_allowed() {
    let (_home, host) = test_host();
    let web_dist = tempdir().unwrap();
    fs::write(web_dist.path().join("index.html"), "<html>holon ui</html>").unwrap();
    let app = router(AppState::for_tcp(host).with_web_dist(Some(web_dist.path().to_path_buf())));
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/search")
                .header(header::ACCEPT, "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], b"<html>holon ui</html>");
}

#[tokio::test]
async fn oidc_callback_state_mismatch_is_bad_request_not_server_error() {
    let (_home, host) = oidc_test_host();
    let app = router(AppState::for_tcp(host));
    // Exact reproduction from the issue: a callback without the state
    // cookie is a client-caused rejection, not a server fault.
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/auth/oidc/callback?code=forged&state=forged-state-xyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["code"], "bad_request");
    assert!(body["error"].as_str().unwrap().contains("does not match"));
}

#[tokio::test]
async fn oidc_routes_require_session_and_web_redirects_to_login() {
    let (_home, host) = oidc_test_host();
    let app = router(AppState::for_tcp(host));

    for uri in [
        "/api/status",
        "/api/briefs",
        "/api/state",
        "/api/transcript",
        "/api/worktree-summary",
    ] {
        let api_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(api_response.status(), StatusCode::UNAUTHORIZED, "{uri}");
        let body: serde_json::Value = serde_json::from_slice(
            &to_bytes(api_response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["code"], "auth_required", "{uri}");
    }

    let web_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/")
                .header(header::ACCEPT, "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(web_response.status(), StatusCode::FOUND);
    assert_eq!(web_response.headers()[header::LOCATION], "/login");

    let login_response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/login")
                .header(header::ACCEPT, "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_response.status(), StatusCode::OK);
}

#[tokio::test]
async fn projection_capacity_response_is_retryable_with_retry_after() {
    let response = projection_gate_error_response("/agents/list", ProjectionGateError::Rejected);

    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[header::RETRY_AFTER], "1");
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["code"], "projection_busy");
    assert_eq!(body["retryable"], true);
}

#[tokio::test]
async fn listener_projection_owner_drains_real_worker_before_shutdown() {
    use std::future::Future;

    let (_home, host) = test_host();
    let tcp = AppState::for_tcp(host.clone());
    let unix = AppState::for_unix(host).share_listener_state_from(&tcp);
    assert!(Arc::ptr_eq(&tcp.projection_gate, &unix.projection_gate));
    let (started_tx, started) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let gate = tcp.projection_gate.clone();
    let caller = tokio::spawn(async move {
        gate.preflight(
            tokio::time::Instant::now() + Duration::from_secs(30),
            move |_| {
                started_tx.send(()).unwrap();
                released.blocking_recv().unwrap();
                Ok(())
            },
        )
        .await
    });
    started.await.unwrap();
    let mut drain = Box::pin(unix.close_projection_reads());
    std::future::poll_fn(|cx| {
        assert!(drain.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    // Shared close stops admission, but the actual worker still blocks drain.
    for state in [tcp.clone(), unix.clone()] {
        let response = router(state)
            .oneshot(
                Request::builder()
                    .uri("/api/agents/list")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    }
    release.send(()).unwrap();
    drain.await;
    assert!(caller.await.unwrap().is_err());
    tcp.close_projection_reads().await;
}

#[tokio::test]
async fn operator_acp_interaction_routes_keep_empty_and_unknown_contracts() {
    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    let agent_id = runtime.instance_agent_id();
    let path = format!("/api/control/agents/{agent_id}/acp-interactions");
    let app = router(AppState::for_unix(host.clone()));

    let list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(path.as_str())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let wire: serde_json::Value =
        serde_json::from_slice(&to_bytes(list.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({"agent_id": agent_id, "interactions": []})
    );

    let missing = app
        .oneshot(
            Request::post(format!("{path}/not-pending"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"action":"decline"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let wire: serde_json::Value =
        serde_json::from_slice(&to_bytes(missing.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(wire["error"], "no pending ACP interaction `not-pending`");
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn operator_state_route_serializes_owned_projection_without_changing_the_wire() {
    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    let timer = runtime
        .schedule_timer(3_600_000, None, Some("State wire".into()))
        .await
        .unwrap();
    let id = runtime.instance_agent_id();
    let app = router(AppState::for_unix(host.clone()));
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/agents/{id}/state"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(wire["agent"]["agent"]["id"], id);
    assert!(wire["tasks"].is_array() && wire["waits"].is_array());
    assert_eq!(wire["timers"][0]["id"], timer.id);
    assert!(wire["agent"].get("active_children").is_none());
    assert!(wire.get("material").is_none());
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn operator_state_route_observes_loaded_commit_but_keeps_cold_reconciliation_strict() {
    use crate::runtime::mutation_owner::{MutationOwnerError, MutationReservation};
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
    };

    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    runtime.await_initial_resources_for_test().await;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let parent_id = runtime.instance_agent_id();
    let child = AgentIdentityRecord::new(
        "cold-state-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_owned()),
        None,
    );
    host.append_agent_identity(&child).unwrap();
    let mut state = AppState::for_unix(host.clone());
    // Expire fresh entries immediately while exercising a previously built projection.
    state.projection_gate = Arc::new(ProjectionGate::new(4, Duration::ZERO));
    let app = router(state);
    let get_state = |agent_id: &str| {
        app.clone().oneshot(
            Request::builder()
                .uri(format!("/api/agents/{agent_id}/state"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    for agent_id in [parent_id, child.agent_id.as_str()] {
        assert_eq!(
            get_state(agent_id).await.unwrap().status(),
            StatusCode::OK,
            "{agent_id}"
        );
    }

    for (agent_id, incarnation, requested_ids) in [
        (parent_id, runtime.instance_incarnation(), vec![parent_id]),
        (
            child.agent_id.as_str(),
            child.incarnation,
            vec![child.agent_id.as_str(), parent_id],
        ),
    ] {
        let owner =
            crate::runtime::http_test_support::host_mutation_owner(&host, agent_id, incarnation)
                .unwrap();
        let mut reservation = owner.reserve().await.unwrap();
        let key = reservation.begin("private-recovery-ticket".into()).unwrap();
        for requested_id in requested_ids {
            let response = get_state(requested_id).await.unwrap();
            let status = response.status();
            let observes_pending_owner = requested_id == agent_id;
            let committing_loaded_owner = observes_pending_owner && requested_id == parent_id;
            let rejects_pending_owner = observes_pending_owner && !committing_loaded_owner;
            if rejects_pending_owner {
                assert!(!response.headers().contains_key("x-holon-projection-stale"));
                let diagnostic = response
                    .extensions()
                    .get::<holon_server::error::HttpServerErrorMetadata>()
                    .unwrap();
                assert_eq!(diagnostic.stage, "cold");
                assert_eq!(diagnostic.category, Some("reconciliation"));
                assert_eq!(diagnostic.reason_code, "agent_reconciliation_pending");
            }
            assert_eq!(
                response.headers().contains_key(header::RETRY_AFTER),
                rejects_pending_owner
            );
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            if rejects_pending_owner {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
                assert_eq!(body["code"], "agent_reconciliation_pending", "{body}");
                assert_eq!(body["retryable"], true);
            } else {
                assert_eq!(status, StatusCode::OK, "{body}");
                assert!(body["agent"].get("active_children").is_none());
                if committing_loaded_owner {
                    assert_eq!(body["observation"]["status"], "committing", "{body}");
                }
            }
            assert!(!body.to_string().contains("private-recovery-ticket"));
            assert!(matches!(
                owner.capture(),
                Err(MutationOwnerError::NeedsReconcile(pending)) if pending == key
            ));
        }
        MutationReservation::definitely_not_committed_all(std::slice::from_mut(&mut reservation))
            .unwrap();
        drop(reservation);
        let recovered = get_state(agent_id).await.unwrap();
        assert_eq!(recovered.status(), StatusCode::OK);
        assert!(recovered
            .extensions()
            .get::<holon_server::error::HttpServerErrorMetadata>()
            .is_none());
        assert!(!recovered.headers().contains_key("x-holon-projection-stale"));
    }
    assert!(host.try_get_loaded_runtime(&child.agent_id).await.is_none());
    drop(run_loop);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn operator_state_route_ignores_child_reconciliation_for_loaded_and_cold_agents() {
    use crate::runtime::mutation_owner::{MutationOwnerError, MutationReservation};
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
    };

    for parent_loaded in [false, true] {
        for child_loaded in [false, true] {
            let (_home, host, runtime) =
                crate::runtime::http_test_support::host_backed_test_runtime().await;
            let parent_id = runtime.instance_agent_id().to_owned();
            let child = AgentIdentityRecord::new(
                "unobserved-state-child",
                AgentKind::Child,
                AgentVisibility::Private,
                AgentOwnership::ParentSupervised,
                AgentProfilePreset::PrivateChild,
                Some(parent_id.clone()),
                None,
            );
            host.append_agent_identity(&child).unwrap();
            if child_loaded {
                host.get_or_create_agent(&child.agent_id).await.unwrap();
            }
            if !parent_loaded {
                host.unload_runtime(&parent_id).await;
            }
            let owner = crate::runtime::http_test_support::host_mutation_owner(
                &host,
                &child.agent_id,
                child.incarnation,
            )
            .unwrap();
            let mut reservation = owner.reserve().await.unwrap();
            let key = reservation
                .begin("unobserved-child-recovery".into())
                .unwrap();
            let response = router(AppState::for_unix(host.clone()))
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/agents/{parent_id}/state"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body["agent"].get("active_children").is_none());
            assert!(matches!(
                owner.capture(),
                Err(MutationOwnerError::NeedsReconcile(pending)) if pending == key
            ));
            assert_eq!(
                host.try_get_loaded_runtime(&parent_id).await.is_some(),
                parent_loaded
            );
            assert_eq!(
                host.try_get_loaded_runtime(&child.agent_id).await.is_some(),
                child_loaded
            );
            MutationReservation::definitely_not_committed_all(std::slice::from_mut(
                &mut reservation,
            ))
            .unwrap();
            drop(reservation);
            host.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn operator_state_route_preserves_large_inventory_with_default_material_limits() {
    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let mut objectives = BTreeMap::new();
    for index in 0..200 {
        let objective = format!("HTTP benchmark work item {index}");
        let item = runtime
            .create_work_item(objective.clone(), None, None, Vec::new())
            .await
            .unwrap();
        objectives.insert(item.id, objective);
    }
    let projection = runtime
        .operator_state_read_projection(40, 50)
        .await
        .unwrap();
    assert_eq!(
        projection.agent.work_queue.items.len(),
        STATE_BOOTSTRAP_WORK_ITEM_LIMIT
    );
    assert_eq!(projection.active_work_item_count, 200);
    drop(projection);

    let id = runtime.instance_agent_id();
    for _ in 0..3 {
        // A new gate reproduces a miss without waiting for a cache timeout.
        let app = router(AppState::for_unix(host.clone()));
        let mut prior = None;
        for _ in 0..2 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/agents/{id}/state"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(
                status,
                StatusCode::OK,
                "{}",
                String::from_utf8_lossy(&bytes)
            );
            let wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(wire["agent"]["agent"]["id"], id);
            let items = wire["work_items"].as_array().unwrap();
            assert_eq!(items.len(), STATE_BOOTSTRAP_WORK_ITEM_LIMIT);
            assert_eq!(wire["active_work_item_count"], 200);
            let mut seen = std::collections::BTreeSet::new();
            for item in items {
                let item_id = item["id"].as_str().unwrap();
                assert!(seen.insert(item_id));
                assert_eq!(item["objective"], objectives[item_id]);
            }
            assert!(wire.get("material").is_none());
            if let Some(prior) = prior {
                assert_eq!(
                    bytes, prior,
                    "a fresh State wire must survive the cache hit"
                );
            }
            prior = Some(bytes);
        }
    }
    drop(run_loop);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn projection_routes_authorize_before_checking_capacity() {
    let (_home, host) = test_host();
    let mut state = AppState::for_tcp(host);
    state.require_control_token = true;
    state.projection_gate = Arc::new(ProjectionGate::new(0, Duration::from_millis(250)));
    let app = router(state);

    for uri in ["/api/agents/list", "/api/agents/default/state"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
        assert!(
            !response.headers().contains_key(header::RETRY_AFTER),
            "{uri}"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["code"], "auth_required", "{uri}");
    }
}

const AUTHORIZED_READ_RETRY_LIMIT: usize = 20;
const AUTHORIZED_READ_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// Bounded retry for authorized runtime reads that can transiently observe
/// a retryable 503 while the projection reassembles. Only
/// `503 + retryable=true` is retried; anything else is returned as-is so
/// auth and assertion semantics never relax.
async fn authorized_read_with_bounded_retry<F, Fut>(label: &str, mut send: F) -> Response
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    for attempt in 0..AUTHORIZED_READ_RETRY_LIMIT {
        let response = send().await;
        let status = response.status();
        if status != StatusCode::SERVICE_UNAVAILABLE {
            return response;
        }
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let retryable = body.get("retryable").and_then(serde_json::Value::as_bool);
        if retryable != Some(true) {
            eprintln!(
                "{label}: giving up after attempt {}: status={status} code={} retryable={:?}",
                attempt + 1,
                body.get("code")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("<none>"),
                retryable
            );
            return Response::builder()
                .status(status)
                .body(Body::from(bytes))
                .unwrap();
        }
        if attempt + 1 < AUTHORIZED_READ_RETRY_LIMIT {
            tokio::time::sleep(AUTHORIZED_READ_RETRY_INTERVAL).await;
        }
    }
    panic!("{label}: retryable 503 persisted after {AUTHORIZED_READ_RETRY_LIMIT} attempts");
}

#[tokio::test]
async fn authorized_read_retry_helper_does_not_retry_success() {
    let mut calls = 0;
    let response = authorized_read_with_bounded_retry("gating", || {
        calls += 1;
        std::future::ready(
            Response::builder()
                .status(StatusCode::OK)
                .body(Body::empty())
                .unwrap(),
        )
    })
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(calls, 1);
}

#[tokio::test]
async fn authorized_read_retry_helper_retries_retryable_503_until_success() {
    let mut calls = 0;
    let body = serde_json::json!({"code": "projection_busy", "retryable": true});
    let response = authorized_read_with_bounded_retry("gating", || {
        calls += 1;
        let builder = Response::builder();
        let out = if calls < 3 {
            builder
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Body::from(body.to_string()))
                .unwrap()
        } else {
            builder.status(StatusCode::OK).body(Body::empty()).unwrap()
        };
        std::future::ready(out)
    })
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(calls, 3);
}

#[tokio::test]
async fn authorized_read_retry_helper_fails_fast_on_non_retryable_503() {
    let mut calls = 0;
    let body = serde_json::json!({"code": "typed_not_found", "retryable": false});
    let response = authorized_read_with_bounded_retry("gating", || {
        calls += 1;
        std::future::ready(
            Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    })
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(calls, 1);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["retryable"], false);
}

/// Bounded, content-aware retry for an authorized public roster read after
/// a private child has become visible through an authorized tree
/// projection: the roster projection can transiently answer 200 while it
/// still lists the child before its visibility marking is durably
/// published. Only `200 + roster still lists the excluded agent` is
/// retried; every other outcome is returned immediately, and an exhausted
/// retry budget returns the last observed response so the caller's original
/// roster assertion still decides the outcome.
async fn authorized_roster_read_excluding_agent<F, Fut>(
    label: &str,
    excluded_agent_id: &str,
    mut send: F,
) -> Response
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    for attempt in 0..AUTHORIZED_READ_RETRY_LIMIT {
        let response = send().await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let returned = Response::builder()
            .status(status)
            .body(Body::from(bytes.clone()))
            .unwrap();
        if status != StatusCode::OK {
            return returned;
        }
        let roster: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let still_listed = roster.as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["identity"]["agent_id"].as_str() == Some(excluded_agent_id))
        });
        if !still_listed {
            return returned;
        }
        if attempt + 1 == AUTHORIZED_READ_RETRY_LIMIT {
            eprintln!(
                "{label}: roster still lists {excluded_agent_id} after {} attempts",
                attempt + 1
            );
            return returned;
        }
        eprintln!(
            "{label}: roster still lists {excluded_agent_id} on attempt {}; retrying",
            attempt + 1
        );
        tokio::time::sleep(AUTHORIZED_READ_RETRY_INTERVAL).await;
    }
    unreachable!("bounded roster retry must return within {AUTHORIZED_READ_RETRY_LIMIT} attempts");
}

#[tokio::test]
async fn authorized_roster_retry_helper_does_not_retry_success() {
    let mut calls = 0;
    let roster = serde_json::json!([{"identity": {"agent_id": "public-agent"}}]);
    let response = authorized_roster_read_excluding_agent("roster retry", "excluded-agent", || {
        calls += 1;
        std::future::ready(
            Response::builder()
                .status(StatusCode::OK)
                .body(Body::from(roster.to_string()))
                .unwrap(),
        )
    })
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(calls, 1);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let returned: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(returned[0]["identity"]["agent_id"], "public-agent");
}

#[tokio::test(start_paused = true)]
async fn authorized_roster_retry_helper_returns_last_response_after_retry_limit() {
    let mut calls = 0;
    let roster = serde_json::json!([{"identity": {"agent_id": "excluded-agent"}}]);
    let response = authorized_roster_read_excluding_agent("roster retry", "excluded-agent", || {
        calls += 1;
        std::future::ready(
            Response::builder()
                .status(StatusCode::OK)
                .body(Body::from(roster.to_string()))
                .unwrap(),
        )
    })
    .await;
    assert_eq!(calls, AUTHORIZED_READ_RETRY_LIMIT);
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let returned: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(returned[0]["identity"]["agent_id"], "excluded-agent");
}

#[tokio::test]
async fn authorized_roster_retry_helper_returns_non_ok_without_retry() {
    let mut calls = 0;
    let body = serde_json::json!({"code": "projection_busy", "retryable": true});
    let response = authorized_roster_read_excluding_agent("roster retry", "excluded-agent", || {
        calls += 1;
        std::future::ready(
            Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    })
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(calls, 1);
}

#[tokio::test]
async fn operator_agent_tree_requires_auth_and_does_not_expand_public_roster() {
    let (_home, host) = control_token_test_host();
    let parent = host.default_runtime().await.unwrap();
    let spawned = invoke_new_subagent(
        &parent,
        "private tree navigation".into(),
        AuthorityClass::OperatorInstruction,
        None,
        None,
    )
    .await
    .unwrap();
    let child_agent_id = spawned.agent_id;
    let app = router(AppState::for_tcp(host));

    for uri in [
        format!("/api/control/agents/{child_agent_id}/detail"),
        "/api/control/agents/unknown-agent/detail".to_string(),
        format!("/api/agents/{child_agent_id}/events"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["code"], "auth_required");
    }

    let authorized = |uri: &str| {
        Request::builder()
            .method("GET")
            .uri(uri)
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::empty())
            .unwrap()
    };
    let detail_uri = format!("/api/control/agents/{child_agent_id}/detail");
    let detail_app = app.clone();
    let detail_response = authorized_read_with_bounded_retry("child detail", || {
        let app = detail_app.clone();
        let uri = detail_uri.clone();
        async move { app.oneshot(authorized(&uri)).await.unwrap() }
    })
    .await;
    assert_eq!(detail_response.status(), StatusCode::OK);

    let tree_app = app.clone();
    let tree_response = authorized_read_with_bounded_retry("agent tree", || {
        let app = tree_app.clone();
        async move {
            app.oneshot(authorized("/api/control/agents/tree"))
                .await
                .unwrap()
        }
    })
    .await;
    assert_eq!(tree_response.status(), StatusCode::OK);
    let tree: AgentTreeProjection = serde_json::from_slice(
        &to_bytes(tree_response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        tree.into_agent_entries()
            .iter()
            .filter(|entry| entry.identity.agent_id == child_agent_id)
            .count(),
        1
    );

    let roster_app = app.clone();
    let roster_response =
        authorized_roster_read_excluding_agent("public roster", &child_agent_id, || {
            let app = roster_app.clone();
            async move { app.oneshot(authorized("/api/agents/list")).await.unwrap() }
        })
        .await;
    assert_eq!(roster_response.status(), StatusCode::OK);
    let roster: Vec<AgentListEntry> = serde_json::from_slice(
        &to_bytes(roster_response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        roster
            .iter()
            .all(|entry| entry.identity.agent_id != child_agent_id),
        "operator tree visibility must not expand the public roster"
    );
}

#[tokio::test]
async fn oidc_event_reads_require_session_before_private_child_lookup() {
    let (_home, host, session_secret) = oidc_test_host_with_session();
    let parent = host.default_runtime().await.unwrap();
    let child_agent_id = invoke_new_subagent(
        &parent,
        "private event navigation".into(),
        AuthorityClass::OperatorInstruction,
        None,
        None,
    )
    .await
    .unwrap()
    .agent_id;
    let app = router(AppState::for_tcp(host));
    let uri = format!("/api/agents/{child_agent_id}/events");

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header(header::COOKIE, format!("holon_session={session_secret}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn runtime_errors_map_typed_and_unknown_to_compatible_http_envelopes() {
    let (status, axum::Json(body)) = error_response(
        RuntimeError::not_found("task_not_found", "task task_123 not found")
            .with_safe_context("task_id", "task_123")
            .into(),
    );
    assert_eq!(status, StatusCode::NOT_FOUND, "case=typed_not_found");
    assert_eq!(body["ok"], false, "case=typed_not_found");
    assert_eq!(
        body["error"], "task task_123 not found",
        "case=typed_not_found"
    );
    assert_eq!(body["code"], "task_not_found", "case=typed_not_found");
    assert_eq!(body["domain"], "not_found", "case=typed_not_found");
    assert_eq!(body["retryable"], false, "case=typed_not_found");
    assert_eq!(
        body["context"]["task_id"], "task_123",
        "case=typed_not_found"
    );
    assert!(body.get("hint").is_none(), "case=typed_not_found");
    assert_eq!(
        serde_json::from_value::<RuntimeErrorDomain>(body["domain"].clone()).unwrap(),
        RuntimeErrorDomain::NotFound,
        "case=typed_not_found"
    );

    let (status, axum::Json(body)) = error_response(anyhow::anyhow!("unexpected runtime failure"));
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "case=unknown_error"
    );
    assert_eq!(body["code"], "runtime_error", "case=unknown_error");
    assert_eq!(body["domain"], "unknown", "case=unknown_error");
    assert_eq!(body["retryable"], false, "case=unknown_error");
}

#[tokio::test]
async fn quarantined_runtime_db_maps_to_typed_503_with_retry_after() {
    let response = error_response(
        RuntimeDbProtectionError::new(Path::new("/tmp/runtime.sqlite"), "deleted-open sidecar")
            .into(),
    )
    .into_response();
    let response = add_retry_after_to_service_unavailable(response).await;

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "1");
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["code"], "runtime_db_quarantined");
    assert_eq!(body["domain"], "storage");
    assert_eq!(body["retryable"], false);
    assert_eq!(body["context"]["protection_state"], "quarantined");
}

#[test]
fn github_limits_project_safe_typed_sources_with_and_without_deadlines() {
    use holon_github::client::{AuthSource, RateLimit, RateLimitKind};

    for auth_source in [AuthSource::Anonymous, AuthSource::Gh] {
        for skill in [false, true] {
            let limit = RateLimit {
                upstream_status: 403,
                kind: RateLimitKind::Primary,
                retry_after_seconds: Some(17),
                reset_at: Some("2026-10-06T12:00:00Z".to_string()),
                auth_source,
            };
            let expected_hint = limit.recovery_hint();
            let error = anyhow::Error::new(limit)
                .context("untrusted upstream context: Bearer do-not-publish");
            let (status, axum::Json(body)) = if skill {
                super::skill_install_error_response(error)
            } else {
                error_response(error)
            };
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(body["ok"], false);
            assert_eq!(body["retryable"], true);
            assert_eq!(
                body["code"],
                if skill {
                    "remote_skill_rate_limited"
                } else {
                    "github_rate_limited"
                }
            );
            assert_eq!(body["upstream_status"], 403);
            assert_eq!(body["rate_limit_kind"], "primary");
            assert_eq!(body["retry_after_seconds"], 17);
            assert_eq!(body["reset_at"], "2026-10-06T12:00:00Z");
            assert_eq!(body["hint"], expected_hint);
            let serialized = body.to_string();
            assert!(!serialized.contains("do-not-publish"));
            for key in ["stdout", "stderr", "exit_status", "body"] {
                assert!(body.get(key).is_none(), "{key}");
            }
        }
    }

    let limit = RateLimit {
        upstream_status: 429,
        kind: RateLimitKind::Unknown,
        retry_after_seconds: None,
        reset_at: None,
        auth_source: AuthSource::Environment,
    };
    let (status, axum::Json(body)) = error_response(anyhow::Error::new(limit));
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "case=no_deadline");
    assert_eq!(body["upstream_status"], 429, "case=no_deadline");
    assert_eq!(body["auth_source"], "environment", "case=no_deadline");
    assert!(body.get("reset_at").is_none(), "case=no_deadline");
    assert!(
        body.get("retry_after_seconds").is_none(),
        "case=no_deadline"
    );
    assert!(
        !body["hint"].as_str().unwrap().contains("GITHUB_TOKEN"),
        "case=no_deadline"
    );
}

#[test]
fn archive_skill_failures_keep_compatibility_fields_and_recovery_policy() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
            "http://archive-user:archive-password@{}/api/callbacks/wake/callback-secret?token=query-secret#fragment-secret",
            listener.local_addr().unwrap()
        );
    drop(listener);
    let connection_error = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap()
        .get(url)
        .send()
        .unwrap_err();
    assert!(connection_error.is_connect());
    for (source, retryable) in [
        (anyhow::Error::new(connection_error), true),
        (
            anyhow::Error::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "temporary archive file access denied",
            )),
            false,
        ),
        (anyhow::anyhow!("archive path validation failed"), false),
    ] {
        let failed = crate::skills::RemoteSkillArchiveFetchFailed::new("owner/repo@skill", &source);
        let cause = failed.cause.clone();
        let hint = failed.recovery_hint();
        let error = source
            .context(failed)
            .context("template skill setup failed");
        let (status, axum::Json(body)) = super::skill_install_error_response(error);
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["code"], "remote_skill_install_failed");
        assert_eq!(body["package"], "owner/repo@skill");
        assert_eq!(body["exit_status"], serde_json::Value::Null);
        assert_eq!(body["stdout"], "");
        assert_eq!(body["stderr"], cause);
        assert_eq!(body["retryable"], retryable);
        assert_eq!(body["hint"], hint);
        assert!(body.get("recovery_hint").is_none());
        assert!(body["error"].as_str().unwrap().contains("owner/repo@skill"));
        assert!(body["error"].as_str().unwrap().contains(&cause));
        assert!(!body.to_string().contains("before process exit"));
        for secret in [
            "archive-user",
            "archive-password",
            "callback-secret",
            "query-secret",
            "fragment-secret",
        ] {
            assert!(!body.to_string().contains(secret), "{secret}: {body}");
        }
    }
}

#[test]
fn archive_skill_http_errors_do_not_expose_sensitive_source_text() {
    let source = anyhow::anyhow!(
            "archive validation failed: Authorization: Bearer do-not-publish\nAuthorization: Bearer second line"
        );
    let failed = crate::skills::RemoteSkillArchiveFetchFailed::new(
        "https://user:password@example.test/archive?token=private#fragment",
        &source,
    );
    let (status, axum::Json(body)) = super::skill_install_error_response(source.context(failed));
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["retryable"], false);
    let serialized = body.to_string();
    for secret in [
        "do-not-publish",
        "password",
        "token=private",
        "#fragment",
        "second line",
    ] {
        assert!(!serialized.contains(secret), "{secret}");
    }
    assert!(!body["stderr"].as_str().unwrap().contains('\n'));
}

#[test]
fn non_limit_skill_failures_keep_existing_status_and_codes() {
    for (upstream, status, code) in [
        (404, StatusCode::BAD_REQUEST, "remote_skill_not_found"),
        (403, StatusCode::BAD_GATEWAY, "remote_skill_install_failed"),
        (401, StatusCode::BAD_GATEWAY, "remote_skill_install_failed"),
    ] {
        let failed = crate::skills::RemoteSkillInstallFailed {
            package: "owner/repo".to_string(),
            status: Some(upstream),
            stdout: String::new(),
            stderr: "Forbidden".to_string(),
        };
        let (actual_status, axum::Json(body)) = super::skill_install_error_response(failed.into());
        assert_eq!(actual_status, status);
        assert_eq!(body["code"], code);
        assert_eq!(body["exit_status"], upstream);
    }
    let (status, axum::Json(body)) = super::skill_install_error_response(
        crate::skills::RemoteSkillInstallTimedOut {
            package: "owner/repo".to_string(),
            timeout_seconds: 120,
        }
        .into(),
    );
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(body["code"], "remote_skill_install_timeout");
}
