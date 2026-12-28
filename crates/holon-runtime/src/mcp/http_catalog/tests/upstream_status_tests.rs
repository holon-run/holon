use super::*;
use crate::mcp::packages::{package_dir, PACKAGE_LOCK_FILE};
use crate::mcp::McpClientErrorKind;
use axum::extract::{Path as AxumPath, Query};
use axum::http::HeaderValue;
use holon_config::ConnectorPackageSource;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;

const BODY_SENTINEL: &str = "sentinel-body-secret-payload";
const BIZ_CODE_SENTINEL: &str = "SENTINEL_BIZ_CODE_40401";
const HEADER_SENTINEL: &str = "sentinel-upstream-header-val";
const CRED_SENTINEL: &str = "sentinel-bearer-cred-token";
const URL_PATH_SENTINEL: &str = "sentinel-upstream-path-seg";
const INPUT_SENTINEL: &str = "sentinel-caller-input-arg";
const DIAG_SENTINEL: &str = "sentinel-upstream-diag-text";
const REDIRECT_SENTINEL: &str = "sentinel-redirect-target";

fn assert_no_sentinels(text: &str, endpoint: &str) {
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
            !text.contains(sentinel),
            "error text leaked sentinel `{sentinel}`: {text}"
        );
    }
}

#[test]
fn classify_invoke_error_maps_only_openapi_3xx_to_5xx_upstream_statuses() {
    for status in [300_u16, 307, 404, 500, 599] {
        let error = classify_invoke_error(
            ClientProtocol::OpenApi,
            ClientError::Upstream {
                status: Some(status),
                message: format!("{BODY_SENTINEL} {DIAG_SENTINEL}"),
            },
        );
        assert!(
            matches!(error, McpHostError::UpstreamHttpStatus { status: got } if got == status),
            "expected UpstreamHttpStatus({status}), got {error:?}"
        );
        assert_eq!(error.to_string(), format!("Upstream HTTP {status}"));
        assert_eq!(error.client_error_kind(), None);
        let debug = format!("{error:?}");
        assert!(!debug.contains(BODY_SENTINEL));
        assert!(!debug.contains(DIAG_SENTINEL));
    }

    // Statusless and out-of-range upstream errors stay on the existing protocol transport mapping.
    for status in [
        None,
        Some(0),
        Some(199),
        Some(200),
        Some(299),
        Some(600),
        Some(999),
    ] {
        let error = classify_invoke_error(
            ClientProtocol::OpenApi,
            ClientError::Upstream {
                status,
                message: format!("{BODY_SENTINEL} {DIAG_SENTINEL}"),
            },
        );
        assert!(
            matches!(
                error,
                McpHostError::Client(McpError::Protocol {
                    json_rpc_code: None,
                    ..
                })
            ),
            "status={status:?} should stay Protocol(None), got {error:?}"
        );
        assert!(!format!("{error} {error:?}").contains(BODY_SENTINEL));
        assert!(!format!("{error} {error:?}").contains(DIAG_SENTINEL));
    }

    // Existing client error categories remain unchanged and are never inferred back to status codes.
    let config_err = classify_invoke_error(
        ClientProtocol::OpenApi,
        ClientError::Configuration(DIAG_SENTINEL.into()),
    );
    assert!(matches!(
        config_err,
        McpHostError::Client(McpError::Configuration)
    ));
    assert_eq!(
        config_err.client_error_kind(),
        Some(McpClientErrorKind::Configuration)
    );
    assert!(!format!("{config_err} {config_err:?}").contains(DIAG_SENTINEL));

    let auth_err = classify_invoke_error(ClientProtocol::OpenApi, ClientError::Authentication);
    assert!(matches!(
        auth_err,
        McpHostError::Client(McpError::Authentication)
    ));
    assert_eq!(
        auth_err.client_error_kind(),
        Some(McpClientErrorKind::Authentication)
    );

    let timeout_err = classify_invoke_error(ClientProtocol::OpenApi, ClientError::Timeout);
    assert!(matches!(
        timeout_err,
        McpHostError::Client(McpError::Timeout)
    ));
    assert_eq!(
        timeout_err.client_error_kind(),
        Some(McpClientErrorKind::Timeout)
    );

    for unchanged in [
        ClientError::RateLimited,
        ClientError::OperationNotFound(DIAG_SENTINEL.into()),
        ClientError::InvalidArguments(DIAG_SENTINEL.into()),
    ] {
        let err = classify_invoke_error(ClientProtocol::OpenApi, unchanged);
        assert!(matches!(
            err,
            McpHostError::Client(McpError::Protocol {
                json_rpc_code: None,
                ..
            })
        ));
        assert!(!format!("{err} {err:?}").contains(DIAG_SENTINEL));
    }

    // Non-OpenAPI protocols never emit UpstreamHttpStatus.
    for protocol in [ClientProtocol::GraphQl, ClientProtocol::JsonRpc] {
        for status in [307_u16, 404, 500] {
            let err = classify_invoke_error(
                protocol,
                ClientError::Upstream {
                    status: Some(status),
                    message: BODY_SENTINEL.into(),
                },
            );
            assert!(
                matches!(
                    err,
                    McpHostError::Client(McpError::Protocol {
                        json_rpc_code: None,
                        ..
                    })
                ),
                "protocol={protocol:?} status={status} must stay Protocol(None), got {err:?}"
            );
            assert!(!format!("{err} {err:?}").contains(BODY_SENTINEL));
        }
    }
}

fn install_openapi_package(home: &Path, endpoint: &str, schema: &Value) -> anyhow::Result<()> {
    let dir = package_dir(
        home,
        ConnectorPackageSource::Official,
        "status-pkg",
        "1.0.0",
    );
    fs::create_dir_all(&dir)?;
    let schema_str = serde_json::to_string(schema)?;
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
        fs::write(dir.join(name), data)?;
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
    fs::write(dir.join(PACKAGE_LOCK_FILE), lock.to_string())?;
    Ok(())
}

#[tokio::test]
async fn openapi_invoke_surfaces_upstream_status_for_direct_and_package_without_leaks(
) -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    write_profile(
        home.path(),
        holon_config::CredentialProfileFile::new(
            holon_config::CredentialKind::BearerToken,
            CRED_SENTINEL.into(),
        ),
    )?;

    let redirect_hits = Arc::new(AtomicUsize::new(0));
    let redirect_hits_route = redirect_hits.clone();

    let status_path = format!("/{URL_PATH_SENTINEL}/status/{{code}}");
    let redirect_path = format!("/{REDIRECT_SENTINEL}");
    let app = Router::new()
        .route(
            &status_path,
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
                    // Deliberately contradict the HTTP status inside the JSON body's `code` field.
                    let body_code = if code == 500 { 404 } else { 500 };
                    let payload = json!({
                        "code": body_code,
                        "business_code": BIZ_CODE_SENTINEL,
                        "detail": BODY_SENTINEL,
                        "diagnostic": DIAG_SENTINEL,
                        "echoed_input": input,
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
            &redirect_path,
            get(move || {
                let redirect_hits_route = redirect_hits_route.clone();
                async move {
                    redirect_hits_route.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"redirected": true}))
                }
            }),
        )
        .route(
            "/broken-schema.json",
            get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        )
        .route(
            "/graphql",
            post(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"code": 500, "detail": BODY_SENTINEL})),
                )
            }),
        )
        .route(
            "/rpc",
            post(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"code": 500, "detail": BODY_SENTINEL})),
                )
            }),
        );

    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", socket.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(socket, app).await });

    let operation = format!("get:/{URL_PATH_SENTINEL}/status/{{code}}");
    let openapi_doc = json!({
        "openapi": "3.0.3",
        "info": {"title": "Status Fixture", "version": "1"},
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
    let schema_file = home.path().join("status-openapi.json");
    fs::write(&schema_file, serde_json::to_vec(&openapi_doc)?)?;
    install_openapi_package(home.path(), &endpoint, &openapi_doc)?;

    let direct_inst: ConnectorInstanceConfigFile = serde_json::from_value(json!({
        "transport": "openapi",
        "url": endpoint,
        "schema_url": schema_file,
        "credential_profile": PROFILE_ID,
    }))?;
    let package_inst: ConnectorInstanceConfigFile = serde_json::from_value(json!({
        "transport": "package",
        "source": "official",
        "id": "status-pkg",
        "version": "1.0.0",
        "credential_profile": PROFILE_ID,
    }))?;

    for (label, inst) in [("direct", &direct_inst), ("package", &package_inst)] {
        // Normal 200 success path: body `code: 500` must NOT turn a 200 into an error.
        let ok = invoke_at(
            home.path(),
            "demo",
            inst,
            &operation,
            json!({"code": 200, "note": INPUT_SENTINEL}),
            Arc::default(),
        )
        .await?;
        assert_eq!(ok["status_code"], 200, "{label}: expected HTTP 200");
        assert_eq!(
            ok["data"]["code"], 500,
            "{label}: body code preserved on 200"
        );

        // 404, 500, and blocked 307 redirect all surface UpstreamHttpStatus without leaking sentinels.
        for code in [404_u16, 500, 307] {
            let err = invoke_at(
                home.path(),
                "demo",
                inst,
                &operation,
                json!({"code": code, "note": INPUT_SENTINEL}),
                Arc::default(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, McpHostError::UpstreamHttpStatus { status } if status == code),
                "{label}: expected UpstreamHttpStatus({code}), got {err:?}"
            );
            assert_eq!(err.to_string(), format!("Upstream HTTP {code}"));
            assert_no_sentinels(&format!("{err} {err:?}"), &endpoint);
        }

        // 401/403 -> Authentication, 408/504 -> Timeout, 429 -> Protocol(None) (all unchanged).
        for auth_code in [401_u16, 403] {
            let err = invoke_at(
                home.path(),
                "demo",
                inst,
                &operation,
                json!({"code": auth_code, "note": INPUT_SENTINEL}),
                Arc::default(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, McpHostError::Client(McpError::Authentication)),
                "{label}: {auth_code} must stay Authentication, got {err:?}"
            );
            assert_no_sentinels(&format!("{err} {err:?}"), &endpoint);
        }
        for timeout_code in [408_u16, 504] {
            let err = invoke_at(
                home.path(),
                "demo",
                inst,
                &operation,
                json!({"code": timeout_code, "note": INPUT_SENTINEL}),
                Arc::default(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, McpHostError::Client(McpError::Timeout)),
                "{label}: {timeout_code} must stay Timeout, got {err:?}"
            );
            assert_no_sentinels(&format!("{err} {err:?}"), &endpoint);
        }
        let rate_limited = invoke_at(
            home.path(),
            "demo",
            inst,
            &operation,
            json!({"code": 429, "note": INPUT_SENTINEL}),
            Arc::default(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                rate_limited,
                McpHostError::Client(McpError::Protocol {
                    json_rpc_code: None,
                    ..
                })
            ),
            "{label}: 429 must stay Protocol(None), got {rate_limited:?}"
        );
        assert_no_sentinels(&format!("{rate_limited} {rate_limited:?}"), &endpoint);
    }

    assert_eq!(
        redirect_hits.load(Ordering::SeqCst),
        0,
        "blocked 3xx redirects must never be followed"
    );

    // Discovery path receiving HTTP 500 stays on the shared Protocol(None) mapping.
    let broken_schema_inst: ConnectorInstanceConfigFile = serde_json::from_value(json!({
        "transport": "openapi",
        "url": endpoint,
        "schema_url": format!("{endpoint}/broken-schema.json"),
        "credential_profile": PROFILE_ID,
    }))?;
    let discover_err = discover_at(home.path(), "demo", &broken_schema_inst, Arc::default())
        .await
        .unwrap_err();
    assert!(matches!(
        discover_err,
        McpHostError::Client(McpError::Protocol {
            json_rpc_code: None,
            ..
        })
    ));

    // GraphQL and JSON-RPC receiving HTTP 500 stay on Protocol(None), not UpstreamHttpStatus.
    let graphql_inst: ConnectorInstanceConfigFile = serde_json::from_value(json!({
        "transport": "graphql",
        "url": format!("{endpoint}/graphql"),
        "credential_profile": PROFILE_ID,
    }))?;
    let graphql_err = invoke_at(
        home.path(),
        "demo",
        &graphql_inst,
        "query/echo",
        json!({}),
        Arc::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        graphql_err,
        McpHostError::Client(McpError::Protocol {
            json_rpc_code: None,
            ..
        })
    ));

    let openrpc_schema = home.path().join("openrpc.json");
    fs::write(
        &openrpc_schema,
        serde_json::to_vec(&json!({
            "openrpc": "1.2.6",
            "info": {"title": "Mock", "version": "1.0.0"},
            "servers": [{"url": "/rpc"}],
            "methods": [{"name": "echo", "params": []}],
        }))?,
    )?;
    let jsonrpc_inst: ConnectorInstanceConfigFile = serde_json::from_value(json!({
        "transport": "jsonrpc",
        "url": format!("{endpoint}/rpc"),
        "schema_url": openrpc_schema,
        "credential_profile": PROFILE_ID,
    }))?;
    let jsonrpc_err = invoke_at(
        home.path(),
        "demo",
        &jsonrpc_inst,
        "echo",
        json!({}),
        Arc::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        jsonrpc_err,
        McpHostError::Client(McpError::Protocol {
            json_rpc_code: None,
            ..
        })
    ));

    server.abort();
    Ok(())
}
