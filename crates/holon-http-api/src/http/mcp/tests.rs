use super::*;
use crate::{
    config::{
        credential_store_path, write_credential_profile_at, AppConfig, ConnectorPackageSource,
        ControlAuthMode, CredentialKind, CredentialProfileFile,
    },
    host::RuntimeHost,
    provider::StubProvider,
};
use axum::{
    body::{to_bytes, Body},
    extract::{Path as AxumPath, Query},
    http::{header, HeaderMap, HeaderValue, Request, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use holon_runtime::mcp::packages::{package_dir, PACKAGE_LOCK_FILE};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tower::ServiceExt;

const PROFILE_ID: &str = "fixture-http-profile";
const BODY_SENTINEL: &str = "http-sentinel-body-secret";
const BIZ_CODE_SENTINEL: &str = "HTTP_SENTINEL_BIZ_CODE_50099";
const HEADER_SENTINEL: &str = "http-sentinel-header-val";
const CRED_SENTINEL: &str = "http-sentinel-bearer-token";
const URL_PATH_SENTINEL: &str = "http-sentinel-path-seg";
const INPUT_SENTINEL: &str = "http-sentinel-input-arg";
const DIAG_SENTINEL: &str = "http-sentinel-diag-text";
const REDIRECT_SENTINEL: &str = "http-sentinel-redirect-loc";

fn assert_no_sentinels(body: &Value, endpoint: &str) {
    let serialized = serde_json::to_string(body).unwrap();
    for sentinel in [
        BODY_SENTINEL,
        BIZ_CODE_SENTINEL,
        HEADER_SENTINEL,
        CRED_SENTINEL,
        URL_PATH_SENTINEL,
        INPUT_SENTINEL,
        DIAG_SENTINEL,
        REDIRECT_SENTINEL,
        endpoint,
    ] {
        assert!(
            !serialized.contains(sentinel),
            "HTTP error body leaked sentinel `{sentinel}`: {serialized}"
        );
    }
}

#[test]
fn mcp_error_renders_upstream_http_status_contract_and_preserves_other_mappings() {
    for status in [307_u16, 404, 500] {
        let (http_status, Json(body)) = mcp_error(McpHostError::UpstreamHttpStatus { status });
        assert_eq!(http_status, StatusCode::BAD_GATEWAY);
        assert_eq!(
            body,
            json!({
                "ok": false,
                "code": "connector_upstream_http_error",
                "error": format!("Upstream HTTP {status}"),
                "upstream_status": status,
            })
        );
        assert_eq!(body["upstream_status"].as_u64(), Some(u64::from(status)));
    }

    for (err, expected_status, expected_code) in [
        (
            McpHostError::SourceUnavailable("missing connector".into()),
            StatusCode::NOT_FOUND,
            "source_unavailable",
        ),
        (
            McpHostError::GrantDenied("denied".into()),
            StatusCode::FORBIDDEN,
            "mcp_grant_denied",
        ),
        (
            McpHostError::InvalidArguments("bad arg".into()),
            StatusCode::BAD_REQUEST,
            "mcp_invalid_arguments",
        ),
        (
            McpHostError::UnsupportedCapability("unsupported".into()),
            StatusCode::UNPROCESSABLE_ENTITY,
            "mcp_unsupported_capability",
        ),
    ] {
        let (http_status, Json(body)) = mcp_error(err);
        assert_eq!(http_status, expected_status);
        assert_eq!(body["ok"], false);
        assert_eq!(body["code"], expected_code);
        assert!(
            body.get("upstream_status").is_none(),
            "non-upstream error `{expected_code}` must not carry upstream_status: {body}"
        );
    }
}

fn install_openapi_package(home: &Path, endpoint: &str, schema: &Value) {
    let dir = package_dir(
        home,
        ConnectorPackageSource::Official,
        "status-pkg",
        "1.0.0",
    );
    fs::create_dir_all(&dir).unwrap();
    let schema_str = serde_json::to_string(schema).unwrap();
    let manifest = json!({
        "formatVersion": 1,
        "id": "status-pkg",
        "version": "1.0.0",
        "protocol": "openapi3",
        "baseUrl": endpoint,
        "apiSchema": "openapi.json",
        "auth": {"type": "bearer"}
    })
    .to_string();
    let mut files = Vec::new();
    for (name, data) in [
        ("connector.yaml", manifest.as_str()),
        ("openapi.json", schema_str.as_str()),
    ] {
        fs::write(dir.join(name), data).unwrap();
        files.push(json!({
            "path": format!("status-pkg/1.0.0/{name}"),
            "bytes": data.len(),
            "sha256": format!("{:x}", Sha256::digest(data.as_bytes())),
        }));
    }
    let lock = json!({
        "schema": 1,
        "source": "official",
        "origin": endpoint,
        "id": "status-pkg",
        "version": "1.0.0",
        "name": "Status Package",
        "summary": "Fixture",
        "protocol": "openapi3",
        "base_url": endpoint,
        "auth_type": "bearer",
        "capabilities": ["http", "openapi3"],
        "files": files,
        "installed_at": "2026-01-01T00:00:00Z"
    });
    fs::write(dir.join(PACKAGE_LOCK_FILE), lock.to_string()).unwrap();
}

async fn call_tool_http(
    app: &Router,
    agent_id: &str,
    connector_id: &str,
    tool_name: &str,
    arguments: Value,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/control/agents/{agent_id}/connectors/{connector_id}/tools/call"
                ))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "tool_name": tool_name,
                        "arguments": arguments,
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap();
    (status, body)
}

#[tokio::test]
async fn openapi_tool_call_http_contract_covers_direct_package_and_non_openapi_boundaries() {
    let home = tempdir().unwrap();
    write_credential_profile_at(
        &credential_store_path(home.path()),
        PROFILE_ID,
        CredentialProfileFile::new(CredentialKind::BearerToken, CRED_SENTINEL.into()),
    )
    .unwrap();

    let redirect_hits = Arc::new(AtomicUsize::new(0));
    let redirect_hits_route = redirect_hits.clone();
    let status_route = format!("/{URL_PATH_SENTINEL}/status/{{code}}");
    let redirect_route = format!("/{REDIRECT_SENTINEL}");

    let mock_app = Router::new()
        .route(
            &status_route,
            get(
                move |headers: HeaderMap,
                      AxumPath(code): AxumPath<u16>,
                      Query(query): Query<HashMap<String, String>>| async move {
                    assert_eq!(
                        headers[header::AUTHORIZATION],
                        format!("Bearer {CRED_SENTINEL}")
                    );
                    let input = query.get("note").cloned().unwrap_or_default();
                    let status = StatusCode::from_u16(code).unwrap();
                    let body_code = if code == 500 { 404 } else { 500 };
                    let payload = json!({
                        "code": body_code,
                        "business_code": BIZ_CODE_SENTINEL,
                        "detail": BODY_SENTINEL,
                        "diagnostic": DIAG_SENTINEL,
                        "input": input,
                    });
                    let mut resp = (status, Json(payload)).into_response();
                    resp.headers_mut().insert(
                        "x-upstream-debug",
                        HeaderValue::from_static(HEADER_SENTINEL),
                    );
                    if code == 307 {
                        resp.headers_mut().insert(
                            header::LOCATION,
                            HeaderValue::from_str(&format!("/{REDIRECT_SENTINEL}")).unwrap(),
                        );
                    }
                    resp
                },
            ),
        )
        .route(
            &redirect_route,
            get(move || {
                let redirect_hits_route = redirect_hits_route.clone();
                async move {
                    redirect_hits_route.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"redirected": true}))
                }
            }),
        )
        .route(
            "/mcp-broken",
            post(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"code": 500, "detail": BODY_SENTINEL})),
                )
            }),
        )
        .route(
            "/graphql-broken",
            post(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"code": 500, "detail": BODY_SENTINEL})),
                )
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let mock_server = tokio::spawn(async move { axum::serve(listener, mock_app).await });

    let operation = format!("get:/{URL_PATH_SENTINEL}/status/{{code}}");
    let openapi_doc = json!({
        "openapi": "3.0.3",
        "info": {"title": "HTTP Contract Fixture", "version": "1"},
        "paths": {
            format!("/{URL_PATH_SENTINEL}/status/{{code}}"): {
                "get": {
                    "parameters": [
                        {"name": "code", "in": "path", "required": true, "schema": {"type": "integer"}},
                        {"name": "note", "in": "query", "required": false, "schema": {"type": "string"}}
                    ],
                    "responses": {"200": {"description": "OK"}}
                }
            }
        }
    });
    let schema_file = home.path().join("openapi.json");
    fs::write(&schema_file, serde_json::to_vec(&openapi_doc).unwrap()).unwrap();
    install_openapi_package(home.path(), &endpoint, &openapi_doc);

    let config_json = json!({
        "model": {"default": "openai/gpt-5.4"},
        "connectors": {
            "instances": {
                "openapi-direct": {
                    "enabled": true,
                    "transport": "openapi",
                    "url": endpoint,
                    "schema_url": schema_file,
                    "credential_profile": PROFILE_ID,
                },
                "openapi-pkg": {
                    "enabled": true,
                    "transport": "package",
                    "source": "official",
                    "id": "status-pkg",
                    "version": "1.0.0",
                    "credential_profile": PROFILE_ID,
                },
                "mcp-broken": {
                    "enabled": true,
                    "transport": "streamable_http",
                    "url": format!("{endpoint}/mcp-broken"),
                },
                "graphql-broken": {
                    "enabled": true,
                    "transport": "graphql",
                    "url": format!("{endpoint}/graphql-broken"),
                    "credential_profile": PROFILE_ID,
                },
            },
            "bindings": [
                {"agent_id": "default", "connector_id": "openapi-direct", "tools": ["*"]},
                {"agent_id": "default", "connector_id": "openapi-pkg", "tools": ["*"]},
                {"agent_id": "default", "connector_id": "mcp-broken", "tools": ["*"]},
                {"agent_id": "default", "connector_id": "graphql-broken", "tools": ["*"]},
            ]
        }
    });
    fs::write(
        home.path().join("config.json"),
        serde_json::to_vec_pretty(&config_json).unwrap(),
    )
    .unwrap();

    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.default_agent_id = "default".into();
    config.control_auth_mode = ControlAuthMode::Auto;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let agent_id = host.ensure_default_agent_identity().unwrap().agent_id;
    let app = super::super::router(AppState::for_unix(host.clone()));

    for connector_id in ["openapi-direct", "openapi-pkg"] {
        // 404, 500, and blocked 307 redirect -> HTTP 502 with connector_upstream_http_error + upstream_status.
        for upstream_code in [404_u16, 500, 307] {
            let (status, body) = call_tool_http(
                &app,
                &agent_id,
                connector_id,
                &operation,
                json!({"code": upstream_code, "note": INPUT_SENTINEL}),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::BAD_GATEWAY,
                "{connector_id} {upstream_code}: {body}"
            );
            assert_eq!(
                body,
                json!({
                    "ok": false,
                    "code": "connector_upstream_http_error",
                    "error": format!("Upstream HTTP {upstream_code}"),
                    "upstream_status": upstream_code,
                }),
                "{connector_id} {upstream_code}"
            );
            assert_no_sentinels(&body, &endpoint);
        }

        // Normal 200 success path: body `code: 500` does NOT trigger error classification.
        let (status, body) = call_tool_http(
            &app,
            &agent_id,
            connector_id,
            &operation,
            json!({"code": 200, "note": INPUT_SENTINEL}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{connector_id} 200: {body}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["is_error"], false);
        assert_eq!(body["structured_content"]["status_code"], 200);
        assert_eq!(body["structured_content"]["data"]["code"], 500);

        // Existing Configuration / Authentication / Timeout / RateLimited mappings stay unchanged.
        for (upstream_code, expected_http, expected_code) in [
            (
                401_u16,
                StatusCode::BAD_GATEWAY,
                "mcp_authentication_failed",
            ),
            (403, StatusCode::BAD_GATEWAY, "mcp_authentication_failed"),
            (408, StatusCode::GATEWAY_TIMEOUT, "mcp_timeout"),
            (504, StatusCode::GATEWAY_TIMEOUT, "mcp_timeout"),
            (429, StatusCode::BAD_GATEWAY, "mcp_transport_error"),
        ] {
            let (status, body) = call_tool_http(
                &app,
                &agent_id,
                connector_id,
                &operation,
                json!({"code": upstream_code, "note": INPUT_SENTINEL}),
            )
            .await;
            assert_eq!(
                status, expected_http,
                "{connector_id} {upstream_code}: {body}"
            );
            assert_eq!(body["ok"], false);
            assert_eq!(body["code"], expected_code);
            assert!(
                body.get("upstream_status").is_none(),
                "{connector_id} {upstream_code} must not expose upstream_status: {body}"
            );
            assert_no_sentinels(&body, &endpoint);
        }
    }

    assert_eq!(
        redirect_hits.load(Ordering::SeqCst),
        0,
        "blocked 3xx redirects must never be followed"
    );

    // Genuine MCP transport failure -> 502 mcp_transport_error with no upstream_status.
    let (mcp_status, mcp_body) =
        call_tool_http(&app, &agent_id, "mcp-broken", "ping", json!({})).await;
    assert_eq!(mcp_status, StatusCode::BAD_GATEWAY, "{mcp_body}");
    assert_eq!(mcp_body["ok"], false);
    assert_eq!(mcp_body["code"], "mcp_transport_error");
    assert!(mcp_body.get("upstream_status").is_none());
    assert_no_sentinels(&mcp_body, &endpoint);

    // GraphQL HTTP 500 -> 502 mcp_transport_error with no upstream_status.
    let (gql_status, gql_body) =
        call_tool_http(&app, &agent_id, "graphql-broken", "query/echo", json!({})).await;
    assert_eq!(gql_status, StatusCode::BAD_GATEWAY, "{gql_body}");
    assert_eq!(gql_body["ok"], false);
    assert_eq!(gql_body["code"], "mcp_transport_error");
    assert!(gql_body.get("upstream_status").is_none());
    assert_no_sentinels(&gql_body, &endpoint);

    mock_server.abort();
    host.shutdown().await.unwrap();
}
