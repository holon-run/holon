//! Real-Runtime + locked-UXC + built-`feishu-mcp` isolated integration tests
//! for Feishu exclusive Push (`#5619`, `#5589`).
//!
//! Point `HOLON_TEST_FEISHU_PUSH_MCP_JS` at a built `agentinbox`
//! `plugins/feishu-mcp/dist/src/server.js` (e.g. `agentinbox#385`) to execute
//! the full real-plugin verification matrix. For Collect <-> Push migration and
//! rollback, also pass `HOLON_TEST_FEISHU_MCP_BIN` pointing at the locked
//! legacy v0.1.0 `agentinbox-feishu-mcp` binary.

use super::*;
use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use axum::routing::get;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use chrono::Utc;
use holon::host::RuntimeHost;
use holon::mcp::{
    subscriptions::{
        exclusive_lease::ExclusivePushAdmissionPolicy,
        server_host::{
            EventItem, GapPersistHook, ServerHostTuning, StreamDeliveryHook, StreamHookDecision,
        },
    },
    McpDeliveryPreference, McpHostError, McpSubscriptionAddRequest,
};
use holon_inbox::{BindingScope, BindingStatus, InboxConfig, ReadQuery};
use serde_json::Map;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::mpsc,
};

const FS_PUSH_APP_A_ID: &str = "cli_5619abcdef000001";
const FS_PUSH_APP_A_SECRET: &str = "fake-fs-push-secret-5619-a-do-not-leak";
const FS_PUSH_APP_A_ROTATED_SECRET: &str = "fake-fs-push-secret-5619-a-rotated-v2";
const FS_PUSH_APP_A_TOKEN: &str = "t-fake-fs-push-tenant-5619-a";
const FS_PUSH_APP_A_BOT_OPEN_ID: &str = "ou_bot_feishu_push_5619_a";

const FS_PUSH_APP_B_ID: &str = "cli_5619abcdef000002";
const FS_PUSH_APP_B_SECRET: &str = "fake-fs-push-secret-5619-b-do-not-leak";
const FS_PUSH_APP_B_TOKEN: &str = "t-fake-fs-push-tenant-5619-b";
const FS_PUSH_APP_B_BOT_OPEN_ID: &str = "ou_bot_feishu_push_5619_b";

const FS_PUSH_UPSTREAM_SECRET: &str = "mock-fs-push-private-detail-5619";

#[derive(Debug)]
enum FsWsControl {
    SendBinary(Vec<u8>),
    DropConnection,
}

#[derive(Clone)]
struct MockFsPushServer {
    app_id: String,
    valid_secrets: Arc<Mutex<Vec<String>>>,
    tenant_token: String,
    bot_open_id: String,
    ws_port: Arc<AtomicUsize>,
    bot_info_calls: Arc<AtomicUsize>,
    ws_discover_calls: Arc<AtomicUsize>,
    total_ws_connections: Arc<AtomicUsize>,
    active_ws_count: Arc<AtomicUsize>,
    max_concurrent_ws: Arc<AtomicUsize>,
    next_conn_id: Arc<AtomicUsize>,
    rr_cursor: Arc<AtomicUsize>,
    active_ws: Arc<Mutex<HashMap<usize, mpsc::UnboundedSender<FsWsControl>>>>,
}

impl MockFsPushServer {
    fn new(app_id: &str, secret: &str, tenant_token: &str, bot_open_id: &str) -> Self {
        Self {
            app_id: app_id.to_owned(),
            valid_secrets: Arc::new(Mutex::new(vec![secret.to_owned()])),
            tenant_token: tenant_token.to_owned(),
            bot_open_id: bot_open_id.to_owned(),
            ws_port: Arc::new(AtomicUsize::new(0)),
            bot_info_calls: Arc::new(AtomicUsize::new(0)),
            ws_discover_calls: Arc::new(AtomicUsize::new(0)),
            total_ws_connections: Arc::new(AtomicUsize::new(0)),
            active_ws_count: Arc::new(AtomicUsize::new(0)),
            max_concurrent_ws: Arc::new(AtomicUsize::new(0)),
            next_conn_id: Arc::new(AtomicUsize::new(1)),
            rr_cursor: Arc::new(AtomicUsize::new(0)),
            active_ws: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn set_valid_secrets(&self, secrets: Vec<String>) {
        *self.valid_secrets.lock().unwrap() = secrets;
    }

    fn ws_discover_count(&self) -> usize {
        self.ws_discover_calls.load(Ordering::SeqCst)
    }

    fn bot_info_count(&self) -> usize {
        self.bot_info_calls.load(Ordering::SeqCst)
    }

    fn active_ws_count(&self) -> usize {
        self.active_ws_count.load(Ordering::SeqCst)
    }

    fn max_concurrent_ws(&self) -> usize {
        self.max_concurrent_ws.load(Ordering::SeqCst)
    }

    fn total_ws_connections(&self) -> usize {
        self.total_ws_connections.load(Ordering::SeqCst)
    }

    fn push_event(&self, frame_id: &str, envelope: &Value) -> Option<usize> {
        let frame = encode_fs_event_frame(frame_id, envelope);
        let guard = self.active_ws.lock().unwrap();
        let mut ids: Vec<usize> = guard.keys().copied().collect();
        if ids.is_empty() {
            return None;
        }
        ids.sort_unstable();
        let idx = self.rr_cursor.fetch_add(1, Ordering::SeqCst) % ids.len();
        let conn_id = ids[idx];
        if let Some(tx) = guard.get(&conn_id) {
            if tx.send(FsWsControl::SendBinary(frame)).is_ok() {
                return Some(conn_id);
            }
        }
        None
    }

    fn drop_all_ws(&self) {
        let guard = self.active_ws.lock().unwrap();
        for tx in guard.values() {
            let _ = tx.send(FsWsControl::DropConnection);
        }
    }
}

fn fs_sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn fs_push_varint(buf: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        buf.push(((value & 0x7f) as u8) | 0x80);
        value >>= 7;
    }
    buf.push(value as u8);
}

fn fs_push_delimited(buf: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    fs_push_varint(buf, (field << 3) | 2);
    fs_push_varint(buf, bytes.len() as u64);
    buf.extend_from_slice(bytes);
}

fn encode_fs_event_frame(frame_id: &str, envelope: &Value) -> Vec<u8> {
    let mut buf = vec![8, 1, 16, 1, 24, 1, 32, 1];
    for (k, v) in [
        ("type", "event"),
        ("message_id", frame_id),
        ("trace_id", frame_id),
        ("sum", "1"),
        ("seq", "0"),
    ] {
        let mut h = Vec::new();
        fs_push_delimited(&mut h, 1, k.as_bytes());
        fs_push_delimited(&mut h, 2, v.as_bytes());
        fs_push_delimited(&mut buf, 5, &h);
    }
    let payload = serde_json::to_vec(envelope).expect("valid feishu envelope");
    fs_push_delimited(&mut buf, 8, &payload);
    buf
}

fn fs_message_envelope(
    event_id: &str,
    message_id: &str,
    chat_id: &str,
    chat_type: &str,
    text: &str,
    mentions: &[&str],
) -> Value {
    json!({
        "schema": "2.0",
        "header": {
            "event_id": event_id,
            "event_type": "im.message.receive_v1",
            "create_time": Utc::now().timestamp_millis().to_string()
        },
        "event": {
            "message": {
                "message_id": message_id,
                "chat_id": chat_id,
                "chat_type": chat_type,
                "message_type": "text",
                "create_time": Utc::now().timestamp_millis().to_string(),
                "content": json!({ "text": text }).to_string(),
                "mentions": mentions.iter().map(|id| json!({ "id": { "open_id": id } })).collect::<Vec<_>>()
            }
        }
    })
}

fn build_ws_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(10 + payload.len());
    frame.push(0x80 | (opcode & 0x0f));
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

async fn read_ws_frame<R: AsyncReadExt + Unpin>(reader: &mut R) -> Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 2];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let opcode = header[0] & 0x0f;
    let masked = (header[1] & 0x80) != 0;
    let mut len = (header[1] & 0x7f) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext).await?;
        len = u16::from_be_bytes(ext) as usize;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext).await?;
        len = u64::from_be_bytes(ext) as usize;
    }
    let mask = if masked {
        let mut m = [0u8; 4];
        reader.read_exact(&mut m).await?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    Ok(Some((opcode, payload)))
}

async fn handle_fs_ws_client(stream: tokio::net::TcpStream, state: MockFsPushServer) {
    let (read_half, mut wr) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut ws_key = None;
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line).await else {
            return;
        };
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                ws_key = Some(v.trim().to_owned());
            }
        }
    }
    let Some(key) = ws_key else {
        return;
    };
    let accept_input = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = BASE64_STANDARD.encode(fs_sha1(accept_input.as_bytes()));
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if wr.write_all(response.as_bytes()).await.is_err() {
        return;
    }

    let conn_id = state.next_conn_id.fetch_add(1, Ordering::SeqCst);
    state.total_ws_connections.fetch_add(1, Ordering::SeqCst);
    let active = state.active_ws_count.fetch_add(1, Ordering::SeqCst) + 1;
    state.max_concurrent_ws.fetch_max(active, Ordering::SeqCst);

    let (tx, mut rx) = mpsc::unbounded_channel::<FsWsControl>();
    state.active_ws.lock().unwrap().insert(conn_id, tx);

    loop {
        tokio::select! {
            ctrl = rx.recv() => {
                match ctrl {
                    Some(FsWsControl::SendBinary(bytes)) => {
                        if wr.write_all(&build_ws_frame(0x2, &bytes)).await.is_err() {
                            break;
                        }
                    }
                    Some(FsWsControl::DropConnection) | None => {
                        let _ = wr.shutdown().await;
                        break;
                    }
                }
            }
            frame = read_ws_frame(&mut reader) => {
                match frame {
                    Ok(Some((0x8, _))) | Ok(None) | Err(_) => break,
                    Ok(Some((0x9, payload))) => {
                        if wr.write_all(&build_ws_frame(0xA, &payload)).await.is_err() {
                            break;
                        }
                    }
                    Ok(Some(_)) => {}
                }
            }
        }
    }

    state.active_ws.lock().unwrap().remove(&conn_id);
    state.active_ws_count.fetch_sub(1, Ordering::SeqCst);
}

async fn handle_fs_tenant_token(
    State(state): State<MockFsPushServer>,
    Json(body): Json<Value>,
) -> Response {
    let app_id = body
        .get("app_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let app_secret = body
        .get("app_secret")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let valid = state
        .valid_secrets
        .lock()
        .unwrap()
        .iter()
        .any(|s| s == app_secret);
    if app_id != state.app_id || !valid {
        return (
            StatusCode::OK,
            Json(json!({ "code": 10014, "msg": FS_PUSH_UPSTREAM_SECRET })),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "code": 0,
            "tenant_access_token": state.tenant_token,
            "expire": 7200
        })),
    )
        .into_response()
}

async fn handle_fs_bot_info(State(state): State<MockFsPushServer>, headers: HeaderMap) -> Response {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if auth != format!("Bearer {}", state.tenant_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "code": 99991663, "msg": FS_PUSH_UPSTREAM_SECRET })),
        )
            .into_response();
    }
    state.bot_info_calls.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::OK,
        Json(json!({
            "code": 0,
            "bot": { "open_id": state.bot_open_id }
        })),
    )
        .into_response()
}

async fn handle_fs_ws_endpoint(
    State(state): State<MockFsPushServer>,
    Json(body): Json<Value>,
) -> Response {
    let app_id = body
        .get("AppID")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let app_secret = body
        .get("AppSecret")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let valid = state
        .valid_secrets
        .lock()
        .unwrap()
        .iter()
        .any(|s| s == app_secret);
    if app_id != state.app_id || !valid {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "code": 10014, "msg": FS_PUSH_UPSTREAM_SECRET })),
        )
            .into_response();
    }
    state.ws_discover_calls.fetch_add(1, Ordering::SeqCst);
    let ws_port = state.ws_port.load(Ordering::SeqCst);
    (
        StatusCode::OK,
        Json(json!({
            "code": 0,
            "data": {
                "URL": format!("ws://127.0.0.1:{ws_port}/fixture?device_id=1&service_id=1"),
                "ClientConfig": {
                    "PingInterval": 60,
                    "ReconnectCount": 10,
                    "ReconnectInterval": 1,
                    "ReconnectNonce": 0
                }
            }
        })),
    )
        .into_response()
}

async fn spawn_mock_fs_push_server(
    state: MockFsPushServer,
) -> Result<(String, JoinHandle<()>, JoinHandle<()>)> {
    let ws_listener = TcpListener::bind("127.0.0.1:0").await?;
    let ws_port = ws_listener.local_addr()?.port() as usize;
    state.ws_port.store(ws_port, Ordering::SeqCst);
    let ws_state = state.clone();
    let ws_handle = tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            tokio::spawn(handle_fs_ws_client(stream, ws_state.clone()));
        }
    });

    let http_listener = TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = http_listener.local_addr()?;
    let app = Router::new()
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(handle_fs_tenant_token),
        )
        .route("/open-apis/bot/v3/info", get(handle_fs_bot_info))
        .route("/callback/ws/endpoint", post(handle_fs_ws_endpoint))
        .with_state(state);
    let http_handle = tokio::spawn(async move {
        let _ = axum::serve(http_listener, app).await;
    });
    Ok((format!("http://{http_addr}"), http_handle, ws_handle))
}

async fn resolve_fs_push_plugin() -> Result<(PathBuf, PathBuf)> {
    let raw = std::env::var_os("HOLON_TEST_FEISHU_PUSH_MCP_JS").ok_or_else(|| {
        anyhow::anyhow!(
            "HOLON_TEST_FEISHU_PUSH_MCP_JS is required (build pinned agentinbox plugin from \
             tests/mcp_event_plugin/fixtures/exclusive-push/plugin-pin.json; never skips silently)"
        )
    })?;
    let server_js = PathBuf::from(raw);
    ensure!(
        server_js.is_file(),
        "HOLON_TEST_FEISHU_PUSH_MCP_JS does not exist: {}",
        server_js.display()
    );
    let node_out = tokio::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .await
        .context("node is required when HOLON_TEST_FEISHU_PUSH_MCP_JS is set")?;
    ensure!(node_out.status.success(), "failed to locate node binary");
    let node_bin = PathBuf::from(String::from_utf8(node_out.stdout)?.trim());
    Ok((node_bin, server_js))
}

fn create_fs_rpc_recording_launcher(
    scratch: &Path,
    launcher_name: &str,
    node_bin: &Path,
    program_or_js: &Path,
    is_direct_bin: bool,
    rpc_log_path: &Path,
) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let proxy_js = scratch.join(format!("{launcher_name}.proxy.mjs"));
    let spawn_stmt = if is_direct_bin {
        format!(
            "spawn({}, [], {{ stdio: [\"pipe\", \"pipe\", \"inherit\"] }})",
            serde_json::to_string(&program_or_js.to_string_lossy())?
        )
    } else {
        format!(
            "spawn({}, [{}], {{ stdio: [\"pipe\", \"pipe\", \"inherit\"] }})",
            serde_json::to_string(&node_bin.to_string_lossy())?,
            serde_json::to_string(&program_or_js.to_string_lossy())?
        )
    };
    let proxy_code = format!(
        r#"import {{ spawn }} from "node:child_process";
import {{ appendFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";

const logPath = {log_path};
const child = {spawn_stmt};

const rlIn = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rlIn.on("line", (line) => {{
  try {{
    const msg = JSON.parse(line);
    if (typeof msg?.method === "string") {{
      appendFileSync(logPath, JSON.stringify({{ dir: "c2s", method: msg.method, pid: child.pid }}) + "\n");
    }}
  }} catch {{}}
  if (!child.stdin.destroyed) child.stdin.write(line + "\n");
}});
rlIn.on("close", () => {{ try {{ child.stdin.end(); }} catch {{}} }});
for (const sig of ["SIGTERM", "SIGINT"]) {{
  process.on(sig, () => {{ try {{ child.kill(sig); }} catch {{}} }});
}}

child.stdout.pipe(process.stdout);
child.on("exit", (code, signal) => {{
  if (signal) process.kill(process.pid, signal);
  process.exit(code ?? 0);
}});
"#,
        log_path = serde_json::to_string(&rpc_log_path.to_string_lossy())?,
        spawn_stmt = spawn_stmt,
    );
    std::fs::write(&proxy_js, proxy_code)?;
    let launcher = scratch.join(launcher_name);
    let script = format!(
        "#!/bin/sh\nexport NO_PROXY='127.0.0.1,localhost'\nexport no_proxy='127.0.0.1,localhost'\nexec '{}' '{}' \"$@\"\n",
        node_bin.display(),
        proxy_js.display()
    );
    std::fs::write(&launcher, script)?;
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))?;
    Ok(launcher)
}

fn read_fs_rpc_counts(rpc_log_path: &Path) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    let Ok(raw) = std::fs::read_to_string(rpc_log_path) else {
        return counts;
    };
    for line in raw.lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if let Some(m) = v.get("method").and_then(Value::as_str) {
                *counts.entry(m.to_owned()).or_insert(0) += 1;
            }
        }
    }
    counts
}

fn fs_push_stdio_connector(
    launcher: &Path,
    api_base: &str,
    credential_profile: &str,
    extra_env: &[(&str, &str)],
) -> ConnectorInstanceConfigFile {
    let mut env = BTreeMap::new();
    env.insert("FEISHU_APP_ID".to_owned(), "{{app_id}}".to_owned());
    env.insert("FEISHU_APP_SECRET".to_owned(), "{{app_secret}}".to_owned());
    env.insert("FEISHU_API_BASE".to_owned(), api_base.to_owned());
    env.insert("FEISHU_HEARTBEAT_MS".to_owned(), "500".to_owned());
    for &(k, v) in extra_env {
        env.insert(k.to_owned(), v.to_owned());
    }
    serde_json::from_value(json!({
        "transport": "stdio",
        "program": launcher.to_string_lossy(),
        "args": [],
        "description": "Built agentinbox-feishu-mcp Push connector",
        "credential_profile": credential_profile,
        "env": env,
        "enabled": true,
        "min_poll_interval_ms": 25
    }))
    .expect("valid feishu push connector")
}

fn grant_fs_delivery(
    agent: &str,
    connector: &str,
    allowed_delivery: &[&str],
) -> ConnectorBindingConfigFile {
    let modes: Vec<String> = allowed_delivery.iter().map(|s| (*s).to_owned()).collect();
    ConnectorBindingConfigFile {
        agent_id: agent.to_owned(),
        connector_id: connector.to_owned(),
        events: vec![
            McpEventBindingConfigFile {
                event_name: "feishu.chat.messages".to_owned(),
                allowed_arguments: BTreeMap::new(),
                allowed_delivery: modes.clone(),
            },
            McpEventBindingConfigFile {
                event_name: "feishu.mentions".to_owned(),
                allowed_arguments: BTreeMap::new(),
                allowed_delivery: modes,
            },
        ],
        tools: vec![],
    }
}

async fn build_fs_push_host(
    home: &Path,
    connectors: ConnectorConfigFile,
    credentials: &[(&str, &str, &str)],
    inbox_cfg: Option<InboxConfig>,
) -> Result<RuntimeHost> {
    let mut config_file = HolonConfigFile::default();
    config_file.model.default = Some("openai/gpt-5.4".to_owned());
    config_file.connectors = connectors;
    save_persisted_config_at(&persisted_config_path(home), &config_file)?;

    let mut store = CredentialStoreFile::default();
    for &(profile_id, app_id, app_secret) in credentials {
        let mut fields = BTreeMap::new();
        fields.insert("app_id".to_owned(), app_id.to_owned());
        fields.insert("app_secret".to_owned(), app_secret.to_owned());
        store.profiles.insert(
            profile_id.to_owned(),
            CredentialProfileFile {
                kind: CredentialKind::ApiKey,
                fields,
                ..Default::default()
            },
        );
    }
    save_credential_store_at(&credential_store_path(home), &store)?;

    let mut app_cfg = holon::config::AppConfig::load_with_home(Some(home.to_path_buf()))?;
    app_cfg.user_home_dir = None;
    app_cfg.default_model =
        holon::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6")?;
    app_cfg.providers =
        holon::config::provider_registry_for_tests(None, Some("dummy"), home.join(".codex"));
    let host = RuntimeHost::new(app_cfg)?;
    if let Some(icfg) = inbox_cfg {
        host.mount_inbox_with_config(icfg).await?;
    } else {
        host.mount_inbox().await?;
    }
    let _ = host.create_named_agent("default", None).await;
    host.mcp_server_host().set_tuning(ServerHostTuning {
        stream_queue_capacity: 32,
        initial_restart_backoff: Duration::from_millis(30),
        max_restart_backoff: Duration::from_millis(120),
        idle_release_delay: Duration::ZERO,
        auth_recheck_interval: Duration::from_millis(50),
        stop_confirm_timeout: Duration::from_secs(3),
        ..ServerHostTuning::default()
    });
    Ok(host)
}

async fn fs_read_event_ids(host: &RuntimeHost, agent: &str) -> Result<Vec<String>> {
    let owner = agent.to_owned();
    host.with_inbox(move |store| {
        let page = store.read_entries(
            &owner,
            ReadQuery {
                include_acked: true,
                limit: Some(200),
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

async fn fs_wait_for<F, Fut>(label: &str, timeout: Duration, mut cond: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    tokio::time::timeout(timeout, async {
        loop {
            if cond().await? {
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for: {label}"))?
}

fn assert_fs_no_secret_leaked(haystack: &str, label: &str) {
    assert!(
        !haystack.contains(FS_PUSH_APP_A_SECRET),
        "{label} leaked app A secret"
    );
    assert!(
        !haystack.contains(FS_PUSH_APP_A_ROTATED_SECRET),
        "{label} leaked rotated app A secret"
    );
    assert!(
        !haystack.contains(FS_PUSH_APP_A_TOKEN),
        "{label} leaked app A token"
    );
    assert!(
        !haystack.contains(FS_PUSH_APP_B_SECRET),
        "{label} leaked app B secret"
    );
    assert!(
        !haystack.contains(FS_PUSH_UPSTREAM_SECRET),
        "{label} leaked upstream secret"
    );
}

struct FsSlowHook {
    stall_binding: Mutex<Option<String>>,
    stall_delay: Duration,
}

#[async_trait]
impl StreamDeliveryHook for FsSlowHook {
    async fn before_commit(&self, binding_id: &str, _item: &EventItem) -> StreamHookDecision {
        let stall = self
            .stall_binding
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|b| b == binding_id);
        if stall {
            tokio::time::sleep(self.stall_delay).await;
        }
        StreamHookDecision::Proceed
    }
}

struct FsToggleGapFailHook {
    fail: AtomicBool,
    attempts_by_binding: Mutex<HashMap<String, usize>>,
}

impl FsToggleGapFailHook {
    fn attempts_for(&self, binding_id: &str) -> usize {
        self.attempts_by_binding
            .lock()
            .unwrap()
            .get(binding_id)
            .copied()
            .unwrap_or(0)
    }
}

#[async_trait]
impl GapPersistHook for FsToggleGapFailHook {
    async fn before_persist_gap(
        &self,
        binding_id: &str,
        _reason: &str,
    ) -> Result<(), &'static str> {
        *self
            .attempts_by_binding
            .lock()
            .unwrap()
            .entry(binding_id.to_owned())
            .or_insert(0) += 1;
        if self.fail.load(Ordering::SeqCst) {
            Err("injected feishu gap persistence failure")
        } else {
            Ok(())
        }
    }
}

/// Directly probe a candidate Feishu MCP stdio plugin from the test harness
/// (tracked strictly separately from Holon host RPC logs) to verify that legacy
/// `events/resolve` and `events/collect` are NOT registered (`-32601`).
async fn probe_fs_candidate_removed_methods(
    node_bin: &Path,
    server_js: &Path,
    env_vars: &[(&str, &str)],
) -> Result<BTreeMap<String, usize>> {
    let mut cmd = tokio::process::Command::new(node_bin);
    cmd.arg(server_js)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    for (k, v) in env_vars {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .context("spawn candidate feishu plugin for probe")?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout).lines();

    let mut probe_counts = BTreeMap::new();
    let probes = [
        (
            1u64,
            "server/discover",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {} }),
            false,
        ),
        (
            2u64,
            "events/resolve",
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "events/resolve",
                "params": { "schemaVersion": 1, "name": "feishu.mentions", "arguments": {} }
            }),
            true,
        ),
        (
            3u64,
            "events/collect",
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "events/collect",
                "params": { "schemaVersion": 1, "streamId": "live_events", "intakeArguments": {} }
            }),
            true,
        ),
    ];

    for (expected_id, method, payload, expect_not_found) in probes {
        *probe_counts.entry(method.to_owned()).or_insert(0) += 1;
        stdin.write_all(payload.to_string().as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        let line = tokio::time::timeout(Duration::from_secs(5), reader.next_line())
            .await
            .context("timed out waiting for candidate feishu probe response")??
            .context("candidate feishu plugin closed stdout during probe")?;
        let resp: Value = serde_json::from_str(&line)?;
        ensure!(
            resp.get("id").and_then(Value::as_u64) == Some(expected_id),
            "unexpected probe response id for {method}: {resp}"
        );
        if expect_not_found {
            let code = resp
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64);
            ensure!(
                code == Some(-32601),
                "candidate feishu plugin must return -32601 for removed method {method}, got: {resp}"
            );
        } else {
            ensure!(
                resp.get("result").is_some(),
                "candidate feishu plugin must answer {method}: {resp}"
            );
        }
    }
    let _ = child.kill().await;
    Ok(probe_counts)
}

#[tokio::test]
async fn feishu_push_default_admission_identity_fail_closed_and_active_probe() -> Result<()> {
    let (node_bin, server_js) = resolve_fs_push_plugin().await?;
    let tmp = tempfile::tempdir()?;
    let rpc_log = tmp.path().join("rpc.jsonl");
    let launcher = create_fs_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-feishu-mcp",
        &node_bin,
        &server_js,
        false,
        &rpc_log,
    )?;
    let renamed = create_fs_rpc_recording_launcher(
        tmp.path(),
        "custom-renamed-feishu",
        &node_bin,
        &server_js,
        false,
        &rpc_log,
    )?;

    let mock = MockFsPushServer::new(
        FS_PUSH_APP_A_ID,
        FS_PUSH_APP_A_SECRET,
        FS_PUSH_APP_A_TOKEN,
        FS_PUSH_APP_A_BOT_OPEN_ID,
    );
    let (api_base, http_task, ws_task) = spawn_mock_fs_push_server(mock.clone()).await?;

    let mut instances = BTreeMap::new();
    instances.insert(
        "fs-main".to_owned(),
        fs_push_stdio_connector(&launcher, &api_base, "cred-fs-a", &[]),
    );
    instances.insert(
        "fs-renamed".to_owned(),
        fs_push_stdio_connector(&renamed, &api_base, "cred-fs-a", &[]),
    );
    instances.insert(
        "fs-bad-secret".to_owned(),
        fs_push_stdio_connector(&launcher, &api_base, "cred-fs-bad", &[]),
    );
    let mut tenant_only_conn = fs_push_stdio_connector(&launcher, &api_base, "cred-fs-a", &[]);
    tenant_only_conn.env.insert(
        "FEISHU_TENANT_ACCESS_TOKEN".to_owned(),
        FS_PUSH_APP_A_TOKEN.to_owned(),
    );
    instances.insert("fs-tenant-only".to_owned(), tenant_only_conn);

    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![
            grant_fs_delivery("default", "fs-main", &["push", "poll"]),
            grant_fs_delivery("default", "fs-renamed", &["push"]),
            grant_fs_delivery("default", "fs-bad-secret", &["push"]),
            grant_fs_delivery("default", "fs-tenant-only", &["push"]),
            grant_fs_delivery("poll-only-agent", "fs-main", &["poll"]),
        ],
    };

    let host = build_fs_push_host(
        tmp.path(),
        connectors,
        &[
            ("cred-fs-a", FS_PUSH_APP_A_ID, FS_PUSH_APP_A_SECRET),
            ("cred-fs-bad", FS_PUSH_APP_A_ID, "wrong-secret-do-not-leak"),
        ],
        None,
    )
    .await?;

    // 1. Renamed/unknown binary must never be admitted onto exclusive Push migration.
    let err_renamed_mig = host
        .mcp_migrate_exclusive_connector_to_push("fs-renamed")
        .await
        .unwrap_err();
    assert!(matches!(err_renamed_mig, McpHostError::InvalidArguments(_)));
    assert_eq!(mock.ws_discover_count(), 0);
    assert_eq!(mock.total_ws_connections(), 0);

    // 2. Under formal candidate default admission:
    // Bad app_secret -> rejected before WS or stream open, zero secret leak!
    let err_bad = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "feishu.mentions".to_owned(),
                connector_id: Some("fs-bad-secret".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err_bad, McpHostError::GrantDenied(_)));
    assert!(!err_bad.to_string().contains("wrong-secret-do-not-leak"));
    assert_fs_no_secret_leaked(&err_bad.to_string(), "feishu bad secret error");

    // Tenant token only -> rejected!
    let err_tenant = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "feishu.mentions".to_owned(),
                connector_id: Some("fs-tenant-only".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err_tenant, McpHostError::GrantDenied(_)));
    assert_fs_no_secret_leaked(&err_tenant.to_string(), "feishu tenant-only error");

    // Explicit poll delivery request against an exclusive push source -> rejected!
    let err_poll_only = host
        .mcp_add_subscription(
            "poll-only-agent",
            McpSubscriptionAddRequest {
                event_name: "feishu.mentions".to_owned(),
                connector_id: Some("fs-main".to_owned()),
                delivery: Some(McpDeliveryPreference::Poll),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_poll_only,
        McpHostError::UnsupportedCapability(_)
    ));
    // Agent without connector access -> rejected before RPC or WS open!
    let err_no_access = host
        .mcp_add_subscription(
            "no-access-agent",
            McpSubscriptionAddRequest {
                event_name: "feishu.mentions".to_owned(),
                connector_id: Some("fs-main".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err_no_access, McpHostError::SourceUnavailable(_)));
    assert_eq!(mock.ws_discover_count(), 0);
    assert_eq!(mock.total_ws_connections(), 0);

    // Normal startup under default admission succeeds and delivers a real event!
    let sub_live = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "feishu.mentions".to_owned(),
                connector_id: Some("fs-main".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_default_5620" }))?,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(sub_live.delivery_mode, "push");
    fs_wait_for(
        "live Feishu Push active under default admission",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let mock = mock.clone();
            let bid = sub_live.binding_id.clone();
            async move {
                Ok(host.mcp_subscription_status("default", &bid).await?.status
                    == BindingStatus::Active
                    && mock.active_ws_count() == 1)
            }
        },
    )
    .await?;
    mock.push_event(
        "default-5620",
        &fs_message_envelope(
            "ev_default_5620",
            "om_default_5620",
            "oc_default_5620",
            "group",
            "hello @bot",
            &[FS_PUSH_APP_A_BOT_OPEN_ID],
        ),
    );
    fs_wait_for(
        "default admission delivers real Feishu mention",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(fs_read_event_ids(&host, "default").await?.len() == 1) }
        },
    )
    .await?;

    // Explicit admission revocation stops active Push stream and blocks new subscriptions.
    host.mcp_try_set_exclusive_push_admission(ExclusivePushAdmissionPolicy::deny_all())?;
    fs_wait_for(
        "revoking admission stops active Feishu Push stream",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = sub_live.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                Ok(s.status == BindingStatus::Degraded
                    && s.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("admission is disabled"))
                    && host
                        .mcp_exclusive_coordinator_snapshot()
                        .iter()
                        .all(|c| c.state == "vacant"))
            }
        },
    )
    .await?;

    let host_rpcs = read_fs_rpc_counts(&rpc_log);
    assert_eq!(host_rpcs.get("events/resolve").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/collect").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/poll").copied().unwrap_or(0), 0);
    assert!(host_rpcs.get("events/stream").copied().unwrap_or(0) >= 1);

    let probe_rpcs = probe_fs_candidate_removed_methods(
        &node_bin,
        &server_js,
        &[
            ("FEISHU_APP_ID", FS_PUSH_APP_A_ID),
            ("FEISHU_APP_SECRET", FS_PUSH_APP_A_SECRET),
            ("FEISHU_API_BASE", &api_base),
        ],
    )
    .await?;
    eprintln!(
        "[5620-evidence:feishu-default] host_rpcs={host_rpcs:?} test_probe_rpcs={probe_rpcs:?} delivered=1"
    );

    host.shutdown_mcp_host().await;
    http_task.abort();
    ws_task.abort();
    Ok(())
}

#[tokio::test]
async fn feishu_push_ten_streams_two_bots_cross_filtering_cancel_slow_commit_fail_alias_and_release(
) -> Result<()> {
    let (node_bin, server_js) = resolve_fs_push_plugin().await?;
    let tmp = tempfile::tempdir()?;
    let rpc_log_a = tmp.path().join("rpc-fs-a.jsonl");
    let rpc_log_b = tmp.path().join("rpc-fs-b.jsonl");
    let launcher_a = create_fs_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-feishu-mcp",
        &node_bin,
        &server_js,
        false,
        &rpc_log_a,
    )?;
    let bot_b_dir = tmp.path().join("bot-b");
    std::fs::create_dir_all(&bot_b_dir)?;
    let launcher_b = create_fs_rpc_recording_launcher(
        &bot_b_dir,
        "agentinbox-feishu-mcp",
        &node_bin,
        &server_js,
        false,
        &rpc_log_b,
    )?;

    let mock_a = MockFsPushServer::new(
        FS_PUSH_APP_A_ID,
        FS_PUSH_APP_A_SECRET,
        FS_PUSH_APP_A_TOKEN,
        FS_PUSH_APP_A_BOT_OPEN_ID,
    );
    let mock_b = MockFsPushServer::new(
        FS_PUSH_APP_B_ID,
        FS_PUSH_APP_B_SECRET,
        FS_PUSH_APP_B_TOKEN,
        FS_PUSH_APP_B_BOT_OPEN_ID,
    );
    let (api_a, http_a, ws_a) = spawn_mock_fs_push_server(mock_a.clone()).await?;
    let (api_b, http_b, ws_b) = spawn_mock_fs_push_server(mock_b.clone()).await?;

    let mut instances = BTreeMap::new();
    instances.insert(
        "fs-bot-a".to_owned(),
        fs_push_stdio_connector(
            &launcher_a,
            &api_a,
            "cred-fs-a",
            &[("FEISHU_STREAM_QUEUE_CAPACITY", "4")],
        ),
    );
    instances.insert(
        "fs-bot-a-alias".to_owned(),
        fs_push_stdio_connector(&launcher_a, &api_a, "cred-fs-a", &[]),
    );
    instances.insert(
        "fs-bot-b".to_owned(),
        fs_push_stdio_connector(&launcher_b, &api_b, "cred-fs-b", &[]),
    );

    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![
            grant_fs_delivery("*", "fs-bot-a", &["push"]),
            grant_fs_delivery("alias-agent", "fs-bot-a-alias", &["push"]),
            grant_fs_delivery("bot-b-agent", "fs-bot-b", &["push"]),
        ],
    };

    let mut inbox_cfg = InboxConfig::default();
    inbox_cfg.max_unread_count = 2;

    let host = build_fs_push_host(
        tmp.path(),
        connectors,
        &[
            ("cred-fs-a", FS_PUSH_APP_A_ID, FS_PUSH_APP_A_SECRET),
            ("cred-fs-b", FS_PUSH_APP_B_ID, FS_PUSH_APP_B_SECRET),
        ],
        Some(inbox_cfg),
    )
    .await?;
    host.mcp_set_exclusive_push_admission(ExclusivePushAdmissionPolicy {
        allow_telegram: false,
        allow_feishu: true,
    });

    let slow_hook = Arc::new(FsSlowHook {
        stall_binding: Mutex::new(None),
        stall_delay: Duration::from_millis(250),
    });
    let mut tuning = host.mcp_server_host().tuning();
    tuning.stream_queue_capacity = 2;
    tuning.delivery_hook = Some(slow_hook.clone());
    host.mcp_server_host().set_tuning(tuning);

    // 1. Concurrent 10 subscriptions on Bot A (并发首订):
    //    0..=6: feishu.chat.messages on oc_chat_0..oc_chat_6
    //    7: feishu.chat.messages on chatIds [oc_chat_0, oc_chat_1]
    //    8: feishu.mentions (default bot open_id)
    //    9: feishu.chat.messages on oc_slow (for slow-consumer isolation!)
    let mut futs = Vec::new();
    for i in 0..10usize {
        let host = host.clone();
        futs.push(async move {
            let agent = format!("fs-agent-{i}");
            let (event_name, args): (&str, Map<String, Value>) = match i {
                0..=6 => (
                    "feishu.chat.messages",
                    serde_json::from_value(json!({ "chatId": format!("oc_chat_{i}") })).unwrap(),
                ),
                7 => (
                    "feishu.chat.messages",
                    serde_json::from_value(json!({ "chatIds": ["oc_chat_0", "oc_chat_1"] }))
                        .unwrap(),
                ),
                8 => ("feishu.mentions", Map::new()),
                _ => (
                    "feishu.chat.messages",
                    serde_json::from_value(json!({ "chatId": "oc_slow" })).unwrap(),
                ),
            };
            host.mcp_add_subscription(
                &agent,
                McpSubscriptionAddRequest {
                    event_name: event_name.to_owned(),
                    connector_id: Some("fs-bot-a".to_owned()),
                    arguments: args,
                    delivery: Some(McpDeliveryPreference::Stream),
                    ..Default::default()
                },
            )
            .await
        });
    }
    let added: Vec<_> = futures_util::future::try_join_all(futs).await?;
    assert_eq!(added.len(), 10);

    // #5921: scale the shared-WS binding-activation budget linearly with the
    // number of concurrent stream subscriptions instead of a fixed 15s. Each
    // fs_wait_for poll round issues one mcp_subscription_status RPC per
    // binding, and full-tier CI runs (all shards on loaded runners) inflate
    // those round trips: ten bindings missed the fixed 15s budget once
    // (CI run 51804902153). 10s base + 2s per stream => 30s for ten streams.
    let stream_count = added.len();
    let activation_budget = Duration::from_secs(10) + Duration::from_secs(2) * stream_count as u32;
    let activation_wait = fs_wait_for(
        "all 10 Feishu bindings active on 1 WS",
        activation_budget,
        || {
            let host = host.clone();
            let mock_a = mock_a.clone();
            let ids: Vec<(String, String)> = added
                .iter()
                .enumerate()
                .map(|(i, r)| (format!("fs-agent-{i}"), r.binding_id.clone()))
                .collect();
            async move {
                if mock_a.active_ws_count() != 1 {
                    return Ok(false);
                }
                for (agent, bid) in &ids {
                    if host.mcp_subscription_status(agent, bid).await?.status
                        != BindingStatus::Active
                    {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        },
    )
    .await;
    if let Err(wait_err) = activation_wait {
        // Best-effort recheck once the budget expired: distinguish zero vs
        // partial activation and name the bindings that are not Active yet.
        let mut active = 0usize;
        let mut not_active = Vec::new();
        for (i, r) in added.iter().enumerate() {
            let agent = format!("fs-agent-{i}");
            match host.mcp_subscription_status(&agent, &r.binding_id).await {
                Ok(summary) if summary.status == BindingStatus::Active => active += 1,
                Ok(summary) => not_active.push(format!(
                    "fs-agent-{i}/{}={:?}",
                    r.binding_id, summary.status
                )),
                Err(err) => not_active.push(format!(
                    "fs-agent-{i}/{}=status query failed: {err}",
                    r.binding_id
                )),
            }
        }
        anyhow::bail!(
            "{wait_err} (recheck: ws_count={}, active={active}/{stream_count}, not active: {not_active:?})",
            mock_a.active_ws_count()
        );
    }

    let snap = host.mcp_server_host().snapshot();
    assert_eq!(snap.active_instances.len(), 1);
    assert_eq!(snap.active_instances[0].ref_count, 10);
    assert_eq!(mock_a.ws_discover_count(), 1);
    assert_eq!(mock_a.total_ws_connections(), 1);
    assert_eq!(mock_a.max_concurrent_ws(), 1);

    // 2. Alias hijacking (别名抢占): second alias for same Feishu app REFUSED!
    let alias_err = host
        .mcp_add_subscription(
            "alias-agent",
            McpSubscriptionAddRequest {
                event_name: "feishu.mentions".to_owned(),
                connector_id: Some("fs-bot-a-alias".to_owned()),
                delivery: Some(McpDeliveryPreference::Stream),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(alias_err, McpHostError::SourceConflict(_)));
    assert_eq!(mock_a.total_ws_connections(), 1);

    // 3. Cross-filtering + dedup (send identical event_id twice!).
    let ev1 = fs_message_envelope(
        "ev_fs_1",
        "om_fs_1",
        "oc_chat_0",
        "group",
        "@bot hello chat 0",
        &[FS_PUSH_APP_A_BOT_OPEN_ID],
    );
    mock_a.push_event("frame-1", &ev1);
    mock_a.push_event("frame-1-dup", &ev1);

    fs_wait_for(
        "ev_fs_1 delivered to agent-0, agent-7, agent-8 once each",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move {
                Ok(fs_read_event_ids(&host, "fs-agent-0").await?.len() == 1
                    && fs_read_event_ids(&host, "fs-agent-7").await?.len() == 1
                    && fs_read_event_ids(&host, "fs-agent-8").await?.len() == 1)
            }
        },
    )
    .await?;
    assert!(fs_read_event_ids(&host, "fs-agent-1").await?.is_empty());

    // 4. Independent commit failure: fill agent-0 to cap=2; 3rd event hits backpressure on agent-0
    //    while agent-7 STILL commits cleanly!
    mock_a.push_event(
        "frame-2",
        &fs_message_envelope("ev_fs_2", "om_fs_2", "oc_chat_0", "group", "second", &[]),
    );
    fs_wait_for("agent-0 hits cap=2", Duration::from_secs(10), || {
        let host = host.clone();
        async move { Ok(fs_read_event_ids(&host, "fs-agent-0").await?.len() == 2) }
    })
    .await?;
    mock_a.push_event(
        "frame-3",
        &fs_message_envelope(
            "ev_fs_3",
            "om_fs_3",
            "oc_chat_0",
            "group",
            "overflow a0",
            &[],
        ),
    );
    mock_a.push_event(
        "frame-4",
        &fs_message_envelope(
            "ev_fs_4",
            "om_fs_4",
            "oc_chat_1",
            "group",
            "agent-1 ok",
            &[],
        ),
    );
    fs_wait_for(
        "agent-1 commits despite agent-0 backpressure",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(fs_read_event_ids(&host, "fs-agent-1").await?.len() == 1) }
        },
    )
    .await?;
    assert_eq!(fs_read_event_ids(&host, "fs-agent-0").await?.len(), 2);

    // 5. Independent cancel: remove agent-2 -> 9 streams keep sharing the 1 WS!
    host.mcp_remove_subscription("fs-agent-2", &added[2].binding_id)
        .await?;
    fs_wait_for(
        "ref_count drops to 9 on same WS",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move {
                let s = host.mcp_server_host().snapshot();
                Ok(s.active_instances.len() == 1 && s.active_instances[0].ref_count == 9)
            }
        },
    )
    .await?;
    mock_a.push_event(
        "frame-5",
        &fs_message_envelope(
            "ev_fs_5",
            "om_fs_5",
            "oc_chat_3",
            "group",
            "after cancel",
            &[],
        ),
    );
    fs_wait_for(
        "agent-3 receives after peer cancel",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(fs_read_event_ids(&host, "fs-agent-3").await?.len() == 1) }
        },
    )
    .await?;

    // 6. Slow consumer isolation: stall agent-9 while agent-4 keeps receiving on same WS!
    *slow_hook.stall_binding.lock().unwrap() = Some(added[9].binding_id.clone());
    for seq in 0..10u64 {
        mock_a.push_event(
            &format!("slow-{seq}"),
            &fs_message_envelope(
                &format!("ev_slow_{seq}"),
                &format!("om_slow_{seq}"),
                "oc_slow",
                "group",
                "slow burst",
                &[],
            ),
        );
    }
    mock_a.push_event(
        "fast-sibling",
        &fs_message_envelope(
            "ev_fast_sib",
            "om_fast_sib",
            "oc_chat_4",
            "group",
            "fast ok",
            &[],
        ),
    );
    fs_wait_for(
        "fast sibling agent-4 receives on same WS",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(fs_read_event_ids(&host, "fs-agent-4").await?.len() == 1) }
        },
    )
    .await?;
    let fast_status = host
        .mcp_subscription_status("fs-agent-4", &added[4].binding_id)
        .await?;
    assert_eq!(fast_status.status, BindingStatus::Active);
    assert!(!fast_status.gap_detected);
    assert!(
        fs_read_event_ids(&host, "fs-agent-9").await?.len() < 10,
        "stalled slow consumer must remain isolated during burst"
    );
    assert_eq!(mock_a.active_ws_count(), 1);
    assert_eq!(mock_a.max_concurrent_ws(), 1);
    fs_wait_for(
        "slow consumer fs-agent-9 overflows and reopens its own stream in isolation",
        Duration::from_secs(10),
        || {
            let log = rpc_log_a.clone();
            async move {
                Ok(read_fs_rpc_counts(&log)
                    .get("events/stream")
                    .copied()
                    .unwrap_or(0)
                    > 10)
            }
        },
    )
    .await?;
    *slow_hook.stall_binding.lock().unwrap() = None;
    let mut normal_tuning = host.mcp_server_host().tuning();
    normal_tuning.stream_queue_capacity = 32;
    host.mcp_server_host().set_tuning(normal_tuning);
    tokio::time::sleep(Duration::from_millis(300)).await;
    fs_wait_for(
        "fs-agent-9 settles to Active or Degraded(gap_detected) after unstall",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = added[9].binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("fs-agent-9", &bid).await?;
                Ok(s.status == BindingStatus::Active
                    || (s.status == BindingStatus::Degraded && s.gap_detected))
            }
        },
    )
    .await?;
    if host
        .mcp_subscription_status("fs-agent-9", &added[9].binding_id)
        .await?
        .status
        == BindingStatus::Degraded
    {
        host.mcp_reestablish_subscription_baseline("fs-agent-9", &added[9].binding_id)
            .await?;
        fs_wait_for(
            "fs-agent-9 active after explicit baseline reset",
            Duration::from_secs(10),
            || {
                let host = host.clone();
                let bid = added[9].binding_id.clone();
                async move {
                    Ok(host
                        .mcp_subscription_status("fs-agent-9", &bid)
                        .await?
                        .status
                        == BindingStatus::Active)
                }
            },
        )
        .await?;
    }
    mock_a.push_event(
        "post-unstall",
        &fs_message_envelope(
            "ev_slow_post_unstall",
            "om_slow_post_unstall",
            "oc_slow",
            "group",
            "post unstall ok",
            &[],
        ),
    );
    fs_wait_for(
        "unstalled agent-9 recovers events",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(!fs_read_event_ids(&host, "fs-agent-9").await?.is_empty()) }
        },
    )
    .await?;

    // 7. Two Bots isolation: Bot B opens its own independent WS and receives identical event_id!
    let sub_b = host
        .mcp_add_subscription(
            "bot-b-agent",
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".to_owned(),
                connector_id: Some("fs-bot-b".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_chat_0" }))?,
                delivery: Some(McpDeliveryPreference::Stream),
                ..Default::default()
            },
        )
        .await?;
    fs_wait_for("Bot B active with own WS", Duration::from_secs(10), || {
        let host = host.clone();
        let mock_b = mock_b.clone();
        let bid = sub_b.binding_id.clone();
        async move {
            Ok(mock_b.active_ws_count() == 1
                && host
                    .mcp_subscription_status("bot-b-agent", &bid)
                    .await?
                    .status
                    == BindingStatus::Active)
        }
    })
    .await?;
    assert_eq!(host.mcp_server_host().snapshot().active_instances.len(), 2);
    mock_b.push_event(
        "frame-b-1",
        &fs_message_envelope(
            "ev_fs_1",
            "om_fs_1",
            "oc_chat_0",
            "group",
            "bot b same id",
            &[],
        ),
    );
    fs_wait_for(
        "Bot B receives identical event_id independently",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(fs_read_event_ids(&host, "bot-b-agent").await?.len() == 1) }
        },
    )
    .await?;

    // 8. Last stream exits -> releases WS, instance, and exclusive lease!
    for (i, r) in added.iter().enumerate() {
        if i == 2 {
            continue;
        }
        host.mcp_remove_subscription(&format!("fs-agent-{i}"), &r.binding_id)
            .await?;
    }
    host.mcp_remove_subscription("bot-b-agent", &sub_b.binding_id)
        .await?;
    fs_wait_for(
        "all Feishu WS, instances, and leases released",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let mock_a = mock_a.clone();
            let mock_b = mock_b.clone();
            async move {
                Ok(mock_a.active_ws_count() == 0
                    && mock_b.active_ws_count() == 0
                    && host
                        .mcp_server_host()
                        .snapshot()
                        .active_instances
                        .is_empty()
                    && host
                        .mcp_exclusive_coordinator_snapshot()
                        .iter()
                        .all(|c| c.state == "vacant"))
            }
        },
    )
    .await?;

    let rpcs_a = read_fs_rpc_counts(&rpc_log_a);
    let rpcs_b = read_fs_rpc_counts(&rpc_log_b);
    assert_eq!(rpcs_a.get("events/resolve").copied().unwrap_or(0), 0);
    assert_eq!(rpcs_a.get("events/collect").copied().unwrap_or(0), 0);
    assert_eq!(rpcs_a.get("events/poll").copied().unwrap_or(0), 0);
    assert!(
        rpcs_a.get("events/stream").copied().unwrap_or(0) > 10,
        "slow-consumer overflow must reopen only the stalled stream while sharing 1 WS: {rpcs_a:?}"
    );
    assert_eq!(mock_a.total_ws_connections(), 1);
    assert_eq!(mock_b.total_ws_connections(), 1);

    eprintln!(
        "[5620-evidence:feishu-multiplex] bot_a_rpcs={rpcs_a:?} bot_b_rpcs={rpcs_b:?} \
         bot_a_ws={} bot_b_ws={} bot_a_max_ws={} bot_a_bot_info={}",
        mock_a.total_ws_connections(),
        mock_b.total_ws_connections(),
        mock_a.max_concurrent_ws(),
        mock_a.bot_info_count(),
    );

    host.shutdown_mcp_host().await;
    http_a.abort();
    ws_a.abort();
    http_b.abort();
    ws_b.abort();
    Ok(())
}

#[tokio::test]
async fn feishu_push_live_only_in_window_ws_disconnect_gap_fail_invalid_cursor_and_rotation(
) -> Result<()> {
    let (node_bin, server_js) = resolve_fs_push_plugin().await?;
    let tmp = tempfile::tempdir()?;
    let rpc_log = tmp.path().join("rpc-fs-rec.jsonl");
    let launcher = create_fs_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-feishu-mcp",
        &node_bin,
        &server_js,
        false,
        &rpc_log,
    )?;

    let mock = MockFsPushServer::new(
        FS_PUSH_APP_A_ID,
        FS_PUSH_APP_A_SECRET,
        FS_PUSH_APP_A_TOKEN,
        FS_PUSH_APP_A_BOT_OPEN_ID,
    );
    mock.set_valid_secrets(vec![
        FS_PUSH_APP_A_SECRET.to_owned(),
        FS_PUSH_APP_A_ROTATED_SECRET.to_owned(),
    ]);
    let (api_base, http_task, ws_task) = spawn_mock_fs_push_server(mock.clone()).await?;

    let mut instances = BTreeMap::new();
    instances.insert(
        "fs-rec".to_owned(),
        fs_push_stdio_connector(&launcher, &api_base, "cred-fs-a", &[]),
    );
    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![grant_fs_delivery("*", "fs-rec", &["push"])],
    };
    let host = build_fs_push_host(
        tmp.path(),
        connectors,
        &[("cred-fs-a", FS_PUSH_APP_A_ID, FS_PUSH_APP_A_SECRET)],
        None,
    )
    .await?;
    host.mcp_set_exclusive_push_admission(ExclusivePushAdmissionPolicy {
        allow_telegram: false,
        allow_feishu: true,
    });

    let gap_hook = Arc::new(FsToggleGapFailHook {
        fail: AtomicBool::new(false),
        attempts_by_binding: Mutex::new(HashMap::new()),
    });
    let mut tuning = host.mcp_server_host().tuning();
    tuning.gap_persist_hook = Some(gap_hook.clone());
    host.mcp_server_host().set_tuning(tuning);

    let sub1 = host
        .mcp_add_subscription(
            "fs-rec-1",
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".to_owned(),
                connector_id: Some("fs-rec".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_r1" }))?,
                delivery: Some(McpDeliveryPreference::Stream),
                ..Default::default()
            },
        )
        .await?;
    let sub2 = host
        .mcp_add_subscription(
            "fs-rec-2",
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".to_owned(),
                connector_id: Some("fs-rec".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_r2" }))?,
                delivery: Some(McpDeliveryPreference::Stream),
                ..Default::default()
            },
        )
        .await?;
    fs_wait_for(
        "fs-rec-1 and fs-rec-2 active",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let mock = mock.clone();
            let b1 = sub1.binding_id.clone();
            let b2 = sub2.binding_id.clone();
            async move {
                Ok(mock.active_ws_count() == 1
                    && host.mcp_subscription_status("fs-rec-1", &b1).await?.status
                        == BindingStatus::Active
                    && host.mcp_subscription_status("fs-rec-2", &b2).await?.status
                        == BindingStatus::Active)
            }
        },
    )
    .await?;

    // 1. Same-epoch in-window replay: deliver ev_1, pause sub1 while sub2 keeps WS alive,
    //    push ev_2 & ev_3, resume sub1 -> replays ev_2 & ev_3 with gap_detected=false!
    mock.push_event(
        "f1",
        &fs_message_envelope("ev_r_1", "om_r_1", "oc_r1", "group", "one", &[]),
    );
    fs_wait_for("sub1 commits ev_r_1", Duration::from_secs(10), || {
        let host = host.clone();
        async move { Ok(fs_read_event_ids(&host, "fs-rec-1").await?.len() == 1) }
    })
    .await?;

    host.mcp_pause_subscription("fs-rec-1", &sub1.binding_id)
        .await?;
    mock.push_event(
        "f2",
        &fs_message_envelope("ev_r_2", "om_r_2", "oc_r1", "group", "two", &[]),
    );
    mock.push_event(
        "f3",
        &fs_message_envelope("ev_r_3", "om_r_3", "oc_r1", "group", "three", &[]),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    host.mcp_resume_subscription("fs-rec-1", &sub1.binding_id)
        .await?;
    fs_wait_for(
        "sub1 catches up ev_r_2 and ev_r_3 in-window",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(fs_read_event_ids(&host, "fs-rec-1").await?.len() == 3) }
        },
    )
    .await?;
    assert!(
        !host
            .mcp_subscription_status("fs-rec-1", &sub1.binding_id)
            .await?
            .gap_detected
    );

    // 2. Live_only WS disconnect + gap persistence failure blocks fresh baseline!
    let cp_before_drop = host
        .mcp_subscription_status("fs-rec-1", &sub1.binding_id)
        .await?
        .remote_checkpoint
        .clone();
    gap_hook.fail.store(true, Ordering::SeqCst);
    mock.drop_all_ws();
    fs_wait_for(
        "sub1 gap persist attempted on WS disconnect CURSOR_EXPIRED",
        Duration::from_secs(15),
        || {
            let gap_hook = gap_hook.clone();
            let bid = sub1.binding_id.clone();
            async move { Ok(gap_hook.attempts_for(&bid) >= 1) }
        },
    )
    .await?;
    host.mcp_pause_subscription("fs-rec-1", &sub1.binding_id)
        .await?;
    let s1_after_fail = host
        .mcp_subscription_status("fs-rec-1", &sub1.binding_id)
        .await?;
    assert!(!s1_after_fail.gap_detected);
    assert_eq!(s1_after_fail.remote_checkpoint, cp_before_drop);
    assert!(host
        .mcp_reestablish_subscription_baseline("fs-rec-1", &sub1.binding_id)
        .await
        .is_err());

    // Now allow gap persistence -> resume triggers CURSOR_EXPIRED -> persists gap preserving old cursor!
    gap_hook.fail.store(false, Ordering::SeqCst);
    host.mcp_resume_subscription("fs-rec-1", &sub1.binding_id)
        .await?;
    fs_wait_for(
        "sub1 persists live_only gap",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = sub1.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("fs-rec-1", &bid).await?;
                Ok(s.gap_detected && s.status == BindingStatus::Degraded)
            }
        },
    )
    .await?;
    assert_eq!(
        host.mcp_subscription_status("fs-rec-1", &sub1.binding_id)
            .await?
            .remote_checkpoint,
        cp_before_drop
    );

    // Explicit baseline re-establishment opens fresh live_only baseline and delivers ev_post_ws!
    host.mcp_reestablish_subscription_baseline("fs-rec-1", &sub1.binding_id)
        .await?;
    fs_wait_for(
        "sub1 active on fresh live_only WS baseline",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let mock = mock.clone();
            let bid = sub1.binding_id.clone();
            let old_cp = cp_before_drop.clone();
            async move {
                let s = host.mcp_subscription_status("fs-rec-1", &bid).await?;
                Ok(mock.active_ws_count() == 1
                    && s.status == BindingStatus::Active
                    && s.remote_checkpoint.is_some()
                    && s.remote_checkpoint != old_cp)
            }
        },
    )
    .await?;
    mock.push_event(
        "f-post",
        &fs_message_envelope(
            "ev_post_ws",
            "om_post_ws",
            "oc_r1",
            "group",
            "after ws gap",
            &[],
        ),
    );
    fs_wait_for(
        "sub1 receives ev_post_ws on new baseline",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move {
                Ok(fs_read_event_ids(&host, "fs-rec-1")
                    .await?
                    .iter()
                    .any(|id| id.contains("ev_post_ws")))
            }
        },
    )
    .await?;

    // 3. Invalid cursor -> rejected, preserves scene, gap_detected=false, baseline reset refused!
    let sub_inv = host
        .mcp_add_subscription(
            "fs-inv",
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".to_owned(),
                connector_id: Some("fs-rec".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_inv" }))?,
                delivery: Some(McpDeliveryPreference::Stream),
                ..Default::default()
            },
        )
        .await?;
    host.mcp_pause_subscription("fs-inv", &sub_inv.binding_id)
        .await?;
    {
        let bid = sub_inv.binding_id.clone();
        let gen = sub_inv.generation;
        host.with_inbox(move |store| {
            let scope = BindingScope {
                owner_agent_id: "fs-inv",
                binding_id: &bid,
                generation: gen,
            };
            store.set_binding_status(scope, BindingStatus::Active, Utc::now())?;
            store.ingest_batch(
                scope,
                &[],
                holon_inbox::BatchProgress {
                    remote_checkpoint: Some("malformed-feishu-cursor-!@#"),
                    gap_detected: Some(false),
                },
                Utc::now(),
            )?;
            store.set_binding_status(scope, BindingStatus::Paused, Utc::now())?;
            Ok(())
        })
        .await?;
    }
    host.mcp_resume_subscription("fs-inv", &sub_inv.binding_id)
        .await?;
    fs_wait_for(
        "INVALID_CURSOR preserves scene",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = sub_inv.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("fs-inv", &bid).await?;
                Ok(s.status == BindingStatus::Degraded
                    && s.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("INVALID_CURSOR")))
            }
        },
    )
    .await?;
    let s_inv = host
        .mcp_subscription_status("fs-inv", &sub_inv.binding_id)
        .await?;
    assert!(!s_inv.gap_detected);
    assert_eq!(
        s_inv.remote_checkpoint.as_deref(),
        Some("malformed-feishu-cursor-!@#")
    );
    assert!(host
        .mcp_reestablish_subscription_baseline("fs-inv", &sub_inv.binding_id)
        .await
        .is_err());

    // 4. Credential rotation (app_secret rotation): fences old generation & bumps monotonic generation!
    host.mcp_remove_subscription("fs-inv", &sub_inv.binding_id)
        .await?;
    host.mcp_remove_subscription("fs-rec-2", &sub2.binding_id)
        .await?;
    let gen_before = host
        .mcp_exclusive_coordinator_snapshot()
        .into_iter()
        .map(|s| s.generation)
        .max()
        .unwrap_or(0);
    let mut rotated_store = CredentialStoreFile::default();
    let mut fields = BTreeMap::new();
    fields.insert("app_id".to_owned(), FS_PUSH_APP_A_ID.to_owned());
    fields.insert(
        "app_secret".to_owned(),
        FS_PUSH_APP_A_ROTATED_SECRET.to_owned(),
    );
    rotated_store.profiles.insert(
        "cred-fs-a".to_owned(),
        CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            fields,
            ..Default::default()
        },
    );
    save_credential_store_at(&credential_store_path(tmp.path()), &rotated_store)?;
    host.mcp_restart_connector_sessions("fs-rec").await?;
    fs_wait_for(
        "rotated generation > gen_before",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move {
                let max_gen = host
                    .mcp_exclusive_coordinator_snapshot()
                    .into_iter()
                    .map(|s| s.generation)
                    .max()
                    .unwrap_or(0);
                Ok(max_gen > gen_before)
            }
        },
    )
    .await?;
    assert_eq!(mock.max_concurrent_ws(), 1);

    let rpcs = read_fs_rpc_counts(&rpc_log);
    assert_eq!(rpcs.get("events/resolve").copied().unwrap_or(0), 0);
    assert_eq!(rpcs.get("events/collect").copied().unwrap_or(0), 0);
    eprintln!(
        "[5620-evidence:feishu-recovery] rpcs={rpcs:?} max_ws={} total_ws={} bot_info={}",
        mock.max_concurrent_ws(),
        mock.total_ws_connections(),
        mock.bot_info_count()
    );

    host.shutdown_mcp_host().await;
    http_task.abort();
    ws_task.abort();
    Ok(())
}

#[tokio::test]
async fn feishu_push_legacy_rejection_explicit_migration_pending_drain_and_interrupt_recovery(
) -> Result<()> {
    use holon::mcp::subscriptions::source_host::ExclusiveHostKey;
    use holon_inbox::{
        BusinessKeys, CursorUpdate, IncomingEvent, IncomingPayload, McpSubscriptionOptions,
        NotifyPolicy, SourceBatchCommit, SourceBatchEvent, SourcePendingTarget, SourceRecoveryMode,
        SourceStreamSpec, WakeClass,
    };

    let (node_bin, push_server_js) = resolve_fs_push_plugin().await?;
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_event_plugin/fixtures/feishu-mcp");
    let pin: Value = serde_json::from_str(&std::fs::read_to_string(
        fixture_dir.join("plugin-pin.json"),
    )?)?;
    let expected_name = pin["packageName"]
        .as_str()
        .context("feishu-mcp plugin-pin.json packageName missing")?;
    let expected_version = pin["packageVersion"]
        .as_str()
        .context("feishu-mcp plugin-pin.json packageVersion missing")?;
    let expected_integrity = pin["integrity"]
        .as_str()
        .context("feishu-mcp plugin-pin.json integrity missing")?;
    let lockfile: Value = serde_json::from_str(&std::fs::read_to_string(
        fixture_dir.join("package-lock.json"),
    )?)?;
    let lock_pkg_key = format!("node_modules/{expected_name}");
    ensure!(
        lockfile["packages"][&lock_pkg_key]["version"].as_str() == Some(expected_version)
            && lockfile["packages"][&lock_pkg_key]["integrity"].as_str()
                == Some(expected_integrity),
        "feishu-mcp package-lock.json must match pinned {expected_name}@{expected_version} integrity"
    );

    let legacy_bin = match std::env::var_os("HOLON_TEST_FEISHU_MCP_BIN") {
        Some(path) => PathBuf::from(path),
        None => Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/feishu-mcp-plugin/node_modules/.bin/agentinbox-feishu-mcp"),
    };
    ensure!(
        legacy_bin.is_file(),
        "HOLON_TEST_FEISHU_MCP_BIN does not exist at {} (install pinned {expected_name}@{expected_version} \
         from tests/mcp_event_plugin/fixtures/feishu-mcp/; never skips silently)",
        legacy_bin.display()
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&legacy_bin)?.permissions().mode();
        ensure!(
            mode & 0o111 != 0,
            "installed Feishu legacy binary is not executable: {}",
            legacy_bin.display()
        );
        let node_modules_dir = legacy_bin
            .parent()
            .and_then(Path::parent)
            .with_context(|| {
                format!(
                    "expected installed binary under node_modules/.bin/, got {}",
                    legacy_bin.display()
                )
            })?;
        let pkg_dir = expected_name
            .split('/')
            .fold(node_modules_dir.to_path_buf(), |acc, seg| acc.join(seg));
        let installed_pkg: Value = serde_json::from_str(
            &std::fs::read_to_string(pkg_dir.join("package.json")).with_context(|| {
                format!(
                    "installed Feishu legacy package manifest missing under {}",
                    pkg_dir.display()
                )
            })?,
        )?;
        ensure!(
            installed_pkg["name"].as_str() == Some(expected_name)
                && installed_pkg["version"].as_str() == Some(expected_version),
            "installed Feishu legacy package mismatch: expected {expected_name}@{expected_version}, got {:?}@{:?}",
            installed_pkg["name"],
            installed_pkg["version"]
        );
        let canonical_pkg = std::fs::canonicalize(&pkg_dir)?;
        let canonical_bin = std::fs::canonicalize(&legacy_bin)?;
        ensure!(
            canonical_bin != canonical_pkg && canonical_bin.starts_with(&canonical_pkg),
            "installed Feishu legacy binary {} resolves outside package directory ({})",
            legacy_bin.display(),
            canonical_bin.display()
        );
    }

    let tmp = tempfile::tempdir()?;
    let legacy_rpc_log = tmp.path().join("rpc-fs-legacy.jsonl");
    let push_rpc_log = tmp.path().join("rpc-fs-push.jsonl");
    let legacy_launcher = create_fs_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-feishu-mcp",
        &node_bin,
        &legacy_bin,
        true,
        &legacy_rpc_log,
    )?;
    let push_dir = tmp.path().join("push-bin");
    std::fs::create_dir_all(&push_dir)?;
    let push_launcher = create_fs_rpc_recording_launcher(
        &push_dir,
        "agentinbox-feishu-mcp",
        &node_bin,
        &push_server_js,
        false,
        &push_rpc_log,
    )?;

    let mock = MockFsPushServer::new(
        FS_PUSH_APP_A_ID,
        FS_PUSH_APP_A_SECRET,
        FS_PUSH_APP_A_TOKEN,
        FS_PUSH_APP_A_BOT_OPEN_ID,
    );
    let (api_base, http_task, ws_task) = spawn_mock_fs_push_server(mock.clone()).await?;
    let api_env = api_base.strip_prefix("http://").unwrap_or(&api_base);
    let api_env = api_env.strip_suffix("/open-apis").unwrap_or(api_env);
    let expected_host_key = ExclusiveHostKey::from_verified_parts(
        "feishu-mcp",
        api_env,
        "feishu_app",
        FS_PUSH_APP_A_ID,
    )?;
    let legacy_stream_key = format!(
        "stream:v1:feishu-mcp:{}:feishu_app:{}:live_events",
        holon::mcp::subscriptions::source_host::encode_key_segment(api_env),
        FS_PUSH_APP_A_ID
    );

    let mut instances = BTreeMap::new();
    instances.insert(
        "fs-mig".to_owned(),
        fs_push_stdio_connector(&legacy_launcher, &api_base, "cred-fs-a", &[]),
    );
    instances.insert(
        "fs-peer-alias".to_owned(),
        fs_push_stdio_connector(&legacy_launcher, &api_base, "cred-fs-a", &[]),
    );
    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![
            grant_fs_delivery("default", "fs-mig", &["poll", "push"]),
            grant_fs_delivery("peer-alias-agent", "fs-peer-alias", &["poll", "push"]),
        ],
    };

    let host = build_fs_push_host(
        tmp.path(),
        connectors,
        &[("cred-fs-a", FS_PUSH_APP_A_ID, FS_PUSH_APP_A_SECRET)],
        None,
    )
    .await?;
    let _ = host.create_named_agent("peer-alias-agent", None).await;

    // 1. Legacy v0.1.0 Feishu plugin MUST be rejected BEFORE collection or WS open!
    let legacy_add_err = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".to_owned(),
                connector_id: Some("fs-mig".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_reject" }))?,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(legacy_add_err, McpHostError::UnsupportedCapability(_))
            && legacy_add_err
                .to_string()
                .contains("exclusive_single_consumer"),
        "legacy v0.1.0 Feishu plugin must be rejected before collection: {legacy_add_err:?}"
    );
    assert_eq!(mock.ws_discover_count(), 0);
    assert_eq!(mock.total_ws_connections(), 0);
    let legacy_rpcs_after_add = read_fs_rpc_counts(&legacy_rpc_log);
    assert_eq!(
        legacy_rpcs_after_add
            .get("events/resolve")
            .copied()
            .unwrap_or(0),
        0
    );
    assert_eq!(
        legacy_rpcs_after_add
            .get("events/collect")
            .copied()
            .unwrap_or(0),
        0
    );

    // 2. Seed persisted legacy Resolve/Collect Feishu binding using the real
    //    deterministic binding ID (matching production add/migrate coordinates)
    //    + committed entry + unsettled pending delivery in `inbox_source_pending_deliveries`.
    let legacy_bid = holon_inbox::mcp_subscription_binding_id(
        "default",
        "fs-mig",
        "feishu.chat.messages",
        r#"{"chatId":"oc_mig"}"#,
    );
    let peer_bid = holon_inbox::mcp_subscription_binding_id(
        "peer-alias-agent",
        "fs-peer-alias",
        "feishu.chat.messages",
        r#"{"chatId":"oc_peer"}"#,
    );
    let legacy_config_json = json!({
        "connector_id": "fs-mig",
        "event_name": "feishu.chat.messages",
        "arguments": { "chatId": "oc_mig" },
        "delivery_mode": "poll",
        "retire_on_terminal": false,
        "exclusive": {
            "exclusive_host_key": expected_host_key.as_str(),
            "stream_key": legacy_stream_key,
            "trusted_provider_id": "feishu-mcp",
            "recovery_mode": "live_only",
            "intake_scope_digest": "sha256:legacy-fs-scope",
            "collection_path": "resolve_collect"
        }
    });
    let peer_config_json = json!({
        "connector_id": "fs-peer-alias",
        "event_name": "feishu.chat.messages",
        "arguments": { "chatId": "oc_peer" },
        "delivery_mode": "poll",
        "retire_on_terminal": false,
        "exclusive": {
            "exclusive_host_key": expected_host_key.as_str(),
            "stream_key": legacy_stream_key,
            "trusted_provider_id": "feishu-mcp",
            "recovery_mode": "live_only",
            "intake_scope_digest": "sha256:legacy-fs-scope",
            "collection_path": "resolve_collect"
        }
    });
    let legacy_gen = {
        let bid = legacy_bid.clone();
        let pbid = peer_bid.clone();
        let cfg_main = legacy_config_json.clone();
        let cfg_peer = peer_config_json.clone();
        let hk = expected_host_key.as_str().to_owned();
        let sk = legacy_stream_key.clone();
        host.with_inbox(move |store| {
            let now = Utc::now();
            let ensured = store.ensure_mcp_subscription_binding(
                "default",
                &bid,
                McpSubscriptionOptions {
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    config: cfg_main,
                },
                now,
            )?;
            let scope = BindingScope {
                owner_agent_id: "default",
                binding_id: &bid,
                generation: ensured.binding.generation,
            };
            store.set_binding_status(scope, BindingStatus::Active, now)?;
            let prov = json!({"authority_class":"integration_signal","kind":"mcp_event","connector_id":"fs-mig"});
            let committed_ev = IncomingEvent {
                external_event_id: Some("fs:legacy-committed-1"),
                business_keys: BusinessKeys::default(),
                source: "mcp:fs-mig",
                event_name: "feishu.chat.messages",
                subject: None,
                group_key: Some("chat:oc_mig:committed"),
                wake_class: WakeClass::Windowed,
                summary: "pre-upgrade committed feishu event",
                provenance: &prov,
                occurred_at: now,
                payload: Some(IncomingPayload {
                    content_type: "application/json",
                    bytes: br#"{"event_id":"ev_mig_1"}"#,
                }),
            };
            store.ingest_poll_page(scope, &[committed_ev], Some("legacy-fs-cur-1"), false, now)?;

            let stream = store.acquire_source_stream_generation(
                &SourceStreamSpec {
                    stream_key: &sk,
                    exclusive_host_key: &hk,
                    trusted_provider_id: "feishu-mcp",
                    recovery_mode: SourceRecoveryMode::LiveOnly,
                    intake_scope_digest: "sha256:legacy-fs-scope",
                },
                now,
            )?;
            let target = SourcePendingTarget {
                binding: scope,
                source: "mcp:fs-mig",
                event_name: "feishu.chat.messages",
                subject: None,
                group_key: None,
                wake_class: WakeClass::Windowed,
                summary: "pre-upgrade pending feishu event",
                provenance: &prov,
                projected_hints: None,
            };
            let ev = SourceBatchEvent {
                source_event_id: "fs:legacy-pending-2",
                event_type: "feishu.chat.messages",
                occurred_at: now,
                business_keys: BusinessKeys::default(),
                payload: IncomingPayload {
                    content_type: "application/json",
                    bytes: br#"{"event_id":"ev_mig_pending"}"#,
                },
                targets: &[target],
            };
            store.commit_source_batch(
                &SourceBatchCommit {
                    stream_key: &sk,
                    stream_generation: stream.stream_generation,
                    lease_token: &stream.lease_token,
                    expected_committed_cursor: None,
                    expected_last_committed_seq: 0,
                    participants: &[scope],
                    events: &[ev],
                    cursor: CursorUpdate::Clear,
                    gap: None,
                },
                now,
            )?;

            let peer = store.ensure_mcp_subscription_binding(
                "peer-alias-agent",
                &pbid,
                McpSubscriptionOptions {
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    config: cfg_peer,
                },
                now,
            )?;
            store.set_binding_status(
                BindingScope {
                    owner_agent_id: "peer-alias-agent",
                    binding_id: &pbid,
                    generation: peer.binding.generation,
                },
                BindingStatus::Active,
                now,
            )?;
            Ok(ensured.binding.generation)
        })
        .await?
    };

    host.shutdown_mcp_host().await;
    drop(host);

    // 3. Boot fresh candidate RuntimeHost: rejects persisted legacy binding with
    //    explicit migration prompt, preserves cursor, opens 0 WS, drains pending row!
    let mut boot_cfg = holon::config::AppConfig::load_with_home(Some(tmp.path().to_path_buf()))?;
    boot_cfg.user_home_dir = None;
    boot_cfg.default_model =
        holon::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6")?;
    boot_cfg.providers =
        holon::config::provider_registry_for_tests(None, Some("dummy"), tmp.path().join(".codex"));
    let host = RuntimeHost::new(boot_cfg)?;
    host.mount_inbox().await?;
    host.spawn_mcp_subscriptions();

    fs_wait_for(
        "boot rejects persisted legacy Feishu binding and drains historical pending delivery",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = legacy_bid.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                let ids = fs_read_event_ids(&host, "default").await?;
                Ok(s.status == BindingStatus::Degraded
                    && s.remote_checkpoint.as_deref() == Some("legacy-fs-cur-1")
                    && s.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("explicit migration"))
                    && ids.contains(&"fs:legacy-committed-1".to_owned())
                    && ids.contains(&"fs:legacy-pending-2".to_owned()))
            }
        },
    )
    .await?;
    assert_eq!(mock.total_ws_connections(), 0);
    assert!(matches!(
        host.mcp_resume_subscription("default", &legacy_bid).await,
        Err(McpHostError::UnsupportedCapability(_))
    ));

    // 4. Peer alias conflict guard & capability mismatch preflight!
    let peer_conflict = host
        .mcp_migrate_exclusive_connector_to_push("fs-mig")
        .await
        .unwrap_err();
    assert!(matches!(peer_conflict, McpHostError::SourceConflict(_)));
    host.mcp_remove_subscription("peer-alias-agent", &peer_bid)
        .await?;

    let preflight_mig_err = host
        .mcp_migrate_exclusive_connector_to_push("fs-mig")
        .await
        .unwrap_err();
    assert!(matches!(
        preflight_mig_err,
        McpHostError::UnsupportedCapability(_)
    ));
    assert_eq!(
        host.mcp_subscription_status("default", &legacy_bid)
            .await?
            .remote_checkpoint
            .as_deref(),
        Some("legacy-fs-cur-1")
    );

    // 5. Switch connector to candidate Push plugin (`0.2.0`) and test StopUnconfirmed
    //    interrupt guard + explicit migration + post-migration pending drain!
    let mut cfg_file = load_persisted_config_at(&persisted_config_path(tmp.path()))?;
    cfg_file.connectors.instances.insert(
        "fs-mig".to_owned(),
        fs_push_stdio_connector(&push_launcher, &api_base, "cred-fs-a", &[]),
    );
    save_persisted_config_at(&persisted_config_path(tmp.path()), &cfg_file)?;

    // Stage one unsettled pending row while Paused so we verify `preserved_pending_deliveries == 1`
    // drains cleanly AFTER `stream_key` transitions to `push:v1:...`.
    {
        let bid = legacy_bid.clone();
        let sk = legacy_stream_key.clone();
        let hk = expected_host_key.as_str().to_owned();
        host.with_inbox(move |store| {
            let now = Utc::now();
            let scope = BindingScope {
                owner_agent_id: "default",
                binding_id: &bid,
                generation: legacy_gen,
            };
            let stream = store.acquire_source_stream_generation(
                &SourceStreamSpec {
                    stream_key: &sk,
                    exclusive_host_key: &hk,
                    trusted_provider_id: "feishu-mcp",
                    recovery_mode: SourceRecoveryMode::LiveOnly,
                    intake_scope_digest: "sha256:legacy-fs-scope",
                },
                now,
            )?;
            let prov = json!({"authority_class":"integration_signal","kind":"mcp_event","connector_id":"fs-mig"});
            let target = SourcePendingTarget {
                binding: scope,
                source: "mcp:fs-mig",
                event_name: "feishu.chat.messages",
                subject: None,
                group_key: None,
                wake_class: WakeClass::Windowed,
                summary: "pending drained after feishu migration",
                provenance: &prov,
                projected_hints: None,
            };
            let ev = SourceBatchEvent {
                source_event_id: "fs:legacy-pending-3",
                event_type: "feishu.chat.messages",
                occurred_at: now,
                business_keys: BusinessKeys::default(),
                payload: IncomingPayload {
                    content_type: "application/json",
                    bytes: br#"{"event_id":"ev_mig_pending_3"}"#,
                },
                targets: &[target],
            };
            store.commit_source_batch(
                &SourceBatchCommit {
                    stream_key: &sk,
                    stream_generation: stream.stream_generation,
                    lease_token: &stream.lease_token,
                    expected_committed_cursor: stream.committed_cursor.as_deref(),
                    expected_last_committed_seq: stream.last_committed_seq,
                    participants: &[scope],
                    events: &[ev],
                    cursor: CursorUpdate::Clear,
                    gap: None,
                },
                now,
            )?;
            store.set_binding_status(scope, BindingStatus::Paused, now)?;
            Ok(())
        })
        .await?;
    }

    let coord = host.mcp_exclusive_coordinator();
    let dummy_key = holon::mcp::subscriptions::server_host::ServerInstanceKey {
        connector_id: "fs-stop-test".to_owned(),
        resolved_version_digest: [2; 32],
        transport_config_digest: [2; 32],
        credential_identity_digest: [2; 32],
        effective_auth_digest: [2; 32],
        execution_env_digest: [2; 32],
    };
    let unconfirmed_lease = coord.acquire_standard_push(&expected_host_key, &dummy_key)?;
    let active_gen = unconfirmed_lease.generation();
    unconfirmed_lease.mark_stop_unconfirmed_unresolved();
    assert!(matches!(
        host.mcp_migrate_exclusive_connector_to_push("fs-mig").await,
        Err(McpHostError::SourceConflict(_))
    ));
    assert!(!coord.confirm_unconfirmed_stop(&expected_host_key, active_gen + 99));
    assert!(coord.confirm_unconfirmed_stop(&expected_host_key, active_gen));

    // Run explicit migration while `legacy_bid` is Paused so `preserved_pending_deliveries == 1`
    // is deterministic (no race with the background drainer).
    let mig_report = host
        .mcp_migrate_exclusive_connector_to_push("fs-mig")
        .await?;
    assert_eq!(mig_report.migrated_bindings, vec![legacy_bid.clone()]);
    assert_eq!(mig_report.preserved_pending_deliveries, 1);
    assert_eq!(
        host.mcp_subscription_status("default", &legacy_bid)
            .await?
            .status,
        BindingStatus::Paused,
        "paused legacy Feishu binding stays Paused until explicitly resumed"
    );

    // Defer `fs:legacy-pending-3` (`next_retry_at = now + 60s`) BEFORE resuming so the
    // migrated Push binding becomes Active and advances its live checkpoint while the
    // historical pending delivery is deterministically still unsettled; then verify that
    // repeating `mcp_add_subscription` on the exact same migrated Feishu Push binding
    // preserves `generation`, `remote_checkpoint`, `gap_detected`, and the pending row,
    // and that once released the historical event drains exactly once.
    let inbox_db_path = host.config().runtime_db_path().with_file_name("inbox.db");
    {
        let db = rusqlite::Connection::open(&inbox_db_path)?;
        let deferred_until = (Utc::now() + chrono::Duration::seconds(60)).to_rfc3339();
        let updated = db.execute(
            "UPDATE inbox_source_pending_deliveries
             SET next_retry_at = ?1
             WHERE binding_id = ?2 AND binding_generation = ?3",
            rusqlite::params![deferred_until, legacy_bid, legacy_gen],
        )?;
        assert_eq!(
            updated, 1,
            "expected exactly 1 unsettled pending row to defer"
        );
    }

    host.mcp_resume_subscription("default", &legacy_bid).await?;

    fs_wait_for(
        "migrated Feishu Push active with 1 WS while historical pending remains deferred",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let mock = mock.clone();
            let bid = legacy_bid.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                Ok(s.status == BindingStatus::Active
                    && s.delivery_mode == "push"
                    && mock.active_ws_count() == 1)
            }
        },
    )
    .await?;

    mock.push_event(
        "mig-2",
        &fs_message_envelope("ev_mig_2", "om_mig_2", "oc_mig", "group", "new push", &[]),
    );
    fs_wait_for(
        "Push delivers ev_mig_2 and records live checkpoint while historical pending stays unsettled",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = legacy_bid.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                let ids = fs_read_event_ids(&host, "default").await?;
                Ok(ids.len() == 3 && s.remote_checkpoint.is_some())
            }
        },
    )
    .await?;

    let before_readd = host.mcp_subscription_status("default", &legacy_bid).await?;
    assert!(before_readd.gap_detected);
    assert_eq!(before_readd.generation, legacy_gen);
    assert!(before_readd.remote_checkpoint.is_some());
    {
        let bid = legacy_bid.clone();
        let pending_before: u64 = host
            .with_inbox(move |store| {
                Ok(store
                    .summarize_pending_source_deliveries(None, None)?
                    .into_iter()
                    .filter(|s| s.binding_id == bid && s.binding_generation == legacy_gen)
                    .map(|s| s.pending_count)
                    .sum())
            })
            .await?;
        assert_eq!(
            pending_before, 1,
            "historical pending row must still be unsettled before duplicate add"
        );
    }

    // Duplicate `mcp_add_subscription` on the same migrated Push binding MUST preserve
    // generation, checkpoint, gap, and the unsettled historical pending delivery!
    let readd = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".to_owned(),
                connector_id: Some("fs-mig".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_mig" }))?,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(readd.binding_id, legacy_bid);
    assert!(
        !readd.created,
        "duplicate add on same migrated Push subscription must not bump generation"
    );
    assert_eq!(readd.generation, legacy_gen);
    let after_readd = host.mcp_subscription_status("default", &legacy_bid).await?;
    assert_eq!(after_readd.generation, before_readd.generation);
    assert_eq!(
        after_readd.remote_checkpoint,
        before_readd.remote_checkpoint
    );
    assert_eq!(after_readd.gap_detected, before_readd.gap_detected);
    assert!(after_readd.gap_detected);

    // Release backoff on the unsettled pending delivery and verify it drains EXACTLY ONCE.
    {
        let db = rusqlite::Connection::open(&inbox_db_path)?;
        let released = db.execute(
            "UPDATE inbox_source_pending_deliveries
             SET next_retry_at = NULL
             WHERE binding_id = ?1 AND binding_generation = ?2",
            rusqlite::params![legacy_bid, legacy_gen],
        )?;
        assert_eq!(
            released, 1,
            "unsettled pending row must survive duplicate add intact"
        );
    }
    fs_wait_for(
        "historical pending delivery drains exactly once after duplicate add",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let bid = legacy_bid.clone();
            async move {
                let ids = fs_read_event_ids(&host, "default").await?;
                let pending: u64 = host
                    .with_inbox(move |store| {
                        Ok(store
                            .summarize_pending_source_deliveries(None, None)?
                            .into_iter()
                            .filter(|s| s.binding_id == bid)
                            .map(|s| s.pending_count)
                            .sum())
                    })
                    .await?;
                Ok(ids.len() == 4
                    && ids
                        .iter()
                        .filter(|id| id.as_str() == "fs:legacy-pending-3")
                        .count()
                        == 1
                    && pending == 0)
            }
        },
    )
    .await?;

    // 6. Daemon restart interrupt recovery!
    host.shutdown_mcp_host().await;
    drop(host);

    let mut app_cfg = holon::config::AppConfig::load_with_home(Some(tmp.path().to_path_buf()))?;
    app_cfg.user_home_dir = None;
    app_cfg.default_model =
        holon::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6")?;
    app_cfg.providers =
        holon::config::provider_registry_for_tests(None, Some("dummy"), tmp.path().join(".codex"));
    let host = RuntimeHost::new(app_cfg)?;
    host.mount_inbox().await?;
    host.spawn_mcp_subscriptions();
    fs_wait_for(
        "restarted daemon admits migrated Feishu Push binding",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let mock = mock.clone();
            let bid = legacy_bid.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                let cross_epoch_expired = s.status == BindingStatus::Degraded
                    && s.gap_detected
                    && s.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("CURSOR_EXPIRED"));
                Ok((s.status == BindingStatus::Active
                    && s.delivery_mode == "push"
                    && mock.active_ws_count() == 1)
                    || cross_epoch_expired)
            }
        },
    )
    .await?;
    if host
        .mcp_subscription_status("default", &legacy_bid)
        .await?
        .status
        == BindingStatus::Degraded
    {
        host.mcp_reestablish_subscription_baseline("default", &legacy_bid)
            .await?;
        fs_wait_for(
            "restarted Feishu Push active after explicit baseline reset",
            Duration::from_secs(15),
            || {
                let host = host.clone();
                let mock = mock.clone();
                let bid = legacy_bid.clone();
                async move {
                    let s = host.mcp_subscription_status("default", &bid).await?;
                    Ok(s.status == BindingStatus::Active
                        && s.delivery_mode == "push"
                        && mock.active_ws_count() == 1)
                }
            },
        )
        .await?;
    }
    mock.push_event(
        "mig-2b",
        &fs_message_envelope(
            "ev_mig_2b",
            "om_mig_2b",
            "oc_mig",
            "group",
            "after restart push",
            &[],
        ),
    );
    fs_wait_for(
        "restarted Feishu Push delivers ev_mig_2b preserving prior events",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(fs_read_event_ids(&host, "default").await?.len() == 5) }
        },
    )
    .await?;

    // 7. Version-level rollback boundary: stop new host cleanly, point connector back at
    //    legacy v0.1.0 binary, confirm new host refuses without probing legacy RPCs or opening WS!
    host.shutdown_mcp_host().await;
    drop(host);
    let ws_before_rollback_check = mock.total_ws_connections();
    let mut cfg_rb = load_persisted_config_at(&persisted_config_path(tmp.path()))?;
    cfg_rb.connectors.instances.insert(
        "fs-mig".to_owned(),
        fs_push_stdio_connector(&legacy_launcher, &api_base, "cred-fs-a", &[]),
    );
    save_persisted_config_at(&persisted_config_path(tmp.path()), &cfg_rb)?;

    let mut rb_cfg = holon::config::AppConfig::load_with_home(Some(tmp.path().to_path_buf()))?;
    rb_cfg.user_home_dir = None;
    rb_cfg.default_model =
        holon::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6")?;
    rb_cfg.providers =
        holon::config::provider_registry_for_tests(None, Some("dummy"), tmp.path().join(".codex"));
    let host_rb = RuntimeHost::new(rb_cfg)?;
    host_rb.mount_inbox().await?;
    host_rb.spawn_mcp_subscriptions();
    fs_wait_for(
        "new candidate host rejects downgraded legacy Feishu plugin without probing old RPCs",
        Duration::from_secs(15),
        || {
            let host = host_rb.clone();
            let bid = legacy_bid.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                Ok(s.status == BindingStatus::Degraded
                    && s.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("explicit migration")))
            }
        },
    )
    .await?;
    assert_eq!(mock.total_ws_connections(), ws_before_rollback_check);
    host_rb.shutdown_mcp_host().await;

    let host_push_rpcs = read_fs_rpc_counts(&push_rpc_log);
    let host_legacy_rpcs = read_fs_rpc_counts(&legacy_rpc_log);
    assert_eq!(
        host_push_rpcs.get("events/resolve").copied().unwrap_or(0),
        0
    );
    assert_eq!(
        host_push_rpcs.get("events/collect").copied().unwrap_or(0),
        0
    );
    assert_eq!(host_push_rpcs.get("events/poll").copied().unwrap_or(0), 0);
    assert!(host_push_rpcs.get("events/stream").copied().unwrap_or(0) >= 2);
    assert_eq!(
        host_legacy_rpcs.get("events/resolve").copied().unwrap_or(0),
        0
    );
    assert_eq!(
        host_legacy_rpcs.get("events/collect").copied().unwrap_or(0),
        0
    );
    assert_eq!(mock.max_concurrent_ws(), 1);

    let test_probe_rpcs = probe_fs_candidate_removed_methods(
        &node_bin,
        &push_server_js,
        &[
            ("FEISHU_APP_ID", FS_PUSH_APP_A_ID),
            ("FEISHU_APP_SECRET", FS_PUSH_APP_A_SECRET),
            ("FEISHU_API_BASE", &api_base),
        ],
    )
    .await?;

    eprintln!(
        "[5620-evidence:feishu-migration] host_push_rpcs={host_push_rpcs:?} host_legacy_rpcs={host_legacy_rpcs:?} test_probe_rpcs={test_probe_rpcs:?} max_ws={} delivered=5",
        mock.max_concurrent_ws()
    );

    http_task.abort();
    ws_task.abort();
    Ok(())
}
