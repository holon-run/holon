use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

use super::*;
use crate::{
    config::ControlAuthMode,
    types::{
        AgentCanonicalDurability, AgentLifecycleAttachment, AgentRegistryStatus, AgentStatus,
        AgentSupervisionCloseReason, AgentSupervisionState, HOLON_CALLER_AGENT_ID_HEADER,
    },
};

async fn post_promote(
    app: &axum::Router,
    target: &str,
    caller_headers: &[&str],
    auth_token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(format!("/api/control/agents/{target}/promote"))
        .header("content-type", "application/json");
    for caller in caller_headers {
        builder = builder.header(HOLON_CALLER_AGENT_ID_HEADER, *caller);
    }
    if let Some(token) = auth_token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json)
}

#[tokio::test]
async fn promote_http_peer_control_plane_matrix_and_validation() {
    let (_home, host) = test_host();
    let parent_a = host.config().default_agent_id.clone();
    host.ensure_default_agent_identity().unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    // 1. Equivalent preconditions under all 3 caller declarations (no declaration, caller A, caller B)
    // plus an unrelated peer caller: each targets ONLY explicit target B and succeeds with caller trace.
    let cases: [(&str, Vec<&str>, Option<&str>); 4] = [
        ("subagent_caller_none", vec![], None),
        (
            "subagent_caller_a",
            vec![parent_a.as_str()],
            Some(parent_a.as_str()),
        ),
        (
            "subagent_caller_b",
            vec!["subagent_caller_b"],
            Some("subagent_caller_b"),
        ),
        (
            "subagent_caller_peer",
            vec!["other-peer"],
            Some("other-peer"),
        ),
    ];
    for (target, headers, expected_trace) in cases {
        let child = fixture::seed_supervised_ephemeral_child(&host, &parent_a, target).unwrap();
        let (status, body) = post_promote(
            &app,
            &child.agent_id,
            &headers,
            None,
            json!({ "name": format!("Promoted {target}") }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "target={target} body={body}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["promoted"], true);
        assert_eq!(body["already_promoted"], false);
        assert_eq!(body["supervisor_agent_id"], parent_a);
        assert_eq!(body["detail"]["identity"]["agent_id"], target);
        assert_eq!(body["detail"]["identity"]["incarnation"], child.incarnation);
        assert_eq!(
            body["detail"]["identity"]["name"],
            format!("Promoted {target}")
        );
        assert_eq!(
            body["detail"]["canonical_relations"]["durability"]["durability"],
            serde_json::to_value(AgentCanonicalDurability::Persistent).unwrap()
        );
        assert_eq!(
            body["detail"]["canonical_relations"]["lifecycle_attachment"]["attachment"],
            serde_json::to_value(AgentLifecycleAttachment::Independent).unwrap()
        );
        assert_eq!(
            body["detail"]["canonical_relations"]["supervision"]["state"],
            serde_json::to_value(AgentSupervisionState::Closed).unwrap()
        );
        assert_eq!(
            body["detail"]["canonical_relations"]["supervision"]["close_reason"],
            serde_json::to_value(AgentSupervisionCloseReason::Promoted).unwrap()
        );

        // Verify audit event recorded declared caller strictly as trace.
        let events = host
            .runtime_db()
            .audit_events()
            .recent(Some(target), 20)
            .unwrap();
        let promoted_event = events
            .iter()
            .find(|event| event.kind == "agent_promoted")
            .expect("agent_promoted audit event must exist");
        assert_eq!(promoted_event.data["caller"].as_str(), expected_trace);

        // Verify caller A itself was never modified!
        let parent_record = host.agent_identity_record(&parent_a).unwrap().unwrap();
        assert_eq!(parent_record.status, AgentRegistryStatus::Active);
    }

    // 2. Real lifecycle/resource/admission failures reject identically across no-declaration, caller A, caller B.
    let busy =
        fixture::seed_supervised_ephemeral_child(&host, &parent_a, "subagent_http_busy").unwrap();
    let mut busy_state = host
        .runtime_db()
        .agent_states()
        .latest(&busy.agent_id)
        .unwrap()
        .unwrap();
    busy_state.status = AgentStatus::AwakeRunning;
    busy_state.current_run_id = Some("run-http-1".into());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&busy_state)
        .unwrap();

    for headers in [
        vec![],
        vec![parent_a.as_str()],
        vec![busy.agent_id.as_str()],
    ] {
        // Blocked busy target -> 409 agent_promote_blocked with blocker field.
        let (status, body) = post_promote(&app, &busy.agent_id, &headers, None, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "agent_promote_blocked", "{body}");
        assert_eq!(body["blocker"], "runtime_execution_or_wake", "{body}");

        // Missing target -> 404 not_found.
        let (status, _) = post_promote(&app, "nonexistent-target", &headers, None, json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Ordinary independent agent -> 409 agent_promote_forbidden.
        let (status, body) = post_promote(&app, &parent_a, &headers, None, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "agent_promote_forbidden", "{body}");
    }

    // 3. Malformed caller declarations fail closed with 400 Bad Request.
    for bad_headers in [
        vec![""],
        vec!["bad caller with spaces"],
        vec![parent_a.as_str(), "subagent_http_busy"],
    ] {
        let (status, _) = post_promote(&app, &busy.agent_id, &bad_headers, None, json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "headers={bad_headers:?}");
    }

    // 4. Invalid --name fails closed with 400 agent_name_invalid.
    let (status, body) =
        post_promote(&app, &busy.agent_id, &[], None, json!({ "name": "   " })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "agent_name_invalid", "{body}");

    // 5. Real control authentication gate rejects unauthenticated callers across all 3 declarations
    // (declared caller never grants authorization).
    let auth_home = tempfile::tempdir().unwrap();
    std::fs::write(
        auth_home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut auth_config = AppConfig::load_with_home(Some(auth_home.path().to_path_buf())).unwrap();
    auth_config.control_token = Some("secret-control-token".into());
    auth_config.control_auth_mode = ControlAuthMode::Required;
    let auth_host = crate::host::RuntimeHost::new_with_provider(
        auth_config,
        std::sync::Arc::new(crate::provider::StubProvider::new("ok")),
    )
    .unwrap();
    let auth_parent = auth_host.config().default_agent_id.clone();
    auth_host.ensure_default_agent_identity().unwrap();
    let auth_child =
        fixture::seed_supervised_ephemeral_child(&auth_host, &auth_parent, "subagent_auth_gate")
            .unwrap();
    let auth_app = crate::http::router(crate::http::AppState::for_tcp(auth_host.clone()));
    for headers in [
        vec![],
        vec![auth_parent.as_str()],
        vec![auth_child.agent_id.as_str()],
    ] {
        let (status, _) =
            post_promote(&auth_app, &auth_child.agent_id, &headers, None, json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    // With real control token, explicit target succeeds.
    let (status, body) = post_promote(
        &auth_app,
        &auth_child.agent_id,
        &[auth_child.agent_id.as_str()],
        Some("secret-control-token"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["promoted"], true);

    auth_host.shutdown().await.unwrap();
    host.shutdown().await.unwrap();
}
