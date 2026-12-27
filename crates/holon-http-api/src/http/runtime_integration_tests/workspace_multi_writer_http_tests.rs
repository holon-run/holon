use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

use super::*;
use crate::types::HOLON_CALLER_AGENT_ID_HEADER;

async fn post_switch(
    app: &axum::Router,
    target: &str,
    caller: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(format!("/api/control/agents/{target}/workspace/switch"))
        .header("content-type", "application/json");
    if let Some(caller) = caller {
        builder = builder.header(HOLON_CALLER_AGENT_ID_HEADER, caller);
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

async fn get_workspace_state(
    app: &axum::Router,
    target: &str,
    caller: Option<&str>,
) -> (StatusCode, Value) {
    get_workspace_state_with_query(app, target, caller, "").await
}

async fn get_workspace_state_with_query(
    app: &axum::Router,
    target: &str,
    caller: Option<&str>,
    query: &str,
) -> (StatusCode, Value) {
    let suffix = if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    };
    let mut builder = Request::builder().method("GET").uri(format!(
        "/api/control/agents/{target}/workspace/state{suffix}"
    ));
    if let Some(caller) = caller {
        builder = builder.header(HOLON_CALLER_AGENT_ID_HEADER, caller);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json)
}

#[tokio::test]
async fn workspace_switch_and_state_http_enforce_non_exclusive_multi_writer_and_reject_exclusivity()
{
    let (_home, host) = test_host();
    host.ensure_default_agent_identity().unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let workspace = host
        .ensure_workspace_entry(repo_dir.path().to_path_buf())
        .unwrap();

    host.create_named_agent("writer-a", None).await.unwrap();
    host.create_named_agent("writer-b", None).await.unwrap();
    let writer_a = host.get_public_agent("writer-a").await.unwrap();
    let writer_b = host.get_public_agent("writer-b").await.unwrap();
    writer_a.attach_workspace(&workspace).await.unwrap();
    writer_b.attach_workspace(&workspace).await.unwrap();

    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    // 1. Writer A switches to non-exclusive write.
    let (status, body_a) = post_switch(
        &app,
        "writer-a",
        Some("writer-a"),
        json!({
            "workspace_id": workspace.workspace_id,
            "intent": "write",
            "exclusive": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "writer-a switch failed: {body_a}");
    assert_eq!(body_a["intent"], "write");
    assert_eq!(body_a["exclusive"], false);
    assert_eq!(body_a["effective_access"], "read_write");
    assert!(
        body_a.get("access_mode").is_none(),
        "write response must omit legacy access_mode: {body_a}"
    );

    // 2. Peer control-plane matrix on target writer-b: no declaration, caller writer-a,
    //    and caller writer-b all reject explicit exclusivity BEFORE mutation.
    for caller in [None, Some("writer-a"), Some("writer-b")] {
        for bad_body in [
            json!({ "workspace_id": workspace.workspace_id, "exclusive": true }),
            json!({ "workspace_id": workspace.workspace_id, "access_mode": "exclusive_write" }),
        ] {
            let (status, err_body) = post_switch(&app, "writer-b", caller, bad_body).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "caller={caller:?} must reject exclusivity: {err_body}"
            );
            let msg = err_body.to_string();
            assert!(
                msg.contains("exclusive write locking is no longer supported")
                    && msg.contains("CreateWorktree"),
                "missing upgrade guidance for caller={caller:?}: {err_body}"
            );
        }
    }
    // Zero mutation occurred on writer-b from rejected exclusivity requests.
    let state_b_before = writer_b.agent_state().await.unwrap();
    assert_ne!(
        state_b_before
            .active_workspace_entry
            .as_ref()
            .map(|e| e.workspace_id.as_str()),
        Some(workspace.workspace_id.as_str()),
        "rejected exclusivity requests must not mutate writer-b active workspace"
    );

    // 3. Writer B switches concurrently to the same root with non-exclusive write.
    let (status, body_b) = post_switch(
        &app,
        "writer-b",
        None,
        json!({
            "workspace_id": workspace.workspace_id,
            "intent": "write",
            "exclusive": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "writer-b switch failed: {body_b}");
    assert_eq!(body_b["intent"], "write");
    assert_eq!(body_b["exclusive"], false);
    assert_eq!(body_b["effective_access"], "read_write");
    assert!(body_b.get("access_mode").is_none());
    assert!(
        body_b["concurrent_write_warning"].is_string(),
        "second writer must receive concurrent_write_warning: {body_b}"
    );

    // 4. GET /workspace/state exposes capability proof, derived usage with
    //    both writers and concurrent_write_warning, and empty legacy occupancies.
    for caller in [None, Some("writer-a"), Some("writer-b")] {
        let (status, state_body) = get_workspace_state(&app, "writer-b", caller).await;
        assert_eq!(status, StatusCode::OK, "caller={caller:?}: {state_body}");
        assert_eq!(
            state_body["workspace_capabilities"],
            json!({
                "non_exclusive_write": true,
                "usage_intent_surface": true
            })
        );
        assert_eq!(state_body["active"]["intent"], "write");
        assert_eq!(state_body["active"]["exclusive"], false);
        assert_eq!(state_body["active"]["effective_access"], "read_write");
        assert!(state_body["active"].get("access_mode").is_none());
        assert_eq!(state_body["occupancies"], json!([]));
        let usage_entry = state_body["usage"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["workspace_id"] == workspace.workspace_id)
            .expect("shared workspace must appear in usage");
        assert_eq!(usage_entry["exclusive"], false);
        assert!(usage_entry["concurrent_write_warning"].is_string());
    }

    // 5. Legacy `shared_read` remains accepted as read-only.
    let (status, read_body) = post_switch(
        &app,
        "writer-b",
        Some("writer-b"),
        json!({
            "workspace_id": workspace.workspace_id,
            "access_mode": "shared_read"
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "legacy shared_read failed: {read_body}"
    );
    assert_eq!(read_body["intent"], "read");
    assert_eq!(read_body["exclusive"], false);
    assert_eq!(read_body["effective_access"], "read_only");
    assert_eq!(read_body["access_mode"], "shared_read");
    assert!(host.workspace_occupancies().unwrap().is_empty());

    // 6. Query parameters `include_removed`, `include_git_status`, and `refresh`
    //    are accepted across the peer control-plane matrix, while unknown query
    //    parameters fail closed with 400 Bad Request.
    for caller in [None, Some("writer-a"), Some("writer-b")] {
        let (ok_status, ok_body) = get_workspace_state_with_query(
            &app,
            "writer-b",
            caller,
            "include_removed=true&include_git_status=true&refresh=true",
        )
        .await;
        assert_eq!(ok_status, StatusCode::OK, "caller={caller:?}: {ok_body}");
        assert_eq!(ok_body["agent_id"], "writer-b");

        let (bad_status, bad_body) =
            get_workspace_state_with_query(&app, "writer-b", caller, "unknown_option=true").await;
        assert_eq!(
            bad_status,
            StatusCode::BAD_REQUEST,
            "caller={caller:?} must reject unknown query param: {bad_body}"
        );
    }
}
