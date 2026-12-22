use super::*;
use axum::{body::Body, extract::Path, http::Request, routing::get, Json, Router};
use tower::ServiceExt;

#[tokio::test]
async fn binding_path_round_trips_selectors_through_route_extraction() {
    let target = ConnectorBindingTarget {
        agent: Some("*".into()),
        connector: Some("天气%预报".into()),
        agent_id: None,
        installation_id: None,
    };
    let path = binding_path(&target).unwrap();
    let app = Router::new().route(
        "/control/agents/{agent}/connectors/{connector}/binding",
        get(|Path(selectors): Path<(String, String)>| async move { Json(selectors) }),
    );
    let response = app
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(response.status().is_success());
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    let selectors: (String, String) = serde_json::from_slice(&body).unwrap();
    assert_eq!(selectors, ("*".to_owned(), "天气%预报".to_owned()));
}

#[test]
fn ensure_sync_succeeded_accepts_empty_and_all_synced_rows() {
    ensure_sync_succeeded(&json!({ "instances": [] })).unwrap();
    ensure_sync_succeeded(&json!({
        "instances": [
            { "connector_id": "alpha", "synced": true },
            { "connector_id": "beta", "synced": true, "skipped_operations": { "patch:/x": "unsupported" } }
        ]
    }))
    .unwrap();
}

#[test]
fn ensure_sync_succeeded_fails_and_names_every_failed_connector() {
    let err = ensure_sync_succeeded(&json!({
        "instances": [
            { "connector_id": "good", "synced": true },
            {
                "connector_id": "bad-stdio",
                "synced": false,
                "error": {
                    "code": "connector_command_unavailable",
                    "message": "MCP stdio runtime command '/missing' for connector 'bad-stdio' was not found"
                }
            }
        ]
    }))
    .expect_err("mixed bulk sync should fail");
    let text = err.to_string();
    assert!(text.contains("bad-stdio"), "{text}");
    assert!(text.contains("was not found"), "{text}");
    assert!(!text.contains("good"), "{text}");
}
