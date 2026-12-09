use super::*;
use holon_runtime::mcp::{McpClientErrorKind, McpHostError};

async fn mock_http_failure(
    axum::extract::Path(status): axum::extract::Path<u16>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let id = &body["id"];
    match body["method"].as_str() {
        Some("server/discover") => Json(json!({
            "jsonrpc": "2.0", "id": id,
            "error": {"code": -32601, "message": "Method not found"}
        }))
        .into_response(),
        Some("initialize") => (
            [("mcp-session-id", "diagnostics-test-session")],
            Json(json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "http-diagnostics-fixture", "version": "1"}
                }
            })),
        )
            .into_response(),
        Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
        Some("tools/list")
            if headers.get("mcp-session-id").and_then(|v| v.to_str().ok())
                == Some("diagnostics-test-session") =>
        {
            StatusCode::from_u16(status).unwrap().into_response()
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

#[tokio::test]
async fn mcp_http_auth_and_session_expiry_are_classified() -> Result<()> {
    let fixture = Router::new().route(
        "/{status}",
        post(mock_http_failure).delete(|| async { StatusCode::NO_CONTENT }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream = listener.local_addr()?;
    let fixture = tokio::spawn(async move { axum::serve(listener, fixture).await });
    let cases = [
        (401, McpClientErrorKind::Authentication),
        (403, McpClientErrorKind::Authentication),
        (404, McpClientErrorKind::Disconnected),
    ];
    let mut config = TestConfigBuilder::new().build_retained();
    for (status, _) in cases {
        let id = format!("http-{status}");
        let instance = serde_json::from_value(json!({
            "transport": "streamable_http",
            "url": format!("http://{upstream}/{status}"),
            "idle_ttl_secs": 0
        }))?;
        config
            .stored_config
            .connectors
            .instances
            .insert(id.clone(), instance);
        config
            .stored_config
            .connectors
            .bindings
            .push(ConnectorBindingConfigFile {
                agent_id: "default".into(),
                connector_id: id,
                events: vec![],
                tools: vec!["echo".into()],
            });
    }
    let (host, _, server) = spawn_server_with_config(config).await?;
    for (status, expected) in cases {
        let err = host
            .mcp_list_tools("default", &format!("http-{status}"))
            .await
            .expect_err("the local MCP endpoint returns an HTTP failure");
        assert_eq!(err.client_error_kind(), Some(expected), "HTTP {status}");
        let McpHostError::Client(err) = err else {
            unreachable!("classification above requires a client error")
        };
        assert_eq!(err.http_status(), Some(status));
        assert_eq!(err.json_rpc_code(), None);
    }
    host.shutdown().await?;
    server.abort();
    fixture.abort();
    Ok(())
}
