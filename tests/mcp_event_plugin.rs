#[cfg(unix)]
#[path = "mcp_event_plugin/feishu_exclusive_push.rs"]
mod feishu_exclusive_push;
#[path = "mcp_event_plugin/http_diagnostics.rs"]
mod http_diagnostics;
#[path = "mcp_event_plugin/poll_checkpoint.rs"]
mod poll_checkpoint;
#[path = "mcp_event_plugin/poll_diagnostics.rs"]
mod poll_diagnostics;
#[path = "mcp_event_plugin/session_lifecycle.rs"]
mod session_lifecycle;
#[cfg(unix)]
#[path = "mcp_event_plugin/shared_poll.rs"]
mod shared_poll;
#[cfg(unix)]
#[path = "mcp_event_plugin/standard_poll_regression.rs"]
mod standard_poll_regression;
#[path = "mcp_event_plugin/stdio_temp_dir.rs"]
mod stdio_temp_dir;
#[path = "mcp_event_plugin/subscription_diagnosis.rs"]
mod subscription_diagnosis;
mod support;
#[cfg(unix)]
#[path = "mcp_event_plugin/telegram_exclusive_push.rs"]
mod telegram_exclusive_push;
#[path = "mcp_event_plugin/waiting_work_items.rs"]
mod waiting_work_items;

use anyhow::Result;
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::post,
    Form, Json, Router,
};
use futures_util::stream;
use holon::config::{
    credential_store_path, load_persisted_config_at, persisted_config_path,
    save_credential_store_at, save_persisted_config_at, ConnectorBindingConfigFile,
    ConnectorConfigFile, ConnectorInstanceConfigFile, ConnectorTransportConfigFile,
    ControlAuthMode, CredentialKind, CredentialProfileFile, CredentialStoreFile, HolonConfigFile,
    McpEventBindingConfigFile, McpSessionScope, OAuthCredentialState,
};
use reqwest::Client;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    convert::Infallible,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use support::{spawn_server_with_config, TestConfigBuilder};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};

const CONTROL_TOKEN: &str = "mcp-plugin-test-control-token";

fn config_connector_command(home: &Path, base: &str) -> tokio::process::Command {
    let mut command = config_command(home, base);
    command.arg("connector");
    command
}

fn config_command(home: &Path, base: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_holon"));
    command
        .env_clear()
        .env("HOLON_HOME", home)
        .env("HOME", home)
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env(
            "HOLON_HTTP_ADDR",
            base.strip_prefix("http://").expect("local HTTP base"),
        )
        .env("HOLON_CONTROL_AUTH_MODE", "required")
        .env("HOLON_CONTROL_TOKEN", CONTROL_TOKEN)
        .arg("config")
        .kill_on_drop(true);
    command
}

#[derive(Clone)]
struct MockMcpState {
    advertise_events: bool,
    expected_bearer: Arc<Mutex<Option<String>>>,
    upstream_hits: Arc<AtomicUsize>,
    poll_pages: Arc<Mutex<VecDeque<Value>>>,
    scripted_poll: Option<tokio::sync::mpsc::UnboundedSender<poll_checkpoint::PollRequest>>,
    stream_events: Arc<Mutex<Vec<Value>>>,
    poll_count: Arc<AtomicUsize>,
    second_poll: Option<Arc<Notify>>,
    late_stream_frame: Option<Arc<Notify>>,
    stream_count: Arc<AtomicUsize>,
    oauth_refresh_count: Arc<AtomicUsize>,
    rotated_access_token: String,
    rotated_refresh_token: String,
}

impl Default for MockMcpState {
    fn default() -> Self {
        Self {
            advertise_events: true,
            expected_bearer: Arc::new(Mutex::new(None)),
            upstream_hits: Arc::new(AtomicUsize::new(0)),
            poll_pages: Arc::new(Mutex::new(VecDeque::new())),
            scripted_poll: None,
            stream_events: Arc::new(Mutex::new(Vec::new())),
            poll_count: Arc::new(AtomicUsize::new(0)),
            second_poll: None,
            late_stream_frame: None,
            stream_count: Arc::new(AtomicUsize::new(0)),
            oauth_refresh_count: Arc::new(AtomicUsize::new(0)),
            rotated_access_token: "fresh-oauth-token-2".into(),
            rotated_refresh_token: "fresh-refresh-token-2".into(),
        }
    }
}

async fn mock_oauth_token(
    State(state): State<MockMcpState>,
    Form(form): Form<HashMap<String, String>>,
) -> impl IntoResponse {
    assert_eq!(
        form.get("grant_type").map(String::as_str),
        Some("refresh_token")
    );
    state.oauth_refresh_count.fetch_add(1, Ordering::SeqCst);
    *state.expected_bearer.lock().unwrap() = Some(state.rotated_access_token.clone());
    (
        StatusCode::OK,
        Json(json!({
            "access_token": state.rotated_access_token,
            "refresh_token": state.rotated_refresh_token,
            "token_type": "Bearer",
            "expires_in": 3600
        })),
    )
}

async fn mock_mcp_endpoint(
    State(state): State<MockMcpState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    state.upstream_hits.fetch_add(1, Ordering::SeqCst);

    if let Some(expected) = state.expected_bearer.lock().unwrap().clone() {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if auth != format!("Bearer {expected}") {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "invalid bearer token"})),
            )
                .into_response();
        }
    }

    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();

    match method {
        "server/discover" => {
            let mut capabilities = json!({
                "tools": {}
            });
            if state.advertise_events {
                capabilities["extensions"] = json!({
                    "io.modelcontextprotocol/events": {}
                });
            }
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "supportedVersions": ["2026-07-28"],
                        "capabilities": capabilities,
                        "serverInfo": { "name": "mock-mcp", "version": "1.0.0" }
                    }
                })),
            )
                .into_response()
        }
        "initialize" => {
            let mut capabilities = json!({
                "tools": {}
            });
            if state.advertise_events {
                capabilities["extensions"] = json!({
                    "io.modelcontextprotocol/events": {}
                });
            }
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": capabilities,
                        "serverInfo": { "name": "mock-mcp", "version": "1.0.0" }
                    }
                })),
            )
                .into_response()
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "echo",
                            "description": "Echo payload back",
                            "inputSchema": { "type": "object" }
                        },
                        { "name": "nested/inspect", "inputSchema": { "type": "object" } },
                        {
                            "name": "secret_tool",
                            "description": "Ungranted privileged tool",
                            "inputSchema": { "type": "object" }
                        }
                    ]
                }
            })),
        )
            .into_response(),
        "tools/call" => {
            let name = body["params"]["name"].as_str().unwrap_or_default();
            let args = body["params"]
                .get("arguments")
                .cloned()
                .unwrap_or(json!({}));
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": false,
                        "content": [{ "type": "text", "text": format!("called:{name}") }],
                        "structuredContent": { "tool": name, "args": args }
                    }
                })),
            )
                .into_response()
        }
        "events/list" => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "events": [
                        {
                            "name": "github.pr.checks",
                            "title": "PR CI checks",
                            "inputSchema": {
                                "type": "object",
                                "required": ["repo"],
                                "properties": { "repo": { "type": "string" } },
                                "additionalProperties": false
                            },
                            "delivery": ["poll"]
                        },
                        {
                            "name": "feishu.mentions",
                            "title": "Feishu mentions",
                            "inputSchema": { "type": "object" },
                            "delivery": ["stream", "poll"]
                        }
                    ]
                }
            })),
        )
            .into_response(),
        "events/poll" => {
            let index = state.poll_count.fetch_add(1, Ordering::SeqCst);
            if let Some(script) = &state.scripted_poll {
                let (reply, response) = tokio::sync::oneshot::channel();
                if script
                    .send(poll_checkpoint::PollRequest {
                        params: body["params"].clone(),
                        reply,
                    })
                    .is_ok()
                {
                    if let Ok(result) = response.await {
                        return Json(json!({"jsonrpc": "2.0", "id": id, "result": result}))
                            .into_response();
                    }
                }
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if index == 1 {
                if let Some(gate) = &state.second_poll {
                    gate.notified().await;
                }
            }
            let next = state
                .poll_pages
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| {
                    json!({
                        "events": [],
                        "cursor": "idle-cursor",
                        "truncated": false,
                        "hasMore": false,
                        "nextPollMs": 120
                    })
                });
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": next
                })),
            )
                .into_response()
        }
        "events/stream" => {
            state.stream_count.fetch_add(1, Ordering::SeqCst);
            let mut frames: Vec<Result<SseEvent, Infallible>> = Vec::new();
            let active = json!({
                "jsonrpc": "2.0",
                "method": "notifications/events/active",
                "params": {
                    "_meta": { "io.modelcontextprotocol/subscriptionId": id },
                    "cursor": "stream-c0",
                    "truncated": false,
                    "heartbeatMs": 500
                }
            });
            frames.push(Ok(SseEvent::default()
                .event("message")
                .data(active.to_string())));

            let items = state.stream_events.lock().unwrap().clone();
            for mut item in items {
                let meta = item
                    .as_object_mut()
                    .unwrap()
                    .entry("_meta")
                    .or_insert_with(|| json!({}));
                meta.as_object_mut()
                    .unwrap()
                    .insert("io.modelcontextprotocol/subscriptionId".into(), id.clone());
                let msg = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/events/event",
                    "params": item
                });
                frames.push(Ok(SseEvent::default()
                    .event("message")
                    .data(msg.to_string())));
            }
            let hb = json!({
                "jsonrpc": "2.0",
                "method": "notifications/events/heartbeat",
                "params": {
                    "_meta": { "io.modelcontextprotocol/subscriptionId": id },
                    "cursor": "stream-c2"
                }
            });
            frames.push(Ok(SseEvent::default()
                .event("message")
                .data(hb.to_string())));

            // Keep stream open briefly before completing so client processes all frames.
            let late = stream::once(async move {
                if let Some(gate) = state.late_stream_frame {
                    gate.notified().await;
                } else {
                    std::future::pending::<()>().await;
                }
                let heartbeat = json!({
                    "jsonrpc": "2.0", "method": "notifications/events/heartbeat",
                    "params": {
                        "_meta": { "io.modelcontextprotocol/subscriptionId": id },
                        "cursor": "stream-revoked"
                    }
                });
                Ok::<_, Infallible>(
                    SseEvent::default()
                        .event("message")
                        .data(heartbeat.to_string()),
                )
            });
            use futures_util::StreamExt;
            let sse_stream = stream::iter(frames).chain(late).chain(stream::pending());
            Sse::new(sse_stream)
                .keep_alive(KeepAlive::default())
                .into_response()
        }
        _ => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("unknown method {method}") }
            })),
        )
            .into_response(),
    }
}

async fn spawn_mock_mcp(state: MockMcpState) -> Result<(String, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = Router::new()
        .route("/mcp", post(mock_mcp_endpoint))
        .route("/oauth/token", post(mock_oauth_token))
        .with_state(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), handle))
}

#[tokio::test]
async fn operator_mcp_crud_and_invalid_edits_are_atomic() -> Result<()> {
    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build();
    let home = &config.config().home_dir;
    let path = persisted_config_path(home);
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let run = |args: &[&str]| {
        let mut command = config_connector_command(home, &base);
        command.args(args);
        async move { command.output().await }
    };
    let read = |args: &[&str]| {
        let output = run(args);
        async move {
            let output = output.await?;
            anyhow::ensure!(output.status.success(), "connector command failed");
            Ok::<Value, anyhow::Error>(serde_json::from_slice(&output.stdout)?)
        }
    };

    let mock_plugin = home.join("mock-plugin");
    std::fs::write(&mock_plugin, "#!/bin/sh\nexit 0\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&mock_plugin, std::fs::Permissions::from_mode(0o755))?;
    }
    let mock_plugin_str = mock_plugin
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("non-UTF-8 mock plugin path"))?;

    read(&["add", "one", "--stdio", mock_plugin_str]).await?;
    read(&["bind", "default", "one", "--tool", "echo"]).await?;
    let before = std::fs::read(&path)?;
    for args in [
        &["add", "one", "--http", "file:///invalid"][..],
        &[
            "bind",
            "default",
            "one",
            "--tool",
            "echo",
            "--delivery",
            "poll",
        ],
        &["unbind", "default", "one", "--tool", "missing"],
    ] {
        assert!(
            !run(args).await?.status.success(),
            "accepted invalid edit: {args:?}"
        );
        assert!(
            std::fs::read(&path)? == before,
            "invalid edit changed config"
        );
    }

    read(&["disable", "one"]).await?;
    let shown = read(&["show", "one"]).await?;
    assert_eq!(shown["instance"]["enabled"], false);
    assert_eq!(shown["bindings"][0]["tools"], json!(["*"]));
    assert_eq!(shown["bindings"][0]["source"], "canonical");
    assert_eq!(shown["bindings"][0]["access_scope"], "direct");
    read(&["enable", "one"]).await?;
    assert_eq!(read(&["show", "one"]).await?["instance"]["enabled"], true);
    assert_eq!(read(&["remove", "one"]).await?["removed_bindings"], 1);
    assert_eq!(read(&["list"]).await?["instances"], json!([]));
    assert!(!run(&["show", "one"]).await?.status.success());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn credential_import_and_rotation_reach_running_connector() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let state = MockMcpState::default();
    let (base, server) = spawn_mock_mcp(state.clone()).await?;
    let fixture = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build();
    let mut config = fixture.config().clone();
    let home = config.home_dir.clone();
    let gh = home.join("gh");
    std::fs::write(
        &gh,
        "#!/bin/sh\nprintf '%s\\n' \"$MOCK_TOKEN\"\nprintf '%s\\n' \"$MOCK_TOKEN\" >&2\n",
    )?;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700))?;
    config.stored_config.connectors.instances.insert("live".into(), serde_json::from_value(json!({
        "transport":"streamable_http", "url":format!("{base}/mcp"), "credential_profile":"github"
    }))?);
    config
        .stored_config
        .connectors
        .bindings
        .push(ConnectorBindingConfigFile {
            agent_id: "default".into(),
            connector_id: "live".into(),
            events: vec![],
            tools: vec!["echo".into()],
        });
    support::persist_reload_config(&mut config)?;
    let (host, control, _service) = spawn_server_with_config(config).await?;
    for token in ["synthetic-first-bearer", "synthetic-second-bearer"] {
        let output = config_command(&home, &control)
            .env("PATH", &home)
            .env("MOCK_TOKEN", token)
            .args(["credentials", "import", "--from", "gh", "github"])
            .output()
            .await?;
        for channel in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(channel).contains(token));
        }
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        *state.expected_bearer.lock().unwrap() = Some(token.into());
        let before = state.upstream_hits.load(Ordering::SeqCst);
        host.mcp_call_tool("default", "live", "echo", Some(json!({"hello":"world"})))
            .await?;
        assert!(state.upstream_hits.load(Ordering::SeqCst) > before);
    }
    // Break only the asynchronous reload, after control authorization and PUT.
    let path = host.config().config_file_path.clone();
    let valid_config = std::fs::read(&path)?;
    std::fs::write(&path, "invalid = [")?;
    let failed = "synthetic-pending-bearer";
    let output = config_command(&home, &control)
        .args([
            "credentials",
            "set",
            "github",
            "--kind",
            "bearer_token",
            "--material",
            failed,
        ])
        .output()
        .await?;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains(failed));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(failed));
    assert!(stderr.contains("committed but not applied"), "{stderr}");
    let store = holon::config::credential_store_path(&home);
    assert!(std::fs::read_to_string(&store)?.contains(failed));
    // Tool admission also reads the binding file. Repair it without requesting
    // another reload: the failed generation must still be invisible to MCP.
    std::fs::write(&path, valid_config)?;
    let before = state.upstream_hits.load(Ordering::SeqCst);
    host.mcp_call_tool("default", "live", "echo", Some(json!({"hello":"world"})))
        .await?;
    assert!(state.upstream_hits.load(Ordering::SeqCst) > before);
    let newest = "synthetic-newest-bearer";
    let output = config_command(&home, &control)
        .args([
            "credentials",
            "set",
            "github",
            "--kind",
            "bearer_token",
            "--material",
            newest,
        ])
        .output()
        .await?;
    assert!(output.status.success());
    *state.expected_bearer.lock().unwrap() = Some(newest.into());
    host.mcp_call_tool("default", "live", "echo", Some(json!({"hello":"world"})))
        .await?;
    host.shutdown().await?;
    let snapshot = std::fs::read(&store)?;
    assert!(host
        .update_runtime_credential("github", None)
        .await
        .is_err());
    assert!(snapshot == std::fs::read(store)?);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn operator_mcp_catalog_add_sync_and_remove() -> Result<()> {
    let token = "test-only-private-header";
    let state = MockMcpState {
        expected_bearer: Arc::new(Mutex::new(Some(token.into()))),
        ..Default::default()
    };
    let (base, server) = spawn_mock_mcp(state).await?;
    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build();
    let home = &config.config().home_dir;
    let (_host, control_base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let run = |args: &[&str]| {
        let mut command = config_connector_command(home, &control_base);
        command.args(args);
        async move {
            let result = command.output().await?;
            anyhow::ensure!(
                result.status.success(),
                "config connector failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok::<Value, anyhow::Error>(serde_json::from_slice(&result.stdout)?)
        }
    };
    let mut store = CredentialStoreFile::default();
    store.profiles.insert(
        "catalog-test".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, token.into()),
    );
    save_credential_store_at(&credential_store_path(home), &store)?;
    let url = format!("{base}/mcp");
    run(&[
        "add",
        "catalog",
        "--http",
        &url,
        "--description",
        "Catalog test",
        "--credential",
        "catalog-test",
    ])
    .await?;
    let catalog = home.join("connectors/catalog");
    let manifest: Value = serde_json::from_slice(&std::fs::read(catalog.join("manifest.json"))?)?;
    assert_eq!(manifest["events_state"], "complete");
    assert_eq!(manifest["events"].as_array().unwrap().len(), 2);
    let nested = manifest["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "nested/inspect")
        .unwrap();
    let file = nested["file"].as_str().unwrap();
    assert!(file.starts_with("nested-inspect-") && file.ends_with(".json"));
    let tool = std::fs::read_to_string(catalog.join("tools").join(file))?;
    assert_eq!(
        serde_json::from_str::<Value>(&tool)?["name"],
        "nested/inspect"
    );
    let index = std::fs::read_to_string(catalog.join("index.md"))?;
    assert!(index.contains("Catalog test") && index.contains(file));
    for contents in [manifest.to_string(), index, tool] {
        for private in [token, &url, "catalog-test"] {
            assert!(!contents.contains(private));
        }
    }

    let stale = catalog.join("tools/stale.json");
    std::fs::write(&stale, b"{}")?;
    assert_eq!(run(&["sync"]).await?["instances"][0]["synced"], true);
    assert!(!stale.exists());
    let legacy = home.join("mcp/catalog");
    std::fs::create_dir_all(&legacy)?;
    run(&["remove", "catalog"]).await?;
    assert!(!catalog.exists());
    assert!(!legacy.exists());
    server.abort();
    Ok(())
}

#[tokio::test]
async fn operator_revoke_fences_already_running_poll_and_stream() -> Result<()> {
    let poll_gate = Arc::new(Notify::new());
    let stream_gate = Arc::new(Notify::new());
    let upstream = MockMcpState {
        second_poll: Some(poll_gate.clone()),
        late_stream_frame: Some(stream_gate.clone()),
        ..MockMcpState::default()
    };
    upstream.poll_pages.lock().unwrap().extend([
        json!({"events": [], "cursor": "poll-before-revoke", "hasMore": false, "nextPollMs": 100}),
        json!({
            "events": [{
                "eventId": "late-poll-event", "name": "github.pr.checks",
                "timestamp": "2026-12-03T12:05:00Z", "cursor": "poll-after-revoke",
                "data": {"repo": "example/example"},
                "_meta": {"io.holon.inbox": {"summary": "must not arrive"}}
            }],
            "cursor": "poll-after-revoke", "hasMore": false, "nextPollMs": 100
        }),
    ]);
    let (mock_base, mock_server) = spawn_mock_mcp(upstream.clone()).await?;
    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build();
    let home = &config.config().home_dir;
    let (host, base, server) = spawn_server_with_config(config.config().clone()).await?;
    let edit = |args: &[&str]| {
        let mut command = config_connector_command(home, &base);
        command.args(args);
        async move {
            let result = tokio::time::timeout(Duration::from_secs(10), command.output()).await??;
            anyhow::ensure!(
                result.status.success(),
                "MCP operator command failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok::<_, anyhow::Error>(())
        }
    };
    edit(&[
        "add",
        "hot",
        "--http",
        &format!("{mock_base}/mcp"),
        "--min-poll-interval-ms",
        "100",
    ])
    .await?;
    let grant = [
        "bind",
        "default",
        "hot",
        "--tool",
        "echo",
        "--event",
        "github.pr.checks",
        "--event",
        "feishu.mentions",
    ];
    edit(&grant).await?;
    host.mount_inbox().await?;
    let client = Client::new();
    let root = format!("{base}/api/control/agents/default");
    let subscriptions = format!("{root}/inbox/subscriptions");
    let add = |name, delivery| {
        let arguments = if name == "github.pr.checks" {
            json!({"repo": "example/example"})
        } else {
            json!({})
        };
        let request = client
            .post(&subscriptions)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "hot", "event_name": name, "delivery": delivery,
                "arguments": arguments,
            }));
        async move {
            let result = expect_json(request.send().await?, StatusCode::OK).await?;
            Ok::<_, anyhow::Error>(result["binding_id"].as_str().unwrap().to_owned())
        }
    };
    let poll = add("github.pr.checks", "poll").await?;
    let stream = add("feishu.mentions", "stream").await?;
    let status = |id: &str| {
        let request = client
            .get(format!("{subscriptions}/{id}"))
            .bearer_auth(CONTROL_TOKEN);
        async move {
            let result = expect_json(request.send().await?, StatusCode::OK).await?;
            Ok::<_, anyhow::Error>(result["subscription"].clone())
        }
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if upstream.poll_count.load(Ordering::SeqCst) == 2
                && status(&poll).await?["remote_checkpoint"] == "poll-before-revoke"
                && status(&stream).await?["remote_checkpoint"] == "stream-c2"
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;

    // Revoking connector access fences both running poll and stream workers
    // and blocks late frames/events from reaching the inbox.
    edit(&["unbind", "default", "hot"]).await?;
    poll_gate.notify_one();
    stream_gate.notify_one();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if status(&poll).await?["status"] == "paused"
                && status(&stream).await?["status"] == "paused"
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    for (id, checkpoint) in [(&poll, "poll-before-revoke"), (&stream, "stream-c2")] {
        let paused = status(id).await?;
        assert_eq!(paused["stop_reason"], "authorization_revoked");
        assert_eq!(paused["remote_checkpoint"], checkpoint);
        assert!(paused["last_error"]
            .as_str()
            .is_some_and(|s| s.contains("revoked")));
    }
    let entries = expect_json(
        client
            .get(format!("{root}/inbox/entries"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(entries["entries"].as_array().unwrap().len(), 0);

    let tools = format!("{root}/connectors/hot/tools");
    for request in [
        client.get(&tools),
        client
            .post(format!("{tools}/call"))
            .json(&json!({"tool_name": "echo"})),
    ] {
        let response = request.bearer_auth(CONTROL_TOKEN).send().await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    edit(&grant).await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(status(&poll).await?["status"], "paused");
    assert_eq!(status(&stream).await?["status"], "paused");
    assert_eq!(upstream.poll_count.load(Ordering::SeqCst), 2);
    assert_eq!(upstream.stream_count.load(Ordering::SeqCst), 1);
    let resumed = add("feishu.mentions", "stream").await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while status(&resumed).await?["status"] != "active" {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    assert_eq!(upstream.stream_count.load(Ordering::SeqCst), 2);

    // An unreadable config is not proof of revocation. An idle stream must
    // degrade instead of retiring and reconnect after the config recovers.
    let config_path = persisted_config_path(&home);
    let valid_config = tokio::fs::read(&config_path).await?;
    tokio::fs::write(&config_path, b"{").await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let current = status(&resumed).await?;
            assert_ne!(current["status"], "paused");
            if current["status"] == "degraded" {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    tokio::fs::write(&config_path, valid_config).await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while status(&resumed).await?["status"] != "active"
            || upstream.stream_count.load(Ordering::SeqCst) < 3
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    host.shutdown().await?;
    server.abort();
    mock_server.abort();
    Ok(())
}

async fn expect_json(response: reqwest::Response, expected: StatusCode) -> Result<Value> {
    let actual = response.status();
    let body: Value = response.json().await?;
    assert_eq!(actual, expected, "unexpected HTTP response body: {body}");
    Ok(body)
}

#[tokio::test]
async fn mcp_tools_grant_enforcement_and_oauth_refresh_in_holon_home() -> Result<()> {
    let mock_state = MockMcpState::default();
    *mock_state.expected_bearer.lock().unwrap() = Some("expired-token-1".into());
    let (mock_base, mock_server) = spawn_mock_mcp(mock_state.clone()).await?;

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "mock-http".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp {
                url: format!("{mock_base}/mcp"),
            },
            credential_profile: Some("mock-oauth".into()),
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "mock-http".into(),
        events: vec![],
        tools: vec!["echo".into()],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;

    // Persist an expired OAuth credential exclusively in `$HOLON_HOME/credentials.json`.
    let cred_path = credential_store_path(&config.home_dir);
    let mut store = CredentialStoreFile::default();
    let mut profile = CredentialProfileFile::new(CredentialKind::OAuth, "expired-token-1".into());
    profile.oauth = Some(OAuthCredentialState {
        token_endpoint: Some(format!("{mock_base}/oauth/token")),
        client_id: Some("holon-test-client".into()),
        access_token: Some("expired-token-1".into()),
        refresh_token: Some("refresh-token-1".into()),
        expires_at: Some(1), // already expired
        ..Default::default()
    });
    store.profiles.insert("mock-oauth".into(), profile);
    save_credential_store_at(&cred_path, &store)?;

    let home_dir = config.home_dir.clone();
    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();

    // Neither an ambient caller nor the absence of one can lend a grant.
    host.create_named_agent("other-agent", None).await?;
    for caller in [None, Some("default"), Some("other-agent")] {
        let root = format!("{base}/api/control/agents/other-agent");
        for (request, status, code) in [
            (
                client.get(format!("{root}/connectors/mock-http/tools")),
                StatusCode::FORBIDDEN,
                "mcp_grant_denied",
            ),
            (
                client
                    .post(format!("{root}/connectors/mock-http/tools/call"))
                    .json(&json!({"tool_name":"echo","arguments":{}})),
                StatusCode::FORBIDDEN,
                "mcp_grant_denied",
            ),
            (
                client
                    .post(format!("{root}/inbox/subscriptions"))
                    .json(&json!({
                        "connector_id":"mock-http", "event_name":"github.pr.checks",
                        "delivery":"poll", "arguments":{}
                    })),
                StatusCode::NOT_FOUND,
                "source_unavailable",
            ),
        ] {
            let mut request = request.bearer_auth(CONTROL_TOKEN);
            if let Some(id) = caller {
                request = request.header("x-holon-caller-agent-id", id);
            }
            let denied = expect_json(request.send().await?, status).await?;
            assert_eq!(denied["code"], code);
        }
        assert_eq!(mock_state.upstream_hits.load(Ordering::SeqCst), 0);
    }

    // A peer sees the same target grants.
    let peer_list = expect_json(
        client
            .get(format!("{base}/api/control/agents/default/connectors"))
            .bearer_auth(CONTROL_TOKEN)
            .header("x-holon-caller-agent-id", "other-agent")
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;

    // Listing granted instances returns sanitized metadata.
    let listed = expect_json(
        client
            .get(format!("{base}/api/control/agents/default/connectors"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(peer_list, listed);
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["connector_id"], "mock-http");
    assert!(listed["items"][0].get("installation_id").is_none());
    assert_eq!(listed["items"][0]["granted_tools"], json!(["*"]));
    assert_eq!(listed["items"][0]["source"], "legacy_migrated");
    assert_eq!(listed["items"][0]["access_scope"], "direct");

    // An agent without connector access fails closed with ZERO upstream requests.
    let denied_tool = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/other-agent/connectors/mock-http/tools/call"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({ "tool_name": "secret_tool" }))
            .send()
            .await?,
        StatusCode::FORBIDDEN,
    )
    .await?;
    assert_eq!(denied_tool["code"], "mcp_grant_denied");
    assert_eq!(mock_state.upstream_hits.load(Ordering::SeqCst), 0);

    // Listing tools triggers OAuth refresh, persists back to `$HOLON_HOME/credentials.json`,
    // and exposes all tools declared by the connector under connector-wide access.
    let tools = expect_json(
        client
            .get(format!(
                "{base}/api/control/agents/default/connectors/mock-http/tools"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(tools["connector_id"], "mock-http");
    assert!(tools.get("installation_id").is_none());
    assert!(tools["tools"].as_array().unwrap().len() >= 2);
    assert!(tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "echo"));
    assert!(tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "secret_tool"));
    assert_eq!(mock_state.oauth_refresh_count.load(Ordering::SeqCst), 1);

    // Calling the granted tool reuses the refreshed token without refreshing again.
    let called = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/default/connectors/mock-http/tools/call"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({ "tool_name": "echo", "arguments": { "hello": "world" } }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(called["connector_id"], "mock-http");
    assert!(called.get("installation_id").is_none());
    assert_eq!(called["is_error"], false);
    assert_eq!(called["structured_content"]["tool"], "echo");
    assert_eq!(called["structured_content"]["args"]["hello"], "world");
    assert_eq!(mock_state.oauth_refresh_count.load(Ordering::SeqCst), 1);

    // Verify refreshed OAuth state was persisted atomically in `$HOLON_HOME/credentials.json`
    // and never created a `.uxc` directory inside `$HOLON_HOME`.
    let updated_store = holon::config::load_credential_store_at(&cred_path)?;
    let updated = updated_store.profiles.get("mock-oauth").unwrap();
    assert_eq!(updated.material, "fresh-oauth-token-2");
    assert_eq!(
        updated.oauth.as_ref().unwrap().refresh_token.as_deref(),
        Some("fresh-refresh-token-2")
    );
    assert!(!home_dir.join(".uxc").exists());

    host.shutdown().await?;
    server.abort();
    mock_server.abort();
    Ok(())
}

#[tokio::test]
async fn agent_can_bind_another_agents_connector_and_only_unbind_that_agent() -> Result<()> {
    let upstream = MockMcpState::default();
    upstream.poll_pages.lock().unwrap().push_back(json!({
        "events": [{
            "eventId": "delegated-event",
            "name": "github.pr.checks",
            "timestamp": "2026-12-03T12:00:00Z",
            "data": {"repo": "example/example"},
            "_meta": {"io.holon.inbox": {"summary": "Delegated connector event"}}
        }],
        "cursor": "delegated-cursor",
        "hasMore": false,
        "nextPollMs": 100
    }));
    let (upstream_base, upstream_server) = spawn_mock_mcp(upstream).await?;
    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build();
    let (host, base, server) = spawn_server_with_config(config.config().clone()).await?;
    host.create_named_agent("worker-b", None).await?;
    host.mount_inbox().await?;
    let mut add = config_connector_command(&config.config().home_dir, &base);
    add.args(["add", "ci", "--http", &format!("{upstream_base}/mcp")]);
    let output = tokio::time::timeout(Duration::from_secs(10), add.output()).await??;
    anyhow::ensure!(
        output.status.success(),
        "connector setup failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let client = Client::new();
    let root = |agent: &str| format!("{base}/api/control/agents/{agent}");
    let declared = |request: reqwest::RequestBuilder, caller: &str| {
        request
            .bearer_auth(CONTROL_TOKEN)
            .header("x-holon-caller-agent-id", caller)
    };
    let binding = |agent: &str| format!("{}/connectors/ci/binding", root(agent));
    for agent in ["default", "worker-b"] {
        let bind = client.put(binding(agent)).json(&json!({
            "tools": [],
            "events": [{"event_name": "github.pr.checks", "allowed_delivery": ["poll"]}]
        }));
        expect_json(declared(bind, "default").send().await?, StatusCode::OK).await?;
    }

    let list = |agent: &str| declared(client.get(format!("{}/connectors", root(agent))), agent);
    let listed = expect_json(list("worker-b").send().await?, StatusCode::OK).await?;
    assert_eq!(listed["items"][0]["connector_id"], "ci");

    let subscribe = |agent: &str| {
        declared(
            client
                .post(format!("{}/inbox/subscriptions", root(agent)))
                .json(&json!({
                    "connector_id": "ci",
                    "event_name": "github.pr.checks",
                    "delivery": "poll",
                    "arguments": {"repo": "example/example"}
                })),
            agent,
        )
    };
    expect_json(subscribe("worker-b").send().await?, StatusCode::OK).await?;
    let entries =
        |agent: &str| declared(client.get(format!("{}/inbox/entries", root(agent))), agent);
    let entry_id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let page = expect_json(entries("worker-b").send().await?, StatusCode::OK).await?;
            if let Some(id) = page["entries"][0]["latest"]["entry"]["entry_id"].as_str() {
                return Ok::<_, anyhow::Error>(id.to_owned());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    let ack = client
        .post(format!("{}/inbox/ack", root("worker-b")))
        .json(&json!({"entry_ids": [entry_id]}));
    let ack = expect_json(declared(ack, "worker-b").send().await?, StatusCode::OK).await?;
    assert_eq!(ack["acked_count"], 1);
    let a_entries = expect_json(entries("default").send().await?, StatusCode::OK).await?;
    assert_eq!(a_entries["entries"], json!([]));

    let delete = client
        .delete(binding("worker-b"))
        .json(&json!({"tools": [], "events": []}));
    expect_json(declared(delete, "default").send().await?, StatusCode::OK).await?;
    let b_after = expect_json(list("worker-b").send().await?, StatusCode::OK).await?;
    assert_eq!(b_after["items"], json!([]));
    let a_after = expect_json(list("default").send().await?, StatusCode::OK).await?;
    assert_eq!(a_after["items"][0]["connector_id"], "ci");
    expect_json(subscribe("default").send().await?, StatusCode::OK).await?;
    server.abort();
    upstream_server.abort();
    Ok(())
}

#[tokio::test]
async fn mcp_subscription_poll_grants_ambiguity_checkpoint_and_terminal_retire() -> Result<()> {
    let good_state = MockMcpState::default();
    good_state.poll_pages.lock().unwrap().push_back(json!({
        "events": [{
            "eventId": "ev-ci-1",
            "name": "github.pr.checks",
            "timestamp": "2026-12-03T12:00:00Z",
            "data": { "pr": 42, "conclusion": "success" },
            "_meta": {
                "io.holon.inbox": {
                    "subject": "pr:42",
                    "groupKey": "pr:42:ci",
                    "summary": "All checks passed on PR #42",
                    "wakeClass": "immediate",
                    "lifecycle": { "terminal": false }
                }
            }
        }],
        "cursor": "c-1",
        "truncated": true,
        "hasMore": true,
        "nextPollMs": 100
    }));
    good_state.poll_pages.lock().unwrap().push_back(json!({
        "events": [{
            "eventId": "ev-ci-2",
            "name": "github.pr.checks",
            "timestamp": "2026-12-03T12:01:00Z",
            "data": { "pr": 42, "action": "closed", "merged": true },
            "_meta": {
                "io.holon.inbox": {
                    "subject": "pr:42",
                    "groupKey": "pr:42:ci",
                    "summary": "PR #42 merged",
                    "wakeClass": "immediate",
                    "lifecycle": { "terminal": true }
                }
            }
        }],
        "cursor": "c-2",
        "truncated": false,
        "hasMore": false,
        "nextPollMs": 100
    }));

    let no_events_state = MockMcpState {
        advertise_events: false,
        ..Default::default()
    };

    let (good_base, good_server) = spawn_mock_mcp(good_state.clone()).await?;
    let (no_events_base, no_events_server) = spawn_mock_mcp(no_events_state.clone()).await?;

    let mut mcp_cfg = ConnectorConfigFile::default();
    for (id, url) in [
        ("github-work", format!("{good_base}/mcp")),
        ("github-personal", format!("{good_base}/mcp")),
        ("no-events", format!("{no_events_base}/mcp")),
    ] {
        mcp_cfg.instances.insert(
            id.into(),
            ConnectorInstanceConfigFile {
                enabled: true,
                description: None,
                transport: ConnectorTransportConfigFile::StreamableHttp { url },
                credential_profile: None,
                env: BTreeMap::new(),
                min_poll_interval_ms: Some(100),
                connect_timeout_ms: Some(5_000),
                request_timeout_ms: Some(5_000),
                close_timeout_ms: Some(2_000),
                idle_ttl_secs: None,
                session_scope: None,
                poll_scope: None,
                exclusive_keys: Vec::new(),
            },
        );
    }
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "github-work".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "github.pr.checks".into(),
            allowed_arguments: BTreeMap::from([("repo".into(), json!("holon-run/holon"))]),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec![],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "github-personal".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "github.pr.checks".into(),
            allowed_arguments: BTreeMap::from([("repo".into(), json!("me/personal"))]),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec![],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "no-events".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "github.pr.checks".into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec![],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;

    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();
    let subs_root = format!("{base}/api/control/agents/default/inbox/subscriptions");

    // 1. Overlapping instances without --installation return 409 ambiguous_source (0 hits).
    let ambig = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "event_name": "github.pr.checks",
                "arguments": { "repo": "holon-run/holon" }
            }))
            .send()
            .await?,
        StatusCode::CONFLICT,
    )
    .await?;
    assert_eq!(ambig["code"], "ambiguous_source");
    assert_eq!(
        ambig["candidates"],
        json!(["github-personal", "github-work", "no-events"])
    );
    assert_eq!(good_state.upstream_hits.load(Ordering::SeqCst), 0);

    // 2. Unconfigured connector fails closed with 404 source_unavailable (0 upstream hits),
    //    and an unknown event on an accessible connector is rejected after events/list.
    let unauthorized = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "github-unbound",
                "event_name": "github.pr.checks",
                "arguments": { "repo": "holon-run/holon" }
            }))
            .send()
            .await?,
        StatusCode::NOT_FOUND,
    )
    .await?;
    assert_eq!(unauthorized["code"], "source_unavailable");
    assert_eq!(good_state.upstream_hits.load(Ordering::SeqCst), 0);

    let denied = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "github-work",
                "event_name": "github.unknown",
                "arguments": { "repo": "evil/repo" }
            }))
            .send()
            .await?,
        StatusCode::NOT_FOUND,
    )
    .await?;
    assert_eq!(denied["code"], "source_unavailable");

    // 3. Server without io.modelcontextprotocol/events is rejected without calling events/*.
    let unsupported = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "no-events",
                "event_name": "github.pr.checks",
                "arguments": { "repo": "holon-run/holon" }
            }))
            .send()
            .await?,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await?;
    assert_eq!(unsupported["code"], "mcp_unsupported_capability");
    assert_eq!(no_events_state.poll_count.load(Ordering::SeqCst), 0);

    // 4. Valid subscription opens, drains both pages, persists checkpoint + gap_detected,
    //    applies _meta hints, and auto-retires on terminal event!
    let added = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "github-work",
                "event_name": "github.pr.checks",
                "arguments": { "repo": "holon-run/holon" },
                "retire_on_terminal": true
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(added["created"], true);
    assert_eq!(added["start_position"], 0);
    assert_eq!(added["delivery_mode"], "poll");
    assert_eq!(added["connector_id"], "github-work");
    assert!(added.get("installation_id").is_none());
    let binding_id = added["binding_id"].as_str().unwrap().to_string();

    // Wait for both pages to commit and binding to auto-retire (`paused`).
    let mut final_status = Value::Null;
    for _ in 0..40 {
        let status = expect_json(
            client
                .get(format!("{subs_root}/{binding_id}"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        final_status = status["subscription"].clone();
        if final_status["status"] == "paused" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(final_status["status"], "paused", "{final_status}");
    assert_eq!(final_status["connector_id"], "github-work");
    assert!(final_status.get("installation_id").is_none());
    assert_eq!(final_status["remote_checkpoint"], "c-2");
    assert_eq!(final_status["gap_detected"], true);
    assert_eq!(final_status["stop_reason"], "retired_on_terminal");
    assert!(
        final_status.get("last_error").is_none() || final_status["last_error"].is_null(),
        "normal terminal retirement must clear last_error: {final_status}"
    );

    // Ensure polling truly stopped after auto-retirement.
    let polls_at_retire = good_state.poll_count.load(Ordering::SeqCst);
    assert_eq!(polls_at_retire, 2);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        good_state.poll_count.load(Ordering::SeqCst),
        polls_at_retire
    );

    // Verify entries committed to inbox.db with normalized _meta fields & host provenance.
    let entries = expect_json(
        client
            .get(format!("{base}/api/control/agents/default/inbox/entries"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let items = entries["entries"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["latest"]["subject"], "pr:42");
    assert_eq!(items[0]["latest"]["group_key"], "pr:42:ci");
    assert_eq!(items[0]["latest"]["wake_class"], "immediate");
    assert_eq!(items[0]["latest"]["summary"], "All checks passed on PR #42");
    assert_eq!(
        items[0]["latest"]["provenance"]["authority_class"],
        "integration_signal"
    );
    assert_eq!(
        items[0]["latest"]["provenance"]["connector_id"],
        "github-work"
    );
    assert!(items[0]["latest"]["provenance"]
        .get("installation_id")
        .is_none());
    assert_eq!(items[1]["latest"]["summary"], "PR #42 merged");
    assert_eq!(items[1]["latest"]["provenance"]["terminal"], true);

    host.shutdown().await?;
    server.abort();
    good_server.abort();
    no_events_server.abort();
    Ok(())
}

#[tokio::test]
async fn mcp_subscription_arguments_are_not_limited_by_advisory_binding_hints() -> Result<()> {
    let state = MockMcpState::default();
    state.poll_pages.lock().unwrap().push_back(json!({
        "events": [{
            "eventId": "ev-repo-b-1",
            "name": "github.pr.checks",
            "timestamp": "2026-12-03T12:10:00Z",
            "data": { "repo": "other/repo", "pr": 7, "conclusion": "success" },
            "_meta": {
                "io.holon.inbox": {
                    "subject": "pr:7",
                    "groupKey": "pr:7:ci",
                    "summary": "CI passed for other/repo PR #7",
                    "wakeClass": "immediate"
                }
            }
        }],
        "cursor": "repo-b-1",
        "truncated": false,
        "hasMore": false,
        "nextPollMs": 100
    }));
    let (mcp_base, mcp_server) = spawn_mock_mcp(state).await?;

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "github-work".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp {
                url: format!("{mcp_base}/mcp"),
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "github-work".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "github.pr.checks".into(),
            allowed_arguments: BTreeMap::from([("repo".into(), json!("holon-run/holon"))]),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec![],
    });
    let persisted = HolonConfigFile {
        connectors: mcp_cfg.clone(),
        ..Default::default()
    };

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let config_path = persisted_config_path(&config.home_dir);
    save_persisted_config_at(&config_path, &persisted)?;
    config.stored_config = persisted;

    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();
    let subs_root = format!("{base}/api/control/agents/default/inbox/subscriptions");

    // The binding advertises repo=A, but a subscription for repo=B is admitted.
    let added = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "github-work",
                "event_name": "github.pr.checks",
                "arguments": { "repo": "other/repo" },
                "retire_on_terminal": false
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(added["created"], true);
    let binding_id = added["binding_id"].as_str().unwrap().to_string();

    // Admission does not rewrite the operator's advisory binding value.
    assert_eq!(
        load_persisted_config_at(&config_path)?.connectors.bindings,
        mcp_cfg.bindings
    );

    // The repo=B event is delivered and identifies its repository.
    let mut summary = Value::Null;
    for _ in 0..40 {
        let entries = expect_json(
            client
                .get(format!("{base}/api/control/agents/default/inbox/entries"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        if let Some(latest) = entries["entries"]
            .as_array()
            .and_then(|items| items.first())
            .map(|entry| entry["latest"].clone())
        {
            summary = latest["summary"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(summary, "CI passed for other/repo PR #7");

    // Poll workers recheck authorization on each batch; repo=B keeps the binding active.
    let status = expect_json(
        client
            .get(format!("{subs_root}/{binding_id}"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(status["subscription"]["status"], "active");

    // Removing the actual event binding still retires the running subscription.
    let mut removed = load_persisted_config_at(&config_path)?;
    removed.connectors.bindings[0].events.clear();
    save_persisted_config_at(&config_path, &removed)?;
    let mut retired = Value::Null;
    for _ in 0..60 {
        let status = expect_json(
            client
                .get(format!("{subs_root}/{binding_id}"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        retired = status["subscription"].clone();
        if retired["status"] == "paused" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(retired["status"], "paused", "{retired}");
    assert_eq!(retired["stop_reason"], "authorization_revoked", "{retired}");
    assert_eq!(
        retired["last_error"],
        "revoked: grant removed or installation unavailable"
    );

    host.shutdown().await?;
    server.abort();
    mcp_server.abort();
    Ok(())
}

#[tokio::test]
async fn mcp_subscription_stream_push_and_remove_fencing() -> Result<()> {
    let stream_state = MockMcpState::default();
    stream_state.stream_events.lock().unwrap().push(json!({
        "eventId": "feishu-ev-1",
        "name": "feishu.mentions",
        "timestamp": "2026-12-03T12:05:00Z",
        "cursor": "stream-c1",
        "data": { "chat_id": "oc_123", "text": "@bot deploy status?" },
        "_meta": {
            "io.holon.inbox": {
                "subject": "chat:oc_123",
                "groupKey": "feishu:oc_123",
                "summary": "Mention in chat oc_123",
                "wakeClass": "immediate"
            }
        }
    }));

    let (mock_base, mock_server) = spawn_mock_mcp(stream_state).await?;

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "feishu".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp {
                url: format!("{mock_base}/mcp"),
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "feishu".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "feishu.mentions".into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["stream".into()],
        }],
        tools: vec![],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;

    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();
    let subs_root = format!("{base}/api/control/agents/default/inbox/subscriptions");

    let added = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "feishu",
                "event_name": "feishu.mentions",
                "delivery": "stream"
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(added["delivery_mode"], "stream");
    let binding_id = added["binding_id"].as_str().unwrap().to_string();

    // Wait for stream event + heartbeat cursor to commit.
    let mut sub_status = Value::Null;
    for _ in 0..40 {
        let status = expect_json(
            client
                .get(format!("{subs_root}/{binding_id}"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        sub_status = status["subscription"].clone();
        if sub_status["status"] == "active" && sub_status["remote_checkpoint"] == "stream-c2" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sub_status["status"], "active", "{sub_status}");
    assert_eq!(sub_status["remote_checkpoint"], "stream-c2");

    let entries = expect_json(
        client
            .get(format!("{base}/api/control/agents/default/inbox/entries"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(entries["entries"].as_array().unwrap().len(), 1);
    assert_eq!(
        entries["entries"][0]["latest"]["summary"],
        "Mention in chat oc_123"
    );

    // Removing the subscription fences generation first and stops the stream worker.
    let removed = expect_json(
        client
            .delete(format!("{subs_root}/{binding_id}"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(removed["status"], "revoked");
    assert_eq!(removed["generation"], 2);

    host.shutdown().await?;
    server.abort();
    mock_server.abort();
    Ok(())
}

#[tokio::test]
async fn mcp_stdio_plugin_injects_holon_credential_and_reaps_cleanly() -> Result<()> {
    let stdio_script = r#"
import json, os, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method == "server/discover":
        # A legacy server rejects unknown methods instead of staying silent, so
        # the client's modern-protocol probe falls back immediately.
        resp = {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": "Method not found"}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-11-25",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "py-stdio-mcp", "version": "1.0.0" }
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": [{ "name": "check_env", "inputSchema": { "type": "object" } }]
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        seen = os.environ.get("PLUGIN_SECRET", "")
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "isError": False,
                "content": [{ "type": "text", "text": "ok" }],
                "structuredContent": { "secret_len": len(seen), "matched": seen == "holon-stdio-secret" }
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "py-stdio".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::Stdio {
                program: "python3".into(),
                args: vec!["-u".into(), "-c".into(), stdio_script.into()],
            },
            credential_profile: Some("stdio-cred".into()),
            env: BTreeMap::from([("PLUGIN_SECRET".into(), "{{secret}}".into())]),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "py-stdio".into(),
        events: vec![],
        tools: vec!["check_env".into()],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;

    let cred_path = credential_store_path(&config.home_dir);
    let mut store = CredentialStoreFile::default();
    store.profiles.insert(
        "stdio-cred".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, "holon-stdio-secret".into()),
    );
    save_credential_store_at(&cred_path, &store)?;

    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();

    let called = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/default/connectors/py-stdio/tools/call"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({ "tool_name": "check_env" }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(called["is_error"], false);
    assert_eq!(called["structured_content"]["matched"], true);
    assert_eq!(called["structured_content"]["secret_len"], 18);

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn stdio_mcp_supports_fields_only_credential_profile() -> Result<()> {
    let stdio_script = r#"
import json, os, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    req_id = req.get("id")
    if method == "server/discover":
        # A legacy server rejects unknown methods instead of staying silent, so
        # the client's modern-protocol probe falls back immediately.
        resp = {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": "Method not found"}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-11-25",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "py-fields-mcp", "version": "1.0.0" }
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        continue
    elif method == "tools/call":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "isError": False,
                "content": [{ "type": "text", "text": "ok" }],
                "structuredContent": {
                    "app_id": os.environ.get("APP_ID", ""),
                    "app_secret": os.environ.get("APP_SECRET", "")
                }
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "py-fields".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::Stdio {
                program: "python3".into(),
                args: vec!["-u".into(), "-c".into(), stdio_script.into()],
            },
            credential_profile: Some("fields-only".into()),
            env: BTreeMap::from([
                ("APP_ID".into(), "{{app_id}}".into()),
                ("APP_SECRET".into(), "{{app_secret}}".into()),
            ]),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "py-fields".into(),
        events: vec![],
        tools: vec!["check_fields".into()],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;

    let cred_path = credential_store_path(&config.home_dir);
    let mut store = CredentialStoreFile::default();
    let mut profile = CredentialProfileFile::new(CredentialKind::ApiKey, String::new());
    profile.fields.insert("app_id".into(), "cli-app-1".into());
    profile
        .fields
        .insert("app_secret".into(), "cli-sec-2".into());
    store.profiles.insert("fields-only".into(), profile);
    save_credential_store_at(&cred_path, &store)?;

    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();

    let called = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/default/connectors/py-fields/tools/call"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({ "tool_name": "check_fields" }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(called["structured_content"]["app_id"], "cli-app-1");
    assert_eq!(called["structured_content"]["app_secret"], "cli-sec-2");

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn persisted_empty_mcp_config_overrides_startup_grants() -> Result<()> {
    let state = MockMcpState::default();
    let (mcp_base, mcp_server) = spawn_mock_mcp(state).await?;

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "github-work".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp {
                url: format!("{mcp_base}/mcp"),
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "github-work".into(),
        events: vec![],
        tools: vec!["list_issues".into()],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;
    // Simulate removing all MCP bindings/instances via persisted config.json while running.
    save_persisted_config_at(
        &persisted_config_path(&config.home_dir),
        &HolonConfigFile::default(),
    )?;

    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();

    let instances = expect_json(
        client
            .get(format!("{base}/api/control/agents/default/connectors"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(instances["items"].as_array().unwrap().len(), 0);

    let denied = client
        .post(format!(
            "{base}/api/control/agents/default/connectors/github-work/tools/call"
        ))
        .bearer_auth(CONTROL_TOKEN)
        .json(&json!({ "tool_name": "list_issues" }))
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);

    host.shutdown().await?;
    server.abort();
    mcp_server.abort();
    Ok(())
}

#[tokio::test]
async fn readding_active_subscription_with_updated_options_restarts_worker() -> Result<()> {
    let state = MockMcpState::default();
    state.poll_pages.lock().unwrap().push_back(json!({
        "events": [{
            "eventId": "ev-initial",
            "name": "github.pr.checks",
            "timestamp": "2026-12-01T00:00:00Z",
            "data": { "kind": "opened" },
            "_meta": {
                "io.holon.inbox": {
                    "subject": "holon-run/holon#1",
                    "lifecycle": { "terminal": false }
                }
            }
        }],
        "cursor": "c1",
        "truncated": false,
        "hasMore": false,
        "nextPollMs": 50
    }));

    let (mcp_base, mcp_server) = spawn_mock_mcp(state.clone()).await?;
    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "github-work".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp {
                url: format!("{mcp_base}/mcp"),
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(50),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "github-work".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "github.pr.checks".into(),
            allowed_arguments: BTreeMap::from([("repo".into(), json!("holon-run/holon"))]),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec![],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;

    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();

    // Start subscription with retire_on_terminal=false.
    let added = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/default/inbox/subscriptions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "github-work",
                "event_name": "github.pr.checks",
                "arguments": { "repo": "holon-run/holon" },
                "retire_on_terminal": false
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let binding_id = added["binding_id"].as_str().unwrap().to_string();

    // Wait for initial event so the binding is active.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let status = expect_json(
            client
                .get(format!(
                    "{base}/api/control/agents/default/inbox/subscriptions/{binding_id}"
                ))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        if status["subscription"]["status"] == "active" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "binding did not activate: {status}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Re-add the active subscription with retire_on_terminal=true and confirm generation is preserved.
    let updated = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/default/inbox/subscriptions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "github-work",
                "event_name": "github.pr.checks",
                "arguments": { "repo": "holon-run/holon" },
                "retire_on_terminal": true
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(updated["created"], false);
    assert_eq!(updated["generation"], 1);

    // Enqueue a terminal event; the restarted worker must honor retire_on_terminal=true.
    state.poll_pages.lock().unwrap().push_back(json!({
        "events": [{
            "eventId": "ev-terminal",
            "name": "github.pr.checks",
            "timestamp": "2026-12-01T00:00:05Z",
            "data": { "kind": "merged" },
            "_meta": {
                "io.holon.inbox": {
                    "subject": "holon-run/holon#1",
                    "lifecycle": { "terminal": true }
                }
            }
        }],
        "cursor": "c2",
        "truncated": false,
        "hasMore": false,
        "nextPollMs": 50
    }));

    let retire_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let status = expect_json(
            client
                .get(format!(
                    "{base}/api/control/agents/default/inbox/subscriptions/{binding_id}"
                ))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        let sub = &status["subscription"];
        if sub["status"] == "paused" {
            assert_eq!(sub["retire_on_terminal"], true);
            assert_eq!(sub["stop_reason"], "retired_on_terminal");
            assert!(
                sub.get("last_error").is_none() || sub["last_error"].is_null(),
                "normal terminal retirement must clear last_error: {sub}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < retire_deadline,
            "restarted worker did not retire on terminal event: {status}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    host.shutdown().await?;
    server.abort();
    mcp_server.abort();
    Ok(())
}

const STATEFUL_STDIO_MCP_PY: &str = r#"
import json, os, sys

counter = 0

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method == "server/discover":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2026-07-28",
                "capabilities": { "tools": {}, "extensions": { "io.modelcontextprotocol/events": {} } },
                "serverInfo": { "name": "stateful-stdio-mcp", "version": "1.0.0" }
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-11-25",
                "capabilities": { "tools": {}, "extensions": { "io.modelcontextprotocol/events": {} } },
                "serverInfo": { "name": "stateful-stdio-mcp", "version": "1.0.0" }
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": [
                    { "name": "bump", "inputSchema": { "type": "object" } },
                    { "name": "admin_only", "inputSchema": { "type": "object" } }
                ]
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "events/list":
        resp = {"jsonrpc": "2.0", "id": req_id, "result": {
            "events": [{"name": "stateful.changed", "inputSchema": {"type": "object"}, "delivery": ["poll"]}]
        }}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        counter += 1
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "isError": False,
                "content": [{ "type": "text", "text": "ok" }],
                "structuredContent": {
                    "pid": os.getpid(),
                    "count": counter,
                    "token": os.environ.get("PLUGIN_TOKEN", "")
                }
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;

#[tokio::test]
async fn mcp_stdio_session_pool_reuses_state_enforces_scope_and_evicts_on_stop() -> Result<()> {
    let make_stdio = |idle_ttl_secs: Option<u64>, session_scope: Option<McpSessionScope>| {
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::Stdio {
                program: "python3".into(),
                args: vec!["-u".into(), "-c".into(), STATEFUL_STDIO_MCP_PY.into()],
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs,
            session_scope,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        }
    };

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg
        .instances
        .insert("ephemeral-stdio".into(), make_stdio(None, None));
    mcp_cfg
        .instances
        .insert("pooled-per-agent".into(), make_stdio(Some(60), None));
    mcp_cfg.instances.insert(
        "pooled-shared".into(),
        make_stdio(Some(60), Some(McpSessionScope::Shared)),
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "*".into(),
        connector_id: "ephemeral-stdio".into(),
        events: vec![],
        tools: vec!["bump".into()],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "*".into(),
        connector_id: "pooled-per-agent".into(),
        events: vec![],
        tools: vec!["bump".into()],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "pooled-shared".into(),
        events: vec![],
        tools: vec!["*".into()],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "agent-b".into(),
        connector_id: "pooled-shared".into(),
        events: vec![],
        tools: vec!["bump".into()],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let home = config.home_dir.clone();
    let pooled = mcp_cfg.instances["pooled-per-agent"].clone();
    config.stored_config.connectors = mcp_cfg;

    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();

    // 1. Default (idle_ttl_secs = None) stays ephemeral: fresh PID and counter == 1 each call.
    let eph1 = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/default/connectors/ephemeral-stdio/tools/call"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({ "tool_name": "bump" }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let eph2 = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/default/connectors/ephemeral-stdio/tools/call"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({ "tool_name": "bump" }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(eph1["structured_content"]["count"], 1);
    assert_eq!(eph2["structured_content"]["count"], 1);
    assert_ne!(
        eph1["structured_content"]["pid"],
        eph2["structured_content"]["pid"]
    );
    assert!(host.mcp_list_sessions().await.is_empty());

    // 2. Pooled per_agent (default scope): default agent reuses state/PID; agent-b is isolated.
    let pa1 = host
        .mcp_call_tool("default", "pooled-per-agent", "bump", None)
        .await?;
    let catalog = home.join("connectors/pooled-per-agent");
    let read_manifest = || -> Result<Value> {
        Ok(serde_json::from_slice(&std::fs::read(
            catalog.join("manifest.json"),
        )?)?)
    };
    assert_eq!(read_manifest()?["events_state"], "not_enumerated");
    assert!(!catalog.join("events/stateful.changed.json").exists());
    holon::mcp::schema::sync_installation(&home, "pooled-per-agent", &pooled).await?;
    assert_eq!(read_manifest()?["events_state"], "complete");
    assert!(catalog.join("events/stateful.changed.json").is_file());
    let pa2 = host
        .mcp_call_tool("default", "pooled-per-agent", "bump", None)
        .await?;
    let pb1 = host
        .mcp_call_tool("agent-b", "pooled-per-agent", "bump", None)
        .await?;
    assert_eq!(pa1.structured_content.as_ref().unwrap()["count"], 1);
    assert_eq!(pa2.structured_content.as_ref().unwrap()["count"], 2);
    assert_eq!(
        pa1.structured_content.as_ref().unwrap()["pid"],
        pa2.structured_content.as_ref().unwrap()["pid"]
    );
    assert_eq!(pb1.structured_content.as_ref().unwrap()["count"], 1);
    assert_ne!(
        pa1.structured_content.as_ref().unwrap()["pid"],
        pb1.structured_content.as_ref().unwrap()["pid"]
    );

    // 3. Pooled shared: authorized agents share one stateful process and see all declared tools,
    //    while unauthorized agents are denied connector access.
    let sh1 = host
        .mcp_call_tool("default", "pooled-shared", "bump", None)
        .await?;
    let sh2 = host
        .mcp_call_tool("agent-b", "pooled-shared", "bump", None)
        .await?;
    assert_eq!(sh1.structured_content.as_ref().unwrap()["count"], 1);
    assert_eq!(sh2.structured_content.as_ref().unwrap()["count"], 2);
    assert_eq!(
        sh1.structured_content.as_ref().unwrap()["pid"],
        sh2.structured_content.as_ref().unwrap()["pid"]
    );
    let default_tools = host.mcp_list_tools("default", "pooled-shared").await?;
    let agent_b_tools = host.mcp_list_tools("agent-b", "pooled-shared").await?;
    assert_eq!(default_tools.tools.len(), 2);
    assert_eq!(agent_b_tools.tools.len(), 2);
    let ungranted_err = host
        .mcp_list_tools("agent-ungranted", "pooled-shared")
        .await
        .expect_err("agent without connector access must be denied tools/list");
    assert!(matches!(
        ungranted_err,
        holon::mcp::McpHostError::GrantDenied(_)
    ));

    // 4. Stopping the default agent evicts its per_agent session without touching agent-b or shared.
    assert_eq!(host.mcp_list_sessions().await.len(), 3);
    host.control_public_agent("default", holon::types::ControlAction::Stop)
        .await?;
    let remaining = host.mcp_list_sessions().await;
    assert_eq!(remaining.len(), 2);
    assert!(remaining
        .iter()
        .all(|s| !s.session_key.starts_with("agent:default|")));

    // 5. Host shutdown cleanly closes and clears all remaining pooled sessions.
    host.shutdown().await?;
    assert!(host.mcp_list_sessions().await.is_empty());
    server.abort();
    Ok(())
}

#[tokio::test]
async fn mcp_session_pool_evicts_on_credential_rotation_exclusive_key_and_disable() -> Result<()> {
    let make_pooled = |exclusive_key: &str| ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::Stdio {
            program: "python3".into(),
            args: vec!["-u".into(), "-c".into(), STATEFUL_STDIO_MCP_PY.into()],
        },
        credential_profile: Some("pool-cred".into()),
        env: BTreeMap::from([("PLUGIN_TOKEN".into(), "{{secret}}".into())]),
        min_poll_interval_ms: Some(100),
        connect_timeout_ms: Some(5_000),
        request_timeout_ms: Some(5_000),
        close_timeout_ms: Some(2_000),
        idle_ttl_secs: Some(60),
        session_scope: Some(McpSessionScope::PerAgent),
        poll_scope: None,
        exclusive_keys: vec![exclusive_key.into()],
    };

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg
        .instances
        .insert("pooled-a".into(), make_pooled("browser-profile:alpha"));
    mcp_cfg
        .instances
        .insert("pooled-b".into(), make_pooled("browser-profile:alpha"));
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "pooled-a".into(),
        events: vec![],
        tools: vec!["bump".into()],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "pooled-b".into(),
        events: vec![],
        tools: vec!["bump".into()],
    });

    let config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let cfg_path = persisted_config_path(&config.home_dir);
    let mut persisted = HolonConfigFile::default();
    persisted.connectors = mcp_cfg;
    save_persisted_config_at(&cfg_path, &persisted)?;

    let cred_path = credential_store_path(&config.home_dir);
    let mut store = CredentialStoreFile::default();
    store.profiles.insert(
        "pool-cred".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, "secret-v1".into()),
    );
    save_credential_store_at(&cred_path, &store)?;

    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();

    // Initial two calls reuse the same pooled process with secret-v1.
    let call1 = host
        .mcp_call_tool("default", "pooled-a", "bump", None)
        .await?;
    let call2 = host
        .mcp_call_tool("default", "pooled-a", "bump", None)
        .await?;
    assert_eq!(
        call1.structured_content.as_ref().unwrap()["token"],
        "secret-v1"
    );
    assert_eq!(call2.structured_content.as_ref().unwrap()["count"], 2);
    assert_eq!(
        call1.structured_content.as_ref().unwrap()["pid"],
        call2.structured_content.as_ref().unwrap()["pid"]
    );
    // Session keys must never expose raw secret values.
    for snap in host.mcp_list_sessions().await {
        assert!(!snap.session_key.contains("secret-v1"));
    }

    // Rotating the credential in credentials.json changes the fingerprint and evicts the old session.
    store.profiles.insert(
        "pool-cred".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, "secret-v2".into()),
    );
    save_credential_store_at(&cred_path, &store)?;

    let call3 = host
        .mcp_call_tool("default", "pooled-a", "bump", None)
        .await?;
    assert_eq!(
        call3.structured_content.as_ref().unwrap()["token"],
        "secret-v2"
    );
    assert_eq!(call3.structured_content.as_ref().unwrap()["count"], 1);
    assert_ne!(
        call1.structured_content.as_ref().unwrap()["pid"],
        call3.structured_content.as_ref().unwrap()["pid"]
    );
    assert_eq!(host.mcp_list_sessions().await.len(), 1);

    // Calling pooled-b with the same exclusive_key evicts pooled-a before spawning pooled-b.
    let call_b = host
        .mcp_call_tool("default", "pooled-b", "bump", None)
        .await?;
    assert_eq!(call_b.structured_content.as_ref().unwrap()["count"], 1);
    let active = host.mcp_list_sessions().await;
    assert_eq!(active.len(), 1);
    assert!(active[0].session_key.contains("|inst:pooled-b|"));

    // Disabling pooled-b in config.json immediately rejects calls and evicts the lingering session.
    persisted
        .connectors
        .instances
        .get_mut("pooled-b")
        .unwrap()
        .enabled = false;
    save_persisted_config_at(&cfg_path, &persisted)?;

    let denied = client
        .post(format!(
            "{base}/api/control/agents/default/connectors/pooled-b/tools/call"
        ))
        .bearer_auth(CONTROL_TOKEN)
        .json(&json!({ "tool_name": "bump" }))
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    assert!(host.mcp_list_sessions().await.is_empty());

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn exclusive_consumption_declaration_fails_closed_without_legacy_worker() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let poll_calls = Arc::new(AtomicUsize::new(0));
    let poll_calls_srv = poll_calls.clone();

    let app = Router::new().route(
        "/mcp",
        post(move |Json(rpc): Json<Value>| {
            let poll_calls = poll_calls_srv.clone();
            async move {
                let id = rpc["id"].clone();
                let method = rpc["method"].as_str().unwrap_or("");
                let body = match method {
                    "server/discover" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "supportedVersions": ["2026-07-28"],
                            "capabilities": {
                                "extensions": { "io.modelcontextprotocol/events": {} }
                            },
                            "serverInfo": { "name": "exclusive-guard-test", "version": "1.0.0" }
                        }
                    }),
                    "events/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "events": [
                                {
                                    "name": "telegram.bot.updates",
                                    "delivery": ["poll"],
                                    "_meta": {
                                        "io.holon.consumption": {
                                            "schemaVersion": 1,
                                            "mode": "exclusive_single_consumer",
                                            "recovery": "offset"
                                        }
                                    }
                                },
                                {
                                    "name": "feishu.chat.messages",
                                    "delivery": ["poll"],
                                    "_meta": {
                                        "io.holon.consumption": {
                                            "schemaVersion": 2,
                                            "mode": "exclusive_single_consumer",
                                            "recovery": "live_only"
                                        }
                                    }
                                },
                                {
                                    "name": "github.pr.activity",
                                    "delivery": ["poll"],
                                    "_meta": {
                                        "io.holon.consumption": {
                                            "schemaVersion": 1,
                                            "mode": "replayable"
                                        }
                                    }
                                }
                            ]
                        }
                    }),
                    "events/poll" => {
                        poll_calls.fetch_add(1, Ordering::SeqCst);
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "events": [],
                                "cursor": "gh_cur_1",
                                "hasMore": false,
                                "nextPollMs": 200
                            }
                        })
                    }
                    _ => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": "method not found" }
                    }),
                };
                (StatusCode::OK, Json(body))
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/mcp", listener.local_addr()?);
    let mock_server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "guard-mcp".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp { url },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "guard-mcp".into(),
        events: [
            "telegram.bot.updates",
            "feishu.chat.messages",
            "github.pr.activity",
        ]
        .into_iter()
        .map(|name| McpEventBindingConfigFile {
            event_name: name.into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["poll".into()],
        })
        .collect(),
        tools: vec![],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;
    let (host, _base, server) = spawn_server_with_config(config).await?;

    // Explicit v1 exclusive declaration must fail closed before #5476 enables durable fan-out.
    let err_v1 = host
        .mcp_add_subscription(
            "default",
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("guard-mcp".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_v1, holon::mcp::McpHostError::UnsupportedCapability(_)),
        "expected UnsupportedCapability, got {err_v1:?}"
    );

    // Unsupported schemaVersion must also fail closed without spawning any worker.
    let err_v2 = host
        .mcp_add_subscription(
            "default",
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("guard-mcp".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_v2, holon::mcp::McpHostError::UnsupportedCapability(_)),
        "expected UnsupportedCapability, got {err_v2:?}"
    );

    assert!(host.mcp_list_subscriptions("default").await?.is_empty());
    assert_eq!(poll_calls.load(Ordering::SeqCst), 0);

    // Explicit replayable mode remains unaffected on the existing poll path.
    let replayable = host
        .mcp_add_subscription(
            "default",
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "github.pr.activity".into(),
                connector_id: Some("guard-mcp".into()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(replayable.delivery_mode, "poll");

    host.shutdown().await?;
    server.abort();
    mock_server.abort();
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn known_exclusive_installation_missing_consumption_declaration_fails_closed() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::tempdir()?;
    let poll_log = scratch.path().join("polls.log");
    let program = scratch.path().join("agentinbox-telegram-mcp");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, pathlib, sys
LOG = pathlib.Path({log:?})
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method in ("server/discover", "initialize"):
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "supportedVersions": ["2026-07-28"],
                "protocolVersion": "2025-11-25",
                "capabilities": {{"extensions": {{"io.modelcontextprotocol/events": {{}}}}}},
                "serverInfo": {{"name": "agentinbox-telegram-mcp", "version": "0.1.0"}}
            }}
        }})
    elif method in ("notifications/initialized", "notifications/cancelled"):
        continue
    elif method == "events/list":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "events": [
                    {{"name": "telegram.bot.updates", "delivery": ["poll"]}}
                ]
            }}
        }})
    elif method == "events/poll":
        with LOG.open("a", encoding="utf-8") as fh:
            fh.write("poll\n")
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"events": [], "cursor": None, "hasMore": False}}}})
"#,
        log = poll_log.to_str().unwrap(),
    );
    std::fs::write(&program, script)?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))?;

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "tg-legacy".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::Stdio {
                program: program.to_string_lossy().into_owned(),
                args: Vec::new(),
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "tg-legacy".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "telegram.bot.updates".into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec![],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;
    let (host, _base, server) = spawn_server_with_config(config).await?;

    let err = host
        .mcp_add_subscription(
            "default",
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg-legacy".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, holon::mcp::McpHostError::UnsupportedCapability(_)),
        "expected UnsupportedCapability for known exclusive installation missing declaration, got {err:?}"
    );
    assert!(host.mcp_list_subscriptions("default").await?.is_empty());
    assert!(
        !poll_log.exists(),
        "known exclusive installation missing declaration must never start a legacy poll worker"
    );

    // Also verify persisted recovery (spawn_mcp_subscriptions) and connector reload
    // (mcp_restart_connector_sessions) fail closed with degraded health and zero polls.
    let persisted_id = holon_inbox::mcp_subscription_binding_id(
        "default",
        "tg-legacy",
        "telegram.bot.updates",
        "{}",
    );
    let seed_id = persisted_id.clone();
    host.with_inbox(move |store| {
        store.ensure_mcp_subscription_binding(
            "default",
            &seed_id,
            holon_inbox::McpSubscriptionOptions {
                notify_policy: holon_inbox::NotifyPolicy::Coalesced,
                quiet_window_ms: 0,
                max_hold_ms: 0,
                config: json!({
                    "connector_id": "tg-legacy",
                    "event_name": "telegram.bot.updates",
                    "delivery_mode": "poll",
                    "arguments": {}
                }),
            },
            chrono::Utc::now(),
        )?;
        Ok(())
    })
    .await?;

    host.spawn_mcp_subscriptions();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let status = host
            .mcp_subscription_status("default", &persisted_id)
            .await?;
        if status.status == holon_inbox::BindingStatus::Degraded {
            let err = status.last_error.as_deref().unwrap_or("");
            assert!(
                err.contains("explicit migration") || err.contains("known exclusive"),
                "unexpected degraded error for persisted known-exclusive binding: {err}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "persisted known-exclusive binding did not degrade on startup recovery: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !poll_log.exists(),
        "persisted known-exclusive binding must never invoke events/poll on startup recovery"
    );

    let restart = host.mcp_restart_connector_sessions("tg-legacy").await?;
    assert_eq!(restart.restarted_subscription_workers, 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !poll_log.exists(),
        "connector reload on known-exclusive binding must never invoke events/poll"
    );

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn connector_reload_fails_closed_when_plugin_declares_exclusive_contract() -> Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let poll_calls = Arc::new(AtomicUsize::new(0));
    let advertise_exclusive = Arc::new(AtomicBool::new(false));
    let poll_calls_srv = poll_calls.clone();
    let exclusive_srv = advertise_exclusive.clone();

    let app = Router::new().route(
        "/mcp",
        post(move |Json(rpc): Json<Value>| {
            let poll_calls = poll_calls_srv.clone();
            let exclusive = exclusive_srv.clone();
            async move {
                let id = rpc["id"].clone();
                let method = rpc["method"].as_str().unwrap_or("");
                let body = match method {
                    "server/discover" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "supportedVersions": ["2026-07-28"],
                            "capabilities": {
                                "extensions": { "io.modelcontextprotocol/events": {} }
                            },
                            "serverInfo": { "name": "reload-guard-mcp", "version": "1.0.0" }
                        }
                    }),
                    "events/list" => {
                        let descriptor = if exclusive.load(Ordering::SeqCst) {
                            json!({
                                "name": "custom.source.events",
                                "delivery": ["poll"],
                                "_meta": {
                                    "io.holon.consumption": {
                                        "schemaVersion": 1,
                                        "mode": "exclusive_single_consumer",
                                        "recovery": "offset"
                                    }
                                }
                            })
                        } else {
                            json!({
                                "name": "custom.source.events",
                                "delivery": ["poll"]
                            })
                        };
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "events": [descriptor] }
                        })
                    }
                    "events/poll" => {
                        poll_calls.fetch_add(1, Ordering::SeqCst);
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "events": [],
                                "cursor": "cur_1",
                                "hasMore": false,
                                "nextPollMs": 100
                            }
                        })
                    }
                    _ => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": "method not found" }
                    }),
                };
                (StatusCode::OK, Json(body))
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/mcp", listener.local_addr()?);
    let mock_server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "reload-guard".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp { url },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "reload-guard".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "custom.source.events".into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec![],
    });

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;
    let (host, _base, server) = spawn_server_with_config(config).await?;

    let added = host
        .mcp_add_subscription(
            "default",
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "custom.source.events".into(),
                connector_id: Some("reload-guard".into()),
                ..Default::default()
            },
        )
        .await?;

    // Wait for initial replayable poll to succeed.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while poll_calls.load(Ordering::SeqCst) == 0 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Plugin upgrades to declare exclusive_single_consumer; trigger connector reload.
    advertise_exclusive.store(true, Ordering::SeqCst);
    let _ = host.mcp_restart_connector_sessions("reload-guard").await?;
    let polls_after_restart = poll_calls.load(Ordering::SeqCst);

    // Worker must detect the exclusive declaration on connect, degrade, and stop without polling.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let status = host
            .mcp_subscription_status("default", &added.binding_id)
            .await?;
        if status.status == holon_inbox::BindingStatus::Degraded {
            let err = status.last_error.as_deref().unwrap_or("");
            assert!(
                err.contains("exclusive_single_consumer") && err.contains("migrate"),
                "unexpected degraded error on exclusive contract reload: {err}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "reloaded worker did not fail closed on exclusive declaration: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        poll_calls.load(Ordering::SeqCst),
        polls_after_restart,
        "reloaded worker must not issue events/poll after plugin declares exclusive contract"
    );

    host.shutdown().await?;
    server.abort();
    mock_server.abort();
    Ok(())
}

#[tokio::test]
async fn mcp_subscription_poll_and_stream_terminal_ttl_and_isolation() -> Result<()> {
    // ── Part 1: Normal poll (terminal + retire_on_terminal=false + TTL + sibling isolation) ──
    let poll_terminal_state = MockMcpState::default();
    poll_terminal_state
        .poll_pages
        .lock()
        .unwrap()
        .push_back(json!({
            "events": [
                {
                    "eventId": "poll-ev-1",
                    "name": "github.pr.checks",
                    "timestamp": "2026-12-03T12:00:00Z",
                    "data": { "state": "open" },
                    "_meta": {
                        "io.holon.inbox": {
                            "subject": "pr:5491",
                            "summary": "PR opened",
                            "wakeClass": "immediate"
                        }
                    }
                },
                {
                    "eventId": "poll-ev-2-terminal",
                    "name": "github.pr.checks",
                    "timestamp": "2026-12-03T12:01:00Z",
                    "data": { "state": "merged" },
                    "_meta": {
                        "io.holon.inbox": {
                            "subject": "pr:5491",
                            "summary": "PR merged",
                            "wakeClass": "immediate",
                            "lifecycle": { "terminal": true }
                        }
                    }
                }
            ],
            "cursor": "p-c1",
            "hasMore": false,
            "truncated": true,
            "nextPollMs": 80
        }));

    let poll_keep_state = MockMcpState::default();
    {
        let mut pages = poll_keep_state.poll_pages.lock().unwrap();
        pages.push_back(json!({
            "events": [{
                "eventId": "keep-ev-1-terminal",
                "name": "github.pr.checks",
                "timestamp": "2026-12-03T12:00:00Z",
                "data": { "state": "closed" },
                "_meta": {
                    "io.holon.inbox": {
                        "subject": "pr:5492",
                        "summary": "PR closed (keep polling)",
                        "wakeClass": "immediate",
                        "lifecycle": { "terminal": true }
                    }
                }
            }],
            "cursor": "k-c1",
            "hasMore": false,
            "nextPollMs": 80
        }));
        pages.push_back(json!({
            "events": [{
                "eventId": "keep-ev-2-reopened",
                "name": "github.pr.checks",
                "timestamp": "2026-12-03T12:01:00Z",
                "data": { "state": "reopened" },
                "_meta": {
                    "io.holon.inbox": {
                        "subject": "pr:5492",
                        "summary": "PR reopened",
                        "wakeClass": "immediate"
                    }
                }
            }],
            "cursor": "k-c2",
            "hasMore": false,
            "nextPollMs": 80
        }));
    }

    let poll_ttl_state = MockMcpState::default();
    poll_ttl_state.poll_pages.lock().unwrap().push_back(json!({
        "events": [{
            "eventId": "ttl-poll-ev-1",
            "name": "github.pr.checks",
            "timestamp": "2026-12-03T12:00:00Z",
            "data": { "state": "open" },
            "_meta": {
                "io.holon.inbox": {
                    "subject": "pr:5493",
                    "summary": "PR before TTL",
                    "wakeClass": "immediate"
                }
            }
        }],
        "cursor": "t-c1",
        "hasMore": false,
        "nextPollMs": 120
    }));

    // ── Part 2: Stream (terminal + retire_on_terminal=false + TTL + sibling isolation) ──
    let stream_terminal_state = MockMcpState::default();
    stream_terminal_state
        .stream_events
        .lock()
        .unwrap()
        .push(json!({
            "eventId": "stream-term-ev-1",
            "name": "feishu.mentions",
            "timestamp": "2026-12-03T12:05:00Z",
            "cursor": "st-c1",
            "data": { "state": "closed" },
            "_meta": {
                "io.holon.inbox": {
                    "subject": "thread:term",
                    "summary": "Terminal stream event",
                    "wakeClass": "immediate",
                    "lifecycle": { "terminal": true }
                }
            }
        }));

    let stream_ttl_state = MockMcpState::default();
    stream_ttl_state.stream_events.lock().unwrap().push(json!({
        "eventId": "stream-ttl-ev-1",
        "name": "feishu.mentions",
        "timestamp": "2026-12-03T12:05:00Z",
        "cursor": "st-ttl-c1",
        "data": { "state": "open" },
        "_meta": {
            "io.holon.inbox": {
                "subject": "thread:ttl",
                "summary": "Stream event before TTL",
                "wakeClass": "immediate"
            }
        }
    }));

    let (poll_term_base, poll_term_srv) = spawn_mock_mcp(poll_terminal_state.clone()).await?;
    let (poll_keep_base, poll_keep_srv) = spawn_mock_mcp(poll_keep_state.clone()).await?;
    let (poll_ttl_base, poll_ttl_srv) = spawn_mock_mcp(poll_ttl_state.clone()).await?;
    let (stream_term_base, stream_term_srv) = spawn_mock_mcp(stream_terminal_state.clone()).await?;
    let (stream_ttl_base, stream_ttl_srv) = spawn_mock_mcp(stream_ttl_state.clone()).await?;

    let make_http_instance = |url: String| ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::StreamableHttp { url },
        credential_profile: None,
        env: BTreeMap::new(),
        min_poll_interval_ms: Some(80),
        connect_timeout_ms: Some(5_000),
        request_timeout_ms: Some(5_000),
        close_timeout_ms: Some(2_000),
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };

    let mut mcp_cfg = ConnectorConfigFile::default();
    for (id, base_url, event_name, delivery) in [
        ("poll-term", poll_term_base, "github.pr.checks", "poll"),
        ("poll-keep", poll_keep_base, "github.pr.checks", "poll"),
        ("poll-ttl", poll_ttl_base, "github.pr.checks", "poll"),
        ("stream-term", stream_term_base, "feishu.mentions", "stream"),
        ("stream-ttl", stream_ttl_base, "feishu.mentions", "stream"),
    ] {
        mcp_cfg
            .instances
            .insert(id.into(), make_http_instance(format!("{base_url}/mcp")));
        mcp_cfg.bindings.push(ConnectorBindingConfigFile {
            agent_id: "default".into(),
            connector_id: id.into(),
            events: vec![McpEventBindingConfigFile {
                event_name: event_name.into(),
                allowed_arguments: BTreeMap::new(),
                allowed_delivery: vec![delivery.into()],
            }],
            tools: vec![],
        });
    }

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors = mcp_cfg;
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();
    let subs_root = format!("{base}/api/control/agents/default/inbox/subscriptions");

    let add_sub = |body: Value| {
        let client = &client;
        let subs_root = &subs_root;
        async move {
            let resp = expect_json(
                client
                    .post(subs_root)
                    .bearer_auth(CONTROL_TOKEN)
                    .json(&body)
                    .send()
                    .await?,
                StatusCode::OK,
            )
            .await?;
            Ok::<String, anyhow::Error>(resp["binding_id"].as_str().unwrap().to_string())
        }
    };

    let poll_term_id = add_sub(json!({
        "connector_id": "poll-term",
        "event_name": "github.pr.checks",
        "arguments": { "repo": "holon-run/holon" },
        "delivery": "poll",
        "retire_on_terminal": true
    }))
    .await?;
    let poll_keep_id = add_sub(json!({
        "connector_id": "poll-keep",
        "event_name": "github.pr.checks",
        "arguments": { "repo": "holon-run/holon" },
        "delivery": "poll",
        "retire_on_terminal": false
    }))
    .await?;
    let poll_ttl_id = add_sub(json!({
        "connector_id": "poll-ttl",
        "event_name": "github.pr.checks",
        "arguments": { "repo": "holon-run/holon" },
        "delivery": "poll",
        "retire_on_terminal": false,
        "ttl_ms": 450
    }))
    .await?;
    let stream_term_id = add_sub(json!({
        "connector_id": "stream-term",
        "event_name": "feishu.mentions",
        "arguments": { "mode": "retire" },
        "delivery": "stream",
        "retire_on_terminal": true
    }))
    .await?;
    let stream_keep_id = add_sub(json!({
        "connector_id": "stream-term",
        "event_name": "feishu.mentions",
        "arguments": { "mode": "keep" },
        "delivery": "stream",
        "retire_on_terminal": false
    }))
    .await?;
    let stream_ttl_id = add_sub(json!({
        "connector_id": "stream-ttl",
        "event_name": "feishu.mentions",
        "delivery": "stream",
        "retire_on_terminal": false,
        "ttl_ms": 500
    }))
    .await?;

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let p_term = host
                .mcp_subscription_status("default", &poll_term_id)
                .await?;
            let p_keep = host
                .mcp_subscription_status("default", &poll_keep_id)
                .await?;
            let p_ttl = host
                .mcp_subscription_status("default", &poll_ttl_id)
                .await?;
            let s_term = host
                .mcp_subscription_status("default", &stream_term_id)
                .await?;
            let s_keep = host
                .mcp_subscription_status("default", &stream_keep_id)
                .await?;
            let s_ttl = host
                .mcp_subscription_status("default", &stream_ttl_id)
                .await?;

            if p_term.status == holon_inbox::BindingStatus::Paused
                && matches!(
                    p_keep.remote_checkpoint.as_deref(),
                    Some("k-c2" | "idle-cursor")
                )
                && p_ttl.status == holon_inbox::BindingStatus::Paused
                && s_term.status == holon_inbox::BindingStatus::Paused
                && s_keep.remote_checkpoint.as_deref() == Some("stream-c2")
                && s_ttl.status == holon_inbox::BindingStatus::Paused
            {
                break Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await??;

    let p_term = host
        .mcp_subscription_status("default", &poll_term_id)
        .await?;
    assert_eq!(p_term.status, holon_inbox::BindingStatus::Paused);
    assert_eq!(
        p_term.stop_reason,
        Some(holon_inbox::BindingStopReason::RetiredOnTerminal)
    );
    assert_eq!(p_term.last_error, None);
    assert_eq!(p_term.remote_checkpoint.as_deref(), Some("p-c1"));
    assert!(p_term.gap_detected);

    let p_ttl = host
        .mcp_subscription_status("default", &poll_ttl_id)
        .await?;
    assert_eq!(p_ttl.status, holon_inbox::BindingStatus::Paused);
    assert_eq!(
        p_ttl.stop_reason,
        Some(holon_inbox::BindingStopReason::Expired)
    );
    assert_eq!(p_ttl.last_error, None);
    assert!(
        matches!(
            p_ttl.remote_checkpoint.as_deref(),
            Some("t-c1" | "idle-cursor")
        ),
        "unexpected p_ttl checkpoint: {:?}",
        p_ttl.remote_checkpoint
    );

    let p_keep = host
        .mcp_subscription_status("default", &poll_keep_id)
        .await?;
    assert_eq!(p_keep.status, holon_inbox::BindingStatus::Active);
    assert_eq!(p_keep.stop_reason, None);
    assert_eq!(p_keep.last_error, None);

    let s_term = host
        .mcp_subscription_status("default", &stream_term_id)
        .await?;
    assert_eq!(s_term.status, holon_inbox::BindingStatus::Paused);
    assert_eq!(
        s_term.stop_reason,
        Some(holon_inbox::BindingStopReason::RetiredOnTerminal)
    );
    assert_eq!(s_term.last_error, None);
    assert_eq!(s_term.remote_checkpoint.as_deref(), Some("st-c1"));

    let s_keep = host
        .mcp_subscription_status("default", &stream_keep_id)
        .await?;
    assert_eq!(s_keep.status, holon_inbox::BindingStatus::Active);
    assert_eq!(s_keep.stop_reason, None);
    assert_eq!(s_keep.last_error, None);
    assert_eq!(s_keep.remote_checkpoint.as_deref(), Some("stream-c2"));

    let s_ttl = host
        .mcp_subscription_status("default", &stream_ttl_id)
        .await?;
    assert_eq!(s_ttl.status, holon_inbox::BindingStatus::Paused);
    assert_eq!(
        s_ttl.stop_reason,
        Some(holon_inbox::BindingStopReason::Expired)
    );
    assert_eq!(s_ttl.last_error, None);

    let term_polls_before = poll_terminal_state.poll_count.load(Ordering::SeqCst);
    let ttl_polls_before = poll_ttl_state.poll_count.load(Ordering::SeqCst);
    let keep_polls_before = poll_keep_state.poll_count.load(Ordering::SeqCst);
    let stream_ttl_opens_before = stream_ttl_state.stream_count.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(260)).await;
    assert_eq!(
        poll_terminal_state.poll_count.load(Ordering::SeqCst),
        term_polls_before,
        "retired poll worker must stop polling"
    );
    assert_eq!(
        poll_ttl_state.poll_count.load(Ordering::SeqCst),
        ttl_polls_before,
        "expired poll worker must stop polling"
    );
    assert_eq!(
        stream_ttl_state.stream_count.load(Ordering::SeqCst),
        stream_ttl_opens_before,
        "expired stream worker must not reconnect"
    );
    assert!(
        poll_keep_state.poll_count.load(Ordering::SeqCst) > keep_polls_before,
        "sibling retire_on_terminal=false poll worker must continue polling"
    );

    let entries = expect_json(
        client
            .get(format!("{base}/api/control/agents/default/inbox/entries"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let entry_ids: Vec<String> = entries["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            e["latest"]["entry"]["entry_id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(
        entry_ids.len(),
        8,
        "all committed entries preserved: {entries}"
    );
    let acked = expect_json(
        client
            .post(format!("{base}/api/control/agents/default/inbox/ack"))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({ "entry_ids": entry_ids }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(acked["acked_count"], 8);

    host.shutdown().await?;
    server.abort();
    poll_term_srv.abort();
    poll_keep_srv.abort();
    poll_ttl_srv.abort();
    stream_term_srv.abort();
    stream_ttl_srv.abort();
    Ok(())
}
