//! Regression for holon#6035 (uxc#533): a Streamable HTTP server that rejects
//! the Modern `server/discover` probe with HTTP 400 and a JSON-RPC error body
//! must be served through the Legacy handshake instead of failing to connect.

use super::connect_mcp_client;
use axum::{body::Body, http::Request, response::Response, routing::post, Router};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use uxc_mcp::{McpConnectOptions, McpEndpoint, McpHttpAuth};

const LEGACY_VERSION: &str = "2025-11-25";

/// Method names received by the mock, in arrival order.
type ObservedMethods = Arc<Mutex<Vec<String>>>;

/// Legacy-only server that rejects `server/discover` exactly like Readwise:
/// HTTP 400 with a JSON-RPC error (`id:"server-error"`, code `-32600`).
async fn legacy_only_server() -> (String, ObservedMethods) {
    let observed: ObservedMethods = Arc::new(Mutex::new(Vec::new()));
    let state = observed.clone();
    let app = Router::new().route(
        "/",
        post(move |req: Request<Body>| {
            let observed = state.clone();
            async move {
                let (parts, body) = req.into_parts();
                let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let method = payload["method"].as_str().unwrap_or_default().to_owned();
                observed.lock().unwrap().push(method.clone());
                respond(&parts.headers, &method, &payload["id"])
            }
        }),
    );
    (serve(app).await, observed)
}

fn discover_rejection() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": "server-error",
        "error": {"code": -32600, "message": "Invalid Request"}
    })
}

fn respond(headers: &axum::http::HeaderMap, method: &str, id: &Value) -> Response<Body> {
    if headers.get("mcp-method").and_then(|v| v.to_str().ok()) == Some("server/discover") {
        return json_response(400, discover_rejection());
    }
    match method {
        "initialize" => json_response(
            200,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": LEGACY_VERSION,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "legacy-only", "version": "1"}
                }
            }),
        ),
        "notifications/initialized" => Response::builder().status(202).body(Body::empty()).unwrap(),
        "tools/list" => json_response(
            200,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"tools": [{"name": "search", "inputSchema": {"type": "object"}}]}
            }),
        ),
        other => json_response(
            404,
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": other}}),
        ),
    }
}

fn json_response(status: u16, body: Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn connect(url: String) -> Result<uxc_mcp::McpClient, super::McpHostError> {
    connect_mcp_client(
        "legacy-only",
        McpConnectOptions::new(McpEndpoint::StreamableHttp {
            url,
            auth: McpHttpAuth::Anonymous,
        }),
    )
    .await
}

#[tokio::test]
async fn discover_400_jsonrpc_error_falls_back_to_legacy_tools_list() {
    let (url, observed) = legacy_only_server().await;
    let mut client = connect(url)
        .await
        .expect("400 JSON-RPC rejection of server/discover must fall back to Legacy");

    let info = client.discover().await.unwrap();
    assert_eq!(info.protocol_version, LEGACY_VERSION);

    let tools = client.list_tools().await.unwrap();
    assert_eq!(
        tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["search"]
    );

    // Exactly one Modern probe, then one Legacy handshake; no retry loop.
    let methods: Vec<String> = std::mem::take(&mut *observed.lock().unwrap());
    assert_eq!(
        methods,
        [
            "server/discover",
            "initialize",
            "notifications/initialized",
            "tools/list"
        ]
    );
}

#[tokio::test]
async fn discover_400_jsonrpc_error_without_legacy_support_fails_connect() {
    // The same 400 rejection with no Legacy `initialize` behind it must still
    // surface as a connect failure rather than a hang or a silent success.
    let app = Router::new().route(
        "/",
        post(|| async { json_response(400, discover_rejection()) }),
    );
    let result = connect(serve(app).await).await;
    assert!(
        result.is_err(),
        "a server with no Legacy support must not connect"
    );
}
