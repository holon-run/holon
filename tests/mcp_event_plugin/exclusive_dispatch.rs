//! Offline MCP-boundary + real temporary `inbox.db` integration and regression
//! tests for exclusive single-consumer event sources (`#5476`).

use super::*;
use anyhow::{ensure, Result};
use chrono::Utc;
use holon::host::RuntimeHost;
use holon_inbox::{BindingFilters, BindingStatus, EventFilter, EventMatch, InboxConfig, ReadQuery};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

const AGENT_A: &str = "default";
const AGENT_B: &str = "agent-b";
const AGENT_C: &str = "agent-c";
const AGENT_D: &str = "agent-d";
const AGENT_UNGRANTED: &str = "agent-ungranted";

#[derive(Clone)]
struct FakeExclusiveMcp {
    recovery: String,
    principal_id: String,
    expected_bearer: Arc<Mutex<Option<String>>>,
    /// Ordered pages returned by `events/collect`.
    collect_pages: Arc<Mutex<VecDeque<Value>>>,
    /// Optional offset-style cursor-keyed page returned whenever `events/collect`
    /// sends the matching `cursor` (simulating an offset upstream until cursor advances).
    sticky_cursor_page: Arc<Mutex<Option<(Option<String>, Value)>>>,
    /// Structured JSON-RPC errors injected before normal collect pages.
    collect_errors: Arc<Mutex<VecDeque<Value>>>,
    /// Optional scripted outcomes for `events/resolve` (`None` = succeed, `Some(err)` = return error).
    resolve_outcomes: Arc<Mutex<VecDeque<Option<Value>>>>,
    /// Recorded `events/collect` requests `(cursor, stream_id)`.
    collect_log: Arc<Mutex<Vec<(Option<String>, String)>>>,
    /// Number of in-flight `events/collect` calls (for concurrent 409 detection).
    in_flight_collects: Arc<AtomicUsize>,
    concurrent_409_count: Arc<AtomicUsize>,
    /// Legacy `events/poll` exclusive queue (each event popped once -> split consumption).
    legacy_queue: Arc<Mutex<VecDeque<Value>>>,
    legacy_poll_delay_ms: Arc<AtomicUsize>,
    legacy_in_flight: Arc<AtomicUsize>,
    legacy_409_count: Arc<AtomicUsize>,
    legacy_poll_calls: Arc<AtomicUsize>,
    resolve_calls: Arc<AtomicUsize>,
    tool_calls: Arc<AtomicUsize>,
    /// Optional hold gate for `events/collect` to pause collection deterministically.
    collect_gate: Arc<Mutex<Option<Arc<Notify>>>>,
    collect_entered: Arc<Mutex<Option<Arc<Notify>>>>,
    hold_collect: Arc<AtomicBool>,
    /// Optional conflict mode on `events/resolve` (returns different intakeScopeDigest).
    alt_scope_digest: Arc<Mutex<Option<String>>>,
    /// Optional toggle for `switch.test.event` declaring exclusive vs replayable.
    switch_event_exclusive: Arc<AtomicBool>,
}

impl FakeExclusiveMcp {
    fn new(recovery: &str, principal_id: &str) -> Self {
        Self {
            recovery: recovery.to_owned(),
            principal_id: principal_id.to_owned(),
            expected_bearer: Arc::new(Mutex::new(None)),
            collect_pages: Arc::new(Mutex::new(VecDeque::new())),
            sticky_cursor_page: Arc::new(Mutex::new(None)),
            collect_errors: Arc::new(Mutex::new(VecDeque::new())),
            resolve_outcomes: Arc::new(Mutex::new(VecDeque::new())),
            collect_log: Arc::new(Mutex::new(Vec::new())),
            in_flight_collects: Arc::new(AtomicUsize::new(0)),
            concurrent_409_count: Arc::new(AtomicUsize::new(0)),
            legacy_queue: Arc::new(Mutex::new(VecDeque::new())),
            legacy_poll_delay_ms: Arc::new(AtomicUsize::new(0)),
            legacy_in_flight: Arc::new(AtomicUsize::new(0)),
            legacy_409_count: Arc::new(AtomicUsize::new(0)),
            legacy_poll_calls: Arc::new(AtomicUsize::new(0)),
            resolve_calls: Arc::new(AtomicUsize::new(0)),
            tool_calls: Arc::new(AtomicUsize::new(0)),
            collect_gate: Arc::new(Mutex::new(None)),
            collect_entered: Arc::new(Mutex::new(None)),
            hold_collect: Arc::new(AtomicBool::new(false)),
            alt_scope_digest: Arc::new(Mutex::new(None)),
            switch_event_exclusive: Arc::new(AtomicBool::new(true)),
        }
    }

    fn push_collect_page(&self, page: Value) {
        self.collect_pages.lock().unwrap().push_back(page);
    }

    fn push_collect_error(&self, err: Value) {
        self.collect_errors.lock().unwrap().push_back(err);
    }
}

async fn handle_fake_exclusive_mcp(
    State(state): State<FakeExclusiveMcp>,
    headers: HeaderMap,
    Json(rpc): Json<Value>,
) -> Response {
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

    let id = rpc["id"].clone();
    let method = rpc["method"].as_str().unwrap_or_default();
    let stream_id = if state.recovery == "offset" {
        "updates"
    } else {
        "live_events"
    };
    let (env_host, principal_kind) = if state.recovery == "offset" {
        ("api.telegram.org", "telegram_bot")
    } else {
        ("open.feishu.cn", "feishu_app")
    };

    match method {
        "server/discover" | "initialize" => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "supportedVersions": ["2026-07-28"],
                    "protocolVersion": "2025-11-25",
                    "capabilities": {
                        "tools": {},
                        "extensions": { "io.modelcontextprotocol/events": {} }
                    },
                    "serverInfo": { "name": "fake-exclusive-mcp", "version": "1.0.0" }
                }
            })),
        )
            .into_response(),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [{
                        "name": "ping",
                        "description": "Echo tool",
                        "inputSchema": { "type": "object" }
                    }]
                }
            })),
        )
            .into_response(),
        "tools/call" => {
            state.tool_calls.fetch_add(1, Ordering::SeqCst);
            let tool = rpc["params"]["name"].as_str().unwrap_or("");
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": false,
                        "content": [{ "type": "text", "text": format!("tool:{tool}") }]
                    }
                })),
            )
                .into_response()
        }
        "events/list" => {
            let events = if state.recovery == "offset" {
                json!([
                    {
                        "name": "telegram.bot.updates",
                        "delivery": ["poll"],
                        "inputSchema": { "type": "object" },
                        "_meta": {
                            "io.holon.consumption": {
                                "schemaVersion": 1,
                                "mode": "exclusive_single_consumer",
                                "recovery": "offset"
                            }
                        }
                    },
                    {
                        "name": "legacy.exclusive.sim",
                        "delivery": ["poll"],
                        "inputSchema": { "type": "object" }
                    },
                    if state.switch_event_exclusive.load(Ordering::SeqCst) {
                        json!({
                            "name": "switch.test.event",
                            "delivery": ["poll"],
                            "inputSchema": { "type": "object" },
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
                            "name": "switch.test.event",
                            "delivery": ["poll"],
                            "inputSchema": { "type": "object" }
                        })
                    }
                ])
            } else {
                json!([
                    {
                        "name": "feishu.chat.messages",
                        "delivery": ["poll"],
                        "inputSchema": { "type": "object" },
                        "_meta": {
                            "io.holon.consumption": {
                                "schemaVersion": 1,
                                "mode": "exclusive_single_consumer",
                                "recovery": "live_only"
                            }
                        }
                    },
                    {
                        "name": "feishu.mentions",
                        "delivery": ["poll"],
                        "inputSchema": { "type": "object" },
                        "_meta": {
                            "io.holon.consumption": {
                                "schemaVersion": 1,
                                "mode": "exclusive_single_consumer",
                                "recovery": "live_only"
                            }
                        }
                    }
                ])
            };
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "events": events }
                })),
            )
                .into_response()
        }
        "events/resolve" => {
            state.resolve_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(Some(err)) = state.resolve_outcomes.lock().unwrap().pop_front() {
                return (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": err
                    })),
                )
                    .into_response();
            }
            let args = rpc["params"]["arguments"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            let event_name = rpc["params"]["name"].as_str().unwrap_or("");
            let route = if let Some(chat_id) = args.get("chatId").and_then(Value::as_str) {
                let mut terms = vec![json!({
                    "key": "chat_id",
                    "op": "eq",
                    "values": [chat_id]
                })];
                if event_name == "feishu.mentions" {
                    if let Some(open_id) = args.get("openId").and_then(Value::as_str) {
                        terms.push(json!({
                            "key": "mention_open_id",
                            "op": "eq",
                            "values": [open_id]
                        }));
                    }
                }
                json!({
                    "schemaVersion": 1,
                    "mode": "filtered",
                    "anyOf": [{ "allOf": terms }]
                })
            } else {
                json!({
                    "schemaVersion": 1,
                    "mode": "match_all"
                })
            };
            let digest = state
                .alt_scope_digest
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| "sha256:default-scope".to_owned());
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "schemaVersion": 1,
                        "consumption": {
                            "mode": "exclusive_single_consumer",
                            "recovery": state.recovery
                        },
                        "verifiedUpstream": {
                            "environment": env_host,
                            "principalKind": principal_kind,
                            "principalId": state.principal_id
                        },
                        "stream": {
                            "streamId": stream_id,
                            "intakeScopeDigest": digest,
                            "intakeArguments": {}
                        },
                        "route": route
                    }
                })),
            )
                .into_response()
        }
        "events/collect" => {
            if state.hold_collect.load(Ordering::SeqCst) {
                let entered = state.collect_entered.lock().unwrap().clone();
                if let Some(notify) = entered {
                    notify.notify_waiters();
                }
                let gate = state.collect_gate.lock().unwrap().clone();
                if let Some(notify) = gate {
                    notify.notified().await;
                }
            }
            let prev = state.in_flight_collects.fetch_add(1, Ordering::SeqCst);
            if prev > 0 {
                state.concurrent_409_count.fetch_add(1, Ordering::SeqCst);
                state.in_flight_collects.fetch_sub(1, Ordering::SeqCst);
                return (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32000,
                            "message": "concurrent exclusive consumer 409",
                            "data": {
                                "schemaVersion": 1,
                                "code": "GET_UPDATES_CONFLICT",
                                "scope": "host",
                                "retryable": true,
                                "retryAfterMs": 50
                            }
                        }
                    })),
                )
                    .into_response();
            }

            let cursor = rpc["params"]["cursor"].as_str().map(str::to_owned);
            let req_stream = rpc["params"]["streamId"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            state
                .collect_log
                .lock()
                .unwrap()
                .push((cursor.clone(), req_stream.clone()));

            let injected_err = state.collect_errors.lock().unwrap().pop_front();
            if let Some(err) = injected_err {
                state.in_flight_collects.fetch_sub(1, Ordering::SeqCst);
                return (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": err
                    })),
                )
                    .into_response();
            }

            let page = {
                let sticky = state.sticky_cursor_page.lock().unwrap();
                match sticky.as_ref() {
                    Some((expected_cursor, page)) if *expected_cursor == cursor => {
                        Some(page.clone())
                    }
                    _ => None,
                }
            }
            .or_else(|| state.collect_pages.lock().unwrap().pop_front())
            .unwrap_or_else(|| {
                json!({
                    "schemaVersion": 1,
                    "streamId": stream_id,
                    "events": [],
                    "cursor": "",
                    "hasMore": false,
                    "nextPollMs": 30,
                    "gap": null
                })
            });
            state.in_flight_collects.fetch_sub(1, Ordering::SeqCst);
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": page
                })),
            )
                .into_response()
        }
        "events/poll" => {
            state.legacy_poll_calls.fetch_add(1, Ordering::SeqCst);
            let prev = state.legacy_in_flight.fetch_add(1, Ordering::SeqCst);
            if prev > 0 {
                state.legacy_409_count.fetch_add(1, Ordering::SeqCst);
                state.legacy_in_flight.fetch_sub(1, Ordering::SeqCst);
                return (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": "Conflict: terminated by other getUpdates request"
                    })),
                )
                    .into_response();
            }
            let delay = state.legacy_poll_delay_ms.load(Ordering::SeqCst);
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay as u64)).await;
            }
            // Single-consumer queue: each update is popped once and handed to whichever poller won.
            let next_item = state.legacy_queue.lock().unwrap().pop_front();
            state.legacy_in_flight.fetch_sub(1, Ordering::SeqCst);
            let events = next_item.into_iter().collect::<Vec<_>>();
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "events": events,
                        "cursor": "legacy-cursor",
                        "hasMore": false,
                        "nextPollMs": 20
                    }
                })),
            )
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

async fn spawn_fake_exclusive_mcp(state: FakeExclusiveMcp) -> Result<(String, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/mcp", listener.local_addr()?);
    let app = Router::new()
        .route("/mcp", post(handle_fake_exclusive_mcp))
        .with_state(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((url, handle))
}

fn http_connector(url: &str, credential_profile: Option<&str>) -> ConnectorInstanceConfigFile {
    ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::StreamableHttp {
            url: url.to_owned(),
        },
        credential_profile: credential_profile.map(str::to_owned),
        env: BTreeMap::new(),
        min_poll_interval_ms: Some(25),
        connect_timeout_ms: Some(5_000),
        request_timeout_ms: Some(5_000),
        close_timeout_ms: Some(2_000),
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    }
}

fn grant_events(
    agent: &str,
    connector: &str,
    events: &[&str],
    tools: &[&str],
) -> ConnectorBindingConfigFile {
    ConnectorBindingConfigFile {
        agent_id: agent.to_owned(),
        connector_id: connector.to_owned(),
        events: events
            .iter()
            .map(|name| McpEventBindingConfigFile {
                event_name: (*name).to_owned(),
                allowed_arguments: BTreeMap::new(),
                allowed_delivery: vec!["poll".to_owned()],
            })
            .collect(),
        tools: tools.iter().map(|t| (*t).to_owned()).collect(),
    }
}

fn tg_event(id: u64, chat_id: &str, body: &str) -> Value {
    tg_event_with_descriptors(id, chat_id, body, &["telegram.bot.updates"])
}

fn tg_event_with_descriptors(id: u64, chat_id: &str, body: &str, descriptors: &[&str]) -> Value {
    json!({
        "sourceEventId": format!("telegram:7700112233:{id}"),
        "eventType": "message",
        "eligibleDescriptors": descriptors,
        "timestamp": "2026-12-16T08:10:00Z",
        "routingKeys": {
            "chat_id": [chat_id],
            "update_type": ["message"]
        },
        "payload": {
            "updateId": id,
            "chatId": chat_id,
            "text": body
        },
        "inboxHints": {
            "subject": format!("msg-{id}"),
            "groupKey": format!("chat:{chat_id}"),
            "summary": body,
            "wakeClass": "windowed"
        }
    })
}

fn feishu_event(
    id: &str,
    chat_id: &str,
    mention_open_id: Option<&str>,
    descriptors: &[&str],
    body: &str,
) -> Value {
    let mut routing_keys = json!({
        "event_type": ["im.message.receive_v1"],
        "chat_id": [chat_id]
    });
    if let Some(open_id) = mention_open_id {
        routing_keys["mention_open_id"] = json!([open_id]);
    }
    json!({
        "sourceEventId": format!("feishu:event:{id}"),
        "eventType": "im.message.receive_v1",
        "eligibleDescriptors": descriptors,
        "timestamp": "2026-12-16T08:20:00Z",
        "routingKeys": routing_keys,
        "payload": {
            "eventId": id,
            "chatId": chat_id,
            "text": body
        },
        "inboxHints": {
            "subject": format!("fs-{id}"),
            "groupKey": format!("chat:{chat_id}"),
            "summary": body,
            "wakeClass": "immediate"
        }
    })
}

async fn read_event_ids(host: &RuntimeHost, agent: &str) -> Result<Vec<String>> {
    let owner = agent.to_owned();
    host.with_inbox(move |store| {
        let page = store.read_entries(
            &owner,
            ReadQuery {
                include_acked: true,
                limit: Some(100),
                ..Default::default()
            },
            Utc::now(),
        )?;
        Ok(page
            .entries
            .into_iter()
            .filter_map(|e| e.latest.external_event_id)
            .collect())
    })
    .await
}

async fn wait_for_event_count(
    host: &RuntimeHost,
    agent: &str,
    expected: usize,
) -> Result<Vec<String>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let ids = read_event_ids(host, agent).await?;
        if ids.len() >= expected {
            return Ok(ids);
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {agent} to receive {expected} entries (got {ids:?})"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_until<F, Fut>(label: &str, mut cond: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if cond().await? {
            return Ok(());
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for condition: {label}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn spawn_status_server_for_host(
    host: RuntimeHost,
    config: &holon::config::AppConfig,
) -> Result<(String, JoinHandle<Result<()>>)> {
    let runtime_service = holon::daemon::RuntimeServiceHandle::new(config)?;
    let router = holon::http::router(holon::http::AppState::for_tcp_with_runtime_service(
        host,
        Some(runtime_service),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await?;
        Ok(())
    });
    Ok((format!("http://{addr}"), server))
}

async fn runtime_status_json(client: &Client, base: &str) -> Result<Value> {
    expect_json(
        client
            .get(format!("{base}/api/control/runtime/status"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await
}

#[tokio::test]
async fn exclusive_vs_legacy_model_prevents_split_and_409_and_enforces_fanout_and_auth(
) -> Result<()> {
    // ── Part A: Legacy per-binding polling model exhibits split consumption + 409 conflicts ──
    let legacy_fake = FakeExclusiveMcp::new("offset", "7700112233");
    legacy_fake
        .legacy_poll_delay_ms
        .store(120, Ordering::SeqCst);
    for seq in 1..=4 {
        legacy_fake.legacy_queue.lock().unwrap().push_back(json!({
            "eventId": format!("legacy-upd-{seq}"),
            "name": "legacy.exclusive.sim",
            "timestamp": "2026-12-16T08:00:00Z",
            "data": { "seq": seq, "chatId": "-1001" }
        }));
    }
    let (legacy_url, legacy_srv) = spawn_fake_exclusive_mcp(legacy_fake.clone()).await?;
    let mut legacy_cfg = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    legacy_cfg
        .stored_config
        .connectors
        .instances
        .insert("legacy-tg".into(), http_connector(&legacy_url, None));
    legacy_cfg
        .stored_config
        .connectors
        .bindings
        .push(grant_events(
            AGENT_A,
            "legacy-tg",
            &["legacy.exclusive.sim"],
            &[],
        ));
    legacy_cfg
        .stored_config
        .connectors
        .bindings
        .push(grant_events(
            AGENT_B,
            "legacy-tg",
            &["legacy.exclusive.sim"],
            &[],
        ));
    let (legacy_host, _legacy_base, legacy_http) = spawn_server_with_config(legacy_cfg).await?;
    legacy_host.create_named_agent(AGENT_B, None).await?;

    legacy_host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "legacy.exclusive.sim".into(),
                connector_id: Some("legacy-tg".into()),
                ..Default::default()
            },
        )
        .await?;
    legacy_host
        .mcp_add_subscription(
            AGENT_B,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "legacy.exclusive.sim".into(),
                connector_id: Some("legacy-tg".into()),
                ..Default::default()
            },
        )
        .await?;

    wait_until("legacy queue drained with 409 conflict", || {
        let legacy_fake = legacy_fake.clone();
        async move {
            Ok(legacy_fake.legacy_queue.lock().unwrap().is_empty()
                && legacy_fake.legacy_409_count.load(Ordering::SeqCst) >= 1)
        }
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let legacy_a = read_event_ids(&legacy_host, AGENT_A).await?;
    let legacy_b = read_event_ids(&legacy_host, AGENT_B).await?;
    assert!(
        legacy_fake.legacy_409_count.load(Ordering::SeqCst) >= 1,
        "legacy per-binding workers must trigger concurrent 409 conflicts"
    );
    assert!(
        legacy_a.len() < 4 || legacy_b.len() < 4,
        "legacy per-binding workers must suffer split/missed consumption (a={legacy_a:?}, b={legacy_b:?})"
    );
    legacy_host.shutdown().await?;
    legacy_http.abort();
    legacy_srv.abort();

    // ── Part B: New Exclusive Source Host + durable holon-inbox fan-out ──
    let fake = FakeExclusiveMcp::new("offset", "7700112233");

    let (url, mock_srv) = spawn_fake_exclusive_mcp(fake.clone()).await?;
    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    // Two distinct connector aliases pointing to the SAME verified upstream bot.
    config
        .stored_config
        .connectors
        .instances
        .insert("tg-alias-ops".into(), http_connector(&url, None));
    config
        .stored_config
        .connectors
        .instances
        .insert("tg-alias-dev".into(), http_connector(&url, None));
    config.stored_config.connectors.bindings.extend([
        grant_events(
            AGENT_A,
            "tg-alias-ops",
            &["telegram.bot.updates"],
            &["ping"],
        ),
        grant_events(
            AGENT_B,
            "tg-alias-dev",
            &["telegram.bot.updates"],
            &["ping"],
        ),
        grant_events(AGENT_C, "tg-alias-ops", &["telegram.bot.updates"], &[]),
    ]);
    support::persist_reload_config(&mut config)?;
    let host = RuntimeHost::new(config.clone())?;
    host.mount_inbox().await?;
    host.create_named_agent(AGENT_A, None).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_C, None).await?;
    host.create_named_agent(AGENT_UNGRANTED, None).await?;
    let (base, server) = spawn_status_server_for_host(host.clone(), &config).await?;

    // Ungranted agent fails closed with zero copies.
    let ungranted_err = host
        .mcp_add_subscription(
            AGENT_UNGRANTED,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg-alias-ops".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            ungranted_err,
            holon::mcp::McpHostError::SourceUnavailable(_)
                | holon::mcp::McpHostError::GrantDenied(_)
        ),
        "expected SourceUnavailable or GrantDenied for ungranted agent, got {ungranted_err:?}"
    );

    // Same group (-1001) on two different aliases, plus split group (-1002).
    host.mcp_add_subscription(
        AGENT_A,
        holon::mcp::McpSubscriptionAddRequest {
            event_name: "telegram.bot.updates".into(),
            connector_id: Some("tg-alias-ops".into()),
            arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
            ..Default::default()
        },
    )
    .await?;
    host.mcp_add_subscription(
        AGENT_B,
        holon::mcp::McpSubscriptionAddRequest {
            event_name: "telegram.bot.updates".into(),
            connector_id: Some("tg-alias-dev".into()),
            arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
            ..Default::default()
        },
    )
    .await?;
    host.mcp_add_subscription(
        AGENT_C,
        holon::mcp::McpSubscriptionAddRequest {
            event_name: "telegram.bot.updates".into(),
            connector_id: Some("tg-alias-ops".into()),
            arguments: serde_json::from_value(json!({"chatId": "-1002"}))?,
            ..Default::default()
        },
    )
    .await?;

    // Wait one poll cycle so the next batch cut point includes all 3 attached subscriptions,
    // then push the fixed 6-event sequence.
    let polls_before = fake.collect_log.lock().unwrap().len();
    wait_until(
        "collector observed idle cycle after all 3 subscriptions attached",
        || {
            let fake = fake.clone();
            async move { Ok(fake.collect_log.lock().unwrap().len() > polls_before) }
        },
    )
    .await?;
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [
            tg_event(9001, "-1001", "same-group-1"),
            tg_event(9002, "-1002", "split-group-1"),
            tg_event(9003, "-1009", "unsubscribed-chat"),
            tg_event_with_descriptors(9004, "-1001", "wrong-descriptor", &["other.descriptor"]),
            tg_event(9005, "-1001", "same-group-2"),
            tg_event(9006, "-1002", "split-group-2")
        ],
        "cursor": "tg_offset_9006",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));

    let got_a = wait_for_event_count(&host, AGENT_A, 2).await?;
    let got_b = wait_for_event_count(&host, AGENT_B, 2).await?;
    let got_c = wait_for_event_count(&host, AGENT_C, 2).await?;
    let got_ungranted = read_event_ids(&host, AGENT_UNGRANTED).await?;

    // Same group -> 2 copies (A and B); split group -> 1 copy (C); unauthorized -> 0 copies.
    assert_eq!(
        got_a,
        vec!["telegram:7700112233:9001", "telegram:7700112233:9005"]
    );
    assert_eq!(
        got_b,
        vec!["telegram:7700112233:9001", "telegram:7700112233:9005"]
    );
    assert_eq!(
        got_c,
        vec!["telegram:7700112233:9002", "telegram:7700112233:9006"]
    );
    assert!(got_ungranted.is_empty());

    // Zero concurrent 409 conflicts: exactly one Source Host & collector.
    assert_eq!(fake.concurrent_409_count.load(Ordering::SeqCst), 0);

    // Verify zero-match events (9003 and 9004) still wrote source dedup tombstones and staged payloads are GC'd.
    let (stream, dedup_9003, dedup_9004, staged_count) = host
        .with_inbox(|store| {
            let streams = store.list_source_streams()?;
            let stream = streams.into_iter().next().expect("one exclusive stream");
            let d3 = store.get_source_dedup(&stream.stream_key, "telegram:7700112233:9003")?;
            let d4 = store.get_source_dedup(&stream.stream_key, "telegram:7700112233:9004")?;
            let staged = store.count_staged_source_events(&stream.stream_key)?;
            Ok((stream, d3, d4, staged))
        })
        .await?;
    assert_eq!(stream.committed_cursor.as_deref(), Some("tg_offset_9006"));
    assert_eq!(stream.last_committed_seq, 6);
    assert!(
        dedup_9003.is_some(),
        "unsubscribed event must record source dedup"
    );
    assert!(
        dedup_9004.is_some(),
        "ineligible descriptor event must record source dedup"
    );
    assert_eq!(staged_count, 0, "settled staged payloads must be freed");

    // Verify per_agent tool calls still coexist without disturbing the exclusive host.
    let tool_res = host
        .mcp_call_tool(AGENT_A, "tg-alias-ops", "ping", None)
        .await?;
    assert!(!tool_res.is_error);
    assert_eq!(fake.tool_calls.load(Ordering::SeqCst), 1);

    // Verify provenance preserves external trust boundary and omits routingKeys/peer data.
    let detail_a = host
        .with_inbox(|store| {
            let page = store.read_entries(AGENT_A, ReadQuery::default(), Utc::now())?;
            let entry_id = page.entries[0].latest.entry.entry_id.clone();
            store.read_entry_detail(AGENT_A, &entry_id)
        })
        .await?;
    assert_eq!(
        detail_a.metadata.provenance["authority_class"],
        "integration_signal"
    );
    let prov_str = detail_a.metadata.provenance.to_string();
    assert!(!prov_str.contains("routingKeys"));
    assert!(!prov_str.contains(AGENT_B));
    assert!(!prov_str.contains("tg_offset_9006"));

    // Verify daemon runtime status diagnostics (`GET /api/control/runtime/status`).
    let client = Client::new();
    let status = runtime_status_json(&client, &base).await?;
    let excl = &status["exclusive_event_sources"];
    assert_eq!(excl["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(excl["hosts"][0]["state"], "active");
    assert_eq!(excl["hosts"][0]["active_stream_count"], 1);
    assert_eq!(excl["hosts"][0]["active_subscriber_count"], 3);
    assert_eq!(excl["streams"].as_array().unwrap().len(), 1);
    assert_eq!(excl["streams"][0]["collected_events"], 6);
    assert_eq!(excl["streams"][0]["matched_deliveries"], 6);
    assert_eq!(excl["streams"][0]["delivered_entries"], 6);
    assert_eq!(excl["streams"][0]["pending_delivery_count"], 0);
    assert_eq!(excl["streams"][0]["has_committed_cursor"], true);
    assert_eq!(excl["streams"][0]["last_committed_seq"], 6);
    assert_eq!(excl["streams"][0]["conflict_count"], 0);
    assert_eq!(excl["streams"][0]["gap_detected"], false);
    // Raw cursor and raw event messages must never appear in status diagnostics.
    let status_text = status.to_string();
    assert!(!status_text.contains("tg_offset_9006"));
    assert!(!status_text.contains("same-group-1"));

    // Verify incompatible intakeScopeDigest is rejected with SourceConflict.
    *fake.alt_scope_digest.lock().unwrap() = Some("sha256:conflicting-scope".to_owned());
    let conflict_err = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg-alias-ops".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1003"}))?,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(conflict_err, holon::mcp::McpHostError::SourceConflict(_)),
        "expected SourceConflict, got {conflict_err:?}"
    );

    host.shutdown().await?;
    server.abort();
    mock_srv.abort();
    Ok(())
}

#[tokio::test]
async fn exclusive_ack_pause_delete_filter_edit_revoke_and_unmatched_redelivery() -> Result<()> {
    let fake = FakeExclusiveMcp::new("offset", "8800112233");

    let (url, mock_srv) = spawn_fake_exclusive_mcp(fake.clone()).await?;
    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config
        .stored_config
        .connectors
        .instances
        .insert("tg".into(), http_connector(&url, None));
    config.stored_config.connectors.bindings.extend([
        grant_events(AGENT_A, "tg", &["telegram.bot.updates"], &[]),
        grant_events(AGENT_B, "tg", &["telegram.bot.updates"], &[]),
        grant_events(AGENT_D, "tg", &["telegram.bot.updates"], &[]),
    ]);
    support::persist_reload_config(&mut config)?;
    let (host, _base, server) = spawn_server_with_config(config).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_D, None).await?;

    let sub_a = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                ..Default::default()
            },
        )
        .await?;

    // Batch cut-point freezing: hold an in-flight collect while B attaches.
    // The in-flight batch (ev 100) must deliver ONLY to A; B starts from the next batch (ev 101).
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    *fake.collect_entered.lock().unwrap() = Some(entered.clone());
    *fake.collect_gate.lock().unwrap() = Some(release.clone());
    fake.hold_collect.store(true, Ordering::SeqCst);
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [tg_event(100, "-1001", "before-b-cut-point")],
        "cursor": "c_100",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("collector should enter held events/collect");

    let sub_b = host
        .mcp_add_subscription(
            AGENT_B,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                ..Default::default()
            },
        )
        .await?;

    fake.hold_collect.store(false, Ordering::SeqCst);
    release.notify_waiters();
    assert_eq!(
        wait_for_event_count(&host, AGENT_A, 1).await?,
        vec!["telegram:7700112233:100"]
    );
    assert!(
        read_event_ids(&host, AGENT_B).await?.is_empty(),
        "newly attached subscription B must not receive an already in-flight batch"
    );

    // Wait one poll cycle so the next batch cut point includes both A and B.
    let polls_before = fake.collect_log.lock().unwrap().len();
    wait_until(
        "collector observed idle cycle after A and B attached",
        || {
            let fake = fake.clone();
            async move { Ok(fake.collect_log.lock().unwrap().len() > polls_before) }
        },
    )
    .await?;

    // Batch 1: ev 101 matches A & B (-1001); ev 102 is unmatched (-1009).
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [
            tg_event(101, "-1001", "initial-alpha"),
            tg_event(102, "-1009", "unmatched-before-d")
        ],
        "cursor": "c_102",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));

    assert_eq!(
        wait_for_event_count(&host, AGENT_A, 2).await?,
        vec!["telegram:7700112233:100", "telegram:7700112233:101"]
    );
    assert_eq!(
        wait_for_event_count(&host, AGENT_B, 1).await?,
        vec!["telegram:7700112233:101"]
    );

    // 1. Independent ACK: Agent A ACKs through 2; Agent B remains unread and cursor stays c_102.
    host.with_inbox(|store| store.ack_through(AGENT_A, 2, Utc::now()))
        .await?;
    let (status_a, status_b, cursor) = host
        .with_inbox(|store| {
            let a = store.agent_status(AGENT_A)?;
            let b = store.agent_status(AGENT_B)?;
            let stream = store.list_source_streams()?.into_iter().next().unwrap();
            Ok((a, b, stream.committed_cursor))
        })
        .await?;
    assert_eq!(status_a.unread_count, 0);
    assert_eq!(status_b.unread_count, 1);
    assert_eq!(cursor.as_deref(), Some("c_102"));

    // 2. Unmatched redelivery: Agent D joins -1009 AFTER ev 102 committed, then upstream redelivers ev 102 + new ev 103.
    let sub_d = host
        .mcp_add_subscription(
            AGENT_D,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1009"}))?,
                ..Default::default()
            },
        )
        .await?;
    let polls_before = fake.collect_log.lock().unwrap().len();
    wait_until("collector observed idle cycle after D attached", || {
        let fake = fake.clone();
        async move { Ok(fake.collect_log.lock().unwrap().len() > polls_before) }
    })
    .await?;
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [
            tg_event(102, "-1009", "unmatched-before-d"),
            tg_event(103, "-1009", "fresh-after-d-joined")
        ],
        "cursor": "c_103",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));
    assert_eq!(
        wait_for_event_count(&host, AGENT_D, 1).await?,
        vec!["telegram:7700112233:103"]
    );
    let diag = host.mcp_exclusive_source_diagnostics().await?;
    assert!(
        diag.streams[0].deduped_events >= 1,
        "unmatched redelivery must increment deduped_events: {diag:?}"
    );

    // 3. Pause A: A stops receiving new batches while B keeps receiving.
    let paused_a = host
        .mcp_pause_subscription(AGENT_A, &sub_a.binding_id)
        .await?;
    assert_eq!(paused_a.status, BindingStatus::Paused);
    let polls_before = fake.collect_log.lock().unwrap().len();
    wait_until("collector observed idle cycle after A paused", || {
        let fake = fake.clone();
        async move { Ok(fake.collect_log.lock().unwrap().len() > polls_before) }
    })
    .await?;
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [tg_event(104, "-1001", "while-a-paused")],
        "cursor": "c_104",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));
    assert_eq!(
        wait_for_event_count(&host, AGENT_B, 2).await?,
        vec!["telegram:7700112233:101", "telegram:7700112233:104"]
    );
    assert_eq!(read_event_ids(&host, AGENT_A).await?.len(), 2);

    // Pause remaining active bindings (B and D) -> Source Host stops completely.
    host.mcp_pause_subscription(AGENT_B, &sub_b.binding_id)
        .await?;
    host.mcp_pause_subscription(AGENT_D, &sub_d.binding_id)
        .await?;
    let diag_paused = host.mcp_exclusive_source_diagnostics().await?;
    assert!(
        diag_paused.hosts.is_empty(),
        "pausing all active bindings must stop the Source Host: {diag_paused:?}"
    );
    let gen_before_resume = diag_paused.streams[0].stream_generation;

    // Resume A and B -> Source Host re-acquires lease (stream_generation bumps!).
    host.mcp_resume_subscription(AGENT_A, &sub_a.binding_id)
        .await?;
    host.mcp_resume_subscription(AGENT_B, &sub_b.binding_id)
        .await?;
    let diag_resumed = host.mcp_exclusive_source_diagnostics().await?;
    assert_eq!(diag_resumed.hosts.len(), 1);
    assert!(
        diag_resumed.streams[0].stream_generation > gen_before_resume,
        "resuming after host stop must bump stream_generation"
    );

    // 4. Filter edit on B bumps binding generation (1 -> 2), invalidates gen-1 pending, and applies new receive filter.
    let edited_b = host
        .mcp_add_subscription(
            AGENT_B,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                filters: Some(BindingFilters {
                    receive: Some(EventFilter {
                        include: Some(EventMatch {
                            group_key: Some(vec!["chat:-1001:thread-b".into()]),
                            ..Default::default()
                        }),
                        exclude: None,
                    }),
                    wake: None,
                }),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(edited_b.binding_id, sub_b.binding_id);
    assert_eq!(edited_b.generation, 2);

    // Wait one poll cycle so the next batch cut point snapshots B at generation 2.
    let polls_before = fake.collect_log.lock().unwrap().len();
    wait_until("collector observed idle cycle after B filter edit", || {
        let fake = fake.clone();
        async move { Ok(fake.collect_log.lock().unwrap().len() > polls_before) }
    })
    .await?;

    let mut ev105 = tg_event(105, "-1001", "filtered-out-by-b-gen2");
    ev105["inboxHints"]["groupKey"] = json!("chat:-1001:thread-a");
    let mut ev106 = tg_event(106, "-1001", "accepted-by-b-gen2");
    ev106["inboxHints"]["groupKey"] = json!("chat:-1001:thread-b");
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [ev105, ev106],
        "cursor": "c_106",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));
    assert_eq!(
        wait_for_event_count(&host, AGENT_A, 4).await?,
        vec![
            "telegram:7700112233:100",
            "telegram:7700112233:101",
            "telegram:7700112233:105",
            "telegram:7700112233:106"
        ]
    );
    assert_eq!(
        wait_for_event_count(&host, AGENT_B, 3).await?,
        vec![
            "telegram:7700112233:101",
            "telegram:7700112233:104",
            "telegram:7700112233:106"
        ]
    );

    // 5. Revoke B's grant in persisted config.json -> B stops receiving while A continues uninterrupted.
    let cfg_path = persisted_config_path(&host.config().home_dir);
    let mut persisted = load_persisted_config_at(&cfg_path)?;
    persisted
        .connectors
        .bindings
        .retain(|b| b.agent_id != AGENT_B);
    save_persisted_config_at(&cfg_path, &persisted)?;

    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [tg_event(107, "-1001", "after-b-revoked")],
        "cursor": "c_107",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));
    assert_eq!(
        wait_for_event_count(&host, AGENT_A, 5).await?,
        vec![
            "telegram:7700112233:100",
            "telegram:7700112233:101",
            "telegram:7700112233:105",
            "telegram:7700112233:106",
            "telegram:7700112233:107"
        ]
    );
    wait_until("revoked binding B retired", || {
        let host = host.clone();
        let bid = sub_b.binding_id.clone();
        async move {
            let status = host.mcp_subscription_status(AGENT_B, &bid).await?;
            Ok(status.status == BindingStatus::Paused)
        }
    })
    .await?;
    assert_eq!(read_event_ids(&host, AGENT_B).await?.len(), 3);

    // 6. Delete remaining active subscription A -> binding revoked and Source Host stops cleanly.
    let removed_a = host
        .mcp_remove_subscription(AGENT_A, &sub_a.binding_id)
        .await?;
    assert_eq!(removed_a.status, BindingStatus::Revoked);
    assert_eq!(removed_a.generation, 2);
    let diag_final = host.mcp_exclusive_source_diagnostics().await?;
    assert!(diag_final.hosts.is_empty());

    host.shutdown().await?;
    server.abort();
    mock_srv.abort();
    Ok(())
}

#[tokio::test]
async fn exclusive_slow_target_backpressure_live_gap_wake_and_diagnostic_isolation() -> Result<()> {
    let secret_token = "super-secret-bearer-token-5476";
    let offset_fake = FakeExclusiveMcp::new("offset", "9900112233");
    *offset_fake.expected_bearer.lock().unwrap() = Some(secret_token.to_owned());
    let live_fake = FakeExclusiveMcp::new("live_only", "cli_app_5476");

    let (offset_url, offset_srv) = spawn_fake_exclusive_mcp(offset_fake.clone()).await?;
    let (live_url, live_srv) = spawn_fake_exclusive_mcp(live_fake.clone()).await?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let mut creds = CredentialStoreFile::default();
    creds.profiles.insert(
        "tg-secret-profile".into(),
        CredentialProfileFile {
            kind: CredentialKind::BearerToken,
            material: secret_token.into(),
            ..Default::default()
        },
    );
    save_credential_store_at(&credential_store_path(&config.home_dir), &creds)?;

    config.stored_config.connectors.instances.insert(
        "tg".into(),
        http_connector(&offset_url, Some("tg-secret-profile")),
    );
    config
        .stored_config
        .connectors
        .instances
        .insert("fs".into(), http_connector(&live_url, None));
    config.stored_config.connectors.bindings.extend([
        grant_events(AGENT_A, "tg", &["telegram.bot.updates"], &[]),
        grant_events(AGENT_B, "tg", &["telegram.bot.updates"], &[]),
        grant_events(
            AGENT_A,
            "fs",
            &["feishu.chat.messages", "feishu.mentions"],
            &[],
        ),
        grant_events(AGENT_B, "fs", &["feishu.mentions"], &[]),
    ]);
    support::persist_reload_config(&mut config)?;

    // Mount real temp inbox.db with tight unread and staging limits BEFORE server starts.
    let tight_limits = InboxConfig {
        max_unread_count: 1,
        max_pending_deliveries_per_stream: 2,
        ..InboxConfig::default()
    };
    let host = RuntimeHost::new(config.clone())?;
    host.mount_inbox_with_config(tight_limits).await?;
    host.create_named_agent(AGENT_A, None).await?;
    host.create_named_agent(AGENT_B, None).await?;
    let (base, server) = spawn_status_server_for_host(host.clone(), &config).await?;

    // Agent A suppresses wake via `filters.wake`; Agent B wakes normally -> verify wake isolation.
    let sub_a = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                filters: Some(BindingFilters {
                    receive: None,
                    wake: Some(EventFilter {
                        include: None,
                        exclude: Some(EventMatch {
                            group_key: Some(vec!["chat:-1001".into()]),
                            ..Default::default()
                        }),
                    }),
                }),
                ..Default::default()
            },
        )
        .await?;
    let sub_b = host
        .mcp_add_subscription(
            AGENT_B,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                ..Default::default()
            },
        )
        .await?;

    let polls_before = offset_fake.collect_log.lock().unwrap().len();
    wait_until(
        "offset collector observed idle cycle after A and B attached",
        || {
            let offset_fake = offset_fake.clone();
            async move { Ok(offset_fake.collect_log.lock().unwrap().len() > polls_before) }
        },
    )
    .await?;

    // Event 1 fills Agent B's unread quota (1/1).
    offset_fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [tg_event(201, "-1001", "sensitive-chat-body-201")],
        "cursor": "c_201",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));

    wait_for_event_count(&host, AGENT_A, 1).await?;
    wait_for_event_count(&host, AGENT_B, 1).await?;

    // Verify wake isolation: A's wake was suppressed by filters.wake, B's eligible wake advanced.
    let (wake_a, wake_b) = host
        .with_inbox(|store| {
            Ok((
                store.agent_status(AGENT_A)?.eligible_wake_position,
                store.agent_status(AGENT_B)?.eligible_wake_position,
            ))
        })
        .await?;
    assert_eq!(wake_a, 0, "Agent A wake must be suppressed by filters.wake");
    assert_eq!(wake_b, 1, "Agent B wake must advance independently");

    // Agent A ACKs Event 1 so A stays healthy; Agent B stays full (unread = 1 == max_unread_count).
    host.with_inbox(|store| store.ack_through(AGENT_A, 1, Utc::now()))
        .await?;

    // Event 2: A drains immediately; B hits TargetBackpressure and stays pending (1 pending row).
    offset_fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [tg_event(202, "-1001", "sensitive-chat-body-202")],
        "cursor": "c_202",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));
    wait_for_event_count(&host, AGENT_A, 2).await?;
    wait_until("Agent B degraded on TargetBackpressure", || {
        let host = host.clone();
        let bid = sub_b.binding_id.clone();
        async move {
            let status = host.mcp_subscription_status(AGENT_B, &bid).await?;
            Ok(status.status == BindingStatus::Degraded)
        }
    })
    .await?;

    // Verify diagnostics distinguish healthy A, single-subscription delivery failure on B, and healthy connection.
    let client = Client::new();
    let status = runtime_status_json(&client, &base).await?;
    let excl = &status["exclusive_event_sources"];
    let binding_a = excl["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["binding_id"] == sub_a.binding_id)
        .unwrap();
    let binding_b = excl["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["binding_id"] == sub_b.binding_id)
        .unwrap();
    assert_eq!(binding_a["status"], "active");
    assert_eq!(binding_a["failure_scope"], "none");
    assert_eq!(binding_a["pending_delivery_count"], 0);
    assert_eq!(binding_b["status"], "degraded");
    assert_eq!(binding_b["failure_scope"], "subscription_delivery");
    assert_eq!(
        binding_b["delivery_error_code"],
        "target_unread_count_quota"
    );
    assert_eq!(binding_b["pending_delivery_count"], 1);
    assert!(excl["streams"][0]["connection_error_code"].is_null());

    // Verify strict owner-scoped diagnostic isolation on `holon inbox sub doctor` (`?view=diagnosis`)
    // plus peer control-plane contract (no declaration, caller A, caller B targeting B).
    let doctor_a = expect_json(
        client
            .get(format!(
                "{base}/api/control/agents/{AGENT_A}/inbox/subscriptions?view=diagnosis"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .header("x-holon-caller-agent-id", AGENT_A)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let doctor_a_text = doctor_a.to_string();
    assert_eq!(doctor_a["items"].as_array().unwrap().len(), 1);
    assert_eq!(doctor_a["items"][0]["diagnosis"]["reason_code"], "healthy");
    assert_eq!(doctor_a["items"][0]["has_checkpoint"], true);
    for forbidden in [
        sub_b.binding_id.as_str(),
        secret_token,
        "sensitive-chat-body",
        "c_202",
        "target_unread_count_quota",
    ] {
        assert!(
            !doctor_a_text.contains(forbidden),
            "Agent A diagnosis leaked forbidden string '{forbidden}': {doctor_a_text}"
        );
    }

    // Requesting Agent B's binding under Agent A returns 404.
    expect_json(
        client
            .get(format!(
                "{base}/api/control/agents/{AGENT_A}/inbox/subscriptions/{}?view=diagnosis",
                sub_b.binding_id
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::NOT_FOUND,
    )
    .await?;

    // Peer control-plane invariance on explicit target B: no caller, caller A, caller B all see B's diagnosis identically.
    let mut peer_views = Vec::new();
    for caller in [None, Some(AGENT_A), Some(AGENT_B)] {
        let mut req = client
            .get(format!(
                "{base}/api/control/agents/{AGENT_B}/inbox/subscriptions/{}?view=diagnosis",
                sub_b.binding_id
            ))
            .bearer_auth(CONTROL_TOKEN);
        if let Some(c) = caller {
            req = req.header("x-holon-caller-agent-id", c);
        }
        peer_views.push(expect_json(req.send().await?, StatusCode::OK).await?);
    }
    assert_eq!(peer_views[0], peer_views[1]);
    assert_eq!(peer_views[1], peer_views[2]);
    assert_eq!(peer_views[0]["subscription"]["status"], "degraded");
    assert!(peer_views[0]["subscription"]["diagnosis"]["next_step"]
        .as_str()
        .unwrap()
        .contains("inbox quota"));

    // ── Offset stream staging backpressure (max_pending_deliveries_per_stream = 2) & zero-skip recovery ──
    // Currently 1 pending row (Event 2 for B). Event 3 matches A + B = 2 targets -> 1 + 2 = 3 > 2 -> SOURCE_BACKPRESSURE!
    host.with_inbox(|store| store.ack_through(AGENT_A, 2, Utc::now()))
        .await?;
    let ev3_page = json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [tg_event(203, "-1001", "sensitive-chat-body-203")],
        "cursor": "c_203",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    });
    // Serve `ev3_page` whenever upstream receives cursor `c_202` (real offset-upstream behavior):
    // first attempts hit SOURCE_BACKPRESSURE (cursor stays c_202); once B ACKs and staging frees,
    // the retry from c_202 succeeds with zero skips and advances cursor to c_203!
    *offset_fake.sticky_cursor_page.lock().unwrap() = Some((Some("c_202".to_owned()), ev3_page));

    wait_until("offset stream hits SOURCE_BACKPRESSURE", || {
        let host = host.clone();
        async move {
            let d = host.mcp_exclusive_source_diagnostics().await?;
            Ok(d.streams.iter().any(|s| {
                s.backpressure_pauses >= 1
                    && s.connection_error_code.as_deref() == Some("SOURCE_BACKPRESSURE")
            }))
        }
    })
    .await?;

    // Verify committed_cursor did NOT advance past c_202 during backpressure.
    let cursor_during_bp = host
        .with_inbox(|store| {
            Ok(store
                .list_source_streams()?
                .into_iter()
                .next()
                .unwrap()
                .committed_cursor)
        })
        .await?;
    assert_eq!(cursor_during_bp.as_deref(), Some("c_202"));

    // Agent B ACKs Event 1 -> Event 2 drains -> staging frees -> Event 3 retries from c_202 and delivers to BOTH A and B!
    host.with_inbox(|store| store.ack_through(AGENT_B, 1, Utc::now()))
        .await?;
    wait_for_event_count(&host, AGENT_B, 2).await?;
    host.with_inbox(|store| store.ack_through(AGENT_B, 2, Utc::now()))
        .await?;
    assert_eq!(
        wait_for_event_count(&host, AGENT_A, 3).await?,
        vec![
            "telegram:7700112233:201",
            "telegram:7700112233:202",
            "telegram:7700112233:203"
        ]
    );
    assert_eq!(
        wait_for_event_count(&host, AGENT_B, 3).await?,
        vec![
            "telegram:7700112233:201",
            "telegram:7700112233:202",
            "telegram:7700112233:203"
        ]
    );
    assert_eq!(
        host.mcp_subscription_status(AGENT_B, &sub_b.binding_id)
            .await?
            .status,
        BindingStatus::Active
    );

    // ── Connection fault (GET_UPDATES_CONFLICT) reported distinctly as source_connection ──
    offset_fake.push_collect_error(json!({
        "code": -32000,
        "message": "secret-raw-upstream-conflict-message",
        "data": {
            "schemaVersion": 1,
            "code": "GET_UPDATES_CONFLICT",
            "scope": "host",
            "retryable": true,
            "retryAfterMs": 200
        }
    }));
    wait_until("GET_UPDATES_CONFLICT recorded in diagnostics", || {
        let host = host.clone();
        async move {
            let d = host.mcp_exclusive_source_diagnostics().await?;
            Ok(d.streams.iter().any(|s| {
                s.conflict_count >= 1
                    && s.connection_error_code.as_deref() == Some("GET_UPDATES_CONFLICT")
            }))
        }
    })
    .await?;
    let conflict_status = runtime_status_json(&client, &base).await?;
    assert!(
        !conflict_status
            .to_string()
            .contains("secret-raw-upstream-conflict-message"),
        "raw JSON-RPC error.message must never leak into diagnostics"
    );

    // ── Live-only stream (Feishu cross-descriptor single host + live_disconnect & host_backpressure_overflow gaps) ──
    let fs_a = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("fs".into()),
                arguments: serde_json::from_value(json!({"chatId": "oc_alpha"}))?,
                ..Default::default()
            },
        )
        .await?;
    let _fs_b = host
        .mcp_add_subscription(
            AGENT_B,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "feishu.mentions".into(),
                connector_id: Some("fs".into()),
                arguments: serde_json::from_value(
                    json!({"chatId": "oc_alpha", "openId": "ou_bot"}),
                )?,
                ..Default::default()
            },
        )
        .await?;

    let live_polls_before = live_fake.collect_log.lock().unwrap().len();
    wait_until(
        "live_only collector observed idle cycle after both descriptors attached",
        || {
            let live_fake = live_fake.clone();
            async move { Ok(live_fake.collect_log.lock().unwrap().len() > live_polls_before) }
        },
    )
    .await?;

    // Make both A and B unread-full (1/1) so fs_1 stays pending for BOTH (2/2 pending deliveries -> full!).
    host.with_inbox(|store| {
        assert_eq!(store.agent_status(AGENT_A)?.unread_count, 1);
        assert_eq!(store.agent_status(AGENT_B)?.unread_count, 1);
        Ok(())
    })
    .await?;

    // Cross-descriptor sharing: feishu.chat.messages + feishu.mentions share ONE live_only host/stream.
    // Batch 1 carries an upstream live_disconnect gap with a secret in `gap.reason`.
    // Wait and assert `live_disconnect` redaction BEFORE pushing Batch 2 (`host_backpressure_overflow`)!
    live_fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "live_events",
        "events": [feishu_event(
            "fs_1",
            "oc_alpha",
            Some("ou_bot"),
            &["feishu.chat.messages", "feishu.mentions"],
            "hello-live-1"
        )],
        "cursor": "fs_c1",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": {
            "kind": "live_disconnect",
            "replayable": false,
            "reason": "secret-gap-reason-leak-5476: token=xyz",
            "sinceCursor": "fs_c0",
            "observedAt": "2026-12-16T08:20:00Z"
        }
    }));
    wait_until("live_disconnect gap recorded before overflow batch", || {
        let host = host.clone();
        async move {
            let d = host.mcp_exclusive_source_diagnostics().await?;
            Ok(d.streams.iter().any(|s| {
                s.recovery_mode == "live_only"
                    && s.gap_detected
                    && s.last_gap_kind.as_deref() == Some("live_disconnect")
                    && s.pending_delivery_count == 2
            }))
        }
    })
    .await?;
    let live_disconnect_status = runtime_status_json(&client, &base).await?;
    assert!(
        !live_disconnect_status
            .to_string()
            .contains("secret-gap-reason-leak-5476"),
        "raw upstream live_disconnect gap.reason must never leak into runtime status: {live_disconnect_status}"
    );
    let live_disconnect_stream = live_disconnect_status["exclusive_event_sources"]["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["recovery_mode"] == "live_only")
        .unwrap();
    assert_eq!(live_disconnect_stream["last_gap_kind"], "live_disconnect");
    assert_eq!(
        live_disconnect_stream["last_gap_reason"],
        "live_connection_disconnected"
    );

    // Batch 2 arrives while staging is full (2 pending rows) -> live_only preserves existing pending & records host_backpressure_overflow!
    live_fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "live_events",
        "events": [feishu_event(
            "fs_2",
            "oc_alpha",
            Some("ou_bot"),
            &["feishu.chat.messages", "feishu.mentions"],
            "overflow-live-2"
        )],
        "cursor": "fs_c2",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));

    wait_until(
        "live_only overflow gap recorded while preserving pending fs_1",
        || {
            let host = host.clone();
            async move {
                let d = host.mcp_exclusive_source_diagnostics().await?;
                Ok(d.streams.iter().any(|s| {
                    s.recovery_mode == "live_only"
                        && s.gap_detected
                        && s.last_gap_kind.as_deref() == Some("host_backpressure_overflow")
                        && s.last_gap_replayable == Some(false)
                        && s.pending_delivery_count == 2
                }))
            }
        },
    )
    .await?;

    // Verify `holon inbox sub doctor` surfaces `gap_detected == true` on Agent A's Feishu binding
    // and that raw upstream `gap.reason` text is never echoed in runtime status or doctor!
    let live_status = runtime_status_json(&client, &base).await?;
    assert!(
        !live_status
            .to_string()
            .contains("secret-gap-reason-leak-5476"),
        "raw upstream gap.reason must never leak into runtime status: {live_status}"
    );
    let live_stream_status = live_status["exclusive_event_sources"]["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["recovery_mode"] == "live_only")
        .unwrap();
    assert_eq!(
        live_stream_status["last_gap_reason"],
        "host_staging_capacity_exceeded"
    );

    let fs_doctor = expect_json(
        client
            .get(format!(
                "{base}/api/control/agents/{AGENT_A}/inbox/subscriptions/{}?view=diagnosis",
                fs_a.binding_id
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(fs_doctor["subscription"]["gap_detected"], true);
    assert!(
        !fs_doctor
            .to_string()
            .contains("secret-gap-reason-leak-5476"),
        "raw upstream gap.reason must never leak into doctor"
    );

    host.shutdown().await?;
    server.abort();
    offset_srv.abort();
    live_srv.abort();
    Ok(())
}

#[tokio::test]
async fn exclusive_restart_recovery_at_both_commit_boundaries_and_late_fencing() -> Result<()> {
    let fake = FakeExclusiveMcp::new("offset", "5500112233");
    let (url, mock_srv) = spawn_fake_exclusive_mcp(fake.clone()).await?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config
        .stored_config
        .connectors
        .instances
        .insert("tg".into(), http_connector(&url, None));
    config.stored_config.connectors.bindings.extend([
        grant_events(AGENT_A, "tg", &["telegram.bot.updates"], &[]),
        grant_events(AGENT_B, "tg", &["telegram.bot.updates"], &[]),
    ]);
    support::persist_reload_config(&mut config)?;

    // ── Boot 1: Commit Event 1, then simulate crash BEFORE Event 2 commits (Boundary 1) ──
    let host1 = RuntimeHost::new(config.clone())?;
    host1
        .mount_inbox_with_config(InboxConfig {
            max_unread_count: 1,
            ..InboxConfig::default()
        })
        .await?;
    host1.create_named_agent(AGENT_A, None).await?;
    host1.create_named_agent(AGENT_B, None).await?;

    host1
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                ..Default::default()
            },
        )
        .await?;
    host1
        .mcp_add_subscription(
            AGENT_B,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                ..Default::default()
            },
        )
        .await?;

    let polls_before = fake.collect_log.lock().unwrap().len();
    wait_until(
        "Boot 1 collector observed idle cycle after A and B attached",
        || {
            let fake = fake.clone();
            async move { Ok(fake.collect_log.lock().unwrap().len() > polls_before) }
        },
    )
    .await?;

    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [tg_event(301, "-1001", "boot1-ev1")],
        "cursor": "c_301",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));

    wait_for_event_count(&host1, AGENT_A, 1).await?;
    wait_for_event_count(&host1, AGENT_B, 1).await?;

    // Save old stream generation + lease token before restart to verify late-connection fencing!
    let old_stream = host1
        .with_inbox(|store| Ok(store.list_source_streams()?.into_iter().next().unwrap()))
        .await?;
    assert_eq!(old_stream.committed_cursor.as_deref(), Some("c_301"));

    // Crash/shutdown before Event 2 is ever committed (Boundary 1).
    host1.shutdown().await?;

    // ── Boot 2: Reopen SAME temp inbox.db; resumes from c_301, commits Event 2 (Boundary 2: A settles, B stays pending) ──
    // Queue Event 2 for Boot 2. Agent A ACKs Event 1 while Agent B stays full (unread = 1 == max_unread_count).
    fake.collect_log.lock().unwrap().clear();
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [tg_event(302, "-1001", "boot2-ev2")],
        "cursor": "c_302",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));

    let host2 = RuntimeHost::new(config.clone())?;
    host2
        .mount_inbox_with_config(InboxConfig {
            max_unread_count: 1,
            ..InboxConfig::default()
        })
        .await?;
    host2
        .with_inbox(|store| store.ack_through(AGENT_A, 1, Utc::now()))
        .await?;
    host2.spawn_mcp_subscriptions();

    // Agent A receives Event 2; Agent B stays blocked at quota with Event 2 pending in SQLite!
    assert_eq!(
        wait_for_event_count(&host2, AGENT_A, 2).await?,
        vec!["telegram:7700112233:301", "telegram:7700112233:302"]
    );
    wait_until(
        "Boot 2 resumed from c_301 and kept Event 2 pending for full B",
        || {
            let host2 = host2.clone();
            async move {
                let d = host2.mcp_exclusive_source_diagnostics().await?;
                Ok(d.streams.iter().any(|s| {
                    s.last_committed_seq == 2
                        && s.pending_delivery_count == 1
                        && s.stream_generation > old_stream.stream_generation
                }))
            }
        },
    )
    .await?;

    // Verify Boot 2 sent the exact committed cursor `c_301` on its first collect!
    let first_boot2_cursor = fake.collect_log.lock().unwrap().first().cloned();
    assert_eq!(
        first_boot2_cursor,
        Some((Some("c_301".to_owned()), "updates".to_owned())),
        "restart after Boundary 1 must resume from last committed cursor c_301"
    );

    // Late-connection fencing: a late commit using Boot 1's old (stream_generation, lease_token) MUST be rejected!
    let old_key = old_stream.stream_key.clone();
    let old_gen = old_stream.stream_generation;
    let old_token = old_stream.lease_token.clone();
    let late_err = host2
        .with_inbox(move |store| {
            store.commit_source_batch(
                &holon_inbox::SourceBatchCommit {
                    stream_key: &old_key,
                    stream_generation: old_gen,
                    lease_token: &old_token,
                    expected_committed_cursor: Some("c_301"),
                    expected_last_committed_seq: 1,
                    participants: &[],
                    events: &[],
                    cursor: holon_inbox::CursorUpdate::Set("stale_late_cursor"),
                    gap: None,
                },
                Utc::now(),
            )
        })
        .await
        .unwrap_err();
    assert!(
        matches!(
            late_err.downcast_ref::<holon_inbox::InboxError>(),
            Some(holon_inbox::InboxError::StaleStreamGeneration { .. })
        ),
        "late connection batch must be fenced with StaleStreamGeneration, got {late_err:?}"
    );

    // Crash/shutdown Boot 2 AFTER Tx #1 committed c_302, while Agent B STILL has pending Event 2 (Boundary 2)!
    host2.shutdown().await?;

    // ── Boot 3: Reopen SAME temp inbox.db -> drains ONLY unsettled B without duplicating A! ──
    fake.collect_log.lock().unwrap().clear();
    let host3 = RuntimeHost::new(config.clone())?;
    host3
        .mount_inbox_with_config(InboxConfig {
            max_unread_count: 10,
            ..InboxConfig::default()
        })
        .await?;
    host3.spawn_mcp_subscriptions();

    // Agent B drains unsettled Event 2 in strict order; Agent A gets zero duplicates!
    assert_eq!(
        wait_for_event_count(&host3, AGENT_B, 2).await?,
        vec!["telegram:7700112233:301", "telegram:7700112233:302"]
    );
    wait_until(
        "Boot 3 drained all pending rows and resumed from c_302",
        || {
            let host3 = host3.clone();
            let fake = fake.clone();
            async move {
                let d = host3.mcp_exclusive_source_diagnostics().await?;
                let log = fake.collect_log.lock().unwrap();
                Ok(d.streams.iter().any(|s| s.pending_delivery_count == 0)
                    && log
                        .first()
                        .is_some_and(|(cur, _)| cur.as_deref() == Some("c_302")))
            }
        },
    )
    .await?;
    assert_eq!(
        read_event_ids(&host3, AGENT_A).await?,
        vec!["telegram:7700112233:301", "telegram:7700112233:302"]
    );

    // Verify staged payload was freed once B settled.
    let staged_after = host3
        .with_inbox(|store| {
            let s = store.list_source_streams()?.into_iter().next().unwrap();
            store.count_staged_source_events(&s.stream_key)
        })
        .await?;
    assert_eq!(staged_after, 0);

    host3.shutdown().await?;
    mock_srv.abort();
    Ok(())
}

#[tokio::test]
async fn exclusive_review_regressions_sole_filter_edit_halted_doctor_ttl_terminal_and_route_switch(
) -> Result<()> {
    let fake = FakeExclusiveMcp::new("offset", "6600112233");
    let (url, mock_srv) = spawn_fake_exclusive_mcp(fake.clone()).await?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config
        .stored_config
        .connectors
        .instances
        .insert("tg".into(), http_connector(&url, None));
    config.stored_config.connectors.bindings.extend([
        grant_events(
            AGENT_A,
            "tg",
            &["telegram.bot.updates", "switch.test.event"],
            &[],
        ),
        grant_events(AGENT_B, "tg", &["telegram.bot.updates"], &[]),
    ]);
    support::persist_reload_config(&mut config)?;

    let host = RuntimeHost::new(config.clone())?;
    host.mount_inbox_with_config(InboxConfig {
        max_unread_count: 1,
        ..InboxConfig::default()
    })
    .await?;
    host.create_named_agent(AGENT_A, None).await?;
    host.create_named_agent(AGENT_B, None).await?;
    let (base, server) = spawn_status_server_for_host(host.clone(), &config).await?;
    let client = Client::new();

    // ── 1. Sole subscriber filter edit during in-flight collect must NOT kill the stream ──
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    *fake.collect_entered.lock().unwrap() = Some(entered.clone());
    *fake.collect_gate.lock().unwrap() = Some(release.clone());
    fake.hold_collect.store(true, Ordering::SeqCst);

    let mut ev501 = tg_event(501, "-1001", "gen1-inflight");
    ev501["inboxHints"]["groupKey"] = json!("chat:-1001:keep");
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [ev501],
        "cursor": "c_501",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));

    let sub_a = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                ..Default::default()
            },
        )
        .await?;

    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("sole-subscriber collector should enter held events/collect");

    // Edit sole subscriber A's filter while gen-1 batch is in flight -> bumps gen 1 -> gen 2.
    let edited_a = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                filters: Some(BindingFilters {
                    receive: Some(EventFilter {
                        include: Some(EventMatch {
                            group_key: Some(vec!["chat:-1001:keep".into()]),
                            ..Default::default()
                        }),
                        exclude: None,
                    }),
                    wake: None,
                }),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(edited_a.binding_id, sub_a.binding_id);
    assert_eq!(edited_a.generation, 2);

    // Queue post-edit events right behind the in-flight batch, then release the held collect!
    let mut ev502 = tg_event(502, "-1001", "filtered-out-by-gen2");
    ev502["inboxHints"]["groupKey"] = json!("chat:-1001:drop");
    let mut ev503 = tg_event(503, "-1001", "accepted-by-gen2");
    ev503["inboxHints"]["groupKey"] = json!("chat:-1001:keep");
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [ev502, ev503],
        "cursor": "c_503",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));

    fake.hold_collect.store(false, Ordering::SeqCst);
    release.notify_waiters();

    // Stream MUST stay alive and deliver ev503 under gen 2 without needing a manual re-attach!
    assert_eq!(
        wait_for_event_count(&host, AGENT_A, 1).await?,
        vec!["telegram:7700112233:503"]
    );
    let diag_live = host.mcp_exclusive_source_diagnostics().await?;
    assert!(diag_live.streams[0].active);
    assert!(!diag_live.streams[0].halted);

    // ── 2. Halted stream reports non-healthy in owner-scoped doctor AND recovers on new attach ──
    fake.push_collect_error(json!({
        "code": -32000,
        "message": "cursor rejected",
        "data": {
            "schemaVersion": 1,
            "code": "INVALID_CURSOR",
            "scope": "stream",
            "retryable": false
        }
    }));
    wait_until("stream halted on non-retryable INVALID_CURSOR", || {
        let host = host.clone();
        async move {
            let d = host.mcp_exclusive_source_diagnostics().await?;
            Ok(d.streams.iter().any(|s| {
                s.halted
                    && !s.active
                    && s.connection_error_code.as_deref() == Some("INVALID_CURSOR")
            }))
        }
    })
    .await?;

    let halted_doctor = expect_json(
        client
            .get(format!(
                "{base}/api/control/agents/{AGENT_A}/inbox/subscriptions/{}?view=diagnosis",
                sub_a.binding_id
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_ne!(
        halted_doctor["subscription"]["diagnosis"]["reason_code"], "healthy",
        "halted exclusive stream must never report healthy: {halted_doctor}"
    );
    assert_eq!(
        halted_doctor["subscription"]["diagnosis"]["reason_code"],
        "invalid_configuration"
    );
    assert_eq!(
        halted_doctor["subscription"]["diagnosis"]["automatic_recovery"],
        "not_possible"
    );

    // Same-binding re-attach at the SAME generation (e.g. re-add with identical params)
    // MUST replace the halted stream loop instead of returning a dead reused stream!
    host.with_inbox(|store| store.ack_through(AGENT_A, 1, Utc::now()))
        .await?;
    let reattached_a = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                filters: Some(BindingFilters {
                    receive: Some(EventFilter {
                        include: Some(EventMatch {
                            group_key: Some(vec!["chat:-1001:keep".into()]),
                            ..Default::default()
                        }),
                        exclude: None,
                    }),
                    wake: None,
                }),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(reattached_a.binding_id, sub_a.binding_id);
    assert_eq!(reattached_a.generation, 2);

    let mut ev504 = tg_event(504, "-1001", "recovered-after-same-binding-reattach");
    ev504["inboxHints"]["groupKey"] = json!("chat:-1001:keep");
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [ev504],
        "cursor": "c_504",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));
    assert_eq!(
        wait_for_event_count(&host, AGENT_A, 2).await?,
        vec!["telegram:7700112233:503", "telegram:7700112233:504"]
    );
    let diag_recovered = host.mcp_exclusive_source_diagnostics().await?;
    assert!(diag_recovered.streams[0].active);
    assert!(!diag_recovered.streams[0].halted);

    // Generation bump followed by replacement `attach_subscription` failure MUST detach the
    // stale gen-2 subscriber cleanly instead of spinning in an unbounded 25ms retry loop!
    {
        let mut outcomes = fake.resolve_outcomes.lock().unwrap();
        // 1st resolve (discovery in add_subscription) succeeds; 2nd resolve (attach_subscription) fails!
        outcomes.push_back(None);
        outcomes.push_back(Some(json!({
            "code": -32000,
            "message": "transient resolve error during replacement attach",
            "data": {
                "schemaVersion": 1,
                "code": "UPSTREAM_UNAVAILABLE",
                "scope": "host",
                "retryable": true
            }
        })));
    }
    let failed_edit = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                filters: Some(BindingFilters {
                    receive: Some(EventFilter {
                        include: Some(EventMatch {
                            group_key: Some(vec!["chat:-1001:keep-v3".into()]),
                            ..Default::default()
                        }),
                        exclude: None,
                    }),
                    wake: None,
                }),
                ..Default::default()
            },
        )
        .await;
    assert!(
        failed_edit.is_err(),
        "replacement attach should fail when scripted resolve errors"
    );
    assert!(
        host.mcp_exclusive_source_diagnostics()
            .await?
            .hosts
            .is_empty(),
        "failed replacement attach after generation bump must detach stale gen-2 subscriber"
    );
    let polls_after_detach = fake.collect_log.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        fake.collect_log.lock().unwrap().len(),
        polls_after_detach,
        "detached stale stream must not spin in a 25ms retry loop"
    );

    // Attach B on the same stream for terminal & TTL checks.
    host.with_inbox(|store| store.ack_through(AGENT_A, 2, Utc::now()))
        .await?;
    let sub_b = host
        .mcp_add_subscription(
            AGENT_B,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                retire_on_terminal: Some(true),
                ..Default::default()
            },
        )
        .await?;
    let polls_before = fake.collect_log.lock().unwrap().len();
    wait_until("stream actively polling with B attached", || {
        let fake = fake.clone();
        async move { Ok(fake.collect_log.lock().unwrap().len() > polls_before) }
    })
    .await?;

    // ── 3. Terminal retirement invalidates remaining pending deliveries and detaches host ──
    host.mcp_remove_subscription(AGENT_A, &sub_a.binding_id)
        .await?;
    let polls_before = fake.collect_log.lock().unwrap().len();
    wait_until("collector settled with only B attached", || {
        let fake = fake.clone();
        async move { Ok(fake.collect_log.lock().unwrap().len() > polls_before) }
    })
    .await?;

    let mut ev701 = tg_event(701, "-1001", "terminal-event");
    ev701["inboxHints"]["lifecycle"] = json!({ "terminal": true });
    let ev702 = tg_event(702, "-1001", "trailing-pending-after-terminal");
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [ev701, ev702],
        "cursor": "c_702",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));

    assert_eq!(
        wait_for_event_count(&host, AGENT_B, 1).await?,
        vec!["telegram:7700112233:701"]
    );
    wait_until(
        "terminal retirement cleared trailing pending row and detached host",
        || {
            let host = host.clone();
            let bid = sub_b.binding_id.clone();
            async move {
                let status = host.mcp_subscription_status(AGENT_B, &bid).await?;
                let d = host.mcp_exclusive_source_diagnostics().await?;
                Ok(status.status == BindingStatus::Paused
                    && d.hosts.is_empty()
                    && d.streams.iter().all(|s| s.pending_delivery_count == 0))
            }
        },
    )
    .await?;

    // ── 4. TTL expiration clears pending rows and immediately detaches host from drainer ──
    host.with_inbox(|store| store.ack_through(AGENT_B, 1, Utc::now()))
        .await?;
    let sub_ttl = host
        .mcp_add_subscription(
            AGENT_B,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({"chatId": "-1001"}))?,
                ttl_ms: Some(1_000),
                ..Default::default()
            },
        )
        .await?;
    let polls_before = fake.collect_log.lock().unwrap().len();
    wait_until("collector polling for TTL subscription", || {
        let fake = fake.clone();
        async move { Ok(fake.collect_log.lock().unwrap().len() > polls_before) }
    })
    .await?;
    // Push 2 events while max_unread_count = 1 -> ev710 fills quota, ev711 stays pending until TTL expires!
    fake.push_collect_page(json!({
        "schemaVersion": 1,
        "streamId": "updates",
        "events": [
            tg_event(710, "-1001", "fills-quota"),
            tg_event(711, "-1001", "pending-when-ttl-expires")
        ],
        "cursor": "c_711",
        "hasMore": false,
        "nextPollMs": 30,
        "gap": null
    }));
    wait_for_event_count(&host, AGENT_B, 2).await?;
    wait_until(
        "TTL expiry retired binding, cleared pending rows, and detached host",
        || {
            let host = host.clone();
            let bid = sub_ttl.binding_id.clone();
            async move {
                let status = host.mcp_subscription_status(AGENT_B, &bid).await?;
                let d = host.mcp_exclusive_source_diagnostics().await?;
                Ok(status.status == BindingStatus::Paused
                    && d.hosts.is_empty()
                    && d.streams.iter().all(|s| s.pending_delivery_count == 0))
            }
        },
    )
    .await?;

    // ── 5. Route-path switch (exclusive -> legacy -> exclusive) on same binding never leaves dual collectors ──
    fake.switch_event_exclusive.store(true, Ordering::SeqCst);
    let sw1 = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "switch.test.event".into(),
                connector_id: Some("tg".into()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(sw1.generation, 1);
    assert_eq!(
        host.mcp_exclusive_source_diagnostics().await?.hosts.len(),
        1
    );

    // Switch descriptor to replayable (legacy) -> bumps generation (1 -> 2) and detaches exclusive host!
    fake.switch_event_exclusive.store(false, Ordering::SeqCst);
    fake.legacy_queue.lock().unwrap().push_back(json!({
        "eventId": "switch-legacy-1",
        "name": "switch.test.event",
        "timestamp": "2026-12-16T08:40:00Z",
        "data": { "mode": "legacy" }
    }));
    let sw2 = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "switch.test.event".into(),
                connector_id: Some("tg".into()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(sw2.binding_id, sw1.binding_id);
    assert_eq!(sw2.generation, 2);
    assert!(
        host.mcp_exclusive_source_diagnostics()
            .await?
            .hosts
            .is_empty(),
        "switching exclusive -> legacy must detach exclusive host"
    );
    wait_for_event_count(&host, AGENT_A, 3).await?;

    // Switch back to exclusive -> bumps generation (2 -> 3), stops legacy worker, and re-attaches exclusive host!
    let legacy_calls_before = fake.legacy_poll_calls.load(Ordering::SeqCst);
    fake.switch_event_exclusive.store(true, Ordering::SeqCst);
    let sw3 = host
        .mcp_add_subscription(
            AGENT_A,
            holon::mcp::McpSubscriptionAddRequest {
                event_name: "switch.test.event".into(),
                connector_id: Some("tg".into()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(sw3.binding_id, sw1.binding_id);
    assert_eq!(sw3.generation, 3);
    assert_eq!(
        host.mcp_exclusive_source_diagnostics().await?.hosts.len(),
        1
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        fake.legacy_poll_calls.load(Ordering::SeqCst),
        legacy_calls_before,
        "switching legacy -> exclusive must stop the legacy poll worker"
    );

    host.shutdown().await?;
    server.abort();
    mock_srv.abort();
    Ok(())
}
