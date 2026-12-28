//! Regression for #6028 (`holon-run/uxc#530`): a slow-starting stdio MCP
//! server that answers `server/discover` after 2-3s must still negotiate the
//! Modern protocol, so `events/stream` is accepted and the binding becomes
//! `active` instead of staying `degraded`. A Legacy-only server must keep
//! initializing and serving tool calls.

use super::tests::{
    build_host, entry_count, fast_tuning, get_binding, insert_persisted_binding,
    run_bounded_stdio_test, wait_until_async, write_config,
};
use crate::mcp::subscriptions::server_host::uxc_adapter;
use holon_inbox::BindingStatus;
use serde_json::{json, Map, Value};
use std::{collections::BTreeSet, path::Path, sync::Arc, time::Duration};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

const DISCOVER_DELAY_MS: u64 = 2_500;

/// Isolated stdio MCP server. `SLOW_DISCOVER_MS` delays the
/// `server/discover` answer; `LEGACY_ONLY=1` rejects it with "Method not
/// found" so the client falls back to `initialize`.
const DISCOVER_STDIO_MCP_PY: &str = r#"#!/usr/bin/env python3
import json
import os
import sys
import time

LOG_PATH = os.environ["DISCOVER_LOG"]
SLOW_DISCOVER_MS = int(os.environ.get("SLOW_DISCOVER_MS", "0"))
LEGACY_ONLY = os.environ.get("LEGACY_ONLY", "0") == "1"

def log_entry(entry):
    entry["pid"] = os.getpid()
    entry["at"] = time.time()
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry, sort_keys=True) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def notify(method, sub_id, extra):
    params = dict(extra)
    params["_meta"] = {"io.modelcontextprotocol/subscriptionId": sub_id}
    send({"jsonrpc": "2.0", "method": method, "params": params})

CAPABILITIES = {"tools": {}, "extensions": {"io.modelcontextprotocol/events": {}}}
SERVER_INFO = {"name": "slow-discover-mcp", "version": "1.0.0"}

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    req_id = msg.get("id")
    method = msg.get("method", "")
    params = msg.get("params") or {}
    if req_id is None:
        continue
    if method == "server/discover":
        log_entry({"method": "server/discover", "phase": "request"})
        if LEGACY_ONLY:
            send({"jsonrpc": "2.0", "id": req_id,
                  "error": {"code": -32601, "message": "Method not found"}})
            continue
        time.sleep(SLOW_DISCOVER_MS / 1000.0)
        log_entry({"method": "server/discover", "phase": "response"})
        send({"jsonrpc": "2.0", "id": req_id, "result": {
            "supportedVersions": ["2026-07-28"],
            "capabilities": CAPABILITIES,
            "serverInfo": SERVER_INFO}})
    elif method == "initialize":
        log_entry({"method": "initialize"})
        send({"jsonrpc": "2.0", "id": req_id, "result": {
            "protocolVersion": "2026-07-28",
            "capabilities": CAPABILITIES,
            "serverInfo": SERVER_INFO}})
    elif method == "tools/list":
        log_entry({"method": "tools/list"})
        send({"jsonrpc": "2.0", "id": req_id, "result": {"tools": [{
            "name": "echo",
            "description": "Echo the text back",
            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
        }]}})
    elif method == "tools/call":
        args = params.get("arguments") or {}
        text = args.get("text", "")
        log_entry({"method": "tools/call", "name": params.get("name"), "text": text})
        send({"jsonrpc": "2.0", "id": req_id, "result": {
            "content": [{"type": "text", "text": f"echo:{text}"}], "isError": False}})
    elif method == "events/list":
        send({"jsonrpc": "2.0", "id": req_id, "result": {
            "events": [{"name": "demo.push", "delivery": ["push"]}], "nextCursor": None}})
    elif method == "events/stream":
        sub_id = req_id
        log_entry({"method": "events/stream", "cursor": params.get("cursor")})
        notify("notifications/events/heartbeat", sub_id, {"cursor": None})
        notify("notifications/events/active", sub_id, {"cursor": params.get("cursor"), "truncated": False})
        notify("notifications/events/event", sub_id, {
            "eventId": "ev-1",
            "name": "demo.push",
            "timestamp": "2026-12-28T18:00:00Z",
            "data": {"seq": 1},
            "cursor": "c1",
        })
    else:
        send({"jsonrpc": "2.0", "id": req_id,
              "error": {"code": -32601, "message": f"unsupported {method}"}})
"#;

fn write_server(home: &Path, log_path: &Path, env: Value) -> Value {
    let script_path = home.join("discover-stdio-mcp.py");
    std::fs::write(&script_path, DISCOVER_STDIO_MCP_PY).unwrap();
    let mut env = env;
    env["DISCOVER_LOG"] = json!(log_path.to_string_lossy());
    json!({
        "enabled": true,
        "transport": "stdio",
        "program": "python3",
        "args": ["-u", script_path.to_string_lossy()],
        "request_timeout_ms": 1000,
        "env": env,
    })
}

fn read_log(log_path: &Path) -> Vec<Value> {
    std::fs::read_to_string(log_path)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect()
}

fn count(records: &[Value], method: &str) -> usize {
    records.iter().filter(|r| r["method"] == method).count()
}

#[tokio::test]
async fn slow_modern_stdio_discover_keeps_modern_protocol_and_activates_push_binding() {
    run_bounded_stdio_test(
        "slow_modern_stdio_discover_keeps_modern_protocol_and_activates_push_binding",
        async {
            let home = tempdir().unwrap();
            let log_path = home.path().join("slow-discover.jsonl");
            write_config(
                home.path(),
                json!({
                    "instances": {
                        "slow-srv": write_server(
                            home.path(),
                            &log_path,
                            json!({"SLOW_DISCOVER_MS": DISCOVER_DELAY_MS.to_string()})
                        )
                    },
                    "bindings": [{
                        "agent_id": "default",
                        "connector_id": "slow-srv",
                        "events": [{"event_name": "demo.push", "allowed_delivery": ["push"]}],
                        "tools": []
                    }]
                }),
            );

            let host = build_host(home.path());
            host.inner.mcp_host.server_host.configure_for_test(
                Arc::new(uxc_adapter::UxcEventServerFactory),
                fast_tuning(16),
            );

            let binding = insert_persisted_binding(
                &host,
                "default",
                "slow-srv",
                "demo.push",
                "push",
                Map::new(),
                None,
            )
            .await;
            let cancel = CancellationToken::new();
            let worker = tokio::spawn(super::super::run_subscription_worker(
                host.clone(),
                binding.clone(),
                cancel.clone(),
            ));

            let bid = binding.spec.binding_id.clone();
            wait_until_async(Duration::from_secs(15), || {
                let host = host.clone();
                let bid = bid.clone();
                async move { entry_count(&host, "default", &bid).await >= 1 }
            })
            .await;

            let current = get_binding(&host, "default", &bid).await;
            assert_eq!(current.spec.status, BindingStatus::Active);
            assert_eq!(current.remote_checkpoint.as_deref(), Some("c1"));
            assert!(current.last_error.is_none(), "{:?}", current.last_error);
            assert_eq!(entry_count(&host, "default", &bid).await, 1);

            // The delayed answer really took ~2.5s and the client never fell
            // back to Legacy `initialize` nor re-probed on a second process.
            let records = read_log(&log_path);
            let request = records
                .iter()
                .find(|r| r["method"] == "server/discover" && r["phase"] == "request")
                .expect("discover request logged");
            let response = records
                .iter()
                .find(|r| r["method"] == "server/discover" && r["phase"] == "response")
                .expect("discover response logged");
            let delay_s = response["at"].as_f64().unwrap() - request["at"].as_f64().unwrap();
            assert!(delay_s >= 2.0, "discover answered after {delay_s}s");
            assert_eq!(
                count(&records, "server/discover"),
                2,
                "exactly one discover round trip"
            );
            assert_eq!(
                count(&records, "initialize"),
                0,
                "must not fall back to Legacy"
            );
            assert_eq!(
                count(&records, "events/stream"),
                1,
                "stream accepted first try"
            );
            let pids: BTreeSet<i64> = records.iter().filter_map(|r| r["pid"].as_i64()).collect();
            assert_eq!(pids.len(), 1, "single server process");

            cancel.cancel();
            worker.await.unwrap();
        },
    )
    .await;
}

#[tokio::test]
async fn legacy_only_stdio_server_initializes_lists_and_calls_tools() {
    run_bounded_stdio_test(
        "legacy_only_stdio_server_initializes_lists_and_calls_tools",
        async {
            let home = tempdir().unwrap();
            let log_path = home.path().join("legacy-discover.jsonl");
            write_config(
                home.path(),
                json!({
                    "instances": {
                        "legacy-srv": write_server(home.path(), &log_path, json!({"LEGACY_ONLY": "1"}))
                    },
                    "bindings": [{
                        "agent_id": "default",
                        "connector_id": "legacy-srv",
                        "events": [],
                        "tools": ["echo"]
                    }]
                }),
            );
            let host = build_host(home.path());

            let tools = host.mcp_list_tools("default", "legacy-srv").await.unwrap();
            assert_eq!(tools.tools.len(), 1);
            assert_eq!(tools.tools[0].name, "echo");

            let outcome = host
                .mcp_call_tool("default", "legacy-srv", "echo", Some(json!({"text": "hello"})))
                .await
                .unwrap();
            assert!(!outcome.is_error);
            assert_eq!(json!(outcome.content), json!([{"type": "text", "text": "echo:hello"}]));

            let records = read_log(&log_path);
            // Every connection probes `server/discover`, gets "Method not
            // found" and falls back to exactly one Legacy `initialize`.
            let discovers = count(&records, "server/discover");
            assert!(discovers >= 1);
            assert_eq!(count(&records, "initialize"), discovers);
            assert_eq!(count(&records, "tools/list"), 1);
            assert_eq!(count(&records, "tools/call"), 1);
            assert_eq!(count(&records, "events/stream"), 0);
        },
    )
    .await;
}
