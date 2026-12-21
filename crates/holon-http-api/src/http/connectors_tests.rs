//! Control-plane tests for daemon-only connector management (#5140).

use super::*;
use crate::{
    config::{load_persisted_config_at, AppConfig, ControlAuthMode},
    host::RuntimeHost,
    provider::StubProvider,
};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use std::{fs, sync::Arc};
use tempfile::tempdir;
use tower::ServiceExt;

const DEFINITION_BODY: &str = r#"{"transport":"stdio","program":"printf","enabled":false}"#;

fn connector_test_state(
    home: &tempfile::TempDir,
    transport: fn(RuntimeHost) -> AppState,
    token: Option<&str>,
) -> AppState {
    fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.control_token = token.map(str::to_owned);
    config.control_auth_mode = ControlAuthMode::Auto;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    transport(host)
}

fn config_bytes(home: &tempfile::TempDir) -> Vec<u8> {
    fs::read(home.path().join("config.json")).unwrap()
}

async fn put_definition(
    app: &Router,
    connector_id: &str,
    token: Option<&str>,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method("PUT")
        .uri(format!("/api/control/connectors/{connector_id}"))
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

async fn request_json(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let response = app
        .clone()
        .oneshot(
            builder
                .body(Body::from(body.unwrap_or_default().to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

fn audit_events(state: &AppState, agent_id: Option<&str>) -> Vec<AuditEvent> {
    state
        .host
        .runtime_db()
        .audit_events()
        .recent(agent_id, 20)
        .unwrap()
}

fn assert_write_audit(events: &[AuditEvent], kind: &str, result: &str) -> AuditEvent {
    assert_eq!(events.len(), 2, "one intent and one correlated outcome");
    let intent = events.iter().find(|event| event.kind == kind).unwrap();
    let outcome = events
        .iter()
        .find(|event| event.kind == "connector_write_outcome")
        .unwrap();
    assert_eq!(intent.data["result"], "prepared");
    assert_eq!(outcome.data["prepared_event_id"], intent.id);
    assert_eq!(outcome.data["result"], result);
    assert!(outcome.event_seq > intent.event_seq);
    intent.clone()
}

fn drop_audit_events_table(state: &AppState) {
    let connection = rusqlite::Connection::open(state.host.config().runtime_db_path()).unwrap();
    connection
        .execute("DROP TABLE IF EXISTS audit_events", [])
        .unwrap();
}

#[tokio::test]
async fn shared_definition_write_uses_ordinary_loopback_admission() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_tcp, None);
    let app = router(state.clone());
    let before = config_bytes(&home);

    let (status, body) = put_definition(&app, "alpha", None, DEFINITION_BODY).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["connector_id"], "alpha");
    assert_ne!(config_bytes(&home), before);
    assert!(!audit_events(&state, None).is_empty());
}

#[tokio::test]
async fn shared_definition_write_rejects_invalid_token_and_accepts_valid_token() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_tcp, Some("secret"));
    let app = router(state.clone());

    let (status, _) = put_definition(&app, "alpha", Some("wrong"), DEFINITION_BODY).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(!load_persisted_config_at(&home.path().join("config.json"))
        .unwrap()
        .connectors
        .instances
        .contains_key("alpha"));

    let (status, body) = put_definition(&app, "alpha", Some("secret"), DEFINITION_BODY).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["connector_id"], "alpha");
    assert_eq!(body["enabled"], false);
    let stored = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(stored.connectors.instances.contains_key("alpha"));

    let intent = assert_write_audit(
        &audit_events(&state, None),
        "connector_definition_write",
        "applied",
    );
    assert_eq!(intent.data["connector_id"], "alpha");
    assert_eq!(intent.data["operation"], "add");
    assert_eq!(intent.data["source"], "");
    assert!(
        intent.data["program"].is_null() && intent.data["credential_profile"].is_null(),
        "audit must not record definition secrets"
    );
}

#[tokio::test]
async fn shared_definition_write_succeeds_on_unix_trusted_admission() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());

    let (status, _) = put_definition(&app, "alpha", None, DEFINITION_BODY).await;

    assert_eq!(status, StatusCode::OK);
    assert!(load_persisted_config_at(&home.path().join("config.json"))
        .unwrap()
        .connectors
        .instances
        .contains_key("alpha"));
    assert_write_audit(
        &audit_events(&state, None),
        "connector_definition_write",
        "applied",
    );
}

#[tokio::test]
async fn caller_declaration_changes_audit_but_not_the_outcome() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());
    put_definition(&app, "alpha", None, DEFINITION_BODY).await;

    let plain = Request::builder()
        .method("PUT")
        .uri("/api/control/agents/agent-a/connectors/alpha/binding")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"tools":["*"],"events":[]}"#.to_owned()))
        .unwrap();
    let response = app.clone().oneshot(plain).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let declared = Request::builder()
        .method("PUT")
        .uri("/api/control/agents/agent-b/connectors/alpha/binding")
        .header("content-type", "application/json")
        .header("x-holon-caller-agent-id", "agent-c")
        .body(Body::from(r#"{"tools":["tool-1"],"events":[]}"#.to_owned()))
        .unwrap();
    let response = app.clone().oneshot(declared).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let stored = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert_eq!(stored.connectors.access.as_deref().unwrap().len(), 2);

    let intent_a = assert_write_audit(
        &audit_events(&state, Some("agent-a")),
        "connector_binding_write",
        "applied",
    );
    assert_eq!(intent_a.data["source"], "");
    let intent_b = assert_write_audit(
        &audit_events(&state, Some("agent-b")),
        "connector_binding_write",
        "applied",
    );
    assert_eq!(intent_b.data["source"], "agent-c");
    assert_eq!(intent_b.data["tools"], serde_json::json!(["tool-1"]));
}

#[tokio::test]
async fn unbinding_one_agent_leaves_other_bindings_intact() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());
    put_definition(&app, "alpha", None, DEFINITION_BODY).await;
    for agent in ["agent-a", "agent-b"] {
        let (status, _) = request_json(
            &app,
            "PUT",
            &format!("/api/control/agents/{agent}/connectors/alpha/binding"),
            Some(r#"{"tools":["*"],"events":[]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    let (status, body) = request_json(
        &app,
        "DELETE",
        "/api/control/agents/agent-b/connectors/alpha/binding",
        Some(r#"{"tools":[],"events":[]}"#),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["unbound"], true);
    let stored = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    let access = stored.connectors.access.as_deref().unwrap();
    assert_eq!(access.len(), 1);
    assert_eq!(access[0].agent_id, "agent-a");
}

#[tokio::test]
async fn binding_audits_scopes_on_bind_and_unbind_without_argument_values() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());
    assert_eq!(
        put_definition(&app, "alpha", None, DEFINITION_BODY).await.0,
        StatusCode::OK
    );
    let binding = "/api/control/agents/agent-a/connectors/alpha/binding";
    let request = r#"{"tools":["read"],"events":[{"event_name":"notice","allowed_arguments":{"repo":"private-test-value"},"allowed_delivery":["poll"]},{"event_name":"activity"}]}"#;
    assert_eq!(
        request_json(&app, "PUT", binding, Some(request)).await.0,
        StatusCode::OK
    );
    assert_eq!(
        request_json(&app, "DELETE", binding, Some(r#"{"tools":[],"events":[]}"#),)
            .await
            .0,
        StatusCode::OK
    );
    let events = audit_events(&state, Some("agent-a"));
    let intents: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "connector_binding_write")
        .collect();
    assert_eq!(intents.len(), 2);
    let bind_intent = intents
        .iter()
        .find(|intent| intent.data["operation"] == "bind")
        .unwrap();
    assert_eq!(bind_intent.data["tools"], serde_json::json!(["read"]));
    let scopes = bind_intent.data["event_scopes"].as_array().unwrap();
    assert!(scopes.contains(&serde_json::json!({
        "event_name": "notice", "allowed_argument_keys": ["repo"], "allowed_delivery": ["poll"]
    })));
    assert!(scopes.contains(&serde_json::json!({
        "event_name": "activity", "allowed_argument_keys": [], "allowed_delivery": ["poll", "stream"]
    })));
    for intent in intents {
        assert!(!intent.data.to_string().contains("private-test-value"));
    }
}

#[tokio::test]
async fn audit_failure_fails_closed_without_committing_the_change() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    drop_audit_events_table(&state);
    let app = router(state.clone());
    let before = config_bytes(&home);

    let (status, body) = put_definition(&app, "alpha", None, DEFINITION_BODY).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["code"], "audit_unavailable");
    assert_eq!(
        config_bytes(&home),
        before,
        "no config change when the audit write fails"
    );
}

#[tokio::test]
async fn definition_remove_deletes_the_definition_and_all_bindings() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());
    put_definition(&app, "alpha", None, DEFINITION_BODY).await;
    for agent in ["agent-a", "agent-b"] {
        request_json(
            &app,
            "PUT",
            &format!("/api/control/agents/{agent}/connectors/alpha/binding"),
            Some(r#"{"tools":["*"],"events":[]}"#),
        )
        .await;
    }

    let (status, body) = request_json(&app, "DELETE", "/api/control/connectors/alpha", None).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["removed"], true);
    assert_eq!(body["removed_bindings"], 2);
    let stored = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(stored.connectors.instances.is_empty());
    assert!(stored.connectors.bindings.is_empty());
}

#[test]
fn failed_config_save_has_intent_but_never_an_applied_outcome() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let result = connectors::save_audited_connector_change(
        &state,
        None,
        serde_json::json!({"connector_id": "alpha"}),
        || {
            let events = audit_events(&state, None);
            assert_eq!(events.len(), 1, "intent is durable before invoking save");
            assert_eq!(events[0].data["result"], "prepared");
            anyhow::bail!("injected pre-replacement save failure")
        },
    );
    assert!(result.is_err());
    assert_write_audit(
        &audit_events(&state, None),
        "connector_definition_write",
        "not_applied",
    );
}

#[tokio::test]
async fn sync_is_a_usable_connector_id_and_bulk_sync_uses_the_collection_route() {
    let home = tempdir().unwrap();
    let app = router(connector_test_state(&home, AppState::for_unix, None));
    assert_eq!(
        put_definition(&app, "sync", None, DEFINITION_BODY).await.0,
        StatusCode::OK
    );
    assert_eq!(
        request_json(&app, "GET", "/api/control/connectors/sync", None)
            .await
            .1["instance"]["connector_id"],
        "sync"
    );
    let (status, bulk) = request_json(&app, "POST", "/api/control/connectors", Some("{}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bulk["instances"], serde_json::json!([]));
    assert_eq!(
        request_json(&app, "DELETE", "/api/control/connectors/sync", None)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn definition_cleanup_gate_is_shared_across_listeners_by_connector() {
    let home = tempdir().unwrap();
    let tcp = connector_test_state(&home, AppState::for_tcp, Some("local-test-token"));
    let unix = AppState::for_unix(tcp.host.clone()).share_listener_state_from(&tcp);
    let app = router(unix);
    let gate = tcp.connector_catalog_gates.lock("alpha").await;
    let recreate = put_definition(&app, "alpha", None, DEFINITION_BODY);
    tokio::pin!(recreate);
    assert!(futures_util::poll!(&mut recreate).is_pending());
    assert_eq!(
        put_definition(&app, "beta", None, DEFINITION_BODY).await.0,
        StatusCode::OK
    );
    assert!(!load_persisted_config_at(&home.path().join("config.json"))
        .unwrap()
        .connectors
        .instances
        .contains_key("alpha"));
    drop(gate);
    assert_eq!(recreate.await.0, StatusCode::OK);
}

#[tokio::test]
async fn overwriting_a_disabled_definition_keeps_it_disabled() {
    let home = tempdir().unwrap();
    let _state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(_state.clone());
    put_definition(&app, "alpha", None, DEFINITION_BODY).await;

    let (status, body) = put_definition(
        &app,
        "alpha",
        None,
        r#"{"transport":"stdio","program":"printf","enabled":true}"#,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["enabled"], false,
        "CLI parity: disabled stays disabled"
    );
    let stored = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(!stored.connectors.instances["alpha"].enabled);
}

#[tokio::test]
async fn agent_sync_requires_a_binding_for_the_target_agent() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());
    put_definition(&app, "alpha", None, DEFINITION_BODY).await;

    let (status, body) = request_json(
        &app,
        "POST",
        "/api/control/agents/agent-a/connectors/alpha/sync",
        None,
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "grant_denied");
    assert!(audit_events(&state, Some("agent-a")).is_empty());
}

#[tokio::test]
async fn unknown_connector_reads_and_writes_return_404() {
    let home = tempdir().unwrap();
    let _state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(_state.clone());

    let (status, _) = request_json(&app, "GET", "/api/control/connectors/missing", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = request_json(&app, "DELETE", "/api/control/connectors/missing", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn openapi_definition_rejects_reserved_headers_without_echoing_values() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());
    let before = config_bytes(&home);

    let (status, body) = put_definition(
        &app,
        "service",
        None,
        r#"{"transport":"openapi","url":"https://api.example.invalid","headers":{"hOsT":"fixture-value"},"enabled":false}"#,
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    let message = body["error"].as_str().unwrap_or_default().to_owned();
    assert!(message.contains("hOsT") && message.contains("reserved"));
    assert!(!message.contains("fixture-value"));
    assert_eq!(config_bytes(&home), before, "rejected write has no effect");
}

#[tokio::test]
async fn credential_header_templates_are_rejected_without_echoing_secrets() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());
    let mut profile = crate::config::CredentialProfileFile::new(
        crate::config::CredentialKind::BearerToken,
        "test-secret".into(),
    );
    profile
        .headers
        .insert("x-test-header".into(), "test-template".into());
    crate::config::write_credential_profile_at(
        &crate::config::credential_store_path(home.path()),
        "test",
        profile,
    )
    .unwrap();

    // A profile with headers cannot back a non-MCP connector definition.
    let (status, body) = put_definition(
        &app,
        "service",
        None,
        r#"{"transport":"openapi","url":"https://api.example.invalid","credential_profile":"test","enabled":false}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let message = body["error"].as_str().unwrap_or_default().to_owned();
    assert!(
        message.contains("manual HTTP headers require a restricted HTTP mapping"),
        "unexpected error: {message}"
    );
    for secret in ["test-secret", "test-template", "x-test-header"] {
        assert!(!message.contains(secret), "error echoes {secret}");
    }

    // Rotating the profile to a clean Bearer profile admits the definition.
    let mut clean = crate::config::CredentialProfileFile::new(
        crate::config::CredentialKind::BearerToken,
        "test-secret".into(),
    );
    clean.headers.clear();
    crate::config::write_credential_profile_at(
        &crate::config::credential_store_path(home.path()),
        "test",
        clean,
    )
    .unwrap();
    let (status, body) = put_definition(
        &app,
        "service",
        None,
        r#"{"transport":"openapi","url":"https://api.example.invalid","credential_profile":"test","enabled":false}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["connector_id"], "service");
}

#[tokio::test]
async fn definition_show_returns_editable_config_env_bindings_and_cached_catalog() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());

    let stdio_def = r#"{
        "transport": "stdio",
        "program": "agentinbox-github-mcp",
        "args": ["--mode", "stdio"],
        "description": "GitHub event plugin",
        "env": {"GITHUB_TOKEN": "{{secret}}", "GITHUB_ORG": "holon-run"},
        "session_scope": "shared",
        "idle_ttl_secs": 300,
        "exclusive_keys": ["gh:org"],
        "enabled": false
    }"#;
    assert_eq!(
        put_definition(&app, "github", None, stdio_def).await.0,
        StatusCode::OK
    );

    // Bind one agent with an event argument filter.
    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/agents/agent-a/connectors/github/binding",
        Some(r#"{"tools":["list_issues"],"events":[{"event_name":"pr_review","allowed_arguments":{"repo":"holon-run/holon"},"allowed_delivery":["poll"]}]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Seed a local cached catalog under $HOLON_HOME/connectors/github/.
    let catalog_dir = home.path().join("connectors").join("github");
    fs::create_dir_all(catalog_dir.join("tools")).unwrap();
    fs::create_dir_all(catalog_dir.join("events")).unwrap();
    fs::write(
        catalog_dir.join("tools").join("list_issues.json"),
        r#"{"name":"list_issues","description":"List repository issues"}"#,
    )
    .unwrap();
    fs::write(
        catalog_dir.join("events").join("pr_review.json"),
        r#"{"name":"pr_review","description":"Pull request review submitted"}"#,
    )
    .unwrap();
    fs::write(
        catalog_dir.join("manifest.json"),
        r#"{
            "connector_id": "github",
            "transport": "stdio",
            "server_info": {"name": "agentinbox-github-mcp", "version": "1.2.3"},
            "tools": [{"name": "list_issues", "file": "list_issues.json"}],
            "events": [{"name": "pr_review", "file": "pr_review.json"}],
            "events_state": "complete",
            "tools_digest": "abc"
        }"#,
    )
    .unwrap();

    // List endpoint includes lightweight counts without dumping full catalog.
    let (status, list_body) = request_json(&app, "GET", "/api/control/connectors", None).await;
    assert_eq!(status, StatusCode::OK);
    let listed = &list_body["instances"][0];
    assert_eq!(listed["connector_id"], "github");
    assert_eq!(listed["has_cached_catalog"], true);
    assert_eq!(listed["cached_tool_count"], 1);
    assert_eq!(listed["cached_event_count"], 1);
    assert_eq!(listed["binding_count"], 1);

    // Detail endpoint returns editable definition (with env verbatim), bindings, and cached catalog.
    let (status, show_body) =
        request_json(&app, "GET", "/api/control/connectors/github", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(show_body["definition"]["transport"], "stdio");
    assert_eq!(show_body["definition"]["program"], "agentinbox-github-mcp");
    assert_eq!(
        show_body["definition"]["args"],
        serde_json::json!(["--mode", "stdio"])
    );
    assert_eq!(
        show_body["definition"]["env"],
        serde_json::json!({"GITHUB_TOKEN": "{{secret}}", "GITHUB_ORG": "holon-run"})
    );
    assert_eq!(show_body["definition"]["session_scope"], "shared");
    assert_eq!(show_body["definition"]["idle_ttl_secs"], 300);
    assert_eq!(
        show_body["definition"]["exclusive_keys"],
        serde_json::json!(["gh:org"])
    );
    assert_eq!(show_body["bindings"][0]["agent_id"], "agent-a");
    assert_eq!(show_body["bindings"][0]["tools"], serde_json::json!(["*"]));
    assert_eq!(show_body["bindings"][0]["source"], "canonical");
    assert_eq!(show_body["bindings"][0]["access_scope"], "direct");
    assert_eq!(show_body["catalog"]["synced"], true);
    assert_eq!(show_body["catalog"]["server_name"], "agentinbox-github-mcp");
    assert_eq!(show_body["catalog"]["server_version"], "1.2.3");
    assert_eq!(show_body["catalog"]["events_enumerated"], true);
    assert_eq!(
        show_body["catalog"]["tools"],
        serde_json::json!([{"name": "list_issues", "description": "List repository issues"}])
    );
    assert_eq!(
        show_body["catalog"]["events"],
        serde_json::json!([{"name": "pr_review", "description": "Pull request review submitted"}])
    );
}

#[tokio::test]
async fn runtime_credentials_list_exposes_non_secret_metadata_only() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state);

    let (status, _) = request_json(
        &app,
        "PUT",
        "/api/control/runtime/credentials/feishu-prod",
        Some(r#"{"kind":"api_key","fields":{"app_id":"cli_secret_id","app_secret":"very-secret-val"},"headers":{"x-tenant":"tenant-secret"}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, list_body) =
        request_json(&app, "GET", "/api/control/runtime/credentials", None).await;
    assert_eq!(status, StatusCode::OK);
    let raw = list_body.to_string();
    assert!(!raw.contains("cli_secret_id"));
    assert!(!raw.contains("very-secret-val"));
    assert!(!raw.contains("tenant-secret"));

    let profile = &list_body["profiles"][0];
    assert_eq!(profile["profile"], "feishu-prod");
    assert_eq!(profile["kind"], "api_key");
    assert_eq!(profile["configured"], true);
    assert_eq!(profile["has_material"], false);
    assert_eq!(profile["has_username"], false);
    assert_eq!(profile["has_password"], false);
    assert_eq!(profile["has_oauth"], false);
    assert_eq!(
        profile["field_keys"],
        serde_json::json!(["app_id", "app_secret"])
    );
    assert_eq!(profile["header_keys"], serde_json::json!(["x-tenant"]));
}

#[tokio::test]
async fn legacy_poll_scope_converges_shared_and_preserves_explicit_per_agent_across_edits() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());

    // 1. New connector omits poll_scope.
    let (status, _) = put_definition(
        &app,
        "gh-new",
        None,
        r#"{"transport":"stdio","program":"agentinbox-github-mcp","enabled":false}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = request_json(&app, "GET", "/api/control/connectors/gh-new", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["definition"].get("poll_scope").is_none());

    // 2. Legacy `poll_scope: "shared"` is accepted and omitted on save/read.
    let (status, _) = put_definition(
        &app,
        "gh-shared",
        None,
        r#"{"transport":"stdio","program":"agentinbox-github-mcp","poll_scope":"shared","enabled":false}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = request_json(&app, "GET", "/api/control/connectors/gh-shared", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["definition"].get("poll_scope").is_none());

    // 3. Legacy explicit `poll_scope: "per_agent"` is preserved across unrelated edits omitting `poll_scope`.
    let (status, _) = put_definition(
        &app,
        "gh-isolated",
        None,
        r#"{"transport":"stdio","program":"agentinbox-github-mcp","poll_scope":"per_agent","session_scope":"shared","enabled":false}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) =
        request_json(&app, "GET", "/api/control/connectors/gh-isolated", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["definition"]["poll_scope"], "per_agent");
    assert_eq!(body["definition"]["session_scope"], "shared");

    let (status, _) = put_definition(
        &app,
        "gh-isolated",
        None,
        r#"{"transport":"stdio","program":"agentinbox-github-mcp","description":"edited without poll_scope","session_scope":"per_agent","enabled":false}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) =
        request_json(&app, "GET", "/api/control/connectors/gh-isolated", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["definition"]["description"],
        "edited without poll_scope"
    );
    assert_eq!(body["definition"]["session_scope"], "per_agent");
    assert_eq!(body["definition"]["poll_scope"], "per_agent");

    let persisted =
        crate::config::load_persisted_config_at(&crate::config::persisted_config_path(home.path()))
            .unwrap();
    assert!(persisted.connectors.instances["gh-isolated"].forces_isolated_polling());
    assert!(!persisted.connectors.instances["gh-shared"].forces_isolated_polling());
    assert!(!persisted.connectors.instances["gh-new"].forces_isolated_polling());
}

#[tokio::test]
async fn legacy_read_projects_without_disk_write_and_normalize_is_audited_and_idempotent() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let config_path = crate::config::persisted_config_path(home.path());
    let legacy_json = serde_json::json!({
        "connectors": {
            "instances": {
                "github-work": {
                    "enabled": true,
                    "transport": "stdio",
                    "program": "github-mcp"
                }
            },
            "bindings": [
                {
                    "agent_id": "agent-a",
                    "connector_id": "github-work",
                    "tools": ["get_pr"],
                    "events": [{ "event_name": "github.pr.activity", "allowed_delivery": ["poll"] }]
                },
                {
                    "agent_id": "*",
                    "connector_id": "github-work",
                    "tools": [],
                    "events": [{ "event_name": "github.pr.checks_settled" }]
                }
            ]
        }
    });
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&legacy_json).unwrap(),
    )
    .unwrap();
    let before_bytes = config_bytes(&home);

    let app = router(state.clone());

    // Read-only GET must not modify config.json on disk and must project source=legacy_migrated.
    let (status, show) =
        request_json(&app, "GET", "/api/control/connectors/github-work", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        config_bytes(&home),
        before_bytes,
        "GET must have no disk side effects"
    );
    let bindings = show["bindings"].as_array().unwrap();
    assert_eq!(bindings.len(), 2);
    assert!(bindings.iter().all(|b| b["source"] == "legacy_migrated"));

    // Explicit normalize atomically materializes canonical connectors.access while retaining legacy bindings.
    let (status, norm) =
        request_json(&app, "POST", "/api/control/connectors/normalize", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(norm["normalized"], true);
    assert_eq!(norm["changed"], true);
    assert_eq!(norm["already_canonical"], false);
    assert_eq!(norm["access_count"], 2);
    assert_eq!(norm["legacy_binding_count"], 2);
    assert_eq!(norm["source"], "canonical");
    assert!(norm["warning"]
        .as_str()
        .is_some_and(|w| w.contains("source=legacy_migrated")));

    let persisted = load_persisted_config_at(&config_path).unwrap();
    assert_eq!(persisted.connectors.access.as_deref().unwrap().len(), 2);
    assert_eq!(
        persisted.connectors.bindings.len(),
        2,
        "legacy bindings preserved on disk"
    );

    // Second normalize is idempotent.
    let (status, norm2) =
        request_json(&app, "POST", "/api/control/connectors/normalize", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(norm2["changed"], false);
    assert_eq!(norm2["already_canonical"], true);
    assert_eq!(norm2["source"], "canonical");

    // Subsequent GET reports source=canonical.
    let (status, show_after) =
        request_json(&app, "GET", "/api/control/connectors/github-work", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(show_after["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .all(|b| b["source"] == "canonical"));
}

#[tokio::test]
async fn normalize_fails_closed_without_half_migrated_state_when_audit_unavailable() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let config_path = crate::config::persisted_config_path(home.path());
    let legacy_json = serde_json::json!({
        "connectors": {
            "instances": {
                "github-work": { "enabled": true, "transport": "stdio", "program": "github-mcp" }
            },
            "bindings": [
                { "agent_id": "agent-a", "connector_id": "github-work", "tools": ["get_pr"] }
            ]
        }
    });
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&legacy_json).unwrap(),
    )
    .unwrap();
    let before = config_bytes(&home);

    drop_audit_events_table(&state);
    let app = router(state.clone());

    let (status, body) =
        request_json(&app, "POST", "/api/control/connectors/normalize", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["code"], "audit_unavailable");
    assert_eq!(config_bytes(&home), before);
}

#[tokio::test]
async fn partial_unbind_is_rejected_and_full_unbind_never_readmits_legacy_bindings() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let config_path = crate::config::persisted_config_path(home.path());
    let legacy_json = serde_json::json!({
        "connectors": {
            "instances": {
                "github-work": { "enabled": true, "transport": "stdio", "program": "github-mcp" }
            },
            "bindings": [
                { "agent_id": "agent-a", "connector_id": "github-work", "tools": ["get_pr"] }
            ]
        }
    });
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&legacy_json).unwrap(),
    )
    .unwrap();

    let app = router(state.clone());

    let (status, body) = request_json(
        &app,
        "DELETE",
        "/api/control/agents/agent-a/connectors/github-work/binding",
        Some(r#"{"tools":["get_pr"],"events":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("connector-wide"));

    let (status, body) = request_json(
        &app,
        "DELETE",
        "/api/control/agents/agent-a/connectors/github-work/binding",
        Some(r#"{"tools":[],"events":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["unbound"], true);

    let persisted = load_persisted_config_at(&config_path).unwrap();
    assert_eq!(persisted.connectors.access, Some(Vec::new()));
    assert_eq!(persisted.connectors.bindings.len(), 1);
    assert!(!persisted
        .connectors
        .has_connector_access("agent-a", "github-work"));
}

#[tokio::test]
async fn enabled_manual_stdio_add_overwrite_and_enable_validate_command_availability() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());
    let initial_config = config_bytes(&home);

    let missing_path = home.path().join("missing-mcp-binary");
    let non_exec_path = home.path().join("non-exec-mcp-binary");
    fs::write(&non_exec_path, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&non_exec_path, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let dir_path = home.path().join("not-a-file-dir");
    fs::create_dir(&dir_path).unwrap();

    // Missing absolute path, non-executable file, directory, and missing bare command all fail pre-commit.
    for (label, program) in [
        ("missing-abs", missing_path.to_str().unwrap()),
        ("dir-path", dir_path.to_str().unwrap()),
        ("missing-bare", "holon-nonexistent-stdio-cmd-5710"),
        #[cfg(unix)]
        ("non-exec", non_exec_path.to_str().unwrap()),
    ] {
        let body = serde_json::json!({
            "transport": "stdio",
            "program": program,
            "enabled": true,
        })
        .to_string();
        let (status, response) = put_definition(&app, "bad-stdio", None, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {response}");
        assert_eq!(
            response["code"], "connector_command_unavailable",
            "{label}: {response}"
        );
        let msg = response["error"].as_str().unwrap();
        assert!(msg.contains("bad-stdio"), "{label}: {msg}");
        assert!(msg.contains(program), "{label}: {msg}");
        assert!(
            msg.contains("install the required runtime tool independently"),
            "{label}: {msg}"
        );
        assert_eq!(
            config_bytes(&home),
            initial_config,
            "{label}: config must not be modified on failed add"
        );
    }

    // Overwriting an existing enabled stdio connector with an unavailable program fails without mutating it.
    let valid_tool = home.path().join("valid-stdio-tool");
    fs::write(&valid_tool, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&valid_tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let valid_body = serde_json::json!({
        "transport": "stdio",
        "program": valid_tool.to_str().unwrap(),
        "enabled": true,
    })
    .to_string();
    assert_eq!(
        put_definition(&app, "live-stdio", None, &valid_body)
            .await
            .0,
        StatusCode::OK
    );
    let saved_before_overwrite = config_bytes(&home);
    let broken_overwrite = serde_json::json!({
        "transport": "stdio",
        "program": missing_path.to_str().unwrap(),
        "enabled": true,
    })
    .to_string();
    let (status, response) = put_definition(&app, "live-stdio", None, &broken_overwrite).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(response["code"], "connector_command_unavailable");
    assert_eq!(
        config_bytes(&home),
        saved_before_overwrite,
        "failed overwrite must leave existing definition intact"
    );

    // Disabled manual stdio add succeeds even when the command is not yet installed; enable validates later.
    let deferred_tool = home.path().join("deferred-stdio-tool");
    let disabled_body = serde_json::json!({
        "transport": "stdio",
        "program": deferred_tool.to_str().unwrap(),
        "enabled": false,
    })
    .to_string();
    let (status, added) = put_definition(&app, "deferred-stdio", None, &disabled_body).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["enabled"], false);

    let (status, enable_err) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/deferred-stdio/enabled",
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(enable_err["code"], "connector_command_unavailable");
    let enable_msg = enable_err["error"].as_str().unwrap();
    assert!(enable_msg.contains("deferred-stdio"));
    assert!(enable_msg.contains(deferred_tool.to_str().unwrap()));
    let stored = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert!(
        !stored.connectors.instances["deferred-stdio"].enabled,
        "failed enable must not flip enabled state"
    );

    // Once the tool is installed and executable, enable succeeds.
    fs::write(&deferred_tool, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&deferred_tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (status, enabled_resp) = request_json(
        &app,
        "PUT",
        "/api/control/connectors/deferred-stdio/enabled",
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{enabled_resp}");
    assert_eq!(enabled_resp["enabled"], true);
}

#[tokio::test]
async fn sync_returns_structured_secret_free_errors_and_preserves_partial_bulk_success() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state.clone());

    // 1. Valid OpenAPI connector backed by a local schema file.
    let schema_path = home.path().join("good.openapi.json");
    fs::write(
        &schema_path,
        serde_json::to_vec(&serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "Good API", "version": "1.0.0" },
            "paths": { "/ping": { "get": { "responses": { "200": { "description": "OK" } } } } },
        }))
        .unwrap(),
    )
    .unwrap();
    let good_body = serde_json::json!({
        "transport": "openapi",
        "url": "https://example.test",
        "schema_url": schema_path.to_str().unwrap(),
        "enabled": true,
    })
    .to_string();
    assert_eq!(
        put_definition(&app, "a-good-openapi", None, &good_body)
            .await
            .0,
        StatusCode::OK
    );

    // 2. Enabled manual stdio connector whose binary disappears after add.
    let vanished_tool = home.path().join("vanished-mcp-tool");
    fs::write(&vanished_tool, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&vanished_tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let stdio_body = serde_json::json!({
        "transport": "stdio",
        "program": vanished_tool.to_str().unwrap(),
        "enabled": true,
    })
    .to_string();
    assert_eq!(
        put_definition(&app, "b-vanished-stdio", None, &stdio_body)
            .await
            .0,
        StatusCode::OK
    );
    fs::remove_file(&vanished_tool).unwrap();

    // Bulk sync stays HTTP 200 with independent row-per-target outcomes.
    let (status, bulk) = request_json(&app, "POST", "/api/control/connectors", Some("{}")).await;
    assert_eq!(status, StatusCode::OK, "{bulk}");
    let instances = bulk["instances"].as_array().unwrap();
    assert_eq!(instances.len(), 2, "{bulk}");
    let good_row = instances
        .iter()
        .find(|row| row["connector_id"] == "a-good-openapi")
        .unwrap();
    assert_eq!(good_row["synced"], true);
    assert!(good_row.get("error").is_none());
    assert!(
        home.path()
            .join("connectors/a-good-openapi/manifest.json")
            .exists(),
        "successful catalog must be written and not rolled back"
    );

    let bad_row = instances
        .iter()
        .find(|row| row["connector_id"] == "b-vanished-stdio")
        .unwrap();
    assert_eq!(bad_row["synced"], false);
    assert_eq!(bad_row["error"]["code"], "connector_command_unavailable");
    let bad_msg = bad_row["error"]["message"].as_str().unwrap();
    assert!(bad_msg.contains("b-vanished-stdio"), "{bad_msg}");
    assert!(
        bad_msg.contains(vanished_tool.to_str().unwrap()),
        "{bad_msg}"
    );

    // Agent-scoped sync also returns HTTP 200 with structured error on failure.
    assert_eq!(
        request_json(
            &app,
            "PUT",
            "/api/control/agents/agent-a/connectors/b-vanished-stdio/binding",
            Some(r#"{"tools":["*"],"events":[]}"#),
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, agent_sync) = request_json(
        &app,
        "POST",
        "/api/control/agents/agent-a/connectors/b-vanished-stdio/sync",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{agent_sync}");
    assert_eq!(agent_sync["instances"][0]["synced"], false);
    assert_eq!(
        agent_sync["instances"][0]["error"]["code"],
        "connector_command_unavailable"
    );
}

#[test]
fn connector_sync_error_never_serializes_raw_anyhow_storage_chains() {
    let secret = "sk-live-secret-token-should-never-leak";
    let err = holon_runtime::mcp::McpHostError::Storage(anyhow::anyhow!(
        "upstream response leaked Authorization: Bearer {secret}"
    ));
    let mapped = super::connectors::connector_sync_error("billing", &err);
    assert_eq!(mapped.code, "connector_sync_failed");
    assert!(mapped.message.contains("billing"));
    assert!(!mapped.message.contains(secret), "{}", mapped.message);
}
