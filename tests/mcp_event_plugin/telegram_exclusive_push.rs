//! Real-Runtime + locked-UXC + built-`telegram-mcp` isolated integration tests
//! for Telegram exclusive Push (`#5619`).
//!
//! Point `HOLON_TEST_TELEGRAM_PUSH_MCP_JS` at a built `agentinbox`
//! `plugins/telegram-mcp/dist/src/server.js` pinned in
//! `tests/mcp_event_plugin/fixtures/exclusive-push/plugin-pin.json` to run the
//! full real-plugin verification matrix. Missing env fails closed (never skips
//! silently).

use super::*;
use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use axum::extract::Path as AxumPath;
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
    collections::{BTreeMap, HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

const TG_PUSH_BOT_A_ID: u64 = 7700561901;
const TG_PUSH_BOT_A_TOKEN: &str = "7700561901:fake-secret-tg-push-5619-a-do-not-leak";
const TG_PUSH_BOT_A_ROTATED_TOKEN: &str = "7700561901:fake-secret-tg-push-5619-a-rotated-v2";
const TG_PUSH_BOT_B_ID: u64 = 7700561902;
const TG_PUSH_BOT_B_TOKEN: &str = "7700561902:fake-secret-tg-push-5619-b-do-not-leak";
const TG_PUSH_UPSTREAM_SECRET: &str = "mock-tg-push-private-detail-5619";

#[derive(Debug, Clone)]
struct TgPushApiCall {
    method: String,
    offset: Option<u64>,
}

struct InFlightGuard(Arc<AtomicUsize>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct MockTgPushBotApi {
    valid_tokens: Arc<Mutex<Vec<String>>>,
    returned_bot_id: Arc<Mutex<u64>>,
    bot_username: String,
    queue: Arc<Mutex<VecDeque<Value>>>,
    scripted_get_updates: Arc<Mutex<VecDeque<(StatusCode, Option<Value>)>>>,
    calls: Arc<Mutex<Vec<TgPushApiCall>>>,
    in_flight_get_updates: Arc<AtomicUsize>,
    max_concurrent_get_updates: Arc<AtomicUsize>,
    delete_webhook_calls: Arc<AtomicUsize>,
    get_updates_delay_ms: u64,
}

impl MockTgPushBotApi {
    fn new(bot_id: u64, token: &str, username: &str) -> Self {
        Self {
            valid_tokens: Arc::new(Mutex::new(vec![token.to_owned()])),
            returned_bot_id: Arc::new(Mutex::new(bot_id)),
            bot_username: username.to_owned(),
            queue: Arc::new(Mutex::new(VecDeque::new())),
            scripted_get_updates: Arc::new(Mutex::new(VecDeque::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
            in_flight_get_updates: Arc::new(AtomicUsize::new(0)),
            max_concurrent_get_updates: Arc::new(AtomicUsize::new(0)),
            delete_webhook_calls: Arc::new(AtomicUsize::new(0)),
            get_updates_delay_ms: 15,
        }
    }

    fn enqueue(&self, update: Value) {
        self.queue.lock().unwrap().push_back(update);
    }

    fn script_status(&self, status: StatusCode) {
        self.scripted_get_updates
            .lock()
            .unwrap()
            .push_back((status, None));
    }

    fn script_batch(&self, updates: Vec<Value>) {
        self.scripted_get_updates.lock().unwrap().push_back((
            StatusCode::OK,
            Some(json!({ "ok": true, "result": updates })),
        ));
    }

    fn set_valid_tokens(&self, tokens: Vec<String>) {
        *self.valid_tokens.lock().unwrap() = tokens;
    }

    fn get_updates_calls(&self) -> Vec<TgPushApiCall> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.method == "getUpdates")
            .cloned()
            .collect()
    }

    fn get_me_count(&self) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.method == "getMe")
            .count()
    }

    fn max_concurrent_get_updates(&self) -> usize {
        self.max_concurrent_get_updates.load(Ordering::SeqCst)
    }

    fn delete_webhook_calls(&self) -> usize {
        self.delete_webhook_calls.load(Ordering::SeqCst)
    }
}

fn tg_push_message(update_id: u64, chat_id: i64, chat_type: &str, text: &str) -> Value {
    json!({
        "update_id": update_id,
        "message": {
            "message_id": update_id * 10,
            "date": Utc::now().timestamp(),
            "chat": { "id": chat_id, "type": chat_type },
            "text": text
        }
    })
}

fn tg_push_edited_message(update_id: u64, chat_id: i64, chat_type: &str, text: &str) -> Value {
    json!({
        "update_id": update_id,
        "edited_message": {
            "message_id": update_id * 10,
            "edit_date": Utc::now().timestamp(),
            "chat": { "id": chat_id, "type": chat_type },
            "text": text
        }
    })
}

async fn handle_mock_tg_push_api(
    State(state): State<MockTgPushBotApi>,
    AxumPath((bot_segment, method)): AxumPath<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let token_ok = {
        let valid = state.valid_tokens.lock().unwrap();
        valid.iter().any(|t| bot_segment == format!("bot{t}"))
    };
    if !token_ok {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error_code": 401,
                "description": format!("Unauthorized {TG_PUSH_UPSTREAM_SECRET}")
            })),
        )
            .into_response();
    }

    if method == "deleteWebhook" {
        state.delete_webhook_calls.fetch_add(1, Ordering::SeqCst);
        return (StatusCode::OK, Json(json!({ "ok": true, "result": true }))).into_response();
    }

    if method == "getMe" {
        state.calls.lock().unwrap().push(TgPushApiCall {
            method,
            offset: None,
        });
        let returned_id = *state.returned_bot_id.lock().unwrap();
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "result": {
                    "id": returned_id,
                    "is_bot": true,
                    "first_name": "HolonPushTestBot",
                    "username": state.bot_username
                }
            })),
        )
            .into_response();
    }

    if method == "getUpdates" {
        let offset = body.get("offset").and_then(Value::as_u64);
        let limit = body.get("limit").and_then(Value::as_u64);
        let allowed_updates: Vec<String> = body
            .get("allowed_updates")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();

        let prev = state.in_flight_get_updates.fetch_add(1, Ordering::SeqCst);
        let _in_flight_guard = InFlightGuard(state.in_flight_get_updates.clone());
        state
            .max_concurrent_get_updates
            .fetch_max(prev + 1, Ordering::SeqCst);
        state.calls.lock().unwrap().push(TgPushApiCall {
            method: "getUpdates".to_owned(),
            offset,
        });

        if state.get_updates_delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(state.get_updates_delay_ms)).await;
        }

        let response = if let Some((status, scripted_body)) =
            state.scripted_get_updates.lock().unwrap().pop_front()
        {
            if let Some(payload) = scripted_body {
                (status, Json(payload)).into_response()
            } else {
                (
                    status,
                    Json(json!({
                        "ok": false,
                        "error_code": status.as_u16(),
                        "description": format!("Conflict: terminated by other getUpdates; {TG_PUSH_UPSTREAM_SECRET}")
                    })),
                )
                    .into_response()
            }
        } else {
            let mut q = state.queue.lock().unwrap();
            if let Some(off) = offset {
                q.retain(|u| u.get("update_id").and_then(Value::as_u64).unwrap_or(0) >= off);
            }
            let max_items = limit.unwrap_or(100) as usize;
            let mut batch = Vec::new();
            for item in q.iter() {
                if batch.len() >= max_items {
                    break;
                }
                if !allowed_updates.is_empty() {
                    let matches_type = item.as_object().is_some_and(|obj| {
                        obj.keys()
                            .any(|k| k != "update_id" && allowed_updates.iter().any(|a| a == k))
                    });
                    if !matches_type {
                        continue;
                    }
                }
                batch.push(item.clone());
            }
            (StatusCode::OK, Json(json!({ "ok": true, "result": batch }))).into_response()
        };

        return response;
    }

    (StatusCode::OK, Json(json!({ "ok": true, "result": {} }))).into_response()
}

async fn spawn_mock_tg_push_api(state: MockTgPushBotApi) -> Result<(String, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = Router::new()
        .route("/{bot_segment}/{method}", post(handle_mock_tg_push_api))
        .with_state(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), handle))
}

/// Resolve the built Telegram Push plugin (`HOLON_TEST_TELEGRAM_PUSH_MCP_JS`).
/// Fails closed when the env var is unset or points to a missing file (never
/// silently skips). Build from the pinned `holon-run/agentinbox` commit in
/// `tests/mcp_event_plugin/fixtures/exclusive-push/plugin-pin.json`.
async fn resolve_tg_push_plugin() -> Result<(PathBuf, PathBuf)> {
    let raw = std::env::var_os("HOLON_TEST_TELEGRAM_PUSH_MCP_JS").ok_or_else(|| {
        anyhow::anyhow!(
            "HOLON_TEST_TELEGRAM_PUSH_MCP_JS is required (build pinned agentinbox plugin from \
             tests/mcp_event_plugin/fixtures/exclusive-push/plugin-pin.json; never skips silently)"
        )
    })?;
    let server_js = PathBuf::from(raw);
    ensure!(
        server_js.is_file(),
        "HOLON_TEST_TELEGRAM_PUSH_MCP_JS does not exist: {}",
        server_js.display()
    );
    let node_out = tokio::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .await
        .context("node is required when HOLON_TEST_TELEGRAM_PUSH_MCP_JS is set")?;
    ensure!(node_out.status.success(), "failed to locate node binary");
    let node_bin = PathBuf::from(String::from_utf8(node_out.stdout)?.trim());
    Ok((node_bin, server_js))
}

/// Create a transparent stdio MCP launcher named `agentinbox-telegram-mcp` (or
/// custom name) that spawns the real built plugin while recording sanitized
/// JSON-RPC method names to `rpc_log_path`.
fn create_rpc_recording_launcher(
    scratch: &Path,
    launcher_name: &str,
    node_bin: &Path,
    server_js: &Path,
    rpc_log_path: &Path,
) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let proxy_js = scratch.join(format!("{launcher_name}.proxy.mjs"));
    let proxy_code = format!(
        r#"import {{ spawn }} from "node:child_process";
import {{ appendFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";

const logPath = {log_path};
const child = spawn({node_bin}, [{server_js}], {{ stdio: ["pipe", "pipe", "inherit"] }});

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
        node_bin = serde_json::to_string(&node_bin.to_string_lossy())?,
        server_js = serde_json::to_string(&server_js.to_string_lossy())?,
    );
    std::fs::write(&proxy_js, proxy_code)?;
    let launcher = scratch.join(launcher_name);
    let script = format!(
        "#!/bin/sh\nexec '{}' '{}' \"$@\"\n",
        node_bin.display(),
        proxy_js.display()
    );
    std::fs::write(&launcher, script)?;
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))?;
    Ok(launcher)
}

fn read_rpc_method_counts(rpc_log_path: &Path) -> BTreeMap<String, usize> {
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

fn tg_push_stdio_connector(
    launcher: &Path,
    api_base: &str,
    credential_profile: &str,
    extra_env: &[(&str, &str)],
) -> ConnectorInstanceConfigFile {
    let mut env = BTreeMap::new();
    env.insert("TELEGRAM_BOT_TOKEN".to_owned(), "{{secret}}".to_owned());
    env.insert("TELEGRAM_API_BASE".to_owned(), api_base.to_owned());
    env.insert("TELEGRAM_LONG_POLL_TIMEOUT_SECS".to_owned(), "0".to_owned());
    env.insert("TELEGRAM_HEARTBEAT_MS".to_owned(), "500".to_owned());
    env.insert("TELEGRAM_BACKOFF_INITIAL_MS".to_owned(), "40".to_owned());
    env.insert("TELEGRAM_BACKOFF_MAX_MS".to_owned(), "120".to_owned());
    for &(k, v) in extra_env {
        env.insert(k.to_owned(), v.to_owned());
    }
    serde_json::from_value(json!({
        "transport": "stdio",
        "program": launcher.to_string_lossy(),
        "args": [],
        "description": "Built agentinbox-telegram-mcp Push connector",
        "credential_profile": credential_profile,
        "env": env,
        "enabled": true,
        "min_poll_interval_ms": 25
    }))
    .expect("valid telegram push connector")
}

fn grant_tg_delivery(
    agent: &str,
    connector: &str,
    allowed_delivery: &[&str],
) -> ConnectorBindingConfigFile {
    ConnectorBindingConfigFile {
        agent_id: agent.to_owned(),
        connector_id: connector.to_owned(),
        events: vec![McpEventBindingConfigFile {
            event_name: "telegram.bot.updates".to_owned(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: allowed_delivery.iter().map(|s| (*s).to_owned()).collect(),
        }],
        tools: vec!["send_message".to_owned()],
    }
}

async fn build_tg_push_host(
    home: &Path,
    connectors: ConnectorConfigFile,
    credentials: &[(&str, &str)],
    inbox_cfg: Option<InboxConfig>,
) -> Result<RuntimeHost> {
    let mut config_file = HolonConfigFile::default();
    config_file.model.default = Some("openai/gpt-5.4".to_owned());
    config_file.connectors = connectors;
    save_persisted_config_at(&persisted_config_path(home), &config_file)?;

    let mut store = CredentialStoreFile::default();
    for &(profile_id, token) in credentials {
        store.profiles.insert(
            profile_id.to_owned(),
            CredentialProfileFile::new(CredentialKind::BearerToken, token.to_owned()),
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

async fn read_agent_event_ids(host: &RuntimeHost, agent: &str) -> Result<Vec<String>> {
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

async fn wait_for_cond<F, Fut>(label: &str, timeout: Duration, mut cond: F) -> Result<()>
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

fn assert_tg_no_secret_leaked(haystack: &str, label: &str) {
    assert!(
        !haystack.contains(TG_PUSH_BOT_A_TOKEN),
        "{label} leaked Bot A token"
    );
    assert!(
        !haystack.contains(TG_PUSH_BOT_A_ROTATED_TOKEN),
        "{label} leaked rotated Bot A token"
    );
    assert!(
        !haystack.contains(TG_PUSH_BOT_B_TOKEN),
        "{label} leaked Bot B token"
    );
    assert!(
        !haystack.contains(TG_PUSH_UPSTREAM_SECRET),
        "{label} leaked raw upstream error detail"
    );
}

struct SlowOrCrashHook {
    stall_binding: Mutex<Option<String>>,
    crash_event_id: Mutex<Option<String>>,
    stall_delay: Duration,
    crashed_once: AtomicBool,
}

#[async_trait]
impl StreamDeliveryHook for SlowOrCrashHook {
    async fn before_commit(&self, binding_id: &str, item: &EventItem) -> StreamHookDecision {
        if self
            .crash_event_id
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|id| id == item.event_id)
            && !self.crashed_once.swap(true, Ordering::SeqCst)
        {
            return StreamHookDecision::CrashConnectionBeforeCommit;
        }
        let should_stall = self
            .stall_binding
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|b| b == binding_id);
        if should_stall {
            tokio::time::sleep(self.stall_delay).await;
        }
        StreamHookDecision::Proceed
    }
}

struct ToggleGapFailHook {
    fail: AtomicBool,
    attempts_by_binding: Mutex<HashMap<String, usize>>,
}

impl ToggleGapFailHook {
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
impl GapPersistHook for ToggleGapFailHook {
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
            Err("injected gap persistence failure")
        } else {
            Ok(())
        }
    }
}

/// Directly probe a candidate MCP stdio plugin from the test harness (tracked
/// strictly separately from Holon host RPC logs) to verify that legacy
/// `events/resolve` and `events/collect` are NOT registered (`-32601`).
async fn probe_tg_candidate_removed_methods(
    node_bin: &Path,
    server_js: &Path,
    env_vars: &[(&str, &str)],
) -> Result<BTreeMap<String, usize>> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
        .context("spawn candidate telegram plugin for probe")?;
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
                "params": { "schemaVersion": 1, "name": "telegram.bot.updates", "arguments": {} }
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
                "params": { "schemaVersion": 1, "streamId": "updates", "intakeArguments": {} }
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
            .context("timed out waiting for candidate probe response")??
            .context("candidate plugin closed stdout during probe")?;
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
                "candidate telegram plugin must return -32601 for removed method {method}, got: {resp}"
            );
        } else {
            ensure!(
                resp.get("result").is_some(),
                "candidate telegram plugin must answer {method}: {resp}"
            );
        }
    }
    let _ = child.kill().await;
    Ok(probe_counts)
}

#[tokio::test]
async fn telegram_push_default_admission_identity_fail_closed_and_active_probe() -> Result<()> {
    let (node_bin, server_js) = resolve_tg_push_plugin().await?;
    let tmp = tempfile::tempdir()?;
    let rpc_log = tmp.path().join("rpc.jsonl");
    let launcher = create_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-telegram-mcp",
        &node_bin,
        &server_js,
        &rpc_log,
    )?;
    // Also create a renamed launcher to prove renaming binary does NOT bypass exclusive protection!
    let renamed_launcher = create_rpc_recording_launcher(
        tmp.path(),
        "custom-unknown-runner",
        &node_bin,
        &server_js,
        &rpc_log,
    )?;

    let mock = MockTgPushBotApi::new(TG_PUSH_BOT_A_ID, TG_PUSH_BOT_A_TOKEN, "push_bot_a");
    let (api_base, api_task) = spawn_mock_tg_push_api(mock.clone()).await?;

    let mut instances = BTreeMap::new();
    instances.insert(
        "tg-main".to_owned(),
        tg_push_stdio_connector(&launcher, &api_base, "cred-tg-a", &[]),
    );
    instances.insert(
        "tg-renamed".to_owned(),
        tg_push_stdio_connector(&renamed_launcher, &api_base, "cred-tg-a", &[]),
    );
    instances.insert(
        "tg-bad-cred".to_owned(),
        tg_push_stdio_connector(&launcher, &api_base, "cred-tg-bad", &[]),
    );
    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![
            grant_tg_delivery("default", "tg-main", &["push", "poll"]),
            grant_tg_delivery("default", "tg-renamed", &["push"]),
            grant_tg_delivery("default", "tg-bad-cred", &["push"]),
            grant_tg_delivery("poll-only-agent", "tg-main", &["poll"]),
        ],
    };

    let host = build_tg_push_host(
        tmp.path(),
        connectors,
        &[
            ("cred-tg-a", TG_PUSH_BOT_A_TOKEN),
            ("cred-tg-bad", "7700561901:wrong-secret-token-value"),
        ],
        None,
    )
    .await?;

    // 1. Renamed/unknown binary must NEVER be admitted onto exclusive push migration.
    let err_renamed_mig = host
        .mcp_migrate_exclusive_connector_to_push("tg-renamed")
        .await
        .unwrap_err();
    assert!(
        matches!(err_renamed_mig, McpHostError::InvalidArguments(_)),
        "renamed unknown binary must never be admitted onto exclusive push migration: {err_renamed_mig:?}"
    );
    assert_eq!(mock.get_updates_calls().len(), 0);

    // 2. Under formal candidate default admission (NO explicit opt-in toggle needed):
    // 2a. Bad credentials fail host-side getMe BEFORE opening any stream, without leaking secret.
    let err_bad = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-bad-cred".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_bad, McpHostError::GrantDenied(_)),
        "bad credentials must fail closed: {err_bad:?}"
    );
    assert!(!err_bad.to_string().contains("wrong-secret-token-value"));
    assert_tg_no_secret_leaked(&err_bad.to_string(), "bad cred error");
    assert_eq!(mock.get_updates_calls().len(), 0);

    // 2b. getMe identity mismatch (returned bot ID != token bot ID) fails closed!
    *mock.returned_bot_id.lock().unwrap() = 999999999;
    let err_mismatch = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-main".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_mismatch, McpHostError::InvalidArguments(_)),
        "getMe bot ID mismatch must fail closed: {err_mismatch:?}"
    );
    assert_tg_no_secret_leaked(&err_mismatch.to_string(), "mismatch error");
    assert_eq!(mock.get_updates_calls().len(), 0);
    *mock.returned_bot_id.lock().unwrap() = TG_PUSH_BOT_A_ID;

    // 2c. Explicit poll delivery request cannot downgrade to poll, and an agent
    //     without connector access is denied before any RPC.
    let err_poll_only = host
        .mcp_add_subscription(
            "poll-only-agent",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-main".to_owned()),
                delivery: Some(McpDeliveryPreference::Poll),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_poll_only, McpHostError::UnsupportedCapability(_)),
        "explicit poll delivery request must not be relaxed to push: {err_poll_only:?}"
    );
    let err_no_access = host
        .mcp_add_subscription(
            "no-access-agent",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-main".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_no_access, McpHostError::SourceUnavailable(_)),
        "agent without connector access must be denied: {err_no_access:?}"
    );

    // 2d. Normal startup under default admission succeeds on standard Push and
    //     delivers real events (proving zero legacy RPCs is NOT due to failing to start!).
    let sub_live = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-main".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": -1001 }))?,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(sub_live.delivery_mode, "push");
    wait_for_cond(
        "live Telegram Push stream active under default admission",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = sub_live.binding_id.clone();
            async move {
                Ok(host.mcp_subscription_status("default", &bid).await?.status
                    == BindingStatus::Active)
            }
        },
    )
    .await?;
    mock.enqueue(tg_push_message(
        56201,
        -1001,
        "supergroup",
        "default admission real push delivery",
    ));
    wait_for_cond(
        "default admission delivers real event 56201",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(read_agent_event_ids(&host, "default").await?.len() == 1) }
        },
    )
    .await?;

    // 2e. Live admission revocation: tightening to deny_all stops active stream,
    //     releases lease, and blocks subsequent subscriptions fail-closed.
    host.mcp_try_set_exclusive_push_admission(ExclusivePushAdmissionPolicy::deny_all())?;
    wait_for_cond(
        "live admission revocation stops active Push stream and releases lease",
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
    let err_revoked = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-main".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": -1002 }))?,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_revoked,
        McpHostError::UnsupportedCapability(_)
    ));

    let host_rpcs = read_rpc_method_counts(&rpc_log);
    assert_eq!(host_rpcs.get("events/resolve").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/collect").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/poll").copied().unwrap_or(0), 0);
    assert!(host_rpcs.get("events/stream").copied().unwrap_or(0) >= 1);

    // 3. Separate active test-side probe confirms candidate plugin does NOT register
    //    `events/resolve` or `events/collect` (both return -32601).
    let probe_rpcs = probe_tg_candidate_removed_methods(
        &node_bin,
        &server_js,
        &[
            ("TELEGRAM_BOT_TOKEN", TG_PUSH_BOT_A_TOKEN),
            ("TELEGRAM_API_BASE", &api_base),
        ],
    )
    .await?;
    eprintln!(
        "[5620-evidence:telegram-default] host_rpcs={host_rpcs:?} test_probe_rpcs={probe_rpcs:?} delivered=1"
    );

    host.shutdown_mcp_host().await;
    api_task.abort();
    Ok(())
}

#[tokio::test]
async fn telegram_push_ten_streams_two_bots_filtering_cancel_slow_commit_fail_alias_and_release(
) -> Result<()> {
    let (node_bin, server_js) = resolve_tg_push_plugin().await?;
    let tmp = tempfile::tempdir()?;
    let rpc_log_a = tmp.path().join("rpc-a.jsonl");
    let rpc_log_b = tmp.path().join("rpc-b.jsonl");
    let launcher_a = create_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-telegram-mcp",
        &node_bin,
        &server_js,
        &rpc_log_a,
    )?;
    let bot_b_dir = tmp.path().join("bot-b");
    std::fs::create_dir_all(&bot_b_dir)?;
    let launcher_b = create_rpc_recording_launcher(
        &bot_b_dir,
        "agentinbox-telegram-mcp",
        &node_bin,
        &server_js,
        &rpc_log_b,
    )?;

    let mock_a = MockTgPushBotApi::new(TG_PUSH_BOT_A_ID, TG_PUSH_BOT_A_TOKEN, "push_bot_a");
    let mock_b = MockTgPushBotApi::new(TG_PUSH_BOT_B_ID, TG_PUSH_BOT_B_TOKEN, "push_bot_b");
    let (api_a, task_a) = spawn_mock_tg_push_api(mock_a.clone()).await?;
    let (api_b, task_b) = spawn_mock_tg_push_api(mock_b.clone()).await?;

    let mut instances = BTreeMap::new();
    instances.insert(
        "tg-bot-a".to_owned(),
        tg_push_stdio_connector(
            &launcher_a,
            &api_a,
            "cred-a",
            &[
                ("TELEGRAM_ALLOWED_UPDATES", "message,edited_message"),
                ("TELEGRAM_STREAM_QUEUE_CAPACITY", "4"),
            ],
        ),
    );
    // Second alias pointing to the EXACT same Bot A (must be REFUSED by exclusive coordinator!).
    instances.insert(
        "tg-bot-a-alias".to_owned(),
        tg_push_stdio_connector(&launcher_a, &api_a, "cred-a", &[]),
    );
    instances.insert(
        "tg-bot-b".to_owned(),
        tg_push_stdio_connector(&launcher_b, &api_b, "cred-b", &[]),
    );

    // Use wildcard binding so all 10 agents share the exact #5582 effective_auth_digest on Bot A!
    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![
            ConnectorBindingConfigFile {
                agent_id: "*".to_owned(),
                connector_id: "tg-bot-a".to_owned(),
                events: vec![McpEventBindingConfigFile {
                    event_name: "telegram.bot.updates".to_owned(),
                    allowed_arguments: BTreeMap::new(),
                    allowed_delivery: vec!["push".to_owned()],
                }],
                tools: vec![],
            },
            grant_tg_delivery("alias-agent", "tg-bot-a-alias", &["push"]),
            grant_tg_delivery("bot-b-agent", "tg-bot-b", &["push"]),
        ],
    };

    // Tight per-agent pending cap (2 entries) so we can verify independent commit failure
    // on one agent without affecting sibling streams!
    let mut inbox_cfg = InboxConfig::default();
    inbox_cfg.max_unread_count = 2;

    let host = build_tg_push_host(
        tmp.path(),
        connectors,
        &[
            ("cred-a", TG_PUSH_BOT_A_TOKEN),
            ("cred-b", TG_PUSH_BOT_B_TOKEN),
        ],
        Some(inbox_cfg),
    )
    .await?;
    host.mcp_set_exclusive_push_admission(ExclusivePushAdmissionPolicy {
        allow_telegram: true,
        allow_feishu: false,
    });

    let slow_hook = Arc::new(SlowOrCrashHook {
        stall_binding: Mutex::new(None),
        crash_event_id: Mutex::new(None),
        stall_delay: Duration::from_millis(250),
        crashed_once: AtomicBool::new(false),
    });
    let mut tuning = host.mcp_server_host().tuning();
    tuning.stream_queue_capacity = 2;
    tuning.delivery_hook = Some(slow_hook.clone());
    host.mcp_server_host().set_tuning(tuning);

    // 1. Concurrent initial subscriptions (并发首订): 10 subscriptions on Bot A!
    //    sub-0..sub-7: chat -1001..-1008 (message only)
    //    sub-8: chatIds [-1001, -1002], allowedUpdates ["edited_message"] (cross-filter!)
    //    sub-9: chat -1009 (will be used for slow-consumer isolation!)
    let mut futs = Vec::new();
    for i in 0..10usize {
        let host = host.clone();
        futs.push(async move {
            let agent = format!("tg-agent-{i}");
            let mut args = Map::new();
            match i {
                0..=7 => {
                    args.insert("chatId".to_owned(), json!(-1001 - (i as i64)));
                    args.insert("allowedUpdates".to_owned(), json!(["message"]));
                }
                8 => {
                    args.insert("chatIds".to_owned(), json!([-1001, -1002]));
                    args.insert("allowedUpdates".to_owned(), json!(["edited_message"]));
                }
                _ => {
                    args.insert("chatId".to_owned(), json!(-1009));
                }
            }
            host.mcp_add_subscription(
                &agent,
                McpSubscriptionAddRequest {
                    event_name: "telegram.bot.updates".to_owned(),
                    connector_id: Some("tg-bot-a".to_owned()),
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

    // Wait until all 10 bindings are Active on the SINGLE shared instance.
    wait_for_cond(
        "10 bindings active on 1 instance",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let ids: Vec<(String, String)> = added
                .iter()
                .enumerate()
                .map(|(i, r)| (format!("tg-agent-{i}"), r.binding_id.clone()))
                .collect();
            async move {
                for (agent, bid) in &ids {
                    let s = host.mcp_subscription_status(agent, bid).await?;
                    if s.status != BindingStatus::Active {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        },
    )
    .await?;

    let snap = host.mcp_server_host().snapshot();
    assert_eq!(
        snap.active_instances.len(),
        1,
        "10 bindings must share 1 instance"
    );
    assert_eq!(snap.active_instances[0].ref_count, 10);
    assert_eq!(snap.total_connects, 1, "single-flight must connect once");
    assert!(
        mock_a.max_concurrent_get_updates() <= 1,
        "at most 1 getUpdates loop for Bot A"
    );

    let coord_snap = host.mcp_exclusive_coordinator_snapshot();
    assert_eq!(coord_snap.len(), 1);
    assert_eq!(coord_snap[0].active_holders, 10);

    // 2. Alias hijacking (别名抢占): second alias pointing to Bot A MUST fail closed!
    let err_alias = host
        .mcp_add_subscription(
            "alias-agent",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-bot-a-alias".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_alias, McpHostError::SourceConflict(_)),
        "alias hijack for same bot must be refused: {err_alias:?}"
    );
    assert_eq!(host.mcp_server_host().snapshot().active_instances.len(), 1);

    // 3. Cross-filtering + independent delivery & ACK.
    mock_a.enqueue(tg_push_message(5001, -1001, "supergroup", "hello chat 1"));
    mock_a.enqueue(tg_push_edited_message(
        5002,
        -1001,
        "supergroup",
        "edited chat 1",
    ));
    mock_a.enqueue(tg_push_message(5003, -1002, "supergroup", "hello chat 2"));

    wait_for_cond(
        "cross-filtered deliveries committed",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move {
                let e0 = read_agent_event_ids(&host, "tg-agent-0").await?;
                let e1 = read_agent_event_ids(&host, "tg-agent-1").await?;
                let e8 = read_agent_event_ids(&host, "tg-agent-8").await?;
                Ok(e0.len() == 1 && e1.len() == 1 && e8.len() == 1)
            }
        },
    )
    .await?;
    assert_eq!(
        read_agent_event_ids(&host, "tg-agent-0").await?,
        vec![format!("telegram:{TG_PUSH_BOT_A_ID}:5001")]
    );
    assert_eq!(
        read_agent_event_ids(&host, "tg-agent-1").await?,
        vec![format!("telegram:{TG_PUSH_BOT_A_ID}:5003")]
    );
    assert_eq!(
        read_agent_event_ids(&host, "tg-agent-8").await?,
        vec![format!("telegram:{TG_PUSH_BOT_A_ID}:5002")]
    );
    assert!(read_agent_event_ids(&host, "tg-agent-2").await?.is_empty());

    // 4. Independent commit failure (agent-0 hits max_pending_entries_per_agent=2 while agent-1 commits cleanly!).
    mock_a.enqueue(tg_push_message(5004, -1001, "supergroup", "agent-0 second"));
    wait_for_cond("agent-0 hits cap=2", Duration::from_secs(10), || {
        let host = host.clone();
        async move { Ok(read_agent_event_ids(&host, "tg-agent-0").await?.len() == 2) }
    })
    .await?;
    // Next event for agent-0 hits InboxError::Backpressure; simultaneous event for agent-1 MUST still commit!
    mock_a.enqueue(tg_push_message(
        5005,
        -1001,
        "supergroup",
        "agent-0 backpressure",
    ));
    mock_a.enqueue(tg_push_message(
        5006,
        -1002,
        "supergroup",
        "agent-1 unaffected",
    ));
    wait_for_cond(
        "agent-1 commits despite agent-0 backpressure",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(read_agent_event_ids(&host, "tg-agent-1").await?.len() == 2) }
        },
    )
    .await?;
    assert_eq!(read_agent_event_ids(&host, "tg-agent-0").await?.len(), 2);

    // 5. Independent cancellation: remove tg-agent-2 without disturbing peers!
    host.mcp_remove_subscription("tg-agent-2", &added[2].binding_id)
        .await?;
    wait_for_cond("ref_count drops to 9", Duration::from_secs(10), || {
        let host = host.clone();
        async move {
            let snap = host.mcp_server_host().snapshot();
            Ok(snap.active_instances.len() == 1 && snap.active_instances[0].ref_count == 9)
        }
    })
    .await?;
    mock_a.enqueue(tg_push_message(5007, -1004, "supergroup", "after cancel"));
    wait_for_cond(
        "agent-3 still receives after peer cancel",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(read_agent_event_ids(&host, "tg-agent-3").await?.len() == 1) }
        },
    )
    .await?;

    // 6. Slow consumer isolation on tg-agent-9 (chat -1009): overflow ONLY agent-9 while agent-4 receives!
    *slow_hook.stall_binding.lock().unwrap() = Some(added[9].binding_id.clone());
    for seq in 0..10u64 {
        mock_a.enqueue(tg_push_message(
            5100 + seq,
            -1009,
            "supergroup",
            "burst slow",
        ));
    }
    mock_a.enqueue(tg_push_message(5200, -1005, "supergroup", "sibling fast"));
    wait_for_cond(
        "fast sibling agent-4 receives during slow burst",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(read_agent_event_ids(&host, "tg-agent-4").await?.len() == 1) }
        },
    )
    .await?;
    // Verify slow consumer isolation: fast sibling agent-4 is clean while agent-9
    // stalled/overflowed in isolation without opening a second getUpdates loop.
    let fast_status = host
        .mcp_subscription_status("tg-agent-4", &added[4].binding_id)
        .await?;
    assert_eq!(fast_status.status, BindingStatus::Active);
    assert!(!fast_status.gap_detected);
    assert!(
        read_agent_event_ids(&host, "tg-agent-9").await?.len() < 10,
        "stalled slow consumer must not have committed all 10 burst events while stalled"
    );
    assert_eq!(mock_a.max_concurrent_get_updates(), 1);
    wait_for_cond(
        "slow consumer agent-9 overflows and reopens its own stream in isolation",
        Duration::from_secs(10),
        || {
            let log = rpc_log_a.clone();
            async move {
                Ok(read_rpc_method_counts(&log)
                    .get("events/stream")
                    .copied()
                    .unwrap_or(0)
                    > 10)
            }
        },
    )
    .await?;
    *slow_hook.stall_binding.lock().unwrap() = None;
    // Restore normal queue capacity so agent-9 can recover cleanly without
    // re-overflowing the 2-slot test queue. Allow any in-flight 250ms stall to
    // finish and settle into Active or Degraded(gap_detected), then recover via
    // explicit baseline re-establishment if the burst expired its cursor.
    let mut normal_tuning = host.mcp_server_host().tuning();
    normal_tuning.stream_queue_capacity = 32;
    host.mcp_server_host().set_tuning(normal_tuning);
    tokio::time::sleep(Duration::from_millis(300)).await;
    wait_for_cond(
        "agent-9 settles to Active or Degraded(gap_detected) after unstall",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = added[9].binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("tg-agent-9", &bid).await?;
                Ok(s.status == BindingStatus::Active
                    || (s.status == BindingStatus::Degraded && s.gap_detected))
            }
        },
    )
    .await?;
    let s9 = host
        .mcp_subscription_status("tg-agent-9", &added[9].binding_id)
        .await?;
    if s9.status == BindingStatus::Degraded {
        assert!(
            s9.gap_detected,
            "slow consumer degraded on overflow/expiry must durably record gap_detected: {s9:?}"
        );
        host.mcp_reestablish_subscription_baseline("tg-agent-9", &added[9].binding_id)
            .await?;
        wait_for_cond(
            "agent-9 active after explicit baseline reset",
            Duration::from_secs(10),
            || {
                let host = host.clone();
                let bid = added[9].binding_id.clone();
                async move {
                    let s = host.mcp_subscription_status("tg-agent-9", &bid).await?;
                    Ok(s.status == BindingStatus::Active)
                }
            },
        )
        .await?;
    }
    mock_a.enqueue(tg_push_message(
        5201,
        -1009,
        "supergroup",
        "post-unstall recovery",
    ));
    wait_for_cond(
        "unstalled agent-9 recovers events",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(!read_agent_event_ids(&host, "tg-agent-9").await?.is_empty()) }
        },
    )
    .await?;

    // 7. Two Bots isolation (Bot B starts its own independent instance & loop, same update_id!).
    let sub_b = host
        .mcp_add_subscription(
            "bot-b-agent",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-bot-b".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": -1001 }))?,
                delivery: Some(McpDeliveryPreference::Stream),
                ..Default::default()
            },
        )
        .await?;
    wait_for_cond(
        "Bot B active alongside Bot A",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = sub_b.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("bot-b-agent", &bid).await?;
                Ok(s.status == BindingStatus::Active)
            }
        },
    )
    .await?;
    assert_eq!(host.mcp_server_host().snapshot().active_instances.len(), 2);
    mock_b.enqueue(tg_push_message(
        5001,
        -1001,
        "supergroup",
        "bot b same update_id",
    ));
    wait_for_cond(
        "Bot B delivers independent update_id 5001",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(read_agent_event_ids(&host, "bot-b-agent").await?.len() == 1) }
        },
    )
    .await?;
    assert_eq!(
        read_agent_event_ids(&host, "bot-b-agent").await?,
        vec![format!("telegram:{TG_PUSH_BOT_B_ID}:5001")]
    );

    // 8. Last stream exits -> releases McpServerHost instance & exclusive lease!
    for (i, r) in added.iter().enumerate() {
        if i == 2 {
            continue;
        }
        host.mcp_remove_subscription(&format!("tg-agent-{i}"), &r.binding_id)
            .await?;
    }
    host.mcp_remove_subscription("bot-b-agent", &sub_b.binding_id)
        .await?;
    wait_for_cond(
        "all instances & leases released on last stream exit",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move {
                let snap = host.mcp_server_host().snapshot();
                let coords = host.mcp_exclusive_coordinator_snapshot();
                Ok(snap.active_instances.is_empty() && coords.iter().all(|c| c.state == "vacant"))
            }
        },
    )
    .await?;

    let rpcs_a = read_rpc_method_counts(&rpc_log_a);
    let rpcs_b = read_rpc_method_counts(&rpc_log_b);
    assert_eq!(rpcs_a.get("events/resolve").copied().unwrap_or(0), 0);
    assert_eq!(rpcs_a.get("events/collect").copied().unwrap_or(0), 0);
    assert_eq!(rpcs_a.get("events/poll").copied().unwrap_or(0), 0);
    assert!(rpcs_a.get("events/stream").copied().unwrap_or(0) >= 10);
    assert_eq!(mock_a.max_concurrent_get_updates(), 1);
    assert_eq!(mock_b.max_concurrent_get_updates(), 1);

    eprintln!(
        "[5620-evidence:telegram-multiplex] bot_a_rpcs={rpcs_a:?} bot_b_rpcs={rpcs_b:?} \
         bot_a_max_polls={} bot_b_max_polls={} bot_a_get_me={} bot_b_get_me={}",
        mock_a.max_concurrent_get_updates(),
        mock_b.max_concurrent_get_updates(),
        mock_a.get_me_count(),
        mock_b.get_me_count(),
    );

    host.shutdown_mcp_host().await;
    task_a.abort();
    task_b.abort();
    Ok(())
}

#[tokio::test]
async fn telegram_push_recovery_in_window_409_crash_window_gap_fail_invalid_cursor_and_rotation(
) -> Result<()> {
    let (node_bin, server_js) = resolve_tg_push_plugin().await?;
    let tmp = tempfile::tempdir()?;
    let rpc_log = tmp.path().join("rpc-recovery.jsonl");
    let launcher = create_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-telegram-mcp",
        &node_bin,
        &server_js,
        &rpc_log,
    )?;

    let mock = MockTgPushBotApi::new(TG_PUSH_BOT_A_ID, TG_PUSH_BOT_A_TOKEN, "push_bot_rec");
    mock.set_valid_tokens(vec![
        TG_PUSH_BOT_A_TOKEN.to_owned(),
        TG_PUSH_BOT_A_ROTATED_TOKEN.to_owned(),
    ]);
    let (api_base, api_task) = spawn_mock_tg_push_api(mock.clone()).await?;

    let mut instances = BTreeMap::new();
    instances.insert(
        "tg-rec".to_owned(),
        tg_push_stdio_connector(&launcher, &api_base, "cred-a", &[]),
    );
    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![ConnectorBindingConfigFile {
            agent_id: "*".to_owned(),
            connector_id: "tg-rec".to_owned(),
            events: vec![McpEventBindingConfigFile {
                event_name: "telegram.bot.updates".to_owned(),
                allowed_arguments: BTreeMap::new(),
                allowed_delivery: vec!["push".to_owned()],
            }],
            tools: vec![],
        }],
    };

    let host = build_tg_push_host(
        tmp.path(),
        connectors,
        &[("cred-a", TG_PUSH_BOT_A_TOKEN)],
        None,
    )
    .await?;
    host.mcp_set_exclusive_push_admission(ExclusivePushAdmissionPolicy {
        allow_telegram: true,
        allow_feishu: false,
    });

    let hook = Arc::new(SlowOrCrashHook {
        stall_binding: Mutex::new(None),
        crash_event_id: Mutex::new(None),
        stall_delay: Duration::ZERO,
        crashed_once: AtomicBool::new(false),
    });
    let gap_hook = Arc::new(ToggleGapFailHook {
        fail: AtomicBool::new(false),
        attempts_by_binding: Mutex::new(HashMap::new()),
    });
    let mut tuning = host.mcp_server_host().tuning();
    tuning.delivery_hook = Some(hook.clone());
    tuning.gap_persist_hook = Some(gap_hook.clone());
    host.mcp_server_host().set_tuning(tuning);

    let sub1 = host
        .mcp_add_subscription(
            "rec-1",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-rec".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": -2001 }))?,
                delivery: Some(McpDeliveryPreference::Stream),
                ..Default::default()
            },
        )
        .await?;
    let sub2 = host
        .mcp_add_subscription(
            "rec-2",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-rec".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": -2002 }))?,
                delivery: Some(McpDeliveryPreference::Stream),
                ..Default::default()
            },
        )
        .await?;
    wait_for_cond("rec-1 and rec-2 active", Duration::from_secs(10), || {
        let host = host.clone();
        let b1 = sub1.binding_id.clone();
        let b2 = sub2.binding_id.clone();
        async move {
            Ok(
                host.mcp_subscription_status("rec-1", &b1).await?.status == BindingStatus::Active
                    && host.mcp_subscription_status("rec-2", &b2).await?.status
                        == BindingStatus::Active,
            )
        }
    })
    .await?;

    // 1. Deliver update 6001 to rec-1; verify upstream offset advances WITHOUT waiting for Agent ACK.
    mock.enqueue(tg_push_message(6001, -2001, "supergroup", "first"));
    wait_for_cond(
        "rec-1 commits 6001 and offset >= 6002",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let mock = mock.clone();
            async move {
                let ids = read_agent_event_ids(&host, "rec-1").await?;
                let advanced = mock
                    .get_updates_calls()
                    .iter()
                    .any(|c| c.offset.is_some_and(|o| o >= 6002));
                Ok(ids.len() == 1 && advanced)
            }
        },
    )
    .await?;

    // 2. Same-epoch in-window catch-up: pause rec-1 while rec-2 keeps the epoch alive,
    //    enqueue 6002 & 6003, resume rec-1 -> replays 6002 & 6003 with zero gap & zero duplicate!
    host.mcp_pause_subscription("rec-1", &sub1.binding_id)
        .await?;
    mock.enqueue(tg_push_message(
        6002,
        -2001,
        "supergroup",
        "missed while paused 1",
    ));
    mock.enqueue(tg_push_message(
        6003,
        -2001,
        "supergroup",
        "missed while paused 2",
    ));
    wait_for_cond(
        "plugin buffered 6002..6003 (offset >= 6004)",
        Duration::from_secs(10),
        || {
            let mock = mock.clone();
            async move {
                Ok(mock
                    .get_updates_calls()
                    .iter()
                    .any(|c| c.offset.is_some_and(|o| o >= 6004)))
            }
        },
    )
    .await?;
    host.mcp_resume_subscription("rec-1", &sub1.binding_id)
        .await?;
    wait_for_cond(
        "rec-1 catches up in-window 6002 and 6003",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(read_agent_event_ids(&host, "rec-1").await?.len() == 3) }
        },
    )
    .await?;
    let s1_after_catchup = host
        .mcp_subscription_status("rec-1", &sub1.binding_id)
        .await?;
    assert!(
        !s1_after_catchup.gap_detected,
        "in-window catch-up must have gap_detected=false"
    );

    // 3. Best-effort crash window:
    //    a) Pre-confirmation duplicate: script duplicate 6003 -> deduplicated by inbox.db!
    mock.script_batch(vec![tg_push_message(
        6003,
        -2001,
        "supergroup",
        "dup before confirm",
    )]);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(read_agent_event_ids(&host, "rec-1").await?.len(), 3);

    //    b) Post-upstream-confirm, pre-Holon-commit crash on 6004 -> permanently lost after restart!
    //       Meanwhile gap persistence failure blocks fresh baseline until persistence succeeds!
    gap_hook.fail.store(true, Ordering::SeqCst);
    *hook.crash_event_id.lock().unwrap() = Some(format!("telegram:{TG_PUSH_BOT_A_ID}:6004"));
    mock.enqueue(tg_push_message(
        6004,
        -2001,
        "supergroup",
        "lost in crash window",
    ));
    wait_for_cond(
        "rec-1 gap persist attempted after process restart/CURSOR_EXPIRED",
        Duration::from_secs(15),
        || {
            let gap_hook = gap_hook.clone();
            let bid = sub1.binding_id.clone();
            async move { Ok(gap_hook.attempts_for(&bid) >= 1) }
        },
    )
    .await?;
    // Ensure rec-1 worker has cleanly stopped before re-testing with gap persistence enabled.
    host.mcp_pause_subscription("rec-1", &sub1.binding_id)
        .await?;
    // Because gap persistence failed, gap_detected stays false and baseline reset MUST REFUSE!
    let s1_gap_fail = host
        .mcp_subscription_status("rec-1", &sub1.binding_id)
        .await?;
    assert!(
        !s1_gap_fail.gap_detected,
        "failed gap persist must not mark gap_detected"
    );
    assert!(
        s1_gap_fail.remote_checkpoint.is_some(),
        "old checkpoint preserved"
    );
    assert!(host
        .mcp_reestablish_subscription_baseline("rec-1", &sub1.binding_id)
        .await
        .is_err());
    // 6004 was confirmed upstream before commit crash -> NOT present in rec-1 inbox!
    assert!(
        !read_agent_event_ids(&host, "rec-1")
            .await?
            .contains(&format!("telegram:{TG_PUSH_BOT_A_ID}:6004")),
        "post-confirm pre-commit crash loses 6004 under best-effort contract"
    );

    // Now allow gap persistence to succeed and resume rec-1 (old cursor rejected -> gap persisted!).
    gap_hook.fail.store(false, Ordering::SeqCst);
    *hook.crash_event_id.lock().unwrap() = None;
    host.mcp_resume_subscription("rec-1", &sub1.binding_id)
        .await?;
    wait_for_cond(
        "rec-1 persists gap on CURSOR_EXPIRED",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = sub1.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("rec-1", &bid).await?;
                Ok(s.gap_detected && s.status == BindingStatus::Degraded)
            }
        },
    )
    .await?;
    let s1_before_reset = host
        .mcp_subscription_status("rec-1", &sub1.binding_id)
        .await?;
    assert_eq!(
        s1_before_reset.remote_checkpoint, s1_gap_fail.remote_checkpoint,
        "CURSOR_EXPIRED must preserve old checkpoint until explicit baseline"
    );

    // Explicit baseline re-establishment now succeeds and receives 6005!
    host.mcp_reestablish_subscription_baseline("rec-1", &sub1.binding_id)
        .await?;
    wait_for_cond(
        "rec-1 active on fresh baseline",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = sub1.binding_id.clone();
            async move {
                Ok(host.mcp_subscription_status("rec-1", &bid).await?.status
                    == BindingStatus::Active)
            }
        },
    )
    .await?;
    mock.enqueue(tg_push_message(
        6005,
        -2001,
        "supergroup",
        "after fresh baseline",
    ));
    wait_for_cond("rec-1 receives 6005", Duration::from_secs(10), || {
        let host = host.clone();
        async move {
            Ok(read_agent_event_ids(&host, "rec-1")
                .await?
                .contains(&format!("telegram:{TG_PUSH_BOT_A_ID}:6005")))
        }
    })
    .await?;

    // 4. Telegram HTTP 409 conflict: stops polling WITHOUT deleteWebhook, surfaces UpstreamConflict!
    mock.script_status(StatusCode::CONFLICT);
    wait_for_cond(
        "409 surfaces degraded without deleteWebhook",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = sub1.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("rec-1", &bid).await?;
                Ok(s.status == BindingStatus::Degraded
                    && s.last_error.as_deref().is_some_and(|e| {
                        e.contains("GET_UPDATES_CONFLICT") || e.contains("CURSOR_EXPIRED")
                    }))
            }
        },
    )
    .await?;
    assert_eq!(
        mock.delete_webhook_calls(),
        0,
        "409 must NEVER call deleteWebhook"
    );
    let s1_409 = host
        .mcp_subscription_status("rec-1", &sub1.binding_id)
        .await?;
    assert_tg_no_secret_leaked(&serde_json::to_string(&s1_409)?, "409 status");

    // 5. Invalid cursor (malformed cursor persisted in DB) -> rejected, preserves scene, gap_detected=false!
    let sub_invalid = host
        .mcp_add_subscription(
            "rec-invalid",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-rec".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": -2009 }))?,
                delivery: Some(McpDeliveryPreference::Stream),
                ..Default::default()
            },
        )
        .await?;
    host.mcp_pause_subscription("rec-invalid", &sub_invalid.binding_id)
        .await?;
    {
        let bid = sub_invalid.binding_id.clone();
        let gen = sub_invalid.generation;
        host.with_inbox(move |store| {
            store
                .ingest_batch(
                    BindingScope {
                        owner_agent_id: "rec-invalid",
                        binding_id: &bid,
                        generation: gen,
                    },
                    &[],
                    holon_inbox::BatchProgress {
                        remote_checkpoint: Some("malformed-invalid-cursor-!@#"),
                        gap_detected: Some(false),
                    },
                    Utc::now(),
                )
                .ok();
            Ok(())
        })
        .await?;
    }
    // Directly seed invalid checkpoint via active -> update -> resume:
    {
        let bid = sub_invalid.binding_id.clone();
        let gen = sub_invalid.generation;
        host.with_inbox(move |store| {
            let scope = BindingScope {
                owner_agent_id: "rec-invalid",
                binding_id: &bid,
                generation: gen,
            };
            store.set_binding_status(scope, BindingStatus::Active, Utc::now())?;
            store.ingest_batch(
                scope,
                &[],
                holon_inbox::BatchProgress {
                    remote_checkpoint: Some("malformed-invalid-cursor-!@#"),
                    gap_detected: Some(false),
                },
                Utc::now(),
            )?;
            store.set_binding_status(scope, BindingStatus::Paused, Utc::now())?;
            Ok(())
        })
        .await?;
    }
    host.mcp_resume_subscription("rec-invalid", &sub_invalid.binding_id)
        .await?;
    wait_for_cond(
        "INVALID_CURSOR degrades preserving scene",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = sub_invalid.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("rec-invalid", &bid).await?;
                Ok(s.status == BindingStatus::Degraded
                    && s.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("INVALID_CURSOR")))
            }
        },
    )
    .await?;
    let s_inv = host
        .mcp_subscription_status("rec-invalid", &sub_invalid.binding_id)
        .await?;
    assert!(
        !s_inv.gap_detected,
        "INVALID_CURSOR must NOT set gap_detected"
    );
    assert_eq!(
        s_inv.remote_checkpoint.as_deref(),
        Some("malformed-invalid-cursor-!@#")
    );
    assert!(host
        .mcp_reestablish_subscription_baseline("rec-invalid", &sub_invalid.binding_id)
        .await
        .is_err());

    // 6. Credential rotation (轮换): rotate token on cred-a -> fences old generation,
    //    re-verifies new token, monotonic generation increases, zero dual polling!
    host.mcp_remove_subscription("rec-invalid", &sub_invalid.binding_id)
        .await?;
    host.mcp_remove_subscription("rec-2", &sub2.binding_id)
        .await?;
    if host
        .mcp_subscription_status("rec-1", &sub1.binding_id)
        .await?
        .gap_detected
    {
        let _ = host
            .mcp_reestablish_subscription_baseline("rec-1", &sub1.binding_id)
            .await;
    }
    let gen_before_rot = host
        .mcp_exclusive_coordinator_snapshot()
        .into_iter()
        .map(|s| s.generation)
        .max()
        .unwrap_or(0);
    let mut rotated_store = CredentialStoreFile::default();
    rotated_store.profiles.insert(
        "cred-a".to_owned(),
        CredentialProfileFile::new(
            CredentialKind::BearerToken,
            TG_PUSH_BOT_A_ROTATED_TOKEN.to_owned(),
        ),
    );
    save_credential_store_at(&credential_store_path(tmp.path()), &rotated_store)?;
    host.mcp_restart_connector_sessions("tg-rec").await?;
    wait_for_cond(
        "rotated generation becomes active or detects epoch cursor gap",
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
                Ok(max_gen > gen_before_rot)
            }
        },
    )
    .await?;
    assert!(mock.max_concurrent_get_updates() <= 1);

    let rpcs = read_rpc_method_counts(&rpc_log);
    assert_eq!(rpcs.get("events/resolve").copied().unwrap_or(0), 0);
    assert_eq!(rpcs.get("events/collect").copied().unwrap_or(0), 0);
    eprintln!(
        "[5620-evidence:telegram-recovery] rpcs={rpcs:?} max_polls={} delete_webhook={} get_me={}",
        mock.max_concurrent_get_updates(),
        mock.delete_webhook_calls(),
        mock.get_me_count()
    );

    host.shutdown_mcp_host().await;
    api_task.abort();
    Ok(())
}

#[tokio::test]
async fn telegram_push_legacy_rejection_explicit_migration_pending_drain_and_interrupt_recovery(
) -> Result<()> {
    use holon::mcp::subscriptions::source_host::ExclusiveHostKey;
    use holon_inbox::{
        BusinessKeys, CursorUpdate, IncomingEvent, IncomingPayload, McpSubscriptionOptions,
        NotifyPolicy, SourceBatchCommit, SourceBatchEvent, SourcePendingTarget, SourceRecoveryMode,
        SourceStreamSpec, WakeClass,
    };

    let (node_bin, push_server_js) = resolve_tg_push_plugin().await?;
    let legacy_server_js = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/mcp_event_plugin/fixtures/telegram-mcp/server.js");
    ensure!(
        legacy_server_js.is_file(),
        "legacy v0.1.0 telegram-mcp fixture missing"
    );

    let tmp = tempfile::tempdir()?;
    let legacy_rpc_log = tmp.path().join("rpc-legacy.jsonl");
    let push_rpc_log = tmp.path().join("rpc-push.jsonl");
    let legacy_launcher = create_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-telegram-mcp",
        &node_bin,
        &legacy_server_js,
        &legacy_rpc_log,
    )?;
    let push_dir = tmp.path().join("push-bin");
    std::fs::create_dir_all(&push_dir)?;
    let push_launcher = create_rpc_recording_launcher(
        &push_dir,
        "agentinbox-telegram-mcp",
        &node_bin,
        &push_server_js,
        &push_rpc_log,
    )?;

    let mock = MockTgPushBotApi::new(TG_PUSH_BOT_A_ID, TG_PUSH_BOT_A_TOKEN, "push_mig_bot");
    let (api_base, api_task) = spawn_mock_tg_push_api(mock.clone()).await?;
    let api_env = api_base
        .strip_prefix("http://")
        .unwrap_or(&api_base)
        .trim_end_matches('/');
    let expected_host_key = ExclusiveHostKey::from_verified_parts(
        "telegram-mcp",
        api_env,
        "telegram_bot",
        &TG_PUSH_BOT_A_ID.to_string(),
    )?;
    let legacy_stream_key = format!(
        "stream:v1:telegram-mcp:{}:telegram_bot:{}:updates",
        holon::mcp::subscriptions::source_host::encode_key_segment(api_env),
        TG_PUSH_BOT_A_ID
    );

    let mut instances = BTreeMap::new();
    instances.insert(
        "tg-mig".to_owned(),
        tg_push_stdio_connector(&legacy_launcher, &api_base, "cred-a", &[]),
    );
    instances.insert(
        "tg-peer-alias".to_owned(),
        tg_push_stdio_connector(&legacy_launcher, &api_base, "cred-a", &[]),
    );
    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![
            grant_tg_delivery("default", "tg-mig", &["poll", "push"]),
            grant_tg_delivery("peer-alias-agent", "tg-peer-alias", &["poll", "push"]),
        ],
    };

    let host = build_tg_push_host(
        tmp.path(),
        connectors,
        &[("cred-a", TG_PUSH_BOT_A_TOKEN)],
        None,
    )
    .await?;
    let _ = host.create_named_agent("peer-alias-agent", None).await;

    // 1. Legacy-only v0.1.0 plugin MUST be rejected BEFORE collection with
    //    explicit migration guidance and ZERO events/resolve or events/collect calls!
    let legacy_add_err = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".to_owned(),
                connector_id: Some("tg-mig".to_owned()),
                arguments: serde_json::from_value(json!({ "chatId": -3099 }))?,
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
        "legacy v0.1.0 telegram plugin must be rejected before collection: {legacy_add_err:?}"
    );
    assert_eq!(mock.get_updates_calls().len(), 0);
    let rpcs_after_legacy_add = read_rpc_method_counts(&legacy_rpc_log);
    assert_eq!(
        rpcs_after_legacy_add
            .get("events/resolve")
            .copied()
            .unwrap_or(0),
        0
    );
    assert_eq!(
        rpcs_after_legacy_add
            .get("events/collect")
            .copied()
            .unwrap_or(0),
        0
    );

    // 2. Seed realistic persisted legacy Resolve/Collect bindings + historical
    //    committed inbox entry + unsettled `inbox_source_pending_deliveries` row
    //    (as left behind by a pre-upgrade daemon before upgrading to the candidate).
    let legacy_bid = "mcp:legacy-tg-mig-5620".to_owned();
    let peer_bid = "mcp:legacy-tg-peer-5620".to_owned();
    let legacy_config_json = json!({
        "connector_id": "tg-mig",
        "event_name": "telegram.bot.updates",
        "arguments": { "chatId": -3001, "pollIntervalSecs": 5 },
        "delivery_mode": "poll",
        "retire_on_terminal": false,
        "exclusive": {
            "exclusive_host_key": expected_host_key.as_str(),
            "stream_key": legacy_stream_key,
            "trusted_provider_id": "telegram-mcp",
            "recovery_mode": "offset",
            "intake_scope_digest": "sha256:legacy-tg-scope",
            "collection_path": "resolve_collect"
        }
    });
    let peer_config_json = json!({
        "connector_id": "tg-peer-alias",
        "event_name": "telegram.bot.updates",
        "arguments": { "chatId": -3002, "pollIntervalSecs": 1 },
        "delivery_mode": "poll",
        "retire_on_terminal": false,
        "exclusive": {
            "exclusive_host_key": expected_host_key.as_str(),
            "stream_key": legacy_stream_key,
            "trusted_provider_id": "telegram-mcp",
            "recovery_mode": "offset",
            "intake_scope_digest": "sha256:legacy-tg-scope",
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
            // Seed 1 committed entry + legacy checkpoint `"legacy-offset-900"`.
            let committed_payload = br#"{"update_id":7001,"text":"pre-upgrade committed"}"#;
            let prov = json!({"authority_class":"integration_signal","kind":"mcp_event","connector_id":"tg-mig"});
            let committed_ev = IncomingEvent {
                external_event_id: Some("tg:legacy-committed-7001"),
                business_keys: BusinessKeys::default(),
                source: "mcp:tg-mig",
                event_name: "telegram.bot.updates",
                subject: None,
                group_key: Some("chat:-3001:committed"),
                wake_class: WakeClass::Windowed,
                summary: "pre-upgrade committed event",
                provenance: &prov,
                occurred_at: now,
                payload: Some(IncomingPayload {
                    content_type: "application/json",
                    bytes: committed_payload,
                }),
            };
            store.ingest_poll_page(scope, &[committed_ev], Some("legacy-offset-900"), false, now)?;

            // Seed 1 unsettled pending delivery in historical `inbox_source_pending_deliveries`
            // while binding is temporarily paused so it stays unsettled across upgrade until
            // we explicitly verify preservation & draining!
            store.set_binding_status(scope, BindingStatus::Paused, now)?;
            let stream = store.acquire_source_stream_generation(
                &SourceStreamSpec {
                    stream_key: &sk,
                    exclusive_host_key: &hk,
                    trusted_provider_id: "telegram-mcp",
                    recovery_mode: SourceRecoveryMode::Offset,
                    intake_scope_digest: "sha256:legacy-tg-scope",
                },
                now,
            )?;
            let pending_payload = br#"{"update_id":7002,"text":"pre-upgrade pending delivery"}"#;
            let pending_target = SourcePendingTarget {
                binding: scope,
                source: "mcp:tg-mig",
                event_name: "telegram.bot.updates",
                subject: None,
                group_key: None,
                wake_class: WakeClass::Windowed,
                summary: "pre-upgrade pending event",
                provenance: &prov,
                projected_hints: None,
            };
            let pending_ev = SourceBatchEvent {
                source_event_id: "tg:legacy-pending-7002",
                event_type: "telegram.bot.updates",
                occurred_at: now,
                business_keys: BusinessKeys::default(),
                payload: IncomingPayload {
                    content_type: "application/json",
                    bytes: pending_payload,
                },
                targets: &[pending_target],
            };
            // Commit batch against active scope, then switch back to Active before boot test.
            store.set_binding_status(scope, BindingStatus::Active, now)?;
            store.commit_source_batch(
                &SourceBatchCommit {
                    stream_key: &sk,
                    stream_generation: stream.stream_generation,
                    lease_token: &stream.lease_token,
                    expected_committed_cursor: None,
                    expected_last_committed_seq: 0,
                    participants: &[scope],
                    events: &[pending_ev],
                    cursor: CursorUpdate::Set("legacy-offset-901"),
                    gap: None,
                },
                now,
            )?;
            // Hold pending delivery in Paused until after boot rejection check, or keep
            // binding Active so boot rejects collection while drainer delivers pending row!
            // Keep peer alias Active to test peer alias conflict guard.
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

    // Pause `default`'s legacy binding briefly only if we want pending row still staged
    // for migration report; keep `legacy_bid` Active on boot so we verify BOTH:
    // - boot rejects collection (Degraded + explicit migration message + cursor preserved)
    // - drainer drains historical committed pending delivery cleanly!
    host.shutdown_mcp_host().await;
    drop(host);

    // 3. Boot fresh candidate RuntimeHost over persisted legacy DB state!
    let mut boot_cfg = holon::config::AppConfig::load_with_home(Some(tmp.path().to_path_buf()))?;
    boot_cfg.user_home_dir = None;
    boot_cfg.default_model =
        holon::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6")?;
    boot_cfg.providers =
        holon::config::provider_registry_for_tests(None, Some("dummy"), tmp.path().join(".codex"));
    let host = RuntimeHost::new(boot_cfg)?;
    host.mount_inbox().await?;
    host.spawn_mcp_subscriptions();

    // Legacy binding MUST be rejected before collection -> Degraded with explicit migration
    // guidance, preserving its cursor `"legacy-offset-900"` and draining historical pending row!
    wait_for_cond(
        "boot rejects persisted legacy binding with explicit migration prompt and drains pending delivery",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            let bid = legacy_bid.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                let ids = read_agent_event_ids(&host, "default").await?;
                Ok(s.status == BindingStatus::Degraded
                    && s.remote_checkpoint.as_deref() == Some("legacy-offset-900")
                    && s.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("explicit migration"))
                    && ids.contains(&"tg:legacy-committed-7001".to_owned())
                    && ids.contains(&"tg:legacy-pending-7002".to_owned()))
            }
        },
    )
    .await?;
    assert_eq!(mock.get_updates_calls().len(), 0);

    // Resume on legacy binding MUST be refused before mutating status or collecting!
    let resume_err = host
        .mcp_resume_subscription("default", &legacy_bid)
        .await
        .unwrap_err();
    assert!(
        matches!(resume_err, McpHostError::UnsupportedCapability(_))
            && resume_err.to_string().contains("explicit migration"),
        "resuming legacy binding must fail closed with explicit migration prompt: {resume_err:?}"
    );
    // Restarting connector sessions MUST keep legacy binding Degraded with zero RPCs!
    let restart_res = host.mcp_restart_connector_sessions("tg-mig").await?;
    assert_eq!(restart_res.restarted_subscription_workers, 0);
    let after_restart = host.mcp_subscription_status("default", &legacy_bid).await?;
    assert_eq!(after_restart.status, BindingStatus::Degraded);
    assert_eq!(
        after_restart.remote_checkpoint.as_deref(),
        Some("legacy-offset-900")
    );

    // 4. Peer alias conflict guard: migration MUST refuse while peer alias shares host key!
    let peer_conflict = host
        .mcp_migrate_exclusive_connector_to_push("tg-mig")
        .await
        .unwrap_err();
    assert!(
        matches!(peer_conflict, McpHostError::SourceConflict(_)),
        "migration must refuse while peer alias shares exclusive host key: {peer_conflict:?}"
    );
    host.mcp_remove_subscription("peer-alias-agent", &peer_bid)
        .await?;

    // 5. Capability mismatch preflight: migrating while `tg-mig` still points at legacy
    //    v0.1.0 plugin MUST refuse with UnsupportedCapability and preserve legacy cursor!
    let preflight_mig_err = host
        .mcp_migrate_exclusive_connector_to_push("tg-mig")
        .await
        .unwrap_err();
    assert!(
        matches!(preflight_mig_err, McpHostError::UnsupportedCapability(_)),
        "migration against legacy non-push plugin must fail preflight: {preflight_mig_err:?}"
    );
    let after_bad_mig = host.mcp_subscription_status("default", &legacy_bid).await?;
    assert_eq!(
        after_bad_mig.remote_checkpoint.as_deref(),
        Some("legacy-offset-900"),
        "failed migration must never silently reset cursor"
    );

    // 6. Switch connector to candidate Push plugin (`0.2.0`) and test StopUnconfirmed
    //    interrupt guard before running explicit migration!
    let mut cfg_file = load_persisted_config_at(&persisted_config_path(tmp.path()))?;
    cfg_file.connectors.instances.insert(
        "tg-mig".to_owned(),
        tg_push_stdio_connector(&push_launcher, &api_base, "cred-a", &[]),
    );
    save_persisted_config_at(&persisted_config_path(tmp.path()), &cfg_file)?;

    // Also stage one more unsettled pending delivery while `legacy_bid` is Degraded
    // (temporarily deferred via Paused -> staged -> Degraded after migration check)
    // to prove `preserved_pending_deliveries` drains even AFTER `stream_key` switches to `push:v1:...`!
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
            store.set_binding_status(scope, BindingStatus::Paused, now)?;
            let stream = store.acquire_source_stream_generation(
                &SourceStreamSpec {
                    stream_key: &sk,
                    exclusive_host_key: &hk,
                    trusted_provider_id: "telegram-mcp",
                    recovery_mode: SourceRecoveryMode::Offset,
                    intake_scope_digest: "sha256:legacy-tg-scope",
                },
                now,
            )?;
            let payload = br#"{"update_id":7003,"text":"post-migration drained pending"}"#;
            let prov = json!({"authority_class":"integration_signal","kind":"mcp_event","connector_id":"tg-mig"});
            let target = SourcePendingTarget {
                binding: scope,
                source: "mcp:tg-mig",
                event_name: "telegram.bot.updates",
                subject: None,
                group_key: None,
                wake_class: WakeClass::Windowed,
                summary: "pending drained after migration",
                provenance: &prov,
                projected_hints: None,
            };
            let ev = SourceBatchEvent {
                source_event_id: "tg:legacy-pending-7003",
                event_type: "telegram.bot.updates",
                occurred_at: now,
                business_keys: BusinessKeys::default(),
                payload: IncomingPayload {
                    content_type: "application/json",
                    bytes: payload,
                },
                targets: &[target],
            };
            // Temporarily set Degraded so commit_source_batch accepts participant,
            // then immediately set Paused so drainer defers until explicit migration!
            store.set_binding_status(scope, BindingStatus::Degraded, now)?;
            store.commit_source_batch(
                &SourceBatchCommit {
                    stream_key: &sk,
                    stream_generation: stream.stream_generation,
                    lease_token: &stream.lease_token,
                    expected_committed_cursor: stream.committed_cursor.as_deref(),
                    expected_last_committed_seq: stream.last_committed_seq,
                    participants: &[scope],
                    events: &[ev],
                    cursor: CursorUpdate::Set("legacy-offset-902"),
                    gap: None,
                },
                now,
            )?;
            store.set_binding_status(scope, BindingStatus::Paused, now)?;
            Ok(())
        })
        .await?;
    }
    // Set back to Degraded right before StopUnconfirmed check (paused binding won't auto-start).
    // First verify StopUnconfirmed blocks migration until confirmed for exact generation.
    let coord = host.mcp_exclusive_coordinator();
    let dummy_key = holon::mcp::subscriptions::server_host::ServerInstanceKey {
        connector_id: "tg-stop-test".to_owned(),
        resolved_version_digest: [1; 32],
        transport_config_digest: [1; 32],
        credential_identity_digest: [1; 32],
        effective_auth_digest: [1; 32],
        execution_env_digest: [1; 32],
    };
    let unconfirmed_lease = coord.acquire_standard_push(&expected_host_key, &dummy_key)?;
    let active_gen = unconfirmed_lease.generation();
    unconfirmed_lease.mark_stop_unconfirmed_unresolved();
    let mig_blocked = host
        .mcp_migrate_exclusive_connector_to_push("tg-mig")
        .await
        .unwrap_err();
    assert!(
        matches!(mig_blocked, McpHostError::SourceConflict(_)),
        "StopUnconfirmed must block explicit migration: {mig_blocked:?}"
    );
    assert!(!coord.confirm_unconfirmed_stop(&expected_host_key, active_gen + 99));
    assert!(coord.confirm_unconfirmed_stop(&expected_host_key, active_gen));

    // 7. Run explicit migration Legacy -> Standard Push (`0.2.0`) while `legacy_bid`
    //    is Paused so the drainer deterministically defers `tg:legacy-pending-7003`
    //    across the migration boundary (`preserved_pending_deliveries == 1`), then
    //    resume the migrated Standard Push binding so it opens Push and drains the
    //    pre-migration pending row via `pre_migration_stream_key`.
    let mig_report = host
        .mcp_migrate_exclusive_connector_to_push("tg-mig")
        .await?;
    assert_eq!(mig_report.migrated_bindings, vec![legacy_bid.clone()]);
    assert_eq!(
        mig_report.stripped_poll_params, 1,
        "migration must strip deprecated pollIntervalSecs"
    );
    assert_eq!(
        mig_report.preserved_pending_deliveries, 1,
        "migration must preserve unsettled pending delivery count"
    );
    assert_eq!(
        host.mcp_subscription_status("default", &legacy_bid)
            .await?
            .status,
        BindingStatus::Paused,
        "paused legacy binding stays Paused until explicitly resumed"
    );
    host.mcp_resume_subscription("default", &legacy_bid).await?;

    wait_for_cond(
        "migrated binding active on Push and post-migration pending delivery drained",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let bid = legacy_bid.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                let ids = read_agent_event_ids(&host, "default").await?;
                Ok(s.status == BindingStatus::Active
                    && s.delivery_mode == "push"
                    && ids.contains(&"tg:legacy-pending-7003".to_owned()))
            }
        },
    )
    .await?;
    let after_mig = host.mcp_subscription_status("default", &legacy_bid).await?;
    assert!(!after_mig.arguments.contains_key("pollIntervalSecs"));
    assert!(after_mig.gap_detected);
    assert_eq!(after_mig.generation, legacy_gen);

    // Deliver a fresh event on Push and verify all prior committed + drained events remain!
    mock.enqueue(tg_push_message(
        70030,
        -3001,
        "supergroup",
        "post-migration push event",
    ));
    wait_for_cond(
        "Push delivers 70030 preserving prior committed and drained pending events",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(read_agent_event_ids(&host, "default").await?.len() == 4) }
        },
    )
    .await?;

    // 8. Daemon restart interrupt recovery: cross-epoch CURSOR_EXPIRED -> durable gap ->
    //    explicit baseline re-establishment -> continues delivering real events!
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
    wait_for_cond(
        "restarted daemon admits migrated Push binding and detects cross-epoch CURSOR_EXPIRED",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let bid = legacy_bid.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                Ok(host.mcp_server_host().snapshot().total_connects >= 1
                    && s.status == BindingStatus::Degraded
                    && s.gap_detected
                    && s.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("CURSOR_EXPIRED")))
            }
        },
    )
    .await?;
    host.mcp_reestablish_subscription_baseline("default", &legacy_bid)
        .await?;
    wait_for_cond(
        "restarted Push binding active after explicit baseline reset",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let bid = legacy_bid.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                Ok(s.status == BindingStatus::Active && s.delivery_mode == "push")
            }
        },
    )
    .await?;
    mock.enqueue(tg_push_message(
        70040,
        -3001,
        "supergroup",
        "post-restart push event",
    ));
    wait_for_cond(
        "restarted Push delivers 70040 preserving all prior events",
        Duration::from_secs(10),
        || {
            let host = host.clone();
            async move { Ok(read_agent_event_ids(&host, "default").await?.len() == 5) }
        },
    )
    .await?;

    // 9. Version-level rollback boundary: stop new host cleanly, point connector back at
    //    legacy v0.1.0 fixture, and confirm new candidate host refuses to probe old RPCs!
    host.shutdown_mcp_host().await;
    drop(host);
    let polls_before_rollback_check = mock.get_updates_calls().len();
    let mut cfg_rb = load_persisted_config_at(&persisted_config_path(tmp.path()))?;
    cfg_rb.connectors.instances.insert(
        "tg-mig".to_owned(),
        tg_push_stdio_connector(&legacy_launcher, &api_base, "cred-a", &[]),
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
    wait_for_cond(
        "new candidate host rejects downgraded legacy plugin without probing old RPCs",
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
    assert_eq!(mock.get_updates_calls().len(), polls_before_rollback_check);
    host_rb.shutdown_mcp_host().await;

    let host_push_rpcs = read_rpc_method_counts(&push_rpc_log);
    let host_legacy_rpcs = read_rpc_method_counts(&legacy_rpc_log);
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
    assert_eq!(mock.max_concurrent_get_updates(), 1);

    // Separate active test-side probe against candidate plugin (`0.2.0`):
    let test_probe_rpcs = probe_tg_candidate_removed_methods(
        &node_bin,
        &push_server_js,
        &[
            ("TELEGRAM_BOT_TOKEN", TG_PUSH_BOT_A_TOKEN),
            ("TELEGRAM_API_BASE", &api_base),
        ],
    )
    .await?;

    eprintln!(
        "[5620-evidence:telegram-migration] host_push_rpcs={host_push_rpcs:?} host_legacy_rpcs={host_legacy_rpcs:?} test_probe_rpcs={test_probe_rpcs:?} max_polls={} delivered=5",
        mock.max_concurrent_get_updates()
    );

    api_task.abort();
    Ok(())
}
