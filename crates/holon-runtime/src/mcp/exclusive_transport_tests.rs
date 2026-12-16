//! Real serialization-boundary round-trip tests verifying Holon's pinned
//! `uxc-mcp` transport against the shared exclusive event source fixtures in
//! `tests/fixtures/exclusive-event-sources/`.

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use uxc_mcp::{
    CollectEventsParams, EventConsumptionError, EventConsumptionMode, EventGapKind,
    EventRecoveryMode, ListEventsParams, McpClient, McpConnectOptions, McpEndpoint, McpError,
    McpHttpAuth, McpRemoteErrorScope, PollEventsParams, ResolveEventParams,
};

const EVENTS_EXTENSION: &str = "io.modelcontextprotocol/events";
const ALLOWED_ERROR_CODES: &[&str] = &[
    "GET_UPDATES_CONFLICT",
    "AUTHENTICATION_FAILED",
    "PERMISSION_DENIED",
    "INVALID_ARGUMENTS",
    "INVALID_CURSOR",
    "CURSOR_EXPIRED",
    "UNSUPPORTED_CONTRACT_VERSION",
    "IDENTITY_UNAVAILABLE",
    "UPSTREAM_UNAVAILABLE",
    "RATE_LIMITED",
];

fn fixture_json(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/exclusive-event-sources")
        .join(name);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read fixture {}: {err}", path.display()));
    serde_json::from_str(&raw)
        .unwrap_or_else(|err| panic!("failed to parse fixture {}: {err}", path.display()))
}

#[derive(Default)]
struct ScriptedServerState {
    descriptors: Vec<Value>,
    resolve_responses: BTreeMap<String, Value>,
    collect_responses: BTreeMap<String, Value>,
    collect_errors: BTreeMap<String, Value>,
    methods_seen: Vec<String>,
}

async fn handle_mcp(
    State(state): State<Arc<Mutex<ScriptedServerState>>>,
    Json(rpc): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let id = rpc["id"].clone();
    let method = rpc["method"].as_str().unwrap_or("").to_owned();
    let mut guard = state.lock().unwrap();
    if method != "server/discover" {
        guard.methods_seen.push(method.clone());
    }

    let body = match method.as_str() {
        "server/discover" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "tools": {},
                    "extensions": { (EVENTS_EXTENSION): {} }
                },
                "serverInfo": { "name": "holon-fixture-mcp", "version": "1.0.0" }
            }
        }),
        "events/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "events": guard.descriptors }
        }),
        "events/resolve" => {
            let key = rpc["params"]["name"].as_str().unwrap_or("");
            if let Some(result) = guard.resolve_responses.get(key) {
                json!({ "jsonrpc": "2.0", "id": id, "result": result })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": format!("unknown resolve case {key}") }
                })
            }
        }
        "events/collect" => {
            let key = rpc["params"]["streamId"].as_str().unwrap_or("");
            if let Some(err) = guard.collect_errors.get(key) {
                json!({ "jsonrpc": "2.0", "id": id, "error": err })
            } else if let Some(result) = guard.collect_responses.get(key) {
                json!({ "jsonrpc": "2.0", "id": id, "result": result })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": format!("unknown collect case {key}") }
                })
            }
        }
        "events/poll" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "events": [{
                    "eventId": "gh-pr-1",
                    "name": "github.pr.activity",
                    "timestamp": "2026-12-16T08:00:00Z",
                    "data": { "repo": "holon-run/holon", "number": 5473 },
                    "entityKey": "v1:github:github.com:holon-run/holon:pr:5473",
                    "operationKey": "v1:github:github.com:holon-run/holon:pr:5473:commented:1",
                    "_meta": { "io.holon.inbox": { "groupKey": "pr:5473" } }
                }],
                "cursor": "gh_cursor_next",
                "hasMore": false
            }
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": [{ "name": "echo", "description": "Echo tool" }] }
        }),
        "tools/call" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "content": [{ "type": "text", "text": "ok" }] }
        }),
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": "method not found" }
        }),
    };
    (StatusCode::OK, Json(body))
}

async fn start_scripted_server(
    state: Arc<Mutex<ScriptedServerState>>,
) -> (String, tokio::task::JoinHandle<()>) {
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

#[tokio::test]
async fn shared_contract_vectors_round_trip_through_pinned_uxc_mcp() {
    let declarations = fixture_json("declarations.json");
    let github_controls = fixture_json("github-control-vectors.json");
    let identity_leases = fixture_json("identity-and-leases.json");
    let routing_auth = fixture_json("routing-and-auth.json");
    let tg_scenarios = fixture_json("telegram-offset-scenarios.json");
    let fs_scenarios = fixture_json("feishu-live-scenarios.json");

    let mut scripted = ScriptedServerState::default();

    // Load all descriptor fixtures (tagged with unique names so every case survives in one catalog).
    for case in declarations["cases"].as_array().unwrap() {
        let mut desc = case["descriptor"].clone();
        desc["name"] = case["id"].clone();
        scripted.descriptors.push(desc);
    }
    for case in github_controls["cases"].as_array().unwrap() {
        let mut desc = case["descriptor"].clone();
        desc["name"] = case["id"].clone();
        scripted.descriptors.push(desc);
    }

    // Load all resolve responses from identity-and-leases.json plus invalid predicates.
    for case in identity_leases["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        for side in ["left", "right"] {
            if let Some(resp) = case.get(side).and_then(|s| s.get("resolveResponse")) {
                scripted
                    .resolve_responses
                    .insert(format!("{id}__{side}"), resp.clone());
            }
        }
    }
    for bad_pred in routing_auth["invalidPredicateCases"].as_array().unwrap() {
        let id = bad_pred["id"].as_str().unwrap();
        scripted.resolve_responses.insert(
            format!("bad_pred__{id}"),
            json!({
                "schemaVersion": 1,
                "consumption": { "mode": "exclusive_single_consumer", "recovery": "offset" },
                "verifiedUpstream": {
                    "environment": "api.telegram.org",
                    "principalKind": "telegram_bot",
                    "principalId": "7700112233"
                },
                "stream": {
                    "streamId": "updates",
                    "intakeScopeDigest": "sha256:tg",
                    "intakeArguments": {}
                },
                "route": bad_pred["predicate"]
            }),
        );
    }

    // Load collect results and RPC errors from telegram and feishu scenario fixtures.
    for scenario in [&tg_scenarios, &fs_scenarios] {
        for step in scenario["steps"].as_array().unwrap() {
            let id = step["id"].as_str().unwrap();
            if let Some(res) = step.get("collectResult") {
                scripted
                    .collect_responses
                    .insert(id.to_owned(), res.clone());
            }
            if let Some(err) = step.get("rpcError") {
                scripted.collect_errors.insert(id.to_owned(), err.clone());
            }
        }
    }

    // Also add missing-cursor collect case and invalid envelope / gap / rpc error cases.
    scripted.collect_responses.insert(
        "cursor_omitted_case".into(),
        json!({
            "schemaVersion": 1,
            "streamId": "updates",
            "events": [],
            "hasMore": false
        }),
    );
    for env_case in routing_auth["invalidEnvelopeCases"].as_array().unwrap() {
        let id = env_case["id"].as_str().unwrap();
        scripted.collect_responses.insert(
            format!("bad_env__{id}"),
            json!({
                "schemaVersion": 1,
                "streamId": "updates",
                "events": [env_case["event"]],
                "cursor": "cur_1",
                "hasMore": false,
                "gap": null
            }),
        );
    }
    for gap_case in routing_auth["invalidGapCases"].as_array().unwrap() {
        let id = gap_case["id"].as_str().unwrap();
        scripted.collect_responses.insert(
            format!("bad_gap__{id}"),
            json!({
                "schemaVersion": 1,
                "streamId": "live_events",
                "events": [],
                "cursor": null,
                "hasMore": false,
                "gap": gap_case["gap"]
            }),
        );
    }
    for err_case in routing_auth["invalidRpcErrorCases"].as_array().unwrap() {
        let id = err_case["id"].as_str().unwrap();
        scripted
            .collect_errors
            .insert(format!("bad_err__{id}"), err_case["rpcError"].clone());
    }

    let state = Arc::new(Mutex::new(scripted));
    let (url, server_task) = start_scripted_server(state.clone()).await;

    let mut client = McpClient::connect(McpConnectOptions::new(McpEndpoint::StreamableHttp {
        url,
        auth: McpHttpAuth::Anonymous,
    }))
    .await
    .unwrap();

    // 1. Verify every descriptor declaration vector across real events/list serialization.
    let page = client
        .list_events_page(ListEventsParams::default())
        .await
        .unwrap();
    let by_id: BTreeMap<_, _> = page.events.iter().map(|d| (d.name.as_str(), d)).collect();

    for case in declarations["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let desc = by_id[id];
        match case["expectedOutcome"].as_str().unwrap() {
            "accept" => {
                let decl = desc
                    .consumption_declaration()
                    .unwrap_or_else(|e| panic!("case {id} should parse cleanly: {e}"));
                match case["expectedPath"].as_str().unwrap() {
                    "exclusive_single_consumer" => {
                        let decl = decl.expect("exclusive case must carry declaration");
                        assert_eq!(decl.schema_version, 1);
                        assert_eq!(decl.mode, EventConsumptionMode::ExclusiveSingleConsumer);
                        let expected_recovery = match case["expectedRecovery"].as_str().unwrap() {
                            "offset" => EventRecoveryMode::Offset,
                            "live_only" => EventRecoveryMode::LiveOnly,
                            other => panic!("unexpected recovery {other}"),
                        };
                        assert_eq!(decl.recovery, Some(expected_recovery));
                    }
                    "replayable_existing_path" => {
                        assert_eq!(
                            decl, None,
                            "case {id} must not be misrecognized as exclusive"
                        );
                    }
                    other => panic!("unexpected expectedPath {other}"),
                }
            }
            "reject" => match case["expectedError"].as_str().unwrap() {
                "missing_consumption_declaration" => {
                    // UXC does not hardcode known-exclusive providers; it returns None for host policy checks.
                    assert_eq!(desc.consumption_declaration().unwrap(), None);
                }
                "unsupported_contract_version" => {
                    assert_eq!(
                        desc.consumption_declaration().unwrap_err(),
                        EventConsumptionError::UnsupportedVersion { version: 2 }
                    );
                }
                "invalid_consumption_declaration" => {
                    assert_eq!(
                        desc.consumption_declaration().unwrap_err(),
                        EventConsumptionError::InvalidDeclaration
                    );
                }
                other => panic!("unexpected expectedError {other}"),
            },
            other => panic!("unexpected expectedOutcome {other}"),
        }
    }
    for case in github_controls["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let desc = by_id[id];
        assert_eq!(
            desc.consumption_declaration().unwrap(),
            None,
            "GitHub control vector {id} must stay replayable"
        );
    }

    // 2. Verify side-effect-free events/resolve round-trip and invalid predicate rejection.
    for case in identity_leases["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        for side in ["left", "right"] {
            let Some(expected) = case.get(side).and_then(|s| s.get("resolveResponse")) else {
                continue;
            };
            let before = state.lock().unwrap().methods_seen.len();
            let mut params = ResolveEventParams::new(format!("{id}__{side}"));
            params.installation_scope = Some(Map::new());
            let resolved = client.resolve_event(params).await.unwrap_or_else(|e| {
                panic!("identity fixture {id}/{side} should cross transport verbatim: {e}")
            });
            assert_eq!(
                &state.lock().unwrap().methods_seen[before..],
                &["events/resolve"],
                "events/resolve must be strictly single-RPC and side-effect-free"
            );
            assert_eq!(
                resolved.verified_upstream.environment,
                expected["verifiedUpstream"]["environment"]
                    .as_str()
                    .unwrap()
            );
            assert_eq!(
                resolved.verified_upstream.principal_kind,
                expected["verifiedUpstream"]["principalKind"]
                    .as_str()
                    .unwrap()
            );
            assert_eq!(
                resolved.verified_upstream.principal_id,
                expected["verifiedUpstream"]["principalId"]
                    .as_str()
                    .unwrap()
            );
            assert_eq!(
                resolved.stream.stream_id,
                expected["stream"]["streamId"].as_str().unwrap()
            );
            assert_eq!(
                resolved.stream.intake_scope_digest,
                expected["stream"]["intakeScopeDigest"].as_str().unwrap()
            );
        }
    }
    for bad_pred in routing_auth["invalidPredicateCases"].as_array().unwrap() {
        let id = bad_pred["id"].as_str().unwrap();
        let err = client
            .resolve_event(ResolveEventParams::new(format!("bad_pred__{id}")))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            McpError::Protocol {
                json_rpc_code: None
            },
            "invalid predicate {id} must fail closed"
        );
    }

    // 3. Verify events/collect round-trip: events, routingKeys, cursor forms, gaps, and errors.
    let tg_step2 = client
        .collect_events_once(CollectEventsParams::new(
            "tg_step_2_retry_commits_and_enables_next_confirm",
        ))
        .await
        .unwrap();
    assert_eq!(tg_step2.cursor.as_deref(), Some("tg_v1_offset_9001"));
    assert_eq!(
        tg_step2.events[0].source_event_id,
        "telegram:7700112233:9001"
    );
    assert_eq!(
        tg_step2.events[0].routing_keys.get("chat_id"),
        Some(&vec!["-1001001".to_owned()])
    );

    // Empty string cursor ("") is distinct from null and omitted cursor.
    let tg_step6 = client
        .collect_events_once(CollectEventsParams::new(
            "tg_step_6_add_subscription_for_9999_redelivery_does_not_recompute_9002",
        ))
        .await
        .unwrap();
    assert_eq!(tg_step6.cursor.as_deref(), Some(""));

    let omitted = client
        .collect_events_once(CollectEventsParams::new("cursor_omitted_case"))
        .await
        .unwrap();
    assert_eq!(omitted.cursor, None);

    // Malformed cursor type returns redacted CollectCursorType without value echo.
    let tg_step7_err = client
        .collect_events_once(CollectEventsParams::new(
            "tg_step_7_invalid_cursor_type_rejected_cursor_preserved",
        ))
        .await
        .unwrap_err();
    assert_eq!(
        tg_step7_err,
        McpError::CollectCursorType { actual: "number" }
    );
    assert!(!tg_step7_err.to_string().contains("9003"));

    // Structured JSON-RPC conflict error is never downgraded to an empty page.
    let tg_step10_err = client
        .collect_events_once(CollectEventsParams::new(
            "tg_step_10_409_conflict_preserves_cursor_with_host_scope",
        ))
        .await
        .unwrap_err();
    assert_eq!(tg_step10_err.json_rpc_code(), Some(-32000));
    let structured = tg_step10_err.structured_remote_error().unwrap();
    assert_eq!(
        structured.code(ALLOWED_ERROR_CODES),
        Some("GET_UPDATES_CONFLICT")
    );
    assert_eq!(structured.scope, McpRemoteErrorScope::Host);
    assert!(structured.retryable);
    assert_eq!(structured.retry_after_ms, Some(2000));

    // Non-replayable gaps on empty pages are preserved intact across Telegram & Feishu fixtures.
    for (step_id, expected_kind) in [
        (
            "tg_step_11_retention_exceeded_non_replayable_gap",
            EventGapKind::UpstreamRetentionExceeded,
        ),
        (
            "fs_step_2_live_disconnect_non_replayable_gap_on_empty_events",
            EventGapKind::LiveDisconnect,
        ),
        (
            "fs_step_3_process_restart_gap_preserves_already_committed_pending",
            EventGapKind::ProcessRestart,
        ),
        (
            "fs_step_4_buffer_overflow_non_replayable_gap",
            EventGapKind::BufferOverflow,
        ),
    ] {
        let batch = client
            .collect_events_once(CollectEventsParams::new(step_id))
            .await
            .unwrap();
        assert!(batch.events.is_empty());
        let gap = batch
            .gap
            .as_ref()
            .unwrap_or_else(|| panic!("{step_id} must preserve non-null gap"));
        assert_eq!(gap.kind, expected_kind);
        assert!(!gap.replayable);
    }

    // Feishu cross-descriptor event preserves routingKeys, inboxHints, and descriptorHints.
    let fs_step1 = client
        .collect_events_once(CollectEventsParams::new(
            "fs_step_1_cross_descriptor_single_stream_fanout",
        ))
        .await
        .unwrap();
    assert_eq!(fs_step1.events[0].source_event_id, "feishu:event:ev_201");
    assert_eq!(
        fs_step1.events[0].eligible_descriptors,
        vec!["feishu.chat.messages", "feishu.mentions"]
    );
    assert!(fs_step1.events[0].descriptor_hints.is_some());

    // Invalid wire envelopes and invalid replayable gaps fail closed (payload_too_large and
    // business-key formatting remain Holon host-policy checks, not UXC wire rejections).
    for id in [
        "env_forbidden_target_agent_id",
        "env_missing_source_event_id",
        "env_missing_timestamp",
        "env_invalid_inbox_hints_wake_class",
    ] {
        let err = client
            .collect_events_once(CollectEventsParams::new(format!("bad_env__{id}")))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            McpError::Protocol {
                json_rpc_code: None
            },
            "invalid envelope {id} must fail closed"
        );
    }
    let bad_gap_err = client
        .collect_events_once(CollectEventsParams::new(
            "bad_gap__gap_replayable_true_rejected",
        ))
        .await
        .unwrap_err();
    assert_eq!(
        bad_gap_err,
        McpError::Protocol {
            json_rpc_code: None
        }
    );

    // Malformed v1 error.data still returns Err with json_rpc_code and no structured classification.
    for id in [
        "rpc_err_bool_schema_version_rejected",
        "rpc_err_extra_field_and_bad_retry_after_rejected",
    ] {
        let err = client
            .collect_events_once(CollectEventsParams::new(format!("bad_err__{id}")))
            .await
            .unwrap_err();
        assert_eq!(err.json_rpc_code(), Some(-32000));
        assert_eq!(err.structured_remote_error(), None);
    }

    // 4. Ordinary events/poll and tools/list + tools/call remain unchanged.
    let poll = client
        .poll_events_once(PollEventsParams::new("github.pr.activity"))
        .await
        .unwrap();
    assert_eq!(poll.cursor.as_deref(), Some("gh_cursor_next"));
    assert_eq!(poll.events.len(), 1);
    assert_eq!(poll.events[0].event_id, "gh-pr-1");

    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "echo");
    let call = client.call_tool("echo", None).await.unwrap();
    assert!(!call.is_error);
    assert_eq!(call.content, vec![json!({"type": "text", "text": "ok"})]);

    client.close().await.unwrap();
    server_task.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_round_trips_shared_exclusive_contract_fixtures() {
    let declarations = fixture_json("declarations.json");
    let tg_decl_desc = declarations["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "decl_telegram_valid_v1")
        .unwrap()["descriptor"]
        .clone();
    let unknown_meta_desc = declarations["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "decl_github_unknown_meta_not_exclusive")
        .unwrap()["descriptor"]
        .clone();
    let tg_scenarios = fixture_json("telegram-offset-scenarios.json");
    let tg_step6 = tg_scenarios["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| {
            s["id"] == "tg_step_6_add_subscription_for_9999_redelivery_does_not_recompute_9002"
        })
        .unwrap()["collectResult"]
        .clone();
    let tg_step10 = tg_scenarios["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "tg_step_10_409_conflict_preserves_cursor_with_host_scope")
        .unwrap()["rpcError"]
        .clone();
    let tg_step11 = tg_scenarios["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "tg_step_11_retention_exceeded_non_replayable_gap")
        .unwrap()["collectResult"]
        .clone();

    let script = format!(
        r#"
        IFS= read -r line || exit 1
        printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"supportedVersions":["2026-07-28"],"capabilities":{{"tools":{{}},"extensions":{{"io.modelcontextprotocol/events":{{}}}}}},"serverInfo":{{"name":"holon-stdio-fixture","version":"1"}}}}}}'
        while IFS= read -r line; do
            case "$line" in
                *'"events/list"'*)
                    printf '%s\n' '{{"jsonrpc":"2.0","id":2,"result":{{"events":[{tg_decl},{unknown_meta}]}}}}'
                    ;;
                *'"streamId":"empty_cursor"'*)
                    printf '%s\n' '{{"jsonrpc":"2.0","id":3,"result":{step6}}}'
                    ;;
                *'"streamId":"retention_gap"'*)
                    printf '%s\n' '{{"jsonrpc":"2.0","id":4,"result":{step11}}}'
                    ;;
                *'"streamId":"conflict"'*)
                    printf '%s\n' '{{"jsonrpc":"2.0","id":5,"error":{step10}}}'
                    ;;
            esac
        done
        "#,
        tg_decl = tg_decl_desc,
        unknown_meta = unknown_meta_desc,
        step6 = tg_step6,
        step11 = tg_step11,
        step10 = tg_step10,
    );

    let mut client = McpClient::connect(McpConnectOptions::new(McpEndpoint::Stdio {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script, "holon-stdio-fixture".into()],
        env_overrides: Default::default(),
    }))
    .await
    .unwrap();

    let list = client
        .list_events_page(ListEventsParams::default())
        .await
        .unwrap();
    let decl = list.events[0]
        .consumption_declaration()
        .unwrap()
        .expect("telegram declaration preserved over stdio");
    assert_eq!(decl.mode, EventConsumptionMode::ExclusiveSingleConsumer);
    assert_eq!(decl.recovery, Some(EventRecoveryMode::Offset));
    assert_eq!(list.events[1].consumption_declaration().unwrap(), None);

    let empty_cur = client
        .collect_events_once(CollectEventsParams::new("empty_cursor"))
        .await
        .unwrap();
    assert_eq!(empty_cur.cursor.as_deref(), Some(""));

    let gap_batch = client
        .collect_events_once(CollectEventsParams::new("retention_gap"))
        .await
        .unwrap();
    assert!(gap_batch.events.is_empty());
    assert_eq!(gap_batch.cursor, None);
    let gap = gap_batch.gap.expect("gap preserved over stdio");
    assert_eq!(gap.kind, EventGapKind::UpstreamRetentionExceeded);
    assert!(!gap.replayable);

    let err = client
        .collect_events_once(CollectEventsParams::new("conflict"))
        .await
        .unwrap_err();
    assert_eq!(err.json_rpc_code(), Some(-32000));
    let structured = err.structured_remote_error().unwrap();
    assert_eq!(
        structured.code(ALLOWED_ERROR_CODES),
        Some("GET_UPDATES_CONFLICT")
    );
    assert_eq!(structured.scope, McpRemoteErrorScope::Host);
    assert!(structured.retryable);
    assert_eq!(structured.retry_after_ms, Some(2000));

    client.close().await.unwrap();
}
