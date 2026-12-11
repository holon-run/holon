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

fn drop_audit_events_table(state: &AppState) {
    let connection = rusqlite::Connection::open(state.host.config().runtime_db_path()).unwrap();
    connection
        .execute("DROP TABLE IF EXISTS audit_events", [])
        .unwrap();
}

#[tokio::test]
async fn shared_definition_write_is_rejected_on_loopback_tcp_without_token() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_tcp, None);
    let app = router(state.clone());
    let before = config_bytes(&home);

    let (status, body) = put_definition(&app, "alpha", None, DEFINITION_BODY).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "auth_required");
    assert_eq!(config_bytes(&home), before, "config must stay unchanged");
    assert!(
        audit_events(&state, None).is_empty(),
        "no audit event for a rejected write"
    );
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

    let events = audit_events(&state, None);
    assert_eq!(events.len(), 1, "one audit event per definition change");
    assert_eq!(events[0].kind, "connector_definition_write");
    assert_eq!(events[0].data["connector_id"], "alpha");
    assert_eq!(events[0].data["operation"], "add");
    assert_eq!(events[0].data["source"], "");
    assert_eq!(events[0].data["result"], "applied");
    assert!(
        events[0].data["program"].is_null() && events[0].data["credential_profile"].is_null(),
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
    assert_eq!(audit_events(&state, None).len(), 1);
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
    assert_eq!(stored.connectors.bindings.len(), 2);

    let events_a = audit_events(&state, Some("agent-a"));
    assert_eq!(events_a.len(), 1);
    assert_eq!(events_a[0].kind, "connector_binding_write");
    assert_eq!(events_a[0].data["source"], "");
    let events_b = audit_events(&state, Some("agent-b"));
    assert_eq!(events_b.len(), 1);
    assert_eq!(events_b[0].data["source"], "agent-c");
    assert_eq!(events_b[0].data["tools"], serde_json::json!(["tool-1"]));
}

#[tokio::test]
async fn binding_api_rejects_invalid_event_argument_values_without_writing_config() {
    let home = tempdir().unwrap();
    let state = connector_test_state(&home, AppState::for_unix, None);
    let app = router(state);
    let (status, _) = put_definition(&app, "alpha", None, DEFINITION_BODY).await;
    assert_eq!(status, StatusCode::OK);
    let uri = "/api/control/agents/agent-a/connectors/alpha/binding";
    let binding = |value| {
        json!({
            "tools": [],
            "events": [{
                "event_name": "changed",
                "allowed_arguments": {"repo": value}
            }]
        })
        .to_string()
    };
    let valid = json!("owner/repo?literal");
    let (status, body) = request_json(&app, "PUT", uri, Some(&binding(valid.clone()))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = load_persisted_config_at(&home.path().join("config.json")).unwrap();
    assert_eq!(
        stored.connectors.bindings[0].events[0].allowed_arguments["repo"],
        valid
    );
    let before = config_bytes(&home);

    for (value, reason) in [
        (json!("*"), "must not contain '*'"),
        (json!(""), "must not be an empty string"),
        (json!({}), "must not be an empty object"),
        (json!([]), "must not be an empty array"),
        (Value::Null, "must not be null"),
    ] {
        let (status, body) = request_json(&app, "PUT", uri, Some(&binding(value))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let message = body["error"].as_str().unwrap_or_default();
        assert!(message.contains(&format!("\"repo\" {reason}")), "{message}");
        assert_eq!(config_bytes(&home), before);
    }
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
    assert_eq!(stored.connectors.bindings.len(), 1);
    assert_eq!(stored.connectors.bindings[0].agent_id, "agent-a");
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
        message.contains("select a Bearer or Basic profile without headers"),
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
