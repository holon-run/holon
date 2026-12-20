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
