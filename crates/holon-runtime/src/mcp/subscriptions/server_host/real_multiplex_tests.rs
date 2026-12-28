//! Real runtime-worker + locked `uxc-mcp` (`614c1316`) multi-stream push and
//! disconnect-recovery acceptance tests (`#5609`).
//!
//! These tests use REAL [`super::uxc_adapter::UxcEventServerFactory`], REAL
//! `holon-runtime` subscription workers, REAL controllable stdio subprocesses,
//! and REAL Streamable HTTP servers — never test doubles for multiplexing.

use super::tests::{
    build_host, entry_count, fast_tuning, get_binding, insert_persisted_binding,
    run_bounded_stdio_test, wait_until_async, write_config, write_credentials,
};
use super::{uxc_adapter, StreamDeliveryHook, StreamHookDecision};
use crate::host::RuntimeHost;
use async_trait::async_trait;
use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use chrono::Utc;
use holon_inbox::{BindingStatus, BindingStopReason, ReadQuery};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tempfile::tempdir;
use tokio::{
    net::TcpListener,
    sync::{mpsc, Notify},
};
use tokio_util::sync::CancellationToken;
use uxc_mcp::EventItem;

const EVENTS_EXTENSION: &str = "io.modelcontextprotocol/events";

pub(super) const CONTROLLED_MULTIPLEX_STDIO_MCP_PY: &str = r#"
import http.server
import json
import os
import sys
import threading

REGISTRY_LOG = os.environ["HOSTED_MPX_REGISTRY"]
BEHAVIOR_FILE = os.environ.get("HOSTED_MPX_BEHAVIOR", "")
SECRET_TAG = os.environ.get("TEST_SECRET_TAG", "")

stdout_lock = threading.Lock()
state_lock = threading.Lock()

handshakes = 0
poll_calls = 0
active_streams = {}  # slot -> {"req_id": id, "cursor": cursor}
all_opens = []       # list of {"slot": slot, "req_id": id, "cursor": cursor}
cancelled_req_ids = []


def send(obj):
    line = json.dumps(obj, separators=(",", ":")) + "\n"
    with stdout_lock:
        sys.stdout.write(line)
        sys.stdout.flush()


def emit_event_unlocked(req_id, event_id, cursor, data):
    params = {
        "eventId": event_id,
        "name": "demo.push",
        "timestamp": "2026-12-19T05:00:00Z",
        "data": data,
        "_meta": {"io.modelcontextprotocol/subscriptionId": req_id},
    }
    if cursor is not None:
        params["cursor"] = cursor
    msg = {
        "jsonrpc": "2.0",
        "method": "notifications/events/event",
        "params": params,
    }
    sys.stdout.write(json.dumps(msg, separators=(",", ":")) + "\n")


def emit_item_unlocked(item):
    kind = item["kind"]
    if kind == "event":
        slot = item.get("slot")
        req_id = item.get("req_id")
        if req_id is None:
            with state_lock:
                entry = active_streams.get(slot)
                req_id = entry["req_id"] if entry else None
        if req_id is None:
            return
        emit_event_unlocked(
            req_id,
            item["event_id"],
            item.get("cursor"),
            item.get("data", {}),
        )
    elif kind == "heartbeat":
        slot = item.get("slot")
        req_id = item.get("req_id")
        if req_id is None:
            with state_lock:
                entry = active_streams.get(slot)
                req_id = entry["req_id"] if entry else None
        if req_id is None:
            return
        msg = {
            "jsonrpc": "2.0",
            "method": "notifications/events/heartbeat",
            "params": {
                "cursor": item.get("cursor"),
                "_meta": {"io.modelcontextprotocol/subscriptionId": req_id},
            },
        }
        sys.stdout.write(json.dumps(msg, separators=(",", ":")) + "\n")
    elif kind == "terminated":
        slot = item["slot"]
        with state_lock:
            entry = active_streams.pop(slot, None)
        if entry is None:
            return
        req_id = entry["req_id"]
        msg = {
            "jsonrpc": "2.0",
            "method": "notifications/events/terminated",
            "params": {"_meta": {"io.modelcontextprotocol/subscriptionId": req_id}},
        }
        sys.stdout.write(json.dumps(msg, separators=(",", ":")) + "\n")
    elif kind == "rejected":
        slot = item["slot"]
        with state_lock:
            entry = active_streams.pop(slot, None)
        if entry is None:
            return
        req_id = entry["req_id"]
        err_obj = {
            "code": item.get("code", -32000),
            "message": item.get("message", "rejected"),
        }
        if "data" in item and item["data"] is not None:
            err_obj["data"] = item["data"]
        msg = {"jsonrpc": "2.0", "id": req_id, "error": err_obj}
        sys.stdout.write(json.dumps(msg, separators=(",", ":")) + "\n")
    elif kind == "unknown_sub_id":
        emit_event_unlocked(
            item.get("sub_id", 999999),
            item["event_id"],
            item.get("cursor"),
            item.get("data", {"bad": True}),
        )


def load_behavior():
    if not BEHAVIOR_FILE or not os.path.exists(BEHAVIOR_FILE):
        return {}
    try:
        with open(BEHAVIOR_FILE, "r", encoding="utf-8") as f:
            return json.load(f)
    except Exception:
        return {}


class ControlHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        return

    def _reply(self, code, payload):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/state":
            with state_lock:
                snapshot = {
                    "pid": os.getpid(),
                    "secret_tag": SECRET_TAG,
                    "handshakes": handshakes,
                    "poll_calls": poll_calls,
                    "active_streams": dict(active_streams),
                    "all_opens": list(all_opens),
                    "cancelled_req_ids": list(cancelled_req_ids),
                }
            self._reply(200, snapshot)
        else:
            self._reply(404, {"error": "not found"})

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length) if length > 0 else b"{}"
        payload = json.loads(raw.decode("utf-8"))
        if self.path == "/push":
            items = payload["items"] if payload.get("kind") == "batch" else [payload]
            with stdout_lock:
                for item in items:
                    emit_item_unlocked(item)
                sys.stdout.flush()
            self._reply(200, {"ok": True})
        elif self.path == "/crash":
            self._reply(200, {"ok": True})
            threading.Timer(0.01, lambda: os._exit(1)).start()
        else:
            self._reply(404, {"error": "not found"})


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), ControlHandler)
port = server.server_address[1]
threading.Thread(target=server.serve_forever, daemon=True).start()

with open(REGISTRY_LOG, "a", encoding="utf-8") as f:
    f.write(json.dumps({
        "pid": os.getpid(),
        "control_url": f"http://127.0.0.1:{port}",
        "secret_tag": SECRET_TAG,
    }) + "\n")
    f.flush()
    os.fsync(f.fileno())

for raw_line in sys.stdin:
    line = raw_line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    req_id = req.get("id")
    params = req.get("params") or {}

    if method == "notifications/initialized":
        continue
    elif method == "notifications/cancelled":
        cancelled_id = params.get("requestId")
        with state_lock:
            cancelled_req_ids.append(cancelled_id)
            for k, v in list(active_streams.items()):
                if v["req_id"] == cancelled_id:
                    del active_streams[k]
        continue
    elif method == "initialize":
        with state_lock:
            handshakes += 1
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2026-07-28",
                "capabilities": {
                    "tools": {},
                    "extensions": {"io.modelcontextprotocol/events": {}}
                },
                "serverInfo": {"name": "controlled-multiplex-mcp", "version": "1.0.0"}
            }
        })
    elif method == "server/discover":
        with state_lock:
            handshakes += 1
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "tools": {},
                    "extensions": {"io.modelcontextprotocol/events": {}}
                },
                "serverInfo": {"name": "controlled-multiplex-mcp", "version": "1.0.0"}
            }
        })
    elif method == "events/list":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "events": [{"name": "demo.push", "delivery": ["push", "poll"]}],
                "nextCursor": None
            }
        })
    elif method == "events/poll":
        with state_lock:
            poll_calls += 1
            seq = poll_calls
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "events": [{
                    "eventId": f"poll-ev-{seq}",
                    "name": "demo.push",
                    "timestamp": "2026-12-19T05:00:00Z",
                    "data": {"poll_seq": seq},
                    "cursor": f"poll-cur-{seq}",
                }],
                "cursor": f"poll-cur-{seq}",
                "hasMore": False,
                "nextPollMs": 60000,
            }
        })
    elif method == "events/stream":
        args = params.get("arguments") or {}
        slot = str(args.get("slot", "default"))
        cursor = params.get("cursor")
        non_replayable = bool(args.get("non_replayable", False))
        behavior = load_behavior()
        reject_spec = (behavior.get("reject_on_open") or {}).get(slot)
        with state_lock:
            all_opens.append({"slot": slot, "req_id": req_id, "cursor": cursor})
        if reject_spec is not None:
            send({"jsonrpc": "2.0", "id": req_id, "error": reject_spec})
            continue
        with state_lock:
            active_streams[slot] = {"req_id": req_id, "cursor": cursor}
        send({
            "jsonrpc": "2.0",
            "method": "notifications/events/active",
            "params": {
                "cursor": None if non_replayable else cursor,
                "truncated": False,
                "heartbeatMs": 30000,
                "_meta": {"io.modelcontextprotocol/subscriptionId": req_id},
            }
        })
    else:
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32601, "message": f"unsupported {method}"}
        })
"#;

fn read_registry(path: &Path) -> Vec<Value> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

fn local_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build local control http client")
}

async fn fetch_state(client: &reqwest::Client, control_url: &str) -> Value {
    client
        .get(format!("{control_url}/state"))
        .send()
        .await
        .expect("GET /state")
        .json::<Value>()
        .await
        .expect("parse /state json")
}

async fn push_cmd(client: &reqwest::Client, control_url: &str, payload: Value) {
    let resp = client
        .post(format!("{control_url}/push"))
        .json(&payload)
        .send()
        .await
        .expect("POST /push");
    assert!(resp.status().is_success(), "POST /push failed");
}

async fn crash_server(client: &reqwest::Client, control_url: &str) {
    let resp = client
        .post(format!("{control_url}/crash"))
        .json(&json!({}))
        .send()
        .await
        .expect("POST /crash");
    assert!(resp.status().is_success(), "POST /crash failed");
}

async fn read_event_ids(host: &RuntimeHost, agent_id: &str, binding_id: &str) -> Vec<String> {
    let owner = agent_id.to_owned();
    let bid = binding_id.to_owned();
    host.with_inbox(move |store| {
        let page = store.read_entries(
            &owner,
            ReadQuery {
                after_position: Some(0),
                limit: Some(200),
                include_acked: true,
                binding_id: Some(&bid),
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
    .unwrap()
}

#[cfg(unix)]
fn process_is_gone(pid: u32) -> bool {
    let proc_path = Path::new("/proc").join(pid.to_string());
    if Path::new("/proc").exists() {
        return !proc_path.exists();
    }
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .is_ok_and(|out| !out.status.success())
}

/// Wait until `flag` becomes `true`, immune to missed wakeups.
async fn wait_flag(flag: &AtomicBool, notify: &Notify) {
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if flag.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

/// Pausing / crash-injecting delivery hook keyed by `(binding_id, event_id)`.
struct TargetedDeliveryHook {
    pause_binding_id: String,
    pause_event_id: String,
    entered_flag: Arc<AtomicBool>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    released: Arc<AtomicBool>,
    triggered: AtomicBool,
}

#[async_trait]
impl StreamDeliveryHook for TargetedDeliveryHook {
    async fn before_commit(&self, binding_id: &str, item: &EventItem) -> StreamHookDecision {
        if binding_id == self.pause_binding_id
            && item.event_id == self.pause_event_id
            && !self.triggered.swap(true, Ordering::AcqRel)
        {
            self.entered_flag.store(true, Ordering::Release);
            self.entered.notify_waiters();
            wait_flag(&self.released, &self.release).await;
        }
        StreamHookDecision::Proceed
    }
}

#[tokio::test]
async fn real_stdio_ten_bindings_multiplex_interleave_cancel_overflow_rpc_reject_terminate_and_clean_exit(
) {
    run_bounded_stdio_test(
        "real_stdio_ten_bindings_multiplex_interleave_cancel_overflow_rpc_reject_terminate_and_clean_exit",
        async {
            let home = tempdir().unwrap();
            let script_path = home.path().join("controlled-multiplex-mcp.py");
            let registry_path = home.path().join("registry.jsonl");
            let behavior_path = home.path().join("behavior.json");
            std::fs::write(&script_path, CONTROLLED_MULTIPLEX_STDIO_MCP_PY).unwrap();
            write_config(
                home.path(),
                json!({
                    "instances": {
                        "mpx-srv": {
                            "enabled": true,
                            "transport": "stdio",
                            "program": "python3",
                            "args": ["-u", script_path.to_string_lossy()],
                            "request_timeout_ms": 5000,
                            "min_poll_interval_ms": 60000,
                            "env": {
                                "HOSTED_MPX_REGISTRY": registry_path.to_string_lossy(),
                                "HOSTED_MPX_BEHAVIOR": behavior_path.to_string_lossy()
                            }
                        }
                    },
                    "bindings": [{
                        "agent_id": "default",
                        "connector_id": "mpx-srv",
                        "events": [{
                            "event_name": "demo.push",
                            "allowed_delivery": ["push", "poll"]
                        }],
                        "tools": []
                    }]
                }),
            );

            let host = build_host(home.path());

            // Pre-create 10 push bindings on the exact same ServerInstanceKey.
            let mut bindings = Vec::new();
            for i in 0..10 {
                let mut args = Map::new();
                args.insert("slot".to_owned(), json!(format!("s{i}")));
                bindings.push(
                    insert_persisted_binding(
                        &host,
                        "default",
                        "mpx-srv",
                        "demo.push",
                        "push",
                        args,
                        None,
                    )
                    .await,
                );
            }

            // Configure pause hook on binding 1's overflow trigger event (`s1-slow-hold`).
            let slow_entered_flag = Arc::new(AtomicBool::new(false));
            let slow_entered = Arc::new(Notify::new());
            let slow_release = Arc::new(Notify::new());
            let slow_released = Arc::new(AtomicBool::new(false));
            let hook = Arc::new(TargetedDeliveryHook {
                pause_binding_id: bindings[1].spec.binding_id.clone(),
                pause_event_id: "s1-slow-hold".to_owned(),
                entered_flag: slow_entered_flag.clone(),
                entered: slow_entered.clone(),
                release: slow_release.clone(),
                released: slow_released.clone(),
                triggered: AtomicBool::new(false),
            });
            let mut tuning = fast_tuning(2);
            tuning.delivery_hook = Some(hook);
            host.inner
                .mcp_host
                .server_host
                .configure_for_test(Arc::new(uxc_adapter::UxcEventServerFactory), tuning);

            // Spawn all 10 push workers concurrently.
            let mut cancels = Vec::new();
            let mut workers = Vec::new();
            for b in &bindings {
                let c = CancellationToken::new();
                let w = tokio::spawn(super::super::run_subscription_worker(
                    host.clone(),
                    b.clone(),
                    c.clone(),
                ));
                cancels.push(c);
                workers.push(Some(w));
            }

            // Wait for all 10 bindings to reach Active simultaneously.
            wait_until_async(Duration::from_secs(15), || {
                let host = host.clone();
                let ids: Vec<String> = bindings.iter().map(|b| b.spec.binding_id.clone()).collect();
                async move {
                    for id in ids {
                        if get_binding(&host, "default", &id).await.spec.status
                            != BindingStatus::Active
                        {
                            return false;
                        }
                    }
                    true
                }
            })
            .await;

            // Verify: 1 PID, 1 connection handshake, 10 active streams with 10 distinct IDs.
            let reg = read_registry(&registry_path);
            assert_eq!(reg.len(), 1, "expected exactly 1 stdio subprocess spawn");
            let pid = reg[0]["pid"].as_u64().unwrap() as u32;
            let control_url = reg[0]["control_url"].as_str().unwrap().to_owned();
            let http = local_http_client();

            let state = fetch_state(&http, &control_url).await;
            assert_eq!(state["pid"].as_u64().unwrap() as u32, pid);
            assert_eq!(
                state["handshakes"].as_u64().unwrap(),
                1,
                "expected exactly 1 connection handshake for 10 concurrent bindings"
            );
            let active_map = state["active_streams"].as_object().unwrap();
            assert_eq!(active_map.len(), 10, "expected 10 active streams simultaneously");
            let distinct_ids: BTreeSet<i64> = active_map
                .values()
                .map(|v| v["req_id"].as_i64().unwrap())
                .collect();
            assert_eq!(
                distinct_ids.len(),
                10,
                "all 10 active streams must carry 10 distinct subscription IDs"
            );
            let snap = host.inner.mcp_host.server_host.snapshot();
            assert_eq!(snap.active_instances.len(), 1);
            assert_eq!(snap.active_instances[0].ref_count, 10);
            assert_eq!(snap.total_connects, 1);

            // Interleaved delivery across all 10 streams + unknown/invalid subscriptionId noise.
            let interleave_order = [9, 0, 7, 2, 5, 1, 8, 3, 6, 4];
            let mut batch_items = Vec::new();
            batch_items.push(json!({
                "kind": "unknown_sub_id",
                "sub_id": 999999,
                "event_id": "rogue-unknown-sub",
                "cursor": "rogue-cur"
            }));
            for idx in interleave_order {
                batch_items.push(json!({
                    "kind": "event",
                    "slot": format!("s{idx}"),
                    "event_id": format!("s{idx}-ev-1"),
                    "cursor": format!("s{idx}-c1"),
                    "data": { "slot": idx, "seq": 1 }
                }));
            }
            push_cmd(&http, &control_url, json!({ "kind": "batch", "items": batch_items })).await;

            // Every binding must receive and commit ONLY its own event with its own checkpoint.
            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let ids: Vec<String> = bindings.iter().map(|b| b.spec.binding_id.clone()).collect();
                async move {
                    for (idx, id) in ids.iter().enumerate() {
                        let expected = format!("s{idx}-c1");
                        if get_binding(&host, "default", id)
                            .await
                            .remote_checkpoint
                            .as_deref()
                            != Some(expected.as_str())
                        {
                            return false;
                        }
                    }
                    true
                }
            })
            .await;
            for (idx, b) in bindings.iter().enumerate() {
                let ids = read_event_ids(&host, "default", &b.spec.binding_id).await;
                assert_eq!(
                    ids,
                    vec![format!("s{idx}-ev-1")],
                    "binding s{idx} must commit only its own event"
                );
            }

            // 1) Cancel stream 0 independently: verify notifications/cancelled reaches server,
            //    late notification for closed ID is dropped, and peer streams stay healthy.
            let s0_req_id = state["active_streams"]["s0"]["req_id"].as_i64().unwrap();
            cancels[0].cancel();
            if let Some(w0) = workers[0].take() {
                w0.await.unwrap();
            }
            // Wait until server observes notifications/cancelled for s0_req_id.
            wait_until_async(Duration::from_secs(10), || {
                let http = http.clone();
                let url = control_url.clone();
                async move {
                    let st = fetch_state(&http, &url).await;
                    st["cancelled_req_ids"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|v| v.as_i64() == Some(s0_req_id))
                }
            })
            .await;
            // Send a late notification on closed s0_req_id + valid event on s9.
            push_cmd(
                &http,
                &control_url,
                json!({
                    "kind": "batch",
                    "items": [
                        {
                            "kind": "event",
                            "req_id": s0_req_id,
                            "event_id": "s0-late-after-cancel",
                            "cursor": "s0-c-late",
                            "data": { "late": true }
                        },
                        {
                            "kind": "event",
                            "slot": "s9",
                            "event_id": "s9-ev-2",
                            "cursor": "s9-c2",
                            "data": { "slot": 9, "seq": 2 }
                        }
                    ]
                }),
            )
            .await;
            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let bid = bindings[9].spec.binding_id.clone();
                async move {
                    get_binding(&host, "default", &bid)
                        .await
                        .remote_checkpoint
                        .as_deref()
                        == Some("s9-c2")
                }
            })
            .await;
            assert_eq!(
                read_event_ids(&host, "default", &bindings[0].spec.binding_id).await,
                vec!["s0-ev-1".to_owned()],
                "late notification for cancelled stream 0 must be dropped"
            );

            // 2) Slow-read binding 1 until bounded overflow (queue capacity = 2):
            //    Pause binding 1 on `s1-slow-hold`, burst 10 events to overflow ONLY s1,
            //    verify peer stream s8 AND ordinary RPC (`events/poll`) still work on the SAME PID!
            let s1_first_req_id = fetch_state(&http, &control_url).await["active_streams"]["s1"]
                ["req_id"]
                .as_i64()
                .unwrap();
            push_cmd(
                &http,
                &control_url,
                json!({
                    "kind": "event",
                    "slot": "s1",
                    "event_id": "s1-slow-hold",
                    "cursor": "s1-c-hold",
                    "data": { "hold": true }
                }),
            )
            .await;
            wait_flag(&slow_entered_flag, &slow_entered).await;

            // Burst 12 events to s1 while consumer is paused -> overflows bounded stream (cap 2).
            let burst: Vec<Value> = (0..12)
                .map(|k| {
                    json!({
                        "kind": "event",
                        "slot": "s1",
                        "event_id": format!("s1-burst-{k}"),
                        "cursor": format!("s1-c-burst-{k}"),
                        "data": { "k": k }
                    })
                })
                .collect();
            push_cmd(&http, &control_url, json!({ "kind": "batch", "items": burst })).await;

            // Server must receive notifications/cancelled for s1_first_req_id due to overflow.
            wait_until_async(Duration::from_secs(10), || {
                let http = http.clone();
                let url = control_url.clone();
                async move {
                    let st = fetch_state(&http, &url).await;
                    st["cancelled_req_ids"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|v| v.as_i64() == Some(s1_first_req_id))
                }
            })
            .await;

            // While s1 is paused & overflowed, peer stream s8 AND an ordinary `events/poll`
            // binding on the SAME ServerInstanceKey must still work on the SAME PID!
            push_cmd(
                &http,
                &control_url,
                json!({
                    "kind": "event",
                    "slot": "s8",
                    "event_id": "s8-ev-2",
                    "cursor": "s8-c2",
                    "data": { "slot": 8, "seq": 2 }
                }),
            )
            .await;
            let mut poll_args = Map::new();
            poll_args.insert("slot".to_owned(), json!("ordinary-rpc-poll"));
            let poll_binding = insert_persisted_binding(
                &host,
                "default",
                "mpx-srv",
                "demo.push",
                "poll",
                poll_args,
                None,
            )
            .await;
            let cancel_poll = CancellationToken::new();
            let poll_worker = tokio::spawn(super::super::run_subscription_worker(
                host.clone(),
                poll_binding.clone(),
                cancel_poll.clone(),
            ));

            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let s8_id = bindings[8].spec.binding_id.clone();
                let p_id = poll_binding.spec.binding_id.clone();
                async move {
                    get_binding(&host, "default", &s8_id)
                        .await
                        .remote_checkpoint
                        .as_deref()
                        == Some("s8-c2")
                        && get_binding(&host, "default", &p_id)
                            .await
                            .remote_checkpoint
                            .as_deref()
                            == Some("poll-cur-1")
                }
            })
            .await;
            assert_eq!(
                fetch_state(&http, &control_url).await["poll_calls"].as_u64(),
                Some(1),
                "ordinary events/poll RPC must succeed on the same PID while push streams are active"
            );
            cancel_poll.cancel();
            poll_worker.await.unwrap();

            // Release s1 pause: s1 recovers by reopening a new stream on the SAME PID from `s1-c1`!
            slow_released.store(true, Ordering::Release);
            slow_release.notify_waiters();
            wait_until_async(Duration::from_secs(10), || {
                let http = http.clone();
                let url = control_url.clone();
                async move {
                    let st = fetch_state(&http, &url).await;
                    st["active_streams"]
                        .get("s1")
                        .and_then(|v| v["req_id"].as_i64())
                        .is_some_and(|id| id != s1_first_req_id)
                }
            })
            .await;
            let s1_reopened = fetch_state(&http, &control_url).await["active_streams"]["s1"].clone();
            assert_eq!(
                s1_reopened["cursor"].as_str(),
                Some("s1-c1"),
                "overflowed stream must resume strictly from last committed checkpoint"
            );
            push_cmd(
                &http,
                &control_url,
                json!({
                    "kind": "event",
                    "slot": "s1",
                    "event_id": "s1-recovered",
                    "cursor": "s1-c2",
                    "data": { "recovered": true }
                }),
            )
            .await;
            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let bid = bindings[1].spec.binding_id.clone();
                async move {
                    get_binding(&host, "default", &bid)
                        .await
                        .remote_checkpoint
                        .as_deref()
                        == Some("s1-c2")
                }
            })
            .await;

            // 3) Single-stream Rejected (with untrusted message & data) and Terminated
            //    must NOT restart the shared instance or leak data/credentials.
            let s3_first_req_id = fetch_state(&http, &control_url).await["active_streams"]["s3"]
                ["req_id"]
                .as_i64()
                .unwrap();
            push_cmd(
                &http,
                &control_url,
                json!({
                    "kind": "batch",
                    "items": [
                        {
                            "kind": "rejected",
                            "slot": "s2",
                            "code": -32000,
                            "message": "upstream rejected api_key=UNTRUSTED_CREDENTIAL_991, recheck bot secret",
                            "data": {
                                "code": "INVALID_ARGUMENTS",
                                "secret": "UNTRUSTED_DATA_SECRET_992"
                            }
                        },
                        {
                            "kind": "terminated",
                            "slot": "s3"
                        }
                    ]
                }),
            )
            .await;

            // s2 stops Degraded with sanitized error: the closed code and the
            // redacted message diagnostic are kept, credentials and raw
            // `error.data` are not.
            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let bid = bindings[2].spec.binding_id.clone();
                async move {
                    get_binding(&host, "default", &bid).await.spec.status == BindingStatus::Degraded
                }
            })
            .await;
            let b2_after = get_binding(&host, "default", &bindings[2].spec.binding_id).await;
            let b2_err = b2_after.last_error.as_deref().unwrap_or("");
            assert!(
                b2_err.ends_with(
                    "code=INVALID_ARGUMENTS, message=upstream rejected api_key=[REDACTED], recheck bot secret"
                ),
                "closed code and redacted diagnostic must be recorded: {b2_err}"
            );
            assert!(
                !b2_err.contains("UNTRUSTED_CREDENTIAL_991") && !b2_err.contains("UNTRUSTED_DATA_SECRET_992"),
                "credentials and raw `error.data` must never be stored: {b2_err}"
            );

            // s3 reopens cleanly on the SAME PID after Terminated.
            wait_until_async(Duration::from_secs(10), || {
                let http = http.clone();
                let url = control_url.clone();
                async move {
                    let st = fetch_state(&http, &url).await;
                    st["active_streams"]
                        .get("s3")
                        .and_then(|v| v["req_id"].as_i64())
                        .is_some_and(|id| id != s3_first_req_id)
                }
            })
            .await;

            // Shared instance must STILL be the exact same 1 PID, 1 connect, 1 handshake!
            assert_eq!(read_registry(&registry_path).len(), 1);
            assert_eq!(host.inner.mcp_host.server_host.snapshot().total_connects, 1);

            // 4) Last release: cancel all remaining bindings -> zero active instances,
            //    zero lingering child process or routes.
            for c in &cancels {
                c.cancel();
            }
            for w in workers.into_iter().flatten() {
                w.await.unwrap();
            }

            let final_snap = host.inner.mcp_host.server_host.snapshot();
            assert!(
                final_snap.active_instances.is_empty(),
                "last release must evict managed instance"
            );
            assert_eq!(final_snap.total_connects, 1);
            assert_eq!(final_snap.total_closes, 1);

            #[cfg(unix)]
            wait_until_async(Duration::from_secs(5), || async move { process_is_gone(pid) }).await;
        },
    )
    .await;
}

#[tokio::test]
async fn real_stdio_disconnect_unified_reconnect_independent_checkpoints_revocation_rotation_precommit_replay_and_gaps(
) {
    run_bounded_stdio_test(
        "real_stdio_disconnect_unified_reconnect_independent_checkpoints_revocation_rotation_precommit_replay_and_gaps",
        async {
            let home = tempdir().unwrap();
            let script_path = home.path().join("controlled-multiplex-recover.py");
            let registry_path = home.path().join("registry-recover.jsonl");
            let behavior_path = home.path().join("behavior-recover.json");
            std::fs::write(&script_path, CONTROLLED_MULTIPLEX_STDIO_MCP_PY).unwrap();
            write_credentials(home.path(), &[("cred-rot", "secret-v1")]);
            write_config(
                home.path(),
                json!({
                    "instances": {
                        "mpx-rec": {
                            "enabled": true,
                            "transport": "stdio",
                            "program": "python3",
                            "args": ["-u", script_path.to_string_lossy()],
                            "credential_profile": "cred-rot",
                            "request_timeout_ms": 5000,
                            "env": {
                                "HOSTED_MPX_REGISTRY": registry_path.to_string_lossy(),
                                "HOSTED_MPX_BEHAVIOR": behavior_path.to_string_lossy(),
                                "TEST_SECRET_TAG": "{{secret}}"
                            }
                        }
                    },
                    "bindings": [
                        {
                            "agent_id": "default",
                            "connector_id": "mpx-rec",
                            "events": [{
                                "event_name": "demo.push",
                                "allowed_delivery": ["push"]
                            }],
                            "tools": []
                        }
                    ]
                }),
            );

            let host = build_host(home.path());

            let make_binding = |slot: &'static str, non_replayable: bool| {
                let host = host.clone();
                async move {
                    let mut args = Map::new();
                    args.insert("slot".to_owned(), json!(slot));
                    if non_replayable {
                        args.insert("non_replayable".to_owned(), json!(true));
                    }
                    insert_persisted_binding(
                        &host,
                        "default",
                        "mpx-rec",
                        "demo.push",
                        "push",
                        args,
                        None,
                    )
                    .await
                }
            };

            // A: replayable, pre-commit crash on `a-ev-2` + trailing heartbeat cursor `a-hb-99`, then duplicate replay.
            let b_a = make_binding("A", false).await;
            // B: replayable, advances to independent committed checkpoint `b-3`, then tests credential rotation + grant revocation.
            let b_b = make_binding("B", false).await;
            // C: replayable, removed/generation-fenced before crash with a late notification attempt.
            let b_c = make_binding("C", false).await;
            // D: replayable, commits `d-1`, then server rejects `d-1` with OUT_OF_WINDOW on reconnect.
            let b_d = make_binding("D", false).await;
            // E: non-replayable (`cursor: null`), commits `e-1`, reports explicit gap on disconnect.
            let b_e = make_binding("E", true).await;

            // Pause Binding A before committing `a-ev-2` so we can crash the real stdio process
            // while `a-ev-2` and a trailing `Heartbeat(a-hb-99)` are already buffered in UXC!
            let a_entered_flag = Arc::new(AtomicBool::new(false));
            let a_entered = Arc::new(Notify::new());
            let a_release = Arc::new(Notify::new());
            let a_released = Arc::new(AtomicBool::new(false));
            let hook = Arc::new(TargetedDeliveryHook {
                pause_binding_id: b_a.spec.binding_id.clone(),
                pause_event_id: "a-ev-2".to_owned(),
                entered_flag: a_entered_flag.clone(),
                entered: a_entered.clone(),
                release: a_release.clone(),
                released: a_released.clone(),
                triggered: AtomicBool::new(false),
            });
            let mut tuning = fast_tuning(16);
            tuning.delivery_hook = Some(hook);
            host.inner
                .mcp_host
                .server_host
                .configure_for_test(Arc::new(uxc_adapter::UxcEventServerFactory), tuning);

            let mut cancels = HashMap::new();
            let mut workers = Vec::new();
            for (name, b) in [
                ("A", b_a.clone()),
                ("B", b_b.clone()),
                ("C", b_c.clone()),
                ("D", b_d.clone()),
                ("E", b_e.clone()),
            ] {
                let c = CancellationToken::new();
                let w = tokio::spawn(super::super::run_subscription_worker(
                    host.clone(),
                    b,
                    c.clone(),
                ));
                cancels.insert(name, c);
                workers.push(w);
            }

            // Wait until A, B, C, D, E are all Active on 1 shared stdio process.
            wait_until_async(Duration::from_secs(15), || {
                let host = host.clone();
                let items = vec![
                    b_a.spec.binding_id.clone(),
                    b_b.spec.binding_id.clone(),
                    b_c.spec.binding_id.clone(),
                    b_d.spec.binding_id.clone(),
                    b_e.spec.binding_id.clone(),
                ];
                async move {
                    for bid in items {
                        if get_binding(&host, "default", &bid).await.spec.status
                            != BindingStatus::Active
                        {
                            return false;
                        }
                    }
                    true
                }
            })
            .await;

            let reg_gen1 = read_registry(&registry_path);
            assert_eq!(reg_gen1.len(), 1, "expected 1 shared stdio process for gen 1");
            let gen1_pid = reg_gen1[0]["pid"].as_u64().unwrap() as u32;
            let gen1_url = reg_gen1[0]["control_url"].as_str().unwrap().to_owned();
            assert_eq!(reg_gen1[0]["secret_tag"].as_str(), Some("secret-v1"));
            let http = local_http_client();

            // Commit distinct initial checkpoints per binding:
            // A -> a-1, B -> b-1, b-2, b-3, C -> c-1, D -> d-1, E -> e-1 (cursor null)
            push_cmd(
                &http,
                &gen1_url,
                json!({
                    "kind": "batch",
                    "items": [
                        { "kind": "event", "slot": "A", "event_id": "a-ev-1", "cursor": "a-1" },
                        { "kind": "event", "slot": "B", "event_id": "b-ev-1", "cursor": "b-1" },
                        { "kind": "event", "slot": "B", "event_id": "b-ev-2", "cursor": "b-2" },
                        { "kind": "event", "slot": "B", "event_id": "b-ev-3", "cursor": "b-3" },
                        { "kind": "event", "slot": "C", "event_id": "c-ev-1", "cursor": "c-1" },
                        { "kind": "event", "slot": "D", "event_id": "d-ev-1", "cursor": "d-1" },
                        { "kind": "event", "slot": "E", "event_id": "e-ev-1", "cursor": null }
                    ]
                }),
            )
            .await;

            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let a = b_a.spec.binding_id.clone();
                let b = b_b.spec.binding_id.clone();
                let c = b_c.spec.binding_id.clone();
                let d = b_d.spec.binding_id.clone();
                let e = b_e.spec.binding_id.clone();
                async move {
                    get_binding(&host, "default", &a).await.remote_checkpoint.as_deref()
                        == Some("a-1")
                        && get_binding(&host, "default", &b).await.remote_checkpoint.as_deref()
                            == Some("b-3")
                        && get_binding(&host, "default", &c).await.remote_checkpoint.as_deref()
                            == Some("c-1")
                        && get_binding(&host, "default", &d).await.remote_checkpoint.as_deref()
                            == Some("d-1")
                        && entry_count(&host, "default", &e).await == 1
                }
            })
            .await;

            // Fence C via explicit subscription removal (generation fence) BEFORE sending
            // a late message on the STILL-OPEN gen-1 stream!
            host.mcp_remove_subscription("default", &b_c.spec.binding_id)
                .await
                .unwrap();

            push_cmd(
                &http,
                &gen1_url,
                json!({
                    "kind": "event",
                    "slot": "C",
                    "event_id": "c-late-fenced",
                    "cursor": "c-2"
                }),
            )
            .await;
            // Wait until server observes cancellation for C's stream (worker stopped on fence).
            let c_req_id = fetch_state(&http, &gen1_url).await["all_opens"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["slot"].as_str() == Some("C"))
                .unwrap()["req_id"]
                .as_i64()
                .unwrap();
            wait_until_async(Duration::from_secs(10), || {
                let http = http.clone();
                let url = gen1_url.clone();
                async move {
                    let st = fetch_state(&http, &url).await;
                    st["cancelled_req_ids"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|v| v.as_i64() == Some(c_req_id))
                }
            })
            .await;
            assert_eq!(
                read_event_ids(&host, "default", &b_c.spec.binding_id).await,
                vec!["c-ev-1".to_owned()],
                "late notification after binding removal/generation fence must not commit"
            );

            // Configure gen-2 server to reject D's cursor with OUT_OF_WINDOW (plus untrusted secret text).
            // The cursor-expiry gap record keeps its closed constant in
            // `last_error`; raw server text must never reach it.
            std::fs::write(
                &behavior_path,
                serde_json::to_string(&json!({
                    "reject_on_open": {
                        "D": {
                            "code": -32000,
                            "message": "UNTRUSTED_OUT_OF_WINDOW_TEXT",
                            "data": { "code": "OUT_OF_WINDOW", "secret": "UNTRUSTED_OOW_DATA" }
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap();

            // Send `a-ev-2` (paused BEFORE commit) + trailing `Heartbeat(a-hb-99)` on Binding A!
            // Then crash the REAL stdio child process while `a-ev-2` is uncommitted!
            push_cmd(
                &http,
                &gen1_url,
                json!({
                    "kind": "batch",
                    "items": [
                        { "kind": "event", "slot": "A", "event_id": "a-ev-2", "cursor": "a-2" },
                        { "kind": "heartbeat", "slot": "A", "cursor": "a-hb-99" }
                    ]
                }),
            )
            .await;
            wait_flag(&a_entered_flag, &a_entered).await;

            // Crash gen-1 process abruptly -> real stdout EOF / EventStreamEndReason::Disconnected!
            crash_server(&http, &gen1_url).await;

            // Wait until gen-2 process registers (unified reconnect ONCE for gen 2).
            wait_until_async(Duration::from_secs(15), || {
                let p = registry_path.clone();
                async move { read_registry(&p).len() >= 2 }
            })
            .await;

            // Release Binding A's pre-commit pause AFTER gen-1 died (epoch invalidated -> StreamFence
            // rejects `a-ev-2` from stale epoch 1, so `a-ev-2` is NEVER committed under epoch 1!).
            a_released.store(true, Ordering::Release);
            a_release.notify_waiters();

            let reg_gen2 = read_registry(&registry_path);
            assert_eq!(
                reg_gen2.len(),
                2,
                "shared connection disconnect must spawn EXACTLY ONE replacement process for gen 2"
            );
            let gen2_pid = reg_gen2[1]["pid"].as_u64().unwrap() as u32;
            assert_ne!(gen1_pid, gen2_pid);
            let gen2_url = reg_gen2[1]["control_url"].as_str().unwrap().to_owned();

            // Wait until A, B, E have reopened on gen-2 and D has recorded gap_detected!
            wait_until_async(Duration::from_secs(15), || {
                let http = http.clone();
                let url = gen2_url.clone();
                let host = host.clone();
                let d_id = b_d.spec.binding_id.clone();
                let e_id = b_e.spec.binding_id.clone();
                async move {
                    let st = fetch_state(&http, &url).await;
                    let active = st["active_streams"].as_object().unwrap();
                    let d_b = get_binding(&host, "default", &d_id).await;
                    let e_b = get_binding(&host, "default", &e_id).await;
                    active.contains_key("A")
                        && active.contains_key("B")
                        && active.contains_key("E")
                        && d_b.spec.status == BindingStatus::Degraded
                        && d_b.gap_detected
                        && e_b.gap_detected
                }
            })
            .await;

            // Verify gen-2 startup count & exact independent committed checkpoints!
            let snap_gen2 = host.inner.mcp_host.server_host.snapshot();
            assert_eq!(snap_gen2.total_connects, 2, "must have exactly 1 shared launch per generation");
            let st2 = fetch_state(&http, &gen2_url).await;
            assert_eq!(st2["handshakes"].as_u64(), Some(1));
            assert_eq!(
                st2["active_streams"]["A"]["cursor"].as_str(),
                Some("a-1"),
                "A must resume from committed `a-1`, NEVER from uncommitted `a-2` or heartbeat `a-hb-99`"
            );
            assert_eq!(
                st2["active_streams"]["B"]["cursor"].as_str(),
                Some("b-3"),
                "B must resume from its own independent committed checkpoint `b-3`"
            );
            assert!(
                st2["active_streams"]["E"]["cursor"].is_null(),
                "non-replayable E must reopen with null cursor"
            );
            // C (removed) must NEVER appear in gen-2 opens!
            let gen2_open_slots: BTreeSet<String> = st2["all_opens"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| o["slot"].as_str().unwrap().to_owned())
                .collect();
            assert!(!gen2_open_slots.contains("C"), "removed binding C must not reopen on gen 2");
            // D preserved its checkpoint `d-1`, set gap_detected=true, and sanitized untrusted text!
            let d_after = get_binding(&host, "default", &b_d.spec.binding_id).await;
            assert_eq!(d_after.remote_checkpoint.as_deref(), Some("d-1"));
            assert!(d_after.gap_detected);
            let d_err = d_after.last_error.as_deref().unwrap_or("");
            assert!(
                !d_err.contains("UNTRUSTED_OUT_OF_WINDOW_TEXT")
                    && !d_err.contains("UNTRUSTED_OOW_DATA"),
                "OUT_OF_WINDOW error must not leak raw server text: {d_err}"
            );

            // Replay on A: duplicate `a-ev-1` + previously uncommitted `a-ev-2` + new `a-ev-3`;
            // deliver `b-ev-4` on B.
            push_cmd(
                &http,
                &gen2_url,
                json!({
                    "kind": "batch",
                    "items": [
                        { "kind": "event", "slot": "A", "event_id": "a-ev-1", "cursor": "a-1" },
                        { "kind": "event", "slot": "A", "event_id": "a-ev-2", "cursor": "a-2" },
                        { "kind": "event", "slot": "A", "event_id": "a-ev-3", "cursor": "a-3" },
                        { "kind": "event", "slot": "B", "event_id": "b-ev-4", "cursor": "b-4" }
                    ]
                }),
            )
            .await;

            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let a = b_a.spec.binding_id.clone();
                let b = b_b.spec.binding_id.clone();
                async move {
                    get_binding(&host, "default", &a).await.remote_checkpoint.as_deref()
                        == Some("a-3")
                        && get_binding(&host, "default", &b).await.remote_checkpoint.as_deref()
                            == Some("b-4")
                }
            })
            .await;
            assert_eq!(
                read_event_ids(&host, "default", &b_a.spec.binding_id).await,
                vec![
                    "a-ev-1".to_owned(),
                    "a-ev-2".to_owned(),
                    "a-ev-3".to_owned()
                ],
                "duplicate replay must not duplicate a-ev-1 and pre-commit crash must not skip a-ev-2"
            );

            // Credential rotation on live real stdio process:
            // Rotate `cred-rot` from `secret-v1` -> `secret-v2`, push a late event on OLD gen-2
            // stream B -> StreamFence rejects it and B rebinds to gen-3 process with `secret-v2`!
            write_credentials(home.path(), &[("cred-rot", "secret-v2")]);
            push_cmd(
                &http,
                &gen2_url,
                json!({
                    "kind": "event",
                    "slot": "B",
                    "event_id": "b-late-old-cred",
                    "cursor": "b-late"
                }),
            )
            .await;

            wait_until_async(Duration::from_secs(15), || {
                let p = registry_path.clone();
                async move {
                    read_registry(&p)
                        .iter()
                        .any(|r| r["secret_tag"].as_str() == Some("secret-v2"))
                }
            })
            .await;
            let reg_gen3 = read_registry(&registry_path);
            let gen3_entry = reg_gen3
                .iter()
                .find(|r| r["secret_tag"].as_str() == Some("secret-v2"))
                .unwrap();
            let gen3_url = gen3_entry["control_url"].as_str().unwrap().to_owned();
            wait_until_async(Duration::from_secs(10), || {
                let http = http.clone();
                let url = gen3_url.clone();
                async move {
                    fetch_state(&http, &url).await["active_streams"]
                        .get("B")
                        .is_some()
                }
            })
            .await;
            assert_eq!(
                fetch_state(&http, &gen3_url).await["active_streams"]["B"]["cursor"].as_str(),
                Some("b-4"),
                "rotated binding B must resume from `b-4`, rejecting late old-credential event"
            );
            push_cmd(
                &http,
                &gen3_url,
                json!({
                    "kind": "event",
                    "slot": "B",
                    "event_id": "b-ev-5-v2",
                    "cursor": "b-5"
                }),
            )
            .await;
            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let b = b_b.spec.binding_id.clone();
                async move {
                    get_binding(&host, "default", &b).await.remote_checkpoint.as_deref()
                        == Some("b-5")
                }
            })
            .await;
            let b_events = read_event_ids(&host, "default", &b_b.spec.binding_id).await;
            assert!(
                !b_events.contains(&"b-late-old-cred".to_owned()),
                "late event on old credential stream must never enter inbox"
            );
            assert!(b_events.contains(&"b-ev-5-v2".to_owned()));

            // Grant revocation on live gen-3 process:
            // Remove `"demo.push"` grant for `"default"`, push a late event on the STILL-OPEN
            // gen-3 stream -> StreamFence rejects it and B retires with AuthorizationRevoked!
            write_config(
                home.path(),
                json!({
                    "instances": {
                        "mpx-rec": {
                            "enabled": true,
                            "transport": "stdio",
                            "program": "python3",
                            "args": ["-u", script_path.to_string_lossy()],
                            "credential_profile": "cred-rot",
                            "request_timeout_ms": 5000,
                            "env": {
                                "HOSTED_MPX_REGISTRY": registry_path.to_string_lossy(),
                                "HOSTED_MPX_BEHAVIOR": behavior_path.to_string_lossy(),
                                "TEST_SECRET_TAG": "{{secret}}"
                            }
                        }
                    },
                    "bindings": []
                }),
            );
            push_cmd(
                &http,
                &gen3_url,
                json!({
                    "kind": "event",
                    "slot": "B",
                    "event_id": "b-late-after-grant-revoke",
                    "cursor": "b-revoked"
                }),
            )
            .await;
            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let b = b_b.spec.binding_id.clone();
                async move {
                    let bb = get_binding(&host, "default", &b).await;
                    bb.spec.status == BindingStatus::Paused
                        && bb.stop_reason == Some(BindingStopReason::AuthorizationRevoked)
                }
            })
            .await;
            assert!(
                !read_event_ids(&host, "default", &b_b.spec.binding_id)
                    .await
                    .contains(&"b-late-after-grant-revoke".to_owned()),
                "late event after grant revocation must never commit"
            );

            // Clean shutdown.
            for c in cancels.values() {
                c.cancel();
            }
            for w in workers {
                w.await.unwrap();
            }
            let final_snap = host.inner.mcp_host.server_host.snapshot();
            assert!(final_snap.active_instances.is_empty());
        },
    )
    .await;
}

// ---------------------------------------------------------------------------
// Streamable HTTP regression: same McpClient multi-stream, independent cancel,
// and cancel during open_event_stream.
// ---------------------------------------------------------------------------

struct HttpMultiplexState {
    discover_calls: AtomicUsize,
    stream_calls: AtomicUsize,
    slow_open_flag: Arc<AtomicBool>,
    slow_open_seen: Arc<Notify>,
    stream_senders:
        Mutex<HashMap<String, mpsc::UnboundedSender<Result<axum::body::Bytes, std::io::Error>>>>,
    stream_req_ids: Mutex<HashMap<String, Value>>,
}

async fn handle_http_multiplex(
    State(state): State<Arc<HttpMultiplexState>>,
    Json(rpc): Json<Value>,
) -> Response {
    let id = rpc["id"].clone();
    let method = rpc["method"].as_str().unwrap_or("");
    match method {
        "server/discover" => {
            state.discover_calls.fetch_add(1, Ordering::AcqRel);
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {
                        "tools": {},
                        "extensions": { (EVENTS_EXTENSION): {} }
                    },
                    "serverInfo": { "name": "http-mpx-mcp", "version": "1.0.0" }
                }
            }))
            .into_response()
        }
        "events/list" => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "events": [{ "name": "demo.http", "delivery": ["push"] }],
                "nextCursor": null
            }
        }))
        .into_response(),
        "events/stream" => {
            state.stream_calls.fetch_add(1, Ordering::AcqRel);
            let args = rpc["params"]["arguments"].as_object();
            let slot = args
                .and_then(|a| a.get("slot"))
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned();
            let slow_open = args
                .and_then(|a| a.get("slow_open"))
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let (tx, mut rx) =
                mpsc::unbounded_channel::<Result<axum::body::Bytes, std::io::Error>>();
            if slow_open {
                // Stall before sending `notifications/events/active` so the test can cancel mid-open.
                state.slow_open_flag.store(true, Ordering::Release);
                state.slow_open_seen.notify_waiters();
            } else {
                let active = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/events/active",
                    "params": {
                        "cursor": rpc["params"]["cursor"],
                        "truncated": false,
                        "heartbeatMs": 30000,
                        "_meta": { "io.modelcontextprotocol/subscriptionId": id }
                    }
                });
                let _ = tx.send(Ok(axum::body::Bytes::from(format!("data: {active}\n\n"))));
            }
            state
                .stream_req_ids
                .lock()
                .unwrap()
                .insert(slot.clone(), id);
            state.stream_senders.lock().unwrap().insert(slot, tx);

            let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
            let body = axum::body::Body::from_stream(stream);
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
            "error": { "code": -32601, "message": "method not found" }
        }))
        .into_response(),
    }
}

fn push_http_event(state: &HttpMultiplexState, slot: &str, event_id: &str, cursor: &str) {
    let req_id = state.stream_req_ids.lock().unwrap()[slot].clone();
    let msg = json!({
        "jsonrpc": "2.0",
        "method": "notifications/events/event",
        "params": {
            "eventId": event_id,
            "name": "demo.http",
            "timestamp": "2026-12-19T05:00:00Z",
            "data": { "slot": slot },
            "cursor": cursor,
            "_meta": { "io.modelcontextprotocol/subscriptionId": req_id }
        }
    });
    let tx = state.stream_senders.lock().unwrap()[slot].clone();
    tx.send(Ok(axum::body::Bytes::from(format!("data: {msg}\n\n"))))
        .expect("send http sse frame");
}

#[tokio::test]
async fn real_http_same_client_multi_stream_independent_cancel_and_cancel_during_open() {
    let state = Arc::new(HttpMultiplexState {
        discover_calls: AtomicUsize::new(0),
        stream_calls: AtomicUsize::new(0),
        slow_open_flag: Arc::new(AtomicBool::new(false)),
        slow_open_seen: Arc::new(Notify::new()),
        stream_senders: Mutex::new(HashMap::new()),
        stream_req_ids: Mutex::new(HashMap::new()),
    });
    let app = Router::new()
        .route("/mcp", post(handle_http_multiplex))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let home = tempdir().unwrap();
    write_config(
        home.path(),
        json!({
            "instances": {
                "http-srv": {
                    "enabled": true,
                    "transport": "streamable_http",
                    "url": url,
                    "request_timeout_ms": 5000
                }
            },
            "bindings": [{
                "agent_id": "default",
                "connector_id": "http-srv",
                "events": [{ "event_name": "demo.http", "allowed_delivery": ["push"] }],
                "tools": []
            }]
        }),
    );

    let host = build_host(home.path());
    host.inner.mcp_host.server_host.configure_for_test(
        Arc::new(uxc_adapter::UxcEventServerFactory),
        fast_tuning(16),
    );

    // 1) Open 4 concurrent Streamable HTTP push streams on ONE shared McpClient.
    let mut bindings = Vec::new();
    let mut cancels = Vec::new();
    let mut workers = Vec::new();
    for i in 0..4 {
        let mut args = Map::new();
        args.insert("slot".to_owned(), json!(format!("h{i}")));
        let b = insert_persisted_binding(
            &host,
            "default",
            "http-srv",
            "demo.http",
            "push",
            args,
            None,
        )
        .await;
        let c = CancellationToken::new();
        let w = tokio::spawn(super::super::run_subscription_worker(
            host.clone(),
            b.clone(),
            c.clone(),
        ));
        bindings.push(b);
        cancels.push(c);
        workers.push(w);
    }

    wait_until_async(Duration::from_secs(10), || {
        let host = host.clone();
        let ids: Vec<String> = bindings.iter().map(|b| b.spec.binding_id.clone()).collect();
        async move {
            for id in ids {
                if get_binding(&host, "default", &id).await.spec.status != BindingStatus::Active {
                    return false;
                }
            }
            true
        }
    })
    .await;

    // Crucial: discover_calls == 1 proves ALL 4 HTTP streams reuse the EXACT SAME McpClient!
    assert_eq!(state.discover_calls.load(Ordering::Acquire), 1);
    assert_eq!(state.stream_calls.load(Ordering::Acquire), 4);
    let distinct_http_ids: BTreeSet<i64> = state
        .stream_req_ids
        .lock()
        .unwrap()
        .values()
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert_eq!(distinct_http_ids.len(), 4);

    // Interleaved delivery to all 4 HTTP streams.
    for i in [3, 1, 2, 0] {
        push_http_event(
            &state,
            &format!("h{i}"),
            &format!("h{i}-ev-1"),
            &format!("h{i}-c1"),
        );
    }
    wait_until_async(Duration::from_secs(10), || {
        let host = host.clone();
        let ids: Vec<String> = bindings.iter().map(|b| b.spec.binding_id.clone()).collect();
        async move {
            for (i, id) in ids.iter().enumerate() {
                if get_binding(&host, "default", id)
                    .await
                    .remote_checkpoint
                    .as_deref()
                    != Some(format!("h{i}-c1").as_str())
                {
                    return false;
                }
            }
            true
        }
    })
    .await;

    // 2) Independently cancel h0; peers h1..h3 keep receiving events on the SAME client.
    cancels[0].cancel();
    workers.remove(0).await.unwrap();
    cancels.remove(0);
    bindings.remove(0);

    push_http_event(&state, "h2", "h2-ev-2", "h2-c2");
    wait_until_async(Duration::from_secs(10), || {
        let host = host.clone();
        let bid = bindings[1].spec.binding_id.clone(); // h2
        async move {
            get_binding(&host, "default", &bid)
                .await
                .remote_checkpoint
                .as_deref()
                == Some("h2-c2")
        }
    })
    .await;
    assert_eq!(state.discover_calls.load(Ordering::Acquire), 1);

    // 3) Cancel a 5th HTTP binding right in the middle of `open_event_stream` (waiting for Active),
    //    then open a 6th binding on the EXACT SAME McpClient!
    let mut slow_args = Map::new();
    slow_args.insert("slot".to_owned(), json!("h-slow"));
    slow_args.insert("slow_open".to_owned(), json!(true));
    let b_slow = insert_persisted_binding(
        &host,
        "default",
        "http-srv",
        "demo.http",
        "push",
        slow_args,
        None,
    )
    .await;
    let cancel_slow = CancellationToken::new();
    let w_slow = tokio::spawn(super::super::run_subscription_worker(
        host.clone(),
        b_slow,
        cancel_slow.clone(),
    ));
    wait_flag(&state.slow_open_flag, &state.slow_open_seen).await;
    cancel_slow.cancel();
    w_slow.await.unwrap();

    // Now open h6 on the same McpClient and confirm it succeeds with discover_calls still == 1!
    let mut h6_args = Map::new();
    h6_args.insert("slot".to_owned(), json!("h6"));
    let b6 = insert_persisted_binding(
        &host,
        "default",
        "http-srv",
        "demo.http",
        "push",
        h6_args,
        None,
    )
    .await;
    let cancel6 = CancellationToken::new();
    let w6 = tokio::spawn(super::super::run_subscription_worker(
        host.clone(),
        b6.clone(),
        cancel6.clone(),
    ));
    wait_until_async(Duration::from_secs(10), || {
        let host = host.clone();
        let bid = b6.spec.binding_id.clone();
        async move { get_binding(&host, "default", &bid).await.spec.status == BindingStatus::Active }
    })
    .await;
    push_http_event(&state, "h6", "h6-ev-1", "h6-c1");
    wait_until_async(Duration::from_secs(10), || {
        let host = host.clone();
        let bid = b6.spec.binding_id.clone();
        async move {
            get_binding(&host, "default", &bid)
                .await
                .remote_checkpoint
                .as_deref()
                == Some("h6-c1")
        }
    })
    .await;
    assert_eq!(
        state.discover_calls.load(Ordering::Acquire),
        1,
        "cancelling during HTTP open_stream must preserve the single shared McpClient"
    );

    // Clean shutdown.
    cancel6.cancel();
    w6.await.unwrap();
    for c in cancels {
        c.cancel();
    }
    for w in workers {
        w.await.unwrap();
    }
    state.stream_senders.lock().unwrap().clear();
    let snap = host.inner.mcp_host.server_host.snapshot();
    assert!(snap.active_instances.is_empty());
    assert_eq!(snap.total_connects, 1);
    assert_eq!(snap.total_closes, 1);
    server_task.abort();
}
