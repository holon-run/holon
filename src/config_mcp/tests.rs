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

#[test]
fn catalog_category_compat_backfills_official_only_and_filters_exact_slug() {
    let mut official_old_daemon = json!({
        "origin": "https://holon.run",
        "connectors": [
            { "id": "coingecko", "name": "CoinGecko", "protocol": "openapi3", "latest_version": "0.1.0", "summary": "Prices" },
            { "id": "playwright-mcp", "name": "Playwright MCP", "protocol": "mcp", "latest_version": "0.1.0", "summary": "Browser" },
            { "id": "uncat", "name": "Uncat", "protocol": "openapi3", "latest_version": "1.0.0", "summary": "Plain" }
        ]
    });
    apply_catalog_category_compat_and_filter(&mut official_old_daemon, None);
    assert_eq!(
        official_old_daemon["connectors"][0]["categories"],
        json!(["finance"])
    );
    assert_eq!(
        official_old_daemon["connectors"][1]["categories"],
        json!(["developer-tools"])
    );
    assert!(official_old_daemon["connectors"][2]
        .get("categories")
        .is_none());

    // Exact filter on already-fetched data selects matching row only.
    let mut filtered = official_old_daemon.clone();
    apply_catalog_category_compat_and_filter(&mut filtered, Some("developer-tools"));
    assert_eq!(filtered["connectors"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["connectors"][0]["id"], "playwright-mcp");

    // Human-readable text output displays categories cleanly.
    let text = render_catalog_text(&filtered);
    assert!(text.contains("playwright-mcp"), "{text}");
    assert!(text.contains("[categories: developer-tools]"), "{text}");

    // Third-party origin with colliding official id (`coingecko`) is never backfilled.
    let mut third_party = json!({
        "origin": "https://third-party.example",
        "connectors": [
            { "id": "coingecko", "name": "Mirror", "protocol": "openapi3", "latest_version": "1.0.0", "summary": "Mirror" }
        ]
    });
    apply_catalog_category_compat_and_filter(&mut third_party, Some("finance"));
    assert_eq!(third_party["connectors"], json!([]));
    assert!(render_catalog_text(&third_party).contains("No matching connector packages."));
}
