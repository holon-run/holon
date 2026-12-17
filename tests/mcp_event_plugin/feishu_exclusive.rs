//! End-to-end integration tests exercising the real npm-installed
//! `@holon-run/agentinbox-plugin-feishu` (`agentinbox-feishu-mcp` bin and real
//! `@larksuiteoapi/node-sdk`) hosted by Holon's exclusive Source Host +
//! `inbox.db` against a controllable loopback mock Feishu HTTP/WebSocket server
//! (`#5478`).
//!
//! No copied plugin JavaScript or SDK shim is checked into this repository.
//! Install the locked npm package first via `npm ci --engine-strict --omit=dev
//! --ignore-scripts` from `tests/mcp_event_plugin/fixtures/feishu-mcp/` (see
//! `README.md` and `.github/workflows/ci.yml`) and pass
//! `HOLON_TEST_FEISHU_MCP_BIN` (or install into `target/feishu-mcp-plugin`).
//! Unsupported Node.js versions, missing package/bin, or unlocked npm
//! integrity fail closed and never skip silently.

use super::*;
use anyhow::{ensure, Context, Result};
use axum::{extract::Path as AxumPath, routing::get};
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use chrono::Utc;
use holon::host::RuntimeHost;
use holon::mcp::McpSubscriptionAddRequest;
use holon_inbox::{InboxConfig, ReadQuery, WakeClass};
use std::{
    collections::{BTreeMap, HashMap},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::mpsc,
};

const FS_AGENT_A: &str = "default";
const FS_AGENT_B: &str = "fs-agent-b";
const FS_AGENT_C: &str = "fs-agent-c";
const FS_AGENT_M: &str = "fs-agent-mentions";
const FS_AGENT_ALL: &str = "fs-agent-all";
const FS_AGENT_UNGRANTED: &str = "fs-agent-ungranted";

const FS_APP_ID: &str = "cli_5478abcdef012345";
const FS_APP_SECRET: &str = "fake-feishu-app-secret-5478-do-not-leak";
const FS_BAD_APP_SECRET: &str = "wrong-feishu-app-secret-5478-do-not-leak";
const FS_TENANT_TOKEN: &str = "fake-feishu-tenant-token-5478-do-not-leak";
const FS_BOT_OPEN_ID: &str = "ou_bot_feishu_5478";
const FS_UPSTREAM_SECRET: &str = "mock-feishu-private-detail-5478";
const FEISHU_PLUGIN_ENGINES_NODE: &str = "^22.23.4 || ^24.22.1 || >=26.12.1";

#[derive(Debug)]
enum WsControl {
    SendBinary(Vec<u8>),
    DropConnection,
}

#[derive(Clone)]
struct MockFeishuServer {
    expected_app_id: String,
    expected_app_secret: String,
    tenant_token: String,
    bot_open_id: String,
    ws_port: Arc<AtomicUsize>,
    bot_info_calls: Arc<AtomicUsize>,
    chat_lookup_calls: Arc<AtomicUsize>,
    ws_discover_calls: Arc<AtomicUsize>,
    total_ws_connections: Arc<AtomicUsize>,
    active_ws_count: Arc<AtomicUsize>,
    max_concurrent_ws: Arc<AtomicUsize>,
    next_conn_id: Arc<AtomicUsize>,
    rr_cursor: Arc<AtomicUsize>,
    active_ws: Arc<Mutex<HashMap<usize, mpsc::UnboundedSender<WsControl>>>>,
}

impl MockFeishuServer {
    fn new() -> Self {
        Self {
            expected_app_id: FS_APP_ID.to_owned(),
            expected_app_secret: FS_APP_SECRET.to_owned(),
            tenant_token: FS_TENANT_TOKEN.to_owned(),
            bot_open_id: FS_BOT_OPEN_ID.to_owned(),
            ws_port: Arc::new(AtomicUsize::new(0)),
            bot_info_calls: Arc::new(AtomicUsize::new(0)),
            chat_lookup_calls: Arc::new(AtomicUsize::new(0)),
            ws_discover_calls: Arc::new(AtomicUsize::new(0)),
            total_ws_connections: Arc::new(AtomicUsize::new(0)),
            active_ws_count: Arc::new(AtomicUsize::new(0)),
            max_concurrent_ws: Arc::new(AtomicUsize::new(0)),
            next_conn_id: Arc::new(AtomicUsize::new(1)),
            rr_cursor: Arc::new(AtomicUsize::new(0)),
            active_ws: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn reset_connection_metrics(&self) {
        self.ws_discover_calls.store(0, Ordering::SeqCst);
        self.total_ws_connections.store(0, Ordering::SeqCst);
        self.max_concurrent_ws.store(
            self.active_ws_count.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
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

    fn active_conn_ids(&self) -> Vec<usize> {
        let mut ids: Vec<usize> = self.active_ws.lock().unwrap().keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Mimic Feishu's single-delivery push semantics: each event is pushed to at
    /// most ONE active WebSocket connection (round-robin across active sockets).
    fn push_event_frame(&self, frame: Vec<u8>) -> Option<usize> {
        let guard = self.active_ws.lock().unwrap();
        let mut ids: Vec<usize> = guard.keys().copied().collect();
        if ids.is_empty() {
            return None;
        }
        ids.sort_unstable();
        let idx = self.rr_cursor.fetch_add(1, Ordering::SeqCst) % ids.len();
        let conn_id = ids[idx];
        if let Some(tx) = guard.get(&conn_id) {
            if tx.send(WsControl::SendBinary(frame)).is_ok() {
                return Some(conn_id);
            }
        }
        None
    }

    fn push_event_to_conn(&self, conn_id: usize, frame: Vec<u8>) -> bool {
        let guard = self.active_ws.lock().unwrap();
        guard
            .get(&conn_id)
            .is_some_and(|tx| tx.send(WsControl::SendBinary(frame)).is_ok())
    }

    fn drop_all_ws(&self) {
        let guard = self.active_ws.lock().unwrap();
        for tx in guard.values() {
            let _ = tx.send(WsControl::DropConnection);
        }
    }
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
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

fn push_varint(buf: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        buf.push(((value & 0x7f) as u8) | 0x80);
        value >>= 7;
    }
    buf.push(value as u8);
}

fn push_delimited(buf: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    push_varint(buf, (field << 3) | 2);
    push_varint(buf, bytes.len() as u64);
    buf.extend_from_slice(bytes);
}

/// Encode a Feishu pbbp2 binary event frame compatible with `@larksuiteoapi/node-sdk` 1.77.
fn encode_feishu_event_frame(frame_id: &str, envelope: &Value) -> Vec<u8> {
    let mut buf = vec![8, 1, 16, 1, 24, 1, 32, 1];
    let headers = [
        ("type", "event"),
        ("message_id", frame_id),
        ("trace_id", frame_id),
        ("sum", "1"),
        ("seq", "0"),
    ];
    for (k, v) in headers {
        let mut h = Vec::new();
        push_delimited(&mut h, 1, k.as_bytes());
        push_delimited(&mut h, 2, v.as_bytes());
        push_delimited(&mut buf, 5, &h);
    }
    let payload = serde_json::to_vec(envelope).expect("valid JSON envelope");
    push_delimited(&mut buf, 8, &payload);
    buf
}

fn feishu_message_envelope(
    event_id: Option<&str>,
    message_id: Option<&str>,
    chat_id: Option<&str>,
    chat_type: &str,
    text: &str,
    mentions: &[&str],
) -> Value {
    let mut header = serde_json::Map::new();
    header.insert("event_type".into(), json!("im.message.receive_v1"));
    if let Some(eid) = event_id {
        header.insert("event_id".into(), json!(eid));
    }
    let mut message = serde_json::Map::new();
    if let Some(mid) = message_id {
        message.insert("message_id".into(), json!(mid));
    }
    if let Some(cid) = chat_id {
        message.insert("chat_id".into(), json!(cid));
    }
    message.insert("chat_type".into(), json!(chat_type));
    message.insert("message_type".into(), json!("text"));
    message.insert(
        "create_time".into(),
        json!(Utc::now().timestamp_millis().to_string()),
    );
    message.insert("content".into(), json!(json!({ "text": text }).to_string()));
    message.insert(
        "mentions".into(),
        json!(mentions
            .iter()
            .map(|id| json!({ "id": { "open_id": id } }))
            .collect::<Vec<_>>()),
    );
    json!({
        "schema": "2.0",
        "header": header,
        "event": { "message": message }
    })
}

fn encode_ws_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 10);
    out.push(0x80 | (opcode & 0x0f));
    if payload.len() < 126 {
        out.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        out.push(126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

async fn read_ws_frame<R: AsyncReadExt + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 2];
    if let Err(err) = reader.read_exact(&mut head).await {
        if err.kind() == ErrorKind::UnexpectedEof {
            return Ok(None);
        }
        return Err(err);
    }
    let opcode = head[0] & 0x0f;
    let masked = (head[1] & 0x80) != 0;
    let mut len = (head[1] & 0x7f) as u64;
    if len == 126 {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext).await?;
        len = u16::from_be_bytes(ext) as u64;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext).await?;
        len = u64::from_be_bytes(ext);
    }
    let mut mask = [0u8; 4];
    if masked {
        reader.read_exact(&mut mask).await?;
    }
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload).await?;
    if masked {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i % 4];
        }
    }
    Ok(Some((opcode, payload)))
}

async fn handle_mock_ws_client(stream: tokio::net::TcpStream, state: MockFeishuServer) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut ws_key = None;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                if line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((name, val)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("sec-websocket-key") {
                        ws_key = Some(val.trim().to_owned());
                    }
                }
            }
        }
    }
    let Some(key) = ws_key else {
        return;
    };
    let accept_input = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = BASE64_STANDARD.encode(sha1_digest(accept_input.as_bytes()));
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if write_half.write_all(response.as_bytes()).await.is_err() {
        return;
    }

    let conn_id = state.next_conn_id.fetch_add(1, Ordering::SeqCst);
    let (tx, mut rx) = mpsc::unbounded_channel();
    state.total_ws_connections.fetch_add(1, Ordering::SeqCst);
    let active = state.active_ws_count.fetch_add(1, Ordering::SeqCst) + 1;
    state.max_concurrent_ws.fetch_max(active, Ordering::SeqCst);
    state.active_ws.lock().unwrap().insert(conn_id, tx);

    loop {
        tokio::select! {
            ctrl = rx.recv() => {
                match ctrl {
                    Some(WsControl::SendBinary(payload)) => {
                        let frame = encode_ws_frame(0x02, &payload);
                        if write_half.write_all(&frame).await.is_err() {
                            break;
                        }
                    }
                    Some(WsControl::DropConnection) | None => {
                        let _ = write_half.shutdown().await;
                        break;
                    }
                }
            }
            incoming = read_ws_frame(&mut reader) => {
                match incoming {
                    Ok(Some((0x08, _))) | Ok(None) | Err(_) => break,
                    Ok(Some((0x09, payload))) => {
                        let pong = encode_ws_frame(0x0A, &payload);
                        if write_half.write_all(&pong).await.is_err() {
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

async fn handle_feishu_tenant_token(
    State(state): State<MockFeishuServer>,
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
    if app_id != state.expected_app_id || app_secret != state.expected_app_secret {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "code": 10014,
                "msg": format!("invalid app secret {} {}", FS_UPSTREAM_SECRET, app_secret)
            })),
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

async fn handle_feishu_bot_info(
    State(state): State<MockFeishuServer>,
    headers: HeaderMap,
) -> Response {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if auth != format!("Bearer {}", state.tenant_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "code": 99991663, "msg": FS_UPSTREAM_SECRET })),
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

async fn handle_feishu_get_chat(
    State(state): State<MockFeishuServer>,
    headers: HeaderMap,
    AxumPath(chat_id): AxumPath<String>,
) -> Response {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if auth != format!("Bearer {}", state.tenant_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "code": 99991663, "msg": FS_UPSTREAM_SECRET })),
        )
            .into_response();
    }
    state.chat_lookup_calls.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::OK,
        Json(json!({
            "code": 0,
            "data": { "chat_id": chat_id, "name": "Mock Feishu Chat" }
        })),
    )
        .into_response()
}

async fn handle_feishu_ws_endpoint(
    State(state): State<MockFeishuServer>,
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
    if app_id != state.expected_app_id || app_secret != state.expected_app_secret {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "code": 10014, "msg": FS_UPSTREAM_SECRET })),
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

async fn spawn_mock_feishu_server(
    state: MockFeishuServer,
) -> Result<(String, String, JoinHandle<()>, JoinHandle<()>)> {
    let ws_listener = TcpListener::bind("127.0.0.1:0").await?;
    let ws_port = ws_listener.local_addr()?.port() as usize;
    state.ws_port.store(ws_port, Ordering::SeqCst);
    let ws_state = state.clone();
    let ws_handle = tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let conn_state = ws_state.clone();
            tokio::spawn(handle_mock_ws_client(stream, conn_state));
        }
    });

    let http_listener = TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = http_listener.local_addr()?;
    let app = Router::new()
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(handle_feishu_tenant_token),
        )
        .route("/open-apis/bot/v3/info", get(handle_feishu_bot_info))
        .route(
            "/open-apis/im/v1/chats/{chat_id}",
            get(handle_feishu_get_chat),
        )
        .route("/callback/ws/endpoint", post(handle_feishu_ws_endpoint))
        .with_state(state);
    let http_handle = tokio::spawn(async move {
        let _ = axum::serve(http_listener, app).await;
    });
    Ok((
        format!("http://{http_addr}"),
        http_addr.to_string(),
        http_handle,
        ws_handle,
    ))
}

fn node_version_satisfies_feishu_engine(version: &str) -> Result<bool> {
    let mut parts = version.trim().trim_start_matches('v').split('.');
    let major: u32 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("unparseable Node.js major version: {version:?}"))?;
    let minor: u32 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("unparseable Node.js minor version: {version:?}"))?;
    let patch: u32 = parts
        .next()
        .and_then(|s| s.split('-').next())
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("unparseable Node.js patch version: {version:?}"))?;
    Ok(match major {
        22 => (minor, patch) >= (23, 4),
        24 => (minor, patch) >= (22, 1),
        26 => (minor, patch) >= (12, 1),
        m if m > 26 => true,
        _ => false,
    })
}

/// Resolve the real npm-installed `agentinbox-feishu-mcp` executable and verify
/// Node.js satisfies `@holon-run/agentinbox-plugin-feishu`'s `engines.node`
/// (`^22.23.4 || ^24.22.1 || >=26.12.1`). Fails closed whenever Node.js or the
/// installed package bin is absent or invalid — never silently skips and never
/// falls back to copied files.
async fn resolve_installed_feishu_plugin_bin(scratch: &Path) -> Result<PathBuf> {
    let node_out = tokio::process::Command::new("node")
        .args(["-p", "process.versions.node"])
        .output()
        .await
        .with_context(|| {
            format!("Node.js ({FEISHU_PLUGIN_ENGINES_NODE}) is required for Feishu real-plugin integration tests")
        })?;
    ensure!(
        node_out.status.success(),
        "Node.js version check failed (exit {:?})",
        node_out.status.code()
    );
    let version = String::from_utf8(node_out.stdout)?.trim().to_owned();
    ensure!(
        node_version_satisfies_feishu_engine(&version)?,
        "Node.js must satisfy {FEISHU_PLUGIN_ENGINES_NODE} for Feishu real-plugin tests, found {version}"
    );

    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_event_plugin/fixtures/feishu-mcp");
    let pin: Value = serde_json::from_str(&std::fs::read_to_string(
        fixture_dir.join("plugin-pin.json"),
    )?)?;
    let expected_name = pin["packageName"]
        .as_str()
        .context("plugin-pin.json packageName missing")?;
    let expected_version = pin["packageVersion"]
        .as_str()
        .context("plugin-pin.json packageVersion missing")?;

    let installed_bin = match std::env::var_os("HOLON_TEST_FEISHU_MCP_BIN") {
        Some(path) => PathBuf::from(path),
        None => Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/feishu-mcp-plugin/node_modules/.bin/agentinbox-feishu-mcp"),
    };
    ensure!(
        installed_bin.is_file(),
        "Installed {expected_name}@{expected_version} binary missing at {}. \
         Install the pinned npm package from tests/mcp_event_plugin/fixtures/feishu-mcp/ \
         via `npm ci --engine-strict --omit=dev --ignore-scripts` \
         (missing package must fail closed; never skipped).",
        installed_bin.display()
    );

    use std::os::unix::fs::PermissionsExt;
    let bin_mode = std::fs::metadata(&installed_bin)?.permissions().mode();
    ensure!(
        bin_mode & 0o111 != 0,
        "Installed Feishu plugin binary is not executable: {}",
        installed_bin.display()
    );

    // Verify installed package manifest and ensure the resolved binary stays
    // strictly inside `node_modules/@holon-run/agentinbox-plugin-feishu`.
    let node_modules_dir = installed_bin
        .parent()
        .and_then(Path::parent)
        .with_context(|| {
            format!(
                "expected installed binary under node_modules/.bin/, got {}",
                installed_bin.display()
            )
        })?;
    let pkg_dir = expected_name
        .split('/')
        .fold(node_modules_dir.to_path_buf(), |acc, seg| acc.join(seg));
    let installed_pkg: Value = serde_json::from_str(
        &std::fs::read_to_string(pkg_dir.join("package.json")).with_context(|| {
            format!(
                "installed package manifest missing under {}",
                pkg_dir.display()
            )
        })?,
    )?;
    ensure!(
        installed_pkg["name"].as_str() == Some(expected_name),
        "installed package name mismatch: expected {expected_name}, got {:?}",
        installed_pkg["name"]
    );
    ensure!(
        installed_pkg["version"].as_str() == Some(expected_version),
        "installed package version mismatch: expected {expected_version}, got {:?}",
        installed_pkg["version"]
    );
    let canonical_pkg_dir = std::fs::canonicalize(&pkg_dir)?;
    let canonical_bin = std::fs::canonicalize(&installed_bin)?;
    ensure!(
        canonical_bin != canonical_pkg_dir && canonical_bin.starts_with(&canonical_pkg_dir),
        "installed binary {} resolves outside package directory ({})",
        installed_bin.display(),
        canonical_bin.display()
    );

    // Launcher filename `agentinbox-feishu-mcp` ensures Holon's
    // `derive_trusted_provider_id` resolves trusted_provider_id = "feishu-mcp"
    // while keeping loopback proxy bypass scoped to this test child.
    let launcher = scratch.join("agentinbox-feishu-mcp");
    let escaped_bin = installed_bin.to_string_lossy().replace('\'', "'\\''");
    let script = format!(
        "#!/bin/sh\nexport NO_PROXY='127.0.0.1,localhost'\nexport no_proxy='127.0.0.1,localhost'\nexec '{escaped_bin}' \"$@\"\n",
    );
    std::fs::write(&launcher, script)?;
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))?;
    Ok(launcher)
}

fn feishu_credential_profile(app_secret: &str) -> CredentialProfileFile {
    let mut profile = CredentialProfileFile::new(CredentialKind::ApiKey, String::new());
    profile.fields.insert("app_id".into(), FS_APP_ID.into());
    profile
        .fields
        .insert("app_secret".into(), app_secret.into());
    profile
}

fn feishu_stdio_connector(
    launcher: &Path,
    api_base: &str,
    credential_profile: &str,
    extra_env: &[(&str, &str)],
) -> ConnectorInstanceConfigFile {
    let mut env = BTreeMap::new();
    env.insert("FEISHU_APP_ID".to_owned(), "{{app_id}}".to_owned());
    env.insert("FEISHU_APP_SECRET".to_owned(), "{{app_secret}}".to_owned());
    env.insert("FEISHU_API_BASE".to_owned(), api_base.to_owned());
    env.insert("FEISHU_POLL_INTERVAL_MS".to_owned(), "25".to_owned());
    for &(k, v) in extra_env {
        env.insert(k.to_owned(), v.to_owned());
    }
    serde_json::from_value(json!({
        "transport": "stdio",
        "program": launcher.to_string_lossy(),
        "args": [],
        "description": "Real npm-installed agentinbox-feishu-mcp stdio connector",
        "credential_profile": credential_profile,
        "env": env,
        "enabled": true,
        "min_poll_interval_ms": 25
    }))
    .expect("valid feishu stdio ConnectorInstanceConfigFile")
}

fn grant_feishu(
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
            .map(|&name| McpEventBindingConfigFile {
                event_name: name.to_owned(),
                allowed_arguments: BTreeMap::new(),
                allowed_delivery: vec!["poll".to_owned()],
            })
            .collect(),
        tools: tools.iter().map(|&t| t.to_owned()).collect(),
    }
}

async fn fs_read_entries(
    host: &RuntimeHost,
    agent: &str,
) -> Result<Vec<(String, String, WakeClass, String)>> {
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
            .map(|e| {
                let entry_json = serde_json::to_string(&e.latest).unwrap_or_default();
                let detail_json = store
                    .read_entry_detail(&owner, &e.latest.entry.entry_id)
                    .ok()
                    .and_then(|d| serde_json::to_string(&d).ok())
                    .unwrap_or_default();
                (
                    e.latest.external_event_id.unwrap_or_default(),
                    e.latest.event_name,
                    e.latest.wake_class,
                    format!("{entry_json}\n{detail_json}"),
                )
            })
            .collect())
    })
    .await
}

async fn fs_read_event_ids(host: &RuntimeHost, agent: &str) -> Result<Vec<String>> {
    Ok(fs_read_entries(host, agent)
        .await?
        .into_iter()
        .map(|(id, _, _, _)| id)
        .collect())
}

async fn fs_wait_until<F, Fut>(label: &str, mut cond: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    tokio::time::timeout(Duration::from_secs(15), async {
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

async fn fs_wait_for_event_count(
    host: &RuntimeHost,
    agent: &str,
    expected: usize,
) -> Result<Vec<String>> {
    fs_wait_until(
        &format!("{agent} to have >= {expected} inbox entries"),
        || async { Ok(fs_read_event_ids(host, agent).await?.len() >= expected) },
    )
    .await?;
    fs_read_event_ids(host, agent).await
}

fn assert_no_feishu_secret_leaked(haystack: &str, label: &str) {
    assert!(
        !haystack.contains(FS_APP_SECRET),
        "{label} must never leak Feishu app_secret"
    );
    assert!(
        !haystack.contains(FS_BAD_APP_SECRET),
        "{label} must never leak invalid Feishu app_secret"
    );
    assert!(
        !haystack.contains(FS_TENANT_TOKEN),
        "{label} must never leak Feishu tenant_access_token"
    );
    assert!(
        !haystack.contains(FS_UPSTREAM_SECRET),
        "{label} must never leak raw upstream error body"
    );
}

#[test]
fn feishu_pinned_npm_manifest_and_lockfile_are_valid() -> Result<()> {
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_event_plugin/fixtures/feishu-mcp");

    // Guardrail: no copied plugin JS artifacts or local SDK shim may be checked in.
    for entry in std::fs::read_dir(&fixture_dir)? {
        let path = entry?.path();
        assert_ne!(
            path.extension().and_then(|e| e.to_str()),
            Some("js"),
            "copied plugin JS must not exist in fixture dir: {}",
            path.display()
        );
        assert_ne!(
            path.file_name().and_then(|n| n.to_str()),
            Some("sdk_shim"),
            "offline SDK shim must not exist in fixture dir"
        );
    }

    let pin: Value = serde_json::from_str(&std::fs::read_to_string(
        fixture_dir.join("plugin-pin.json"),
    )?)?;
    assert_eq!(pin["schemaVersion"], 1);
    assert_eq!(pin["issue"], "holon-run/holon#5478");
    assert_eq!(pin["packageName"], "@holon-run/agentinbox-plugin-feishu");
    let version = pin["packageVersion"]
        .as_str()
        .context("packageVersion must be a string")?;
    assert!(
        !version.is_empty() && !version.starts_with('^') && !version.starts_with('~'),
        "packageVersion must be an exact semver string, got {version:?}"
    );
    assert_eq!(pin["binName"], "agentinbox-feishu-mcp");
    assert_eq!(pin["contractVersion"], 1);
    assert_eq!(pin["consumptionMode"], "exclusive_single_consumer");
    assert_eq!(pin["recoveryMode"], "live_only");
    assert_eq!(
        pin["sourceRepository"],
        "https://github.com/holon-run/agentinbox"
    );
    assert_eq!(pin["sourceDirectory"], "plugins/feishu-mcp");
    assert_eq!(pin["sourceBranch"], "main");
    let commit = pin["sourceCommit"]
        .as_str()
        .context("sourceCommit must be a string")?;
    assert!(
        commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit()),
        "sourceCommit must be a full 40-char git commit SHA, got {commit:?}"
    );
    assert_eq!(pin["registry"], "https://registry.npmjs.org");
    assert_eq!(pin["lockfile"], "package-lock.json");
    assert_eq!(pin["binEnv"], "HOLON_TEST_FEISHU_MCP_BIN");
    assert!(
        pin["sourceTag"]
            .as_str()
            .is_some_and(|tag| tag.starts_with("feishu-mcp-v")),
        "sourceTag must record release tag metadata"
    );

    let pkg: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_dir.join("package.json"))?)?;
    assert_eq!(
        pkg["dependencies"]["@holon-run/agentinbox-plugin-feishu"].as_str(),
        Some(version),
        "package.json must pin exact version matching plugin-pin.json"
    );

    // Fail closed unless `@holon-run/agentinbox-plugin-feishu` is locked with a
    // verified registry `sha512-...` integrity hash in package-lock.json.
    assert_eq!(
        pin["integrityStatus"].as_str(),
        Some("locked"),
        "plugin-pin.json integrityStatus must be 'locked' (currently {:?})",
        pin["integrityStatus"]
    );
    let integrity = pin["integrity"]
        .as_str()
        .context("plugin-pin.json integrity must be a locked sha512 SRI string")?;
    assert!(
        integrity.starts_with("sha512-") && integrity.len() > 20,
        "plugin-pin.json integrity must be a sha512 SRI hash, got {integrity:?}"
    );
    let tarball_url = pin["tarballUrl"]
        .as_str()
        .context("tarballUrl must be a string")?;
    assert!(
        tarball_url
            .starts_with("https://registry.npmjs.org/@holon-run/agentinbox-plugin-feishu/-/"),
        "tarballUrl must point to npm registry, got {tarball_url:?}"
    );

    let lock_path = fixture_dir.join("package-lock.json");
    ensure!(
        lock_path.is_file(),
        "package-lock.json missing at {}",
        lock_path.display()
    );
    let lock: Value = serde_json::from_str(&std::fs::read_to_string(&lock_path)?)?;
    assert!(
        lock["lockfileVersion"].as_u64().unwrap_or(0) >= 3,
        "package-lock.json must use lockfileVersion >= 3"
    );
    let packages = lock["packages"]
        .as_object()
        .context("package-lock.json packages map missing")?;
    assert_eq!(
        packages
            .get("")
            .and_then(|root| root["dependencies"]["@holon-run/agentinbox-plugin-feishu"].as_str()),
        Some(version),
        "package-lock.json root dependency must match exact pinned version"
    );
    let locked_entry = packages
        .get("node_modules/@holon-run/agentinbox-plugin-feishu")
        .context("package-lock.json missing node_modules/@holon-run/agentinbox-plugin-feishu")?;
    assert_eq!(locked_entry["version"].as_str(), Some(version));
    assert_eq!(locked_entry["resolved"].as_str(), Some(tarball_url));
    assert_eq!(locked_entry["integrity"].as_str(), Some(integrity));
    assert_eq!(
        locked_entry["bin"]["agentinbox-feishu-mcp"].as_str(),
        Some("dist/src/server.js")
    );
    assert_eq!(
        locked_entry["engines"]["node"].as_str(),
        Some(FEISHU_PLUGIN_ENGINES_NODE)
    );

    // Every transitive runtime package in package-lock.json must come from the
    // official npm registry and carry a locked sha512 integrity hash.
    let mut transitive_count = 0usize;
    for (pkg_key, entry) in packages {
        if pkg_key.is_empty() {
            continue;
        }
        transitive_count += 1;
        let resolved = entry["resolved"]
            .as_str()
            .with_context(|| format!("package-lock.json entry {pkg_key} missing resolved URL"))?;
        assert!(
            resolved.starts_with("https://registry.npmjs.org/"),
            "package-lock.json entry {pkg_key} must resolve from https://registry.npmjs.org/, got {resolved:?}"
        );
        let entry_integrity = entry["integrity"]
            .as_str()
            .with_context(|| format!("package-lock.json entry {pkg_key} missing integrity"))?;
        assert!(
            entry_integrity.starts_with("sha512-") && entry_integrity.len() > 20,
            "package-lock.json entry {pkg_key} must have a sha512 SRI integrity hash, got {entry_integrity:?}"
        );
    }
    assert!(
        transitive_count >= 2,
        "expected @holon-run/agentinbox-plugin-feishu plus runtime dependencies in package-lock.json"
    );
    Ok(())
}

/// Spawn a raw plugin child process over stdio to demonstrate multi-connection
/// competition when two legacy/uncoordinated collectors connect to the same app.
async fn spawn_raw_competing_plugin(
    launcher: &Path,
    api_base: &str,
) -> Result<(
    tokio::process::Child,
    tokio::process::ChildStdin,
    BufReader<tokio::process::ChildStdout>,
)> {
    let mut child = tokio::process::Command::new(launcher)
        .env("FEISHU_APP_ID", FS_APP_ID)
        .env("FEISHU_APP_SECRET", FS_APP_SECRET)
        .env("FEISHU_API_BASE", api_base)
        .env("FEISHU_POLL_INTERVAL_MS", "20")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    Ok((child, stdin, stdout))
}

async fn stdio_rpc(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut BufReader<tokio::process::ChildStdout>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(15), async {
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        stdin.write_all(format!("{}\n", req).as_bytes()).await?;
        stdin.flush().await?;
        let mut line = String::new();
        let bytes = stdout.read_line(&mut line).await?;
        ensure!(
            bytes > 0,
            "plugin closed stdout before responding to {method}"
        );
        let parsed: Value = serde_json::from_str(&line)?;
        Ok::<Value, anyhow::Error>(parsed)
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for stdio RPC response to {method}"))?
}

#[tokio::test]
async fn feishu_real_plugin_competition_single_receiver_routing_auth_missing_fields_and_redelivery(
) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let launcher = resolve_installed_feishu_plugin_bin(scratch.path()).await?;

    let mock = MockFeishuServer::new();
    let (api_base, _api_host, http_srv, ws_srv) = spawn_mock_feishu_server(mock.clone()).await?;

    // Part 1: Demonstrate multi-connection competition with TWO separate real plugin processes
    // connected to the same Feishu app — each competing receiver gets only half the events!
    {
        let (mut c1, mut in1, mut out1) = spawn_raw_competing_plugin(&launcher, &api_base).await?;
        let (mut c2, mut in2, mut out2) = spawn_raw_competing_plugin(&launcher, &api_base).await?;

        let b1 = stdio_rpc(
            &mut in1,
            &mut out1,
            1,
            "events/collect",
            json!({ "schemaVersion": 1, "streamId": "live_events", "intakeArguments": {}, "cursor": null }),
        )
        .await?;
        let b2 = stdio_rpc(
            &mut in2,
            &mut out2,
            1,
            "events/collect",
            json!({ "schemaVersion": 1, "streamId": "live_events", "intakeArguments": {}, "cursor": null }),
        )
        .await?;
        let cur1 = b1["result"]["cursor"]
            .as_str()
            .context("missing cursor from competing plugin 1")?
            .to_owned();
        let cur2 = b2["result"]["cursor"]
            .as_str()
            .context("missing cursor from competing plugin 2")?
            .to_owned();

        fs_wait_until("both competing plugin processes connected", || async {
            Ok(mock.active_ws_count() == 2)
        })
        .await?;
        tokio::time::sleep(Duration::from_millis(50)).await;

        for i in 0..4 {
            let env = feishu_message_envelope(
                Some(&format!("comp_{i}")),
                Some(&format!("om_comp_{i}")),
                Some("oc_alpha"),
                "group",
                "competing",
                &[],
            );
            mock.push_event_frame(encode_feishu_event_frame(&format!("comp_{i}"), &env));
        }

        let mut seen1 = 0usize;
        let mut seen2 = 0usize;
        let mut cursor1 = cur1;
        let mut cursor2 = cur2;
        tokio::time::timeout(Duration::from_secs(15), async {
            while seen1 + seen2 < 4 {
                let r1 = stdio_rpc(
                    &mut in1,
                    &mut out1,
                    2,
                    "events/collect",
                    json!({ "schemaVersion": 1, "streamId": "live_events", "intakeArguments": {}, "cursor": cursor1 }),
                )
                .await?;
                if let Some(arr) = r1["result"]["events"].as_array() {
                    seen1 += arr.len();
                }
                if let Some(next) = r1["result"]["cursor"].as_str().filter(|s| !s.is_empty()) {
                    cursor1 = next.to_owned();
                }
                let r2 = stdio_rpc(
                    &mut in2,
                    &mut out2,
                    2,
                    "events/collect",
                    json!({ "schemaVersion": 1, "streamId": "live_events", "intakeArguments": {}, "cursor": cursor2 }),
                )
                .await?;
                if let Some(arr) = r2["result"]["events"].as_array() {
                    seen2 += arr.len();
                }
                if let Some(next) = r2["result"]["cursor"].as_str().filter(|s| !s.is_empty()) {
                    cursor2 = next.to_owned();
                }
                if seen1 + seen2 < 4 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
            Ok::<(), anyhow::Error>(())
        })
        .await??;
        assert_eq!(seen1, 2, "competing receiver 1 misses half the events");
        assert_eq!(seen2, 2, "competing receiver 2 misses half the events");

        drop(in1);
        drop(in2);
        let _ = c1.kill().await;
        let _ = c2.kill().await;
        fs_wait_until("competing WS connections closed", || async {
            Ok(mock.active_ws_count() == 0)
        })
        .await?;
    }

    // Reset connection metrics for Part 2: New exclusive path MUST open at most ONE receiver!
    mock.reset_connection_metrics();

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let mut creds = CredentialStoreFile::default();
    creds.profiles.insert(
        "feishu-app-cred".into(),
        feishu_credential_profile(FS_APP_SECRET),
    );
    creds.profiles.insert(
        "feishu-bad-cred".into(),
        feishu_credential_profile(FS_BAD_APP_SECRET),
    );
    save_credential_store_at(&credential_store_path(&config.home_dir), &creds)?;

    // Two connector aliases pointing to the SAME verified Feishu app, plus one bad-secret alias
    // to verify upstream 401 failures are redacted without leaking secrets or opening WS.
    config.stored_config.connectors.instances.insert(
        "feishu-ops".into(),
        feishu_stdio_connector(&launcher, &api_base, "feishu-app-cred", &[]),
    );
    config.stored_config.connectors.instances.insert(
        "feishu-dev".into(),
        feishu_stdio_connector(&launcher, &api_base, "feishu-app-cred", &[]),
    );
    config.stored_config.connectors.instances.insert(
        "feishu-bad-auth".into(),
        feishu_stdio_connector(&launcher, &api_base, "feishu-bad-cred", &[]),
    );
    config.stored_config.connectors.bindings.extend([
        grant_feishu(
            FS_AGENT_A,
            "feishu-ops",
            &["feishu.chat.messages"],
            &["get_chat"],
        ),
        grant_feishu(
            FS_AGENT_A,
            "feishu-bad-auth",
            &["feishu.chat.messages"],
            &[],
        ),
        grant_feishu(FS_AGENT_B, "feishu-dev", &["feishu.chat.messages"], &[]),
        grant_feishu(FS_AGENT_C, "feishu-dev", &["feishu.chat.messages"], &[]),
        grant_feishu(FS_AGENT_M, "feishu-ops", &["feishu.mentions"], &[]),
        grant_feishu(FS_AGENT_ALL, "feishu-dev", &["feishu.chat.messages"], &[]),
        // FS_AGENT_UNGRANTED only has `feishu.mentions`, NEVER `feishu.chat.messages`.
        grant_feishu(FS_AGENT_UNGRANTED, "feishu-ops", &["feishu.mentions"], &[]),
    ]);
    support::persist_reload_config(&mut config)?;

    let host = RuntimeHost::new(config.clone())?;
    host.mount_inbox().await?;
    for agent in [
        FS_AGENT_A,
        FS_AGENT_B,
        FS_AGENT_C,
        FS_AGENT_M,
        FS_AGENT_ALL,
        FS_AGENT_UNGRANTED,
    ] {
        host.create_named_agent(agent, None).await?;
    }

    // Tool calls must execute the real plugin path and MUST NOT start any WebSocket receiver.
    let chat_res = host
        .mcp_call_tool(
            FS_AGENT_A,
            "feishu-ops",
            "get_chat",
            Some(json!({ "chatId": "oc_alpha" })),
        )
        .await?;
    assert!(!chat_res.is_error);
    let structured = chat_res
        .structured_content
        .as_ref()
        .context("get_chat must return structured_content")?;
    assert_eq!(structured["chat"]["chatId"], "oc_alpha");
    assert_eq!(structured["chat"]["name"], "Mock Feishu Chat");
    assert_eq!(
        mock.ws_discover_count(),
        0,
        "tools/call must never open a WebSocket receiver"
    );

    // Upstream 401 auth failure on `events/resolve` must fail closed without leaking secrets
    // and without opening any WebSocket connection.
    let auth_err = host
        .mcp_add_subscription(
            FS_AGENT_A,
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("feishu-bad-auth".into()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_alpha" }))?,
                ..Default::default()
            },
        )
        .await
        .expect_err("bad app_secret must fail closed on events/resolve");
    assert_no_feishu_secret_leaked(&auth_err.to_string(), "upstream 401 resolve error");
    assert_eq!(
        mock.ws_discover_count(),
        0,
        "failed events/resolve must not open a WebSocket receiver"
    );

    // Unauthorized `allChats: true` MUST fail closed (never grants access).
    let ungranted_err = host
        .mcp_add_subscription(
            FS_AGENT_UNGRANTED,
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("feishu-ops".into()),
                arguments: serde_json::from_value(json!({ "allChats": true }))?,
                ..Default::default()
            },
        )
        .await
        .expect_err("ungranted agent must not subscribe with allChats: true");
    assert!(!ungranted_err.to_string().is_empty());

    // Missing selection on `feishu.chat.messages` (`{}`) MUST fail closed.
    let empty_err = host
        .mcp_add_subscription(
            FS_AGENT_A,
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("feishu-ops".into()),
                arguments: serde_json::from_value(json!({}))?,
                ..Default::default()
            },
        )
        .await
        .expect_err("empty arguments on feishu.chat.messages must fail closed");
    assert!(!empty_err.to_string().is_empty());

    // Attach 5 authorized subscriptions across two aliases (`feishu-ops` & `feishu-dev`),
    // two groups (`oc_alpha` & `oc_beta`), same group (`oc_alpha`: A & C), cross-descriptor
    // mention (`feishu.mentions`: M), and authorized `allChats: true` (ALL).
    let _sub_a = host
        .mcp_add_subscription(
            FS_AGENT_A,
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("feishu-ops".into()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_alpha" }))?,
                ..Default::default()
            },
        )
        .await?;
    assert!(mock.bot_info_count() >= 1);

    let _sub_b = host
        .mcp_add_subscription(
            FS_AGENT_B,
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("feishu-dev".into()),
                arguments: serde_json::from_value(json!({ "chatIds": ["oc_beta"] }))?,
                ..Default::default()
            },
        )
        .await?;
    let _sub_c = host
        .mcp_add_subscription(
            FS_AGENT_C,
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("feishu-dev".into()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_alpha" }))?,
                ..Default::default()
            },
        )
        .await?;
    let _sub_m = host
        .mcp_add_subscription(
            FS_AGENT_M,
            McpSubscriptionAddRequest {
                event_name: "feishu.mentions".into(),
                connector_id: Some("feishu-ops".into()),
                arguments: serde_json::from_value(json!({}))?,
                ..Default::default()
            },
        )
        .await?;
    let _sub_all = host
        .mcp_add_subscription(
            FS_AGENT_ALL,
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("feishu-dev".into()),
                arguments: serde_json::from_value(json!({ "allChats": true }))?,
                ..Default::default()
            },
        )
        .await?;

    // Wait for the single live WS receiver and all 5 subscribers on one shared stream.
    fs_wait_until("single Feishu WS connected with 5 subscribers", || async {
        let diag = host.mcp_exclusive_source_diagnostics().await?;
        Ok(mock.active_ws_count() == 1
            && diag
                .streams
                .iter()
                .any(|s| s.active && s.active_subscribers == 5 && s.committed_batches >= 2))
    })
    .await?;

    let diag = host.mcp_exclusive_source_diagnostics().await?;
    assert_eq!(
        diag.hosts.len(),
        1,
        "aliases and descriptors must share 1 Source Host"
    );
    assert_eq!(
        diag.streams.len(),
        1,
        "aliases and descriptors must share 1 live_events stream"
    );
    let host_key = &diag.hosts[0].exclusive_host_key;
    assert!(
        host_key.contains("feishu-mcp")
            && host_key.contains("feishu_app")
            && host_key.contains(FS_APP_ID),
        "unexpected exclusive_host_key: {host_key}"
    );
    assert!(!host_key.contains("feishu-ops") && !host_key.contains("feishu-dev"));
    assert_eq!(mock.max_concurrent_ws(), 1);
    assert_no_feishu_secret_leaked(&serde_json::to_string(&diag)?, "exclusive diagnostics");

    // Push test events over the single WS receiver:
    // 1) Group oc_alpha mentioning bot -> hits A (windowed), C (windowed), M (immediate), ALL (windowed); NOT B.
    let ev1 = feishu_message_envelope(
        Some("ev_alpha_mention"),
        Some("om_alpha_1"),
        Some("oc_alpha"),
        "group",
        "@bot deploy check",
        &[FS_BOT_OPEN_ID],
    );
    mock.push_event_frame(encode_feishu_event_frame("f1", &ev1));
    // Redelivery of the exact same event_id -> deduplicated ONCE at source!
    mock.push_event_frame(encode_feishu_event_frame("f1_dup", &ev1));

    // 2) Group oc_beta WITHOUT event_id -> safe fallback `feishu:message:om_beta_fb` -> hits B and ALL.
    let ev2 = feishu_message_envelope(
        None,
        Some("om_beta_fb"),
        Some("oc_beta"),
        "group",
        "beta update",
        &[],
    );
    mock.push_event_frame(encode_feishu_event_frame("f2", &ev2));

    // 3) Message with MISSING chat_id -> fails closed on filtered routes (A, B, C, M); hits ONLY authorized ALL!
    let ev3 = feishu_message_envelope(
        Some("ev_missing_chat"),
        Some("om_nochat"),
        None,
        "group",
        "missing chat_id",
        &[],
    );
    mock.push_event_frame(encode_feishu_event_frame("f3", &ev3));

    // 4) Unidentifiable message (neither event_id nor message_id) -> quarantined at plugin, never delivered!
    let ev4 = feishu_message_envelope(None, None, Some("oc_alpha"), "group", "no identity", &[]);
    mock.push_event_frame(encode_feishu_event_frame("f4", &ev4));

    // 5) Follow-up sentinel in oc_alpha so we know all prior frames have been processed.
    let ev5 = feishu_message_envelope(
        Some("ev_alpha_plain"),
        Some("om_alpha_2"),
        Some("oc_alpha"),
        "group",
        "plain alpha follow-up",
        &[],
    );
    mock.push_event_frame(encode_feishu_event_frame("f5", &ev5));

    assert_eq!(
        fs_wait_for_event_count(&host, FS_AGENT_A, 2).await?,
        vec![
            "feishu:event:ev_alpha_mention",
            "feishu:event:ev_alpha_plain"
        ]
    );
    assert_eq!(
        fs_wait_for_event_count(&host, FS_AGENT_C, 2).await?,
        vec![
            "feishu:event:ev_alpha_mention",
            "feishu:event:ev_alpha_plain"
        ]
    );
    assert_eq!(
        fs_wait_for_event_count(&host, FS_AGENT_B, 1).await?,
        vec!["feishu:message:om_beta_fb"]
    );
    assert_eq!(
        fs_wait_for_event_count(&host, FS_AGENT_M, 1).await?,
        vec!["feishu:event:ev_alpha_mention"]
    );
    assert_eq!(
        fs_wait_for_event_count(&host, FS_AGENT_ALL, 4).await?,
        vec![
            "feishu:event:ev_alpha_mention",
            "feishu:message:om_beta_fb",
            "feishu:event:ev_missing_chat",
            "feishu:event:ev_alpha_plain",
        ]
    );

    // Cross-descriptor projection isolation: A got `feishu.chat.messages` + Windowed,
    // while M got `feishu.mentions` + Immediate, and neither leaked routingKeys/descriptorHints!
    let a_entries = fs_read_entries(&host, FS_AGENT_A).await?;
    let m_entries = fs_read_entries(&host, FS_AGENT_M).await?;
    assert_eq!(a_entries[0].1, "feishu.chat.messages");
    assert_eq!(a_entries[0].2, WakeClass::Windowed);
    assert_eq!(m_entries[0].1, "feishu.mentions");
    assert_eq!(m_entries[0].2, WakeClass::Immediate);
    for (_, _, _, text) in a_entries.iter().chain(m_entries.iter()) {
        assert!(
            !text.contains("routingKeys")
                && !text.contains("eligibleDescriptors")
                && !text.contains("descriptorHints")
        );
        assert_no_feishu_secret_leaked(text, "agent-visible entry and payload");
    }

    // Independent ACK: A ACKs its entries; C remains unread.
    host.with_inbox(|store| store.ack_through(FS_AGENT_A, 1, Utc::now()))
        .await?;
    let c_unread = host
        .with_inbox(|store| Ok(store.agent_status(FS_AGENT_C)?.unread_count))
        .await?;
    assert_eq!(c_unread, 2);

    assert_eq!(
        mock.max_concurrent_ws(),
        1,
        "new exclusive path must keep <= 1 receiver"
    );
    assert_eq!(
        mock.ws_discover_count(),
        1,
        "only 1 WS endpoint discovery for 5 subscriptions"
    );

    host.shutdown().await?;
    http_srv.abort();
    ws_srv.abort();
    Ok(())
}

#[tokio::test]
async fn feishu_real_plugin_gaps_pending_restart_disable_isolation_and_reconnect_fencing(
) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let launcher = resolve_installed_feishu_plugin_bin(scratch.path()).await?;

    let mock = MockFeishuServer::new();
    let (api_base, _api_host, http_srv, ws_srv) = spawn_mock_feishu_server(mock.clone()).await?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let mut creds = CredentialStoreFile::default();
    creds.profiles.insert(
        "feishu-app-cred".into(),
        feishu_credential_profile(FS_APP_SECRET),
    );
    save_credential_store_at(&credential_store_path(&config.home_dir), &creds)?;

    // Two connector aliases sharing one Feishu app, with small ring buffer (capacity = 1)
    // and 300ms collect cadence so a burst of 3 frames deterministically overflows the ring buffer
    // while retaining only `ev_ov_3`, which fits in A's `max_unread_count = 1` quota.
    let extra_env = [
        ("FEISHU_LIVE_BUFFER_CAPACITY", "1"),
        ("FEISHU_POLL_INTERVAL_MS", "300"),
    ];
    config.stored_config.connectors.instances.insert(
        "feishu-ops".into(),
        feishu_stdio_connector(&launcher, &api_base, "feishu-app-cred", &extra_env),
    );
    config.stored_config.connectors.instances.insert(
        "feishu-dev".into(),
        feishu_stdio_connector(&launcher, &api_base, "feishu-app-cred", &extra_env),
    );
    config.stored_config.connectors.bindings.extend([
        grant_feishu(FS_AGENT_A, "feishu-ops", &["feishu.chat.messages"], &[]),
        grant_feishu(FS_AGENT_B, "feishu-dev", &["feishu.chat.messages"], &[]),
    ]);
    support::persist_reload_config(&mut config)?;

    let tight_inbox = InboxConfig {
        max_unread_count: 1,
        max_pending_deliveries_per_stream: 16,
        ..InboxConfig::default()
    };
    let host1 = RuntimeHost::new(config.clone())?;
    host1.mount_inbox_with_config(tight_inbox.clone()).await?;
    host1.create_named_agent(FS_AGENT_A, None).await?;
    host1.create_named_agent(FS_AGENT_B, None).await?;

    let sub_a = host1
        .mcp_add_subscription(
            FS_AGENT_A,
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("feishu-ops".into()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_alpha" }))?,
                ..Default::default()
            },
        )
        .await?;
    let sub_b = host1
        .mcp_add_subscription(
            FS_AGENT_B,
            McpSubscriptionAddRequest {
                event_name: "feishu.chat.messages".into(),
                connector_id: Some("feishu-dev".into()),
                arguments: serde_json::from_value(json!({ "chatId": "oc_alpha" }))?,
                ..Default::default()
            },
        )
        .await?;

    fs_wait_until("single WS active with A & B", || async {
        let diag = host1.mcp_exclusive_source_diagnostics().await?;
        Ok(mock.active_ws_count() == 1
            && diag
                .streams
                .iter()
                .any(|s| s.active && s.active_subscribers == 2 && s.committed_batches >= 2))
    })
    .await?;

    let initial_conn_id = mock.active_conn_ids()[0];

    // 1) Initial live event `ev_1` fills B's inbox (max_unread_count = 1), while A ACKs it.
    let ev1 = feishu_message_envelope(
        Some("ev_1"),
        Some("om_1"),
        Some("oc_alpha"),
        "group",
        "before disconnect",
        &[],
    );
    mock.push_event_frame(encode_feishu_event_frame("g1", &ev1));
    assert_eq!(
        fs_wait_for_event_count(&host1, FS_AGENT_A, 1).await?,
        vec!["feishu:event:ev_1"]
    );
    assert_eq!(
        fs_wait_for_event_count(&host1, FS_AGENT_B, 1).await?,
        vec!["feishu:event:ev_1"]
    );
    host1
        .with_inbox(|store| store.ack_through(FS_AGENT_A, 1, Utc::now()))
        .await?;

    // 2) Live disconnect -> visible non-replayable `live_disconnect` gap -> normal reconnect
    //    replaces the socket without resurrecting the old WS connection!
    mock.drop_all_ws();
    fs_wait_until(
        "live_disconnect gap recorded and WS reconnected",
        || async {
            let diag = host1.mcp_exclusive_source_diagnostics().await?;
            Ok(mock.active_ws_count() == 1
                && mock.total_ws_connections() >= 2
                && diag.streams.iter().any(|s| {
                    s.gap_detected
                        && s.last_gap_kind.as_deref() == Some("live_disconnect")
                        && s.last_gap_replayable == Some(false)
                }))
        },
    )
    .await?;

    let reconnected_conn_id = mock.active_conn_ids()[0];
    assert_ne!(
        reconnected_conn_id, initial_conn_id,
        "reconnect must use a new socket"
    );
    assert!(
        !mock.push_event_to_conn(initial_conn_id, encode_feishu_event_frame("stale", &ev1)),
        "old WS connection must remain dead and never be resurrected"
    );
    assert_eq!(mock.max_concurrent_ws(), 1);

    let doctor_disconnect = host1
        .mcp_subscription_diagnostics(FS_AGENT_A, Some(&sub_a.binding_id))
        .await?;
    assert!(doctor_disconnect[0].gap_detected);
    assert_no_feishu_secret_leaked(
        &serde_json::to_string(&doctor_disconnect)?,
        "doctor after live_disconnect",
    );

    // 3) Buffer overflow: push 3 events in a single burst against capacity=1 ring buffer!
    //    Wait for a fresh committed batch right before bursting so the reconnected WS is ready
    //    and the full 300ms poll window is open.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let batches_before_burst =
        host1.mcp_exclusive_source_diagnostics().await?.streams[0].committed_batches;
    fs_wait_until("poll tick aligned before overflow burst", || async {
        let diag = host1.mcp_exclusive_source_diagnostics().await?;
        Ok(diag.streams[0].committed_batches > batches_before_burst)
    })
    .await?;
    for i in 1..=3 {
        let ev = feishu_message_envelope(
            Some(&format!("ev_ov_{i}")),
            Some(&format!("om_ov_{i}")),
            Some("oc_alpha"),
            "group",
            &format!("overflow burst {i}"),
            &[],
        );
        mock.push_event_frame(encode_feishu_event_frame(&format!("ov_{i}"), &ev));
    }

    fs_wait_until(
        "buffer_overflow gap recorded and retained tail delivered to A",
        || async {
            let diag = host1.mcp_exclusive_source_diagnostics().await?;
            let a_ids = fs_read_event_ids(&host1, FS_AGENT_A).await?;
            Ok(diag.streams.iter().any(|s| {
                s.gap_detected
                    && s.last_gap_kind.as_deref() == Some("buffer_overflow")
                    && s.last_gap_replayable == Some(false)
            }) && a_ids == vec!["feishu:event:ev_1", "feishu:event:ev_ov_3"])
        },
    )
    .await?;

    // Because B's inbox is full (max_unread_count = 1), B still has `ev_ov_3` staged as a
    // committed pending delivery in `inbox.db`!
    fs_wait_until(
        "B has committed pending deliveries waiting before restart",
        || async {
            let diag = host1.mcp_exclusive_source_diagnostics().await?;
            Ok(diag.streams.iter().any(|s| s.pending_delivery_count >= 1))
        },
    )
    .await?;
    let a_count_before_restart = fs_read_event_ids(&host1, FS_AGENT_A).await?.len();

    // 4) Full daemon + plugin restart: `host1` shuts down, `host2` restarts over the same `inbox.db`
    //    with freed quota for B -> reports visible `process_restart` gap, drains B's committed
    //    pending deliveries without duplicating A, and continues collecting live events!
    host1.shutdown().await?;
    fs_wait_until("host1 plugin WS closed cleanly on shutdown", || async {
        Ok(mock.active_ws_count() == 0)
    })
    .await?;

    let host2 = RuntimeHost::new(config.clone())?;
    host2
        .mount_inbox_with_config(InboxConfig {
            max_unread_count: 50,
            ..InboxConfig::default()
        })
        .await?;
    host2.spawn_mcp_subscriptions();

    fs_wait_until(
        "host2 recorded process_restart gap and drained B pending deliveries",
        || async {
            let diag = host2.mcp_exclusive_source_diagnostics().await?;
            let b_ids = fs_read_event_ids(&host2, FS_AGENT_B).await?;
            Ok(mock.active_ws_count() == 1
                && diag.streams.iter().any(|s| {
                    s.active
                        && s.active_subscribers == 2
                        && s.gap_detected
                        && s.last_gap_kind.as_deref() == Some("process_restart")
                        && s.last_gap_replayable == Some(false)
                        && s.pending_delivery_count == 0
                })
                && b_ids == vec!["feishu:event:ev_1", "feishu:event:ev_ov_3"])
        },
    )
    .await?;

    // A must not receive duplicate deliveries after restart.
    assert_eq!(
        fs_read_event_ids(&host2, FS_AGENT_A).await?.len(),
        a_count_before_restart
    );

    // Push a post-restart live event -> delivered to both A and B.
    let ev_post_restart = feishu_message_envelope(
        Some("ev_after_restart"),
        Some("om_after_restart"),
        Some("oc_alpha"),
        "group",
        "after restart",
        &[],
    );
    mock.push_event_frame(encode_feishu_event_frame("pr1", &ev_post_restart));
    assert!(
        fs_wait_for_event_count(&host2, FS_AGENT_A, a_count_before_restart + 1)
            .await?
            .contains(&"feishu:event:ev_after_restart".to_owned())
    );
    fs_wait_until("B received ev_after_restart", || async {
        Ok(fs_read_event_ids(&host2, FS_AGENT_B)
            .await?
            .iter()
            .any(|id| id == "feishu:event:ev_after_restart"))
    })
    .await?;

    // 5) Single-party disable isolation: disable connector alias `feishu-ops` (used by A,
    //    and potentially the alias that opened the shared Source Host). Holon hands over
    //    cleanly onto `feishu-dev` without exceeding 1 concurrent WS, A stops receiving,
    //    and B keeps receiving uninterrupted!
    let a_count_before_disable = fs_read_event_ids(&host2, FS_AGENT_A).await?.len();
    let b_count_before_disable = fs_read_event_ids(&host2, FS_AGENT_B).await?.len();
    let conn_before_disable = mock.active_conn_ids()[0];
    {
        let mut updated = load_persisted_config_at(&persisted_config_path(&config.home_dir))?;
        updated
            .connectors
            .instances
            .get_mut("feishu-ops")
            .expect("feishu-ops instance")
            .enabled = false;
        save_persisted_config_at(&persisted_config_path(&config.home_dir), &updated)?;
    }
    host2.mcp_restart_connector_sessions("feishu-ops").await?;

    fs_wait_until(
        "Source Host settled with only B active after disabling feishu-ops",
        || async {
            let diag = host2.mcp_exclusive_source_diagnostics().await?;
            Ok(mock.active_ws_count() == 1
                && diag
                    .streams
                    .iter()
                    .any(|s| s.active && s.active_subscribers == 1))
        },
    )
    .await?;

    let ev_after_disable = feishu_message_envelope(
        Some("ev_after_disable"),
        Some("om_after_disable"),
        Some("oc_alpha"),
        "group",
        "only for B",
        &[],
    );
    mock.push_event_frame(encode_feishu_event_frame("dis1", &ev_after_disable));
    assert_eq!(
        fs_wait_for_event_count(&host2, FS_AGENT_B, b_count_before_disable + 1)
            .await?
            .last()
            .map(String::as_str),
        Some("feishu:event:ev_after_disable")
    );
    assert_eq!(
        fs_read_event_ids(&host2, FS_AGENT_A).await?.len(),
        a_count_before_disable,
        "disabled feishu-ops subscriber A must not receive ev_after_disable"
    );

    // If handover replaced the socket, verify old socket did not survive or resurrect.
    let current_conn = mock.active_conn_ids()[0];
    if current_conn != conn_before_disable {
        assert!(!mock.push_event_to_conn(
            conn_before_disable,
            encode_feishu_event_frame("old_after_handover", &ev_after_disable)
        ));
    }

    let final_diag = host2.mcp_exclusive_source_diagnostics().await?;
    let final_doctor = host2
        .mcp_subscription_diagnostics(FS_AGENT_B, Some(&sub_b.binding_id))
        .await?;
    assert_no_feishu_secret_leaked(&serde_json::to_string(&final_diag)?, "final diagnostics");
    assert_no_feishu_secret_leaked(&serde_json::to_string(&final_doctor)?, "final doctor");
    assert_eq!(
        mock.max_concurrent_ws(),
        1,
        "must never exceed 1 concurrent WS across disconnect, overflow, restart, and alias disable"
    );

    host2.shutdown().await?;
    http_srv.abort();
    ws_srv.abort();
    Ok(())
}
