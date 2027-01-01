use super::*;
use crate::config::AppConfig;
use crate::provider::StubProvider;
use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use holon_inbox::{BusinessKey, ReadQuery};
use std::sync::{Arc, Mutex};
use tempfile::{tempdir, TempDir};
use tokio::net::TcpListener;
use uxc_mcp::{
    EventStreamMessage, McpConnectOptions, McpEndpoint, McpHttpAuth, StreamEventsParams,
};

const EVENTS_EXTENSION: &str = "io.modelcontextprotocol/events";
const CONNECTOR_ID: &str = "github-test";
const AGENT_ID: &str = "default";

struct ScriptedMcpState {
    poll_events: Vec<Value>,
    stream_events: Vec<Value>,
}

async fn handle_mcp(
    State(state): State<Arc<Mutex<ScriptedMcpState>>>,
    Json(rpc): Json<Value>,
) -> Response {
    let id = rpc["id"].clone();
    let method = rpc["method"].as_str().unwrap_or("");
    match method {
        "server/discover" => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "tools": {},
                    "extensions": { (EVENTS_EXTENSION): {} }
                },
                "serverInfo": { "name": "business-keys-test-mcp", "version": "1.0.0" }
            }
        }))
        .into_response(),
        "events/poll" => {
            let events = state.lock().unwrap().poll_events.clone();
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "events": events,
                    "cursor": "poll-cursor-1",
                    "hasMore": false
                }
            }))
            .into_response()
        }
        "events/stream" => {
            let events = state.lock().unwrap().stream_events.clone();
            let mut body = String::new();
            let active = json!({
                "jsonrpc": "2.0",
                "method": "notifications/events/active",
                "params": {
                    "cursor": "stream-cursor-0",
                    "truncated": false,
                    "heartbeatMs": 30000,
                    "_meta": { "io.modelcontextprotocol/subscriptionId": id }
                }
            });
            body.push_str(&format!("data: {active}\n\n"));

            for mut event in events {
                let obj = event
                    .as_object_mut()
                    .expect("scripted stream event must be a JSON object");
                let meta = obj
                    .entry("_meta")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .expect("_meta must be a JSON object");
                meta.insert("io.modelcontextprotocol/subscriptionId".into(), id.clone());
                let notification = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/events/event",
                    "params": event
                });
                body.push_str(&format!("data: {notification}\n\n"));
            }

            let terminated = json!({
                "jsonrpc": "2.0",
                "method": "notifications/events/terminated",
                "params": {
                    "_meta": { "io.modelcontextprotocol/subscriptionId": id }
                }
            });
            body.push_str(&format!("data: {terminated}\n\n"));

            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/event-stream")],
                body,
            )
                .into_response()
        }
        _ => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("unsupported method {method}") }
        }))
        .into_response(),
    }
}

async fn start_scripted_mcp(
    poll_events: Vec<Value>,
    stream_events: Vec<Value>,
) -> (String, tokio::task::JoinHandle<()>) {
    let state = Arc::new(Mutex::new(ScriptedMcpState {
        poll_events,
        stream_events,
    }));
    let app = Router::new()
        .route("/mcp", post(handle_mcp))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, task)
}

async fn connect_client(url: &str) -> McpClient {
    let mut client = McpClient::connect(McpConnectOptions::new(McpEndpoint::StreamableHttp {
        url: url.to_string(),
        auth: McpHttpAuth::Anonymous,
    }))
    .await
    .expect("connect scripted MCP client");
    client.discover().await.expect("discover scripted MCP");
    client
}

async fn setup_host_with_connector(mcp_url: &str) -> (TempDir, RuntimeHost) {
    let home = tempdir().unwrap();
    let config_json = json!({
        "model": { "default": "openai/gpt-5.4" },
        "connectors": {
            "instances": {
                (CONNECTOR_ID): {
                    "enabled": true,
                    "transport": "streamable_http",
                    "url": mcp_url
                }
            },
            "bindings": [{
                "agent_id": AGENT_ID,
                "connector_id": CONNECTOR_ID,
                "events": [
                    {
                        "event_name": "github.repo.events",
                        "allowed_delivery": ["poll"]
                    },
                    {
                        "event_name": "github.pr.activity",
                        "allowed_delivery": ["stream"]
                    }
                ],
                "tools": []
            }]
        }
    });
    std::fs::write(
        persisted_config_path(home.path()),
        serde_json::to_string_pretty(&config_json).unwrap(),
    )
    .unwrap();
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = None;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok"))).unwrap();
    (home, host)
}

async fn register_binding(
    host: &RuntimeHost,
    event_name: &str,
    delivery_mode: &str,
    arguments: Map<String, Value>,
) -> (String, u64, PersistedMcpSubscriptionConfig) {
    let sub_cfg = PersistedMcpSubscriptionConfig {
        connector_id: CONNECTOR_ID.to_string(),
        event_name: event_name.to_string(),
        arguments: arguments.clone(),
        delivery_mode: delivery_mode.to_string(),
        retire_on_terminal: false,
        expires_at: None,
        filters: None,
        exclusive: None,
    };
    let canonical_args = canonical_json_object(&arguments);
    let binding_id =
        mcp_subscription_binding_id(AGENT_ID, CONNECTOR_ID, event_name, &canonical_args);
    let config_value = serde_json::to_value(&sub_cfg).unwrap();
    let bid_clone = binding_id.clone();
    let outcome = host
        .with_inbox(move |store| {
            store.ensure_mcp_subscription_binding(
                AGENT_ID,
                &bid_clone,
                McpSubscriptionOptions {
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    config: config_value,
                },
                Utc::now(),
            )
        })
        .await
        .unwrap();
    (binding_id, outcome.binding.generation, sub_cfg)
}

fn unwrap_commit(result: Result<CommitOutcome, CommitError>, context: &str) -> CommitOutcome {
    match result {
        Ok(outcome) => outcome,
        Err(CommitError::StopWorker) => panic!("{context}: StopWorker"),
        Err(CommitError::IdentityChanged) => panic!("{context}: IdentityChanged"),
        Err(CommitError::Retryable) => panic!("{context}: Retryable"),
    }
}

async fn collect_stream_events(client: &mut McpClient, event_name: &str) -> Vec<EventItem> {
    let mut stream = client
        .open_event_stream(StreamEventsParams::new(event_name))
        .await
        .expect("open push event stream");
    let mut received = Vec::new();
    while let Some(message) = stream.recv().await {
        match message {
            EventStreamMessage::Active { .. } => {}
            EventStreamMessage::Event(item) => received.push(item),
            EventStreamMessage::Terminated | EventStreamMessage::Ended { .. } => break,
            _ => {}
        }
    }
    received
}

#[tokio::test]
async fn poll_and_push_preserve_valid_business_keys_across_subscriptions_and_lookup() {
    let entity_key = "v1:github:github.com:42:review_comment:9001";
    let operation_key = "v1:github:github.com:42:review_comment:9001:created:1";

    let poll_wire = vec![json!({
        "eventId": "github:holon-run/holon:event:1001",
        "name": "github.repo.events",
        "timestamp": "2026-12-16T10:00:00Z",
        "data": { "repo": "holon-run/holon", "comment_id": 9001 },
        "entityKey": entity_key,
        "operationKey": operation_key,
        "_meta": { "io.holon.inbox": { "groupKey": "repo:holon-run/holon" } }
    })];
    let stream_wire = vec![json!({
        "eventId": "github:holon-run/holon:pr:7:comment:9001",
        "name": "github.pr.activity",
        "timestamp": "2026-12-16T10:00:01Z",
        "data": { "repo": "holon-run/holon", "pr": 7, "comment_id": 9001 },
        "cursor": "stream-cursor-1",
        "entityKey": entity_key,
        "operationKey": operation_key,
        "_meta": { "io.holon.inbox": { "groupKey": "pr:7" } }
    })];

    let (url, server) = start_scripted_mcp(poll_wire, stream_wire).await;
    let (_home, host) = setup_host_with_connector(&url).await;

    let (poll_bid, poll_gen, poll_sub) = register_binding(
        &host,
        "github.repo.events",
        "poll",
        json!({ "repo": "holon-run/holon" })
            .as_object()
            .unwrap()
            .clone(),
    )
    .await;
    let (stream_bid, stream_gen, stream_sub) = register_binding(
        &host,
        "github.pr.activity",
        "stream",
        json!({ "repo": "holon-run/holon", "number": 7 })
            .as_object()
            .unwrap()
            .clone(),
    )
    .await;

    // Decode poll page through real uxc-mcp `poll_events_once` and commit.
    let mut poll_client = connect_client(&url).await;
    let page = poll_client
        .poll_events_once(PollEventsParams::new("github.repo.events"))
        .await
        .expect("poll_events_once");
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].entity_key.as_deref(), Some(entity_key));
    assert_eq!(page.events[0].operation_key.as_deref(), Some(operation_key));

    let poll_commit = unwrap_commit(
        commit_mcp_items(
            &host,
            AGENT_ID,
            &poll_bid,
            poll_gen,
            &poll_sub,
            "streamable_http",
            &page.events,
            McpBatchProgress::Poll {
                cursor: page.cursor.clone(),
                truncated: page.truncated,
                fence: None,
            },
        )
        .await,
        "commit poll page",
    );
    assert_eq!(poll_commit.inserted, 1);

    // Replaying the same poll delivery on the same binding must not add a record.
    let poll_replay = unwrap_commit(
        commit_mcp_items(
            &host,
            AGENT_ID,
            &poll_bid,
            poll_gen,
            &poll_sub,
            "streamable_http",
            &page.events,
            McpBatchProgress::Poll {
                cursor: page.cursor.clone(),
                truncated: page.truncated,
                fence: None,
            },
        )
        .await,
        "replay poll page",
    );
    assert_eq!(poll_replay.inserted, 0);

    // Decode push events through real uxc-mcp `open_event_stream` / `EventStream::recv` and commit.
    let mut stream_client = connect_client(&url).await;
    let stream_items = collect_stream_events(&mut stream_client, "github.pr.activity").await;
    assert_eq!(stream_items.len(), 1);
    assert_eq!(stream_items[0].entity_key.as_deref(), Some(entity_key));
    assert_eq!(
        stream_items[0].operation_key.as_deref(),
        Some(operation_key)
    );

    let stream_commit = unwrap_commit(
        commit_mcp_items(
            &host,
            AGENT_ID,
            &stream_bid,
            stream_gen,
            &stream_sub,
            "streamable_http",
            &stream_items,
            McpBatchProgress::Stream {
                checkpoint: stream_items[0].cursor.clone(),
                gap_detected: None,
                activate_opening: true,
                fence: None,
            },
        )
        .await,
        "commit push event",
    );
    assert_eq!(stream_commit.inserted, 1);

    // Query by entity_key and operation_key: both deliveries must exist with verbatim keys.
    let (by_entity, by_operation) = host
        .with_inbox(move |store| {
            let e =
                store.lookup_business_key(AGENT_ID, BusinessKey::Entity(entity_key), None, None)?;
            let o = store.lookup_business_key(
                AGENT_ID,
                BusinessKey::Operation(operation_key),
                None,
                None,
            )?;
            Ok((e, o))
        })
        .await
        .unwrap();

    assert_eq!(by_entity.entries.len(), 2);
    assert_eq!(by_operation.entries.len(), 2);
    assert_eq!(by_entity.entries[0].binding_id, poll_bid);
    assert_eq!(by_entity.entries[0].event_name, "github.repo.events");
    assert_eq!(by_entity.entries[0].entity_key.as_deref(), Some(entity_key));
    assert_eq!(
        by_entity.entries[0].operation_key.as_deref(),
        Some(operation_key)
    );
    assert_eq!(by_entity.entries[1].binding_id, stream_bid);
    assert_eq!(by_entity.entries[1].event_name, "github.pr.activity");
    assert_eq!(by_entity.entries[1].entity_key.as_deref(), Some(entity_key));
    assert_eq!(
        by_entity.entries[1].operation_key.as_deref(),
        Some(operation_key)
    );
    assert_ne!(
        by_entity.entries[0].external_event_id,
        by_entity.entries[1].external_event_id
    );

    // Acking the poll delivery must leave the push delivery unacked (independent ack).
    let poll_entry_id = by_entity.entries[0].entry.entry_id.clone();
    let after_ack = host
        .with_inbox(move |store| {
            let acked = store.ack_ids(AGENT_ID, &[poll_entry_id.as_str()], Utc::now())?;
            assert_eq!(acked, 1);
            store.lookup_business_key(AGENT_ID, BusinessKey::Operation(operation_key), None, None)
        })
        .await
        .unwrap();
    assert!(after_ack.entries[0].acked_at.is_some());
    assert!(after_ack.entries[1].acked_at.is_none());

    // A distinct external_event_id with the same business keys on the same binding must NOT dedup.
    let mut second_poll_item = page.events[0].clone();
    second_poll_item.event_id = "github:holon-run/holon:event:1002".to_string();
    let second_commit = unwrap_commit(
        commit_mcp_items(
            &host,
            AGENT_ID,
            &poll_bid,
            poll_gen,
            &poll_sub,
            "streamable_http",
            &[second_poll_item],
            McpBatchProgress::Poll {
                cursor: Some("poll-cursor-2".into()),
                truncated: false,
                fence: None,
            },
        )
        .await,
        "commit distinct event with same business keys",
    );
    assert_eq!(second_commit.inserted, 1);

    let after_third = host
        .with_inbox(move |store| {
            store.lookup_business_key(AGENT_ID, BusinessKey::Operation(operation_key), None, None)
        })
        .await
        .unwrap();
    assert_eq!(after_third.entries.len(), 3);

    let _ = poll_client.close().await;
    let _ = stream_client.close().await;
    server.abort();
}

#[tokio::test]
async fn poll_and_push_missing_or_invalid_business_keys_do_not_dedup_or_drop() {
    let valid_entity = "v1:github:github.com:42:review_comment:9002";
    let decoy_entity = "v1:github:github.com:42:review_comment:7777";
    let decoy_operation = "v1:github:github.com:42:review_comment:7777:created:1";

    let build_cases = |prefix: &str, event_name: &str| {
        vec![
            // 1. Missing top-level keys with decoy keys inside payload and `_meta`.
            json!({
                "eventId": format!("{prefix}-missing-1"),
                "name": event_name,
                "timestamp": "2026-12-16T10:10:00Z",
                "data": { "entityKey": decoy_entity, "operationKey": decoy_operation },
                "_meta": {
                    "io.holon.inbox": {
                        "entityKey": decoy_entity,
                        "operationKey": decoy_operation
                    }
                }
            }),
            // 2. Second missing-key delivery with distinct eventId: must not dedup against #1.
            json!({
                "eventId": format!("{prefix}-missing-2"),
                "name": event_name,
                "timestamp": "2026-12-16T10:10:01Z",
                "data": { "entityKey": decoy_entity, "operationKey": decoy_operation }
            }),
            // 3. Invalid entityKey (non-canonical host case) + valid-looking operationKey.
            json!({
                "eventId": format!("{prefix}-invalid-entity-1"),
                "name": event_name,
                "timestamp": "2026-12-16T10:10:02Z",
                "data": { "seq": 3 },
                "entityKey": "v1:github:GitHub.com:42:review_comment:9002",
                "operationKey": "v1:github:github.com:42:review_comment:9002:created:1"
            }),
            // 4. Second invalid-entity delivery with distinct eventId: must not dedup against #3.
            json!({
                "eventId": format!("{prefix}-invalid-entity-2"),
                "name": event_name,
                "timestamp": "2026-12-16T10:10:03Z",
                "data": { "seq": 4 },
                "entityKey": "v1:github:GitHub.com:42:review_comment:9002",
                "operationKey": "v1:github:github.com:42:review_comment:9002:created:1"
            }),
            // 5. Valid entityKey + mismatched operationKey: keep entity, drop operation, keep delivery.
            json!({
                "eventId": format!("{prefix}-mismatched-op"),
                "name": event_name,
                "timestamp": "2026-12-16T10:10:04Z",
                "data": { "seq": 5 },
                "entityKey": valid_entity,
                "operationKey": "v1:github:github.com:42:review_comment:9999:created:1"
            }),
            // 6. Missing entityKey + present operationKey: both absent, delivery kept.
            json!({
                "eventId": format!("{prefix}-orphan-op"),
                "name": event_name,
                "timestamp": "2026-12-16T10:10:05Z",
                "data": { "seq": 6 },
                "operationKey": "v1:github:github.com:42:review_comment:9002:created:1"
            }),
        ]
    };

    let poll_wire = build_cases("poll", "github.repo.events");
    let stream_wire = build_cases("stream", "github.pr.activity");
    let expected_per_path = poll_wire.len();

    let (url, server) = start_scripted_mcp(poll_wire, stream_wire).await;
    let (_home, host) = setup_host_with_connector(&url).await;

    let (poll_bid, poll_gen, poll_sub) =
        register_binding(&host, "github.repo.events", "poll", Map::new()).await;
    let (stream_bid, stream_gen, stream_sub) =
        register_binding(&host, "github.pr.activity", "stream", Map::new()).await;

    let mut poll_client = connect_client(&url).await;
    let page = poll_client
        .poll_events_once(PollEventsParams::new("github.repo.events"))
        .await
        .expect("poll_events_once");
    assert_eq!(page.events.len(), expected_per_path);
    let poll_commit = unwrap_commit(
        commit_mcp_items(
            &host,
            AGENT_ID,
            &poll_bid,
            poll_gen,
            &poll_sub,
            "streamable_http",
            &page.events,
            McpBatchProgress::Poll {
                cursor: page.cursor.clone(),
                truncated: page.truncated,
                fence: None,
            },
        )
        .await,
        "commit poll batch",
    );
    assert_eq!(poll_commit.inserted, expected_per_path);

    let mut stream_client = connect_client(&url).await;
    let stream_items = collect_stream_events(&mut stream_client, "github.pr.activity").await;
    assert_eq!(stream_items.len(), expected_per_path);
    let mut stream_inserted = 0;
    for (idx, item) in stream_items.into_iter().enumerate() {
        let outcome = unwrap_commit(
            commit_mcp_items(
                &host,
                AGENT_ID,
                &stream_bid,
                stream_gen,
                &stream_sub,
                "streamable_http",
                &[item],
                McpBatchProgress::Stream {
                    checkpoint: Some(format!("stream-cursor-{}", idx + 1)),
                    gap_detected: None,
                    activate_opening: idx == 0,
                    fence: None,
                },
            )
            .await,
            "commit push item",
        );
        stream_inserted += outcome.inserted;
    }
    assert_eq!(stream_inserted, expected_per_path);

    let (all_entries, valid_entity_hits, decoy_entity_hits) = host
        .with_inbox(move |store| {
            let page = store.read_entries(
                AGENT_ID,
                ReadQuery {
                    after_position: Some(0),
                    binding_id: None,
                    group_key: None,
                    group_by_key: false,
                    include_acked: true,
                    limit: Some(50),
                    ack_through: None,
                    ack: false,
                    include_payload: false,
                },
                Utc::now(),
            )?;
            let valid_hits = store.lookup_business_key(
                AGENT_ID,
                BusinessKey::Entity(valid_entity),
                None,
                None,
            )?;
            let decoy_hits = store.lookup_business_key(
                AGENT_ID,
                BusinessKey::Entity(decoy_entity),
                None,
                None,
            )?;
            Ok((page.entries, valid_hits.entries, decoy_hits.entries))
        })
        .await
        .unwrap();

    // No delivery lost and no spurious dedup across either transport.
    assert_eq!(all_entries.len(), expected_per_path * 2);
    // Decoy keys in payload / `_meta` must never be indexed.
    assert!(decoy_entity_hits.is_empty());
    // Valid entity with mismatched operation keeps the entity key and clears only the operation key.
    assert_eq!(valid_entity_hits.len(), 2);
    for entry in &valid_entity_hits {
        assert_eq!(entry.entity_key.as_deref(), Some(valid_entity));
        assert_eq!(entry.operation_key, None);
    }
    // Every other case must have both business keys absent.
    for summary in &all_entries {
        let ext = summary.latest.external_event_id.as_deref().unwrap_or("");
        if ext.ends_with("-mismatched-op") {
            assert_eq!(summary.latest.entity_key.as_deref(), Some(valid_entity));
            assert_eq!(summary.latest.operation_key, None);
        } else {
            assert_eq!(
                summary.latest.entity_key, None,
                "unexpected entity_key for {ext}"
            );
            assert_eq!(
                summary.latest.operation_key, None,
                "unexpected operation_key for {ext}"
            );
        }
    }

    let _ = poll_client.close().await;
    let _ = stream_client.close().await;
    server.abort();
}
