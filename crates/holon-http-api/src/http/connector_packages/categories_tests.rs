//! Issue #5806 HTTP control-plane tests for connector catalog categories:
//! - Effective `categories` exposed on `GET /control/connector-packages/catalog`
//!   (omitted when empty).
//! - Exact `?category=<slug>` filtering, empty result without `upgrade_notice`
//!   for valid unmatched slugs, 400 on invalid slugs, zero extra catalog fetches.
//! - Third-party origin colliding official id (`coingecko`) is never backfilled.
//! - Official-origin default fallback vs explicit override verified directly on
//!   `catalog_rows`.

use super::tests::{
    billing_files, lock_origin, request_json as raw_request_json, serve_catalog, test_state,
    version_entry, OriginGuard,
};
use super::*;
use crate::http::router;
use axum::http::StatusCode;
use axum::Router;
use holon_runtime::mcp::packages::{parse_catalog_index, DEFAULT_CATALOG_ORIGIN};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use tempfile::tempdir;

async fn request_json(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let serialized = body.map(|value| value.to_string());
    raw_request_json(app, method, uri, serialized.as_deref()).await
}

fn clone_version_for_id(v1: &Value, id: &str) -> Value {
    let mut cloned = v1.clone();
    if let Some(files) = cloned.get_mut("files").and_then(Value::as_array_mut) {
        for file in files {
            if let Some(path) = file.get("path").and_then(Value::as_str) {
                file["path"] = json!(path.replacen("billing/", &format!("{id}/"), 1));
            }
        }
    }
    cloned
}

#[test]
fn catalog_rows_exposes_effective_categories_and_omits_empty() {
    let files = billing_files();
    let v1 = version_entry("1.0.0", &files[..3]);
    let cg_v1 = clone_version_for_id(&v1, "coingecko");
    let uncat_v1 = clone_version_for_id(&v1, "uncat-api");

    let bytes = serde_json::to_vec(&json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {
            "repo": "holon-run/holon",
            "ref": "0123456789abcdef0123456789abcdef01234567",
            "sha": "0123456789abcdef0123456789abcdef01234567"
        },
        "connectors": [
            {
                "id": "coingecko",
                "name": "CoinGecko",
                "summary": "Prices",
                "protocol": "openapi3",
                "versions": [cg_v1]
            },
            {
                "id": "billing",
                "name": "Billing",
                "summary": "Explicit override",
                "protocol": "openapi3",
                "categories": ["finance", "blockchain"],
                "versions": [v1]
            },
            {
                "id": "uncat-api",
                "name": "Uncat",
                "summary": "No categories",
                "protocol": "openapi3",
                "versions": [uncat_v1]
            }
        ]
    }))
    .unwrap();

    let official = parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &bytes).unwrap();
    let rows = catalog_rows(&official, None, None);
    let serialized = serde_json::to_value(&rows).unwrap();
    let by_id: BTreeMap<String, Value> = serialized
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["id"].as_str().unwrap().to_owned(), row.clone()))
        .collect();
    assert_eq!(by_id["coingecko"]["categories"], json!(["finance"]));
    assert_eq!(
        by_id["billing"]["categories"],
        json!(["finance", "blockchain"])
    );
    assert!(
        by_id["uncat-api"].get("categories").is_none(),
        "empty categories must be omitted from JSON row"
    );

    // Filter by category matches multi-tag billing and backfilled coingecko once each.
    let finance_rows = catalog_rows(&official, None, Some("finance"));
    assert_eq!(
        finance_rows
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["billing", "coingecko"]
    );
    let blockchain_rows = catalog_rows(&official, None, Some("blockchain"));
    assert_eq!(
        blockchain_rows
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["billing"]
    );
    assert!(catalog_rows(&official, None, Some("nonexistent-slug")).is_empty());

    // Third-party origin never backfills colliding official id `coingecko`.
    let third_party = parse_catalog_index("https://third-party.example", &bytes).unwrap();
    let tp_rows = serde_json::to_value(catalog_rows(&third_party, None, None)).unwrap();
    let tp_cg = tp_rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "coingecko")
        .unwrap();
    assert!(tp_cg.get("categories").is_none());
}

#[tokio::test]
async fn http_catalog_endpoint_filters_categories_and_rejects_invalid_slugs() {
    let _origin_lock = lock_origin().await;
    let home = tempdir().unwrap();
    let state = test_state(home.path());
    let app = router(state);

    let files = billing_files();
    let v1 = version_entry("1.0.0", &files[..3]);
    let cg_v1 = clone_version_for_id(&v1, "coingecko");

    let index = json!({
        "schema": 1,
        "basePath": "/connectors/",
        "source": {
            "repo": "holon-run/holon",
            "ref": "0123456789abcdef0123456789abcdef01234567",
            "sha": "0123456789abcdef0123456789abcdef01234567"
        },
        "connectors": [
            {
                "id": "billing",
                "name": "Billing",
                "summary": "Billing API",
                "protocol": "openapi3",
                "categories": ["business", "ai-agents"],
                "versions": [v1]
            },
            {
                "id": "coingecko",
                "name": "Third-Party CoinGecko",
                "summary": "No explicit category on non-official origin",
                "protocol": "openapi3",
                "versions": [cg_v1]
            }
        ]
    });
    let (origin, hits, server) = serve_catalog(index, files).await;
    let _guard = OriginGuard::new(&origin);

    // 1. Unfiltered list exposes explicit categories (including unknown valid slug)
    // and omits categories on non-official colliding `coingecko`.
    let (status, body) =
        request_json(&app, "GET", "/api/control/connector-packages/catalog", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let rows = body["connectors"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "billing");
    assert_eq!(rows[0]["categories"], json!(["business", "ai-agents"]));
    assert_eq!(rows[1]["id"], "coingecko");
    assert!(rows[1].get("categories").is_none());

    // 2. Exact category filter (including unknown valid slug `ai-agents`) returns matching row.
    let (status, filtered) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/catalog?category=ai-agents",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "one catalog index fetch per HTTP request"
    );
    let rows = filtered["connectors"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "billing");

    // 3. Valid unmatched category returns empty array and no upgrade_notice.
    let (status, empty) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/catalog?category=finance",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["connectors"], json!([]));
    assert!(empty.get("upgrade_notice").is_none());

    // 4. Invalid category slug fails fast with 400 before touching catalog origin.
    let before_invalid = hits.load(Ordering::SeqCst);
    let (status, err) = request_json(
        &app,
        "GET",
        "/api/control/connector-packages/catalog?category=Invalid_Slug",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(hits.load(Ordering::SeqCst), before_invalid);

    server.abort();
}
