//! End-to-end integration tests exercising the real `agentinbox-telegram-mcp`
//! Node.js stdio plugin hosted by Holon's exclusive Source Host + `inbox.db`
//! against an offline mock Telegram Bot API (`#5477`).
//!
//! By default these tests execute the reproducible pinned plugin build under
//! `tests/mcp_event_plugin/fixtures/telegram-mcp/` (verified against
//! `plugin-pin.json`). Set `HOLON_TEST_TELEGRAM_MCP_JS` to point directly at a
//! local `agentinbox/plugins/telegram-mcp/dist/src/server.js` build to verify
//! an uncommitted checkout.

use super::*;
use anyhow::{ensure, Context, Result};
use axum::extract::Path as AxumPath;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use holon::host::RuntimeHost;
use holon::mcp::{McpSubscriptionAddRequest, McpSubscriptionReasonCode};
use holon_inbox::{BindingStatus, InboxConfig, ReadQuery};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

const TG_AGENT_A: &str = "default";
const TG_AGENT_B: &str = "tg-agent-b";
const TG_AGENT_C: &str = "tg-agent-c";
const TG_AGENT_D: &str = "tg-agent-d";
const TG_BOT_ID: u64 = 7700112233;
const TG_BOT_TOKEN: &str = "7700112233:fake-secret-telegram-token-5477-do-not-leak";
const TG_UPSTREAM_SECRET: &str = "mock-upstream-private-detail-5477";

#[derive(Debug, Clone)]
struct BotApiCall {
    method: String,
    offset: Option<u64>,
    allowed_updates: Vec<String>,
}

#[derive(Clone)]
struct MockTelegramBotApi {
    expected_token: String,
    bot_id: u64,
    bot_username: String,
    /// Unconfirmed upstream queue, mimicking Telegram's pending `getUpdates` buffer.
    queue: Arc<Mutex<VecDeque<Value>>>,
    /// One-shot scripted responses for `getUpdates` (`status`, optional JSON body).
    scripted_get_updates: Arc<Mutex<VecDeque<(StatusCode, Option<Value>)>>>,
    /// Ordered call log for `getMe`, `getUpdates`, `sendMessage`, etc.
    calls: Arc<Mutex<Vec<BotApiCall>>>,
    in_flight_get_updates: Arc<AtomicUsize>,
    completed_get_updates: Arc<AtomicUsize>,
    max_concurrent_get_updates: Arc<AtomicUsize>,
    get_updates_delay_ms: u64,
}

impl MockTelegramBotApi {
    fn new(bot_id: u64, token: &str, username: &str) -> Self {
        Self {
            expected_token: token.to_owned(),
            bot_id,
            bot_username: username.to_owned(),
            queue: Arc::new(Mutex::new(VecDeque::new())),
            scripted_get_updates: Arc::new(Mutex::new(VecDeque::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
            in_flight_get_updates: Arc::new(AtomicUsize::new(0)),
            completed_get_updates: Arc::new(AtomicUsize::new(0)),
            max_concurrent_get_updates: Arc::new(AtomicUsize::new(0)),
            get_updates_delay_ms: 15,
        }
    }

    fn enqueue_update(&self, update: Value) {
        self.queue.lock().unwrap().push_back(update);
    }

    fn script_get_updates_status(&self, status: StatusCode) {
        self.scripted_get_updates
            .lock()
            .unwrap()
            .push_back((status, None));
    }

    fn script_get_updates_batch(&self, updates: Vec<Value>) {
        self.scripted_get_updates.lock().unwrap().push_back((
            StatusCode::OK,
            Some(json!({ "ok": true, "result": updates })),
        ));
    }

    fn get_updates_calls(&self) -> Vec<BotApiCall> {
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

    fn completed_get_updates(&self) -> usize {
        self.completed_get_updates.load(Ordering::SeqCst)
    }

    fn queue_update_ids(&self) -> Vec<u64> {
        self.queue
            .lock()
            .unwrap()
            .iter()
            .filter_map(|u| u.get("update_id").and_then(Value::as_u64))
            .collect()
    }
}

fn update_message(update_id: u64, chat_id: i64, chat_type: &str, text: &str) -> Value {
    let now_secs = Utc::now().timestamp();
    json!({
        "update_id": update_id,
        "message": {
            "message_id": update_id * 10,
            "date": now_secs,
            "chat": { "id": chat_id, "type": chat_type },
            "text": text
        }
    })
}

fn update_edited_message(update_id: u64, chat_id: i64, chat_type: &str, text: &str) -> Value {
    let now_secs = Utc::now().timestamp();
    json!({
        "update_id": update_id,
        "edited_message": {
            "message_id": update_id * 10,
            "edit_date": now_secs,
            "chat": { "id": chat_id, "type": chat_type },
            "text": text
        }
    })
}

async fn handle_mock_telegram_api(
    State(state): State<MockTelegramBotApi>,
    AxumPath((bot_segment, method)): AxumPath<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let expected_segment = format!("bot{}", state.expected_token);
    if bot_segment != expected_segment {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error_code": 401,
                "description": format!("Unauthorized {} {}", TG_UPSTREAM_SECRET, state.expected_token)
            })),
        )
            .into_response();
    }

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

    if method == "getMe" {
        state.calls.lock().unwrap().push(BotApiCall {
            method,
            offset: None,
            allowed_updates: Vec::new(),
        });
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "result": {
                    "id": state.bot_id,
                    "is_bot": true,
                    "first_name": "HolonTestBot",
                    "username": state.bot_username
                }
            })),
        )
            .into_response();
    }

    if method == "getUpdates" {
        let prev = state.in_flight_get_updates.fetch_add(1, Ordering::SeqCst);
        let concurrent = prev + 1;
        state
            .max_concurrent_get_updates
            .fetch_max(concurrent, Ordering::SeqCst);
        state.calls.lock().unwrap().push(BotApiCall {
            method: "getUpdates".to_owned(),
            offset,
            allowed_updates: allowed_updates.clone(),
        });

        // Small delay so concurrent pollers, if any ever existed, would overlap deterministically.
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
                        "description": format!(
                            "Conflict: terminated by other getUpdates request; {} {}",
                            TG_UPSTREAM_SECRET, state.expected_token
                        )
                    })),
                )
                    .into_response()
            }
        } else {
            let mut q = state.queue.lock().unwrap();
            // Telegram confirms and removes updates with update_id < offset only when offset is sent.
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

        state.in_flight_get_updates.fetch_sub(1, Ordering::SeqCst);
        state.completed_get_updates.fetch_add(1, Ordering::SeqCst);
        return response;
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "result": {
                "message_id": 1,
                "chat": { "id": body.get("chat_id").cloned().unwrap_or(json!(0)) }
            }
        })),
    )
        .into_response()
}

async fn spawn_mock_telegram_api(
    state: MockTelegramBotApi,
) -> Result<(String, String, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = Router::new()
        .route("/{bot_segment}/{method}", post(handle_mock_telegram_api))
        .with_state(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), addr.to_string(), handle))
}

async fn resolve_node_and_plugin_entrypoint(scratch: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    let explicit = std::env::var_os("HOLON_TEST_TELEGRAM_MCP_JS").map(PathBuf::from);
    let node_out = match tokio::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .await
    {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            ensure!(
                explicit.is_none(),
                "HOLON_TEST_TELEGRAM_MCP_JS was set but Node.js is not installed"
            );
            eprintln!("skipping real Telegram plugin test: Node.js is not installed");
            return Ok(None);
        }
        res => res?,
    };
    ensure!(
        node_out.status.success(),
        "Node.js executable lookup failed"
    );
    let node_bin = PathBuf::from(String::from_utf8(node_out.stdout)?.trim());

    let server_js = match explicit {
        Some(path) => {
            ensure!(
                path.is_file(),
                "HOLON_TEST_TELEGRAM_MCP_JS does not exist: {}",
                path.display()
            );
            path
        }
        None => Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/mcp_event_plugin/fixtures/telegram-mcp/server.js"),
    };
    ensure!(
        server_js.is_file(),
        "Telegram MCP plugin entrypoint missing at {}",
        server_js.display()
    );

    // Create a launcher script named `agentinbox-telegram-mcp` so Holon's
    // `derive_trusted_provider_id` resolves trusted_provider_id = "telegram-mcp".
    use std::os::unix::fs::PermissionsExt;
    let launcher = scratch.join("agentinbox-telegram-mcp");
    let script = format!(
        "#!/bin/sh\nexec '{}' '{}' \"$@\"\n",
        node_bin.display(),
        server_js.display()
    );
    std::fs::write(&launcher, script)?;
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))?;

    Ok(Some((launcher, server_js)))
}

fn telegram_stdio_connector(
    launcher: &Path,
    api_base: &str,
    credential_profile: &str,
    extra_env: &[(&str, &str)],
) -> ConnectorInstanceConfigFile {
    let mut env = BTreeMap::new();
    env.insert("TELEGRAM_BOT_TOKEN".to_owned(), "{{secret}}".to_owned());
    env.insert("TELEGRAM_API_BASE".to_owned(), api_base.to_owned());
    env.insert("TELEGRAM_POLL_INTERVAL_MS".to_owned(), "25".to_owned());
    for &(k, v) in extra_env {
        env.insert(k.to_owned(), v.to_owned());
    }
    serde_json::from_value(json!({
        "transport": "stdio",
        "program": launcher.to_string_lossy(),
        "args": [],
        "description": "Real agentinbox-telegram-mcp stdio connector",
        "credential_profile": credential_profile,
        "env": env,
        "enabled": true,
        "min_poll_interval_ms": 25
    }))
    .expect("valid telegram stdio ConnectorInstanceConfigFile")
}

fn grant_tg(agent: &str, connector: &str) -> ConnectorBindingConfigFile {
    ConnectorBindingConfigFile {
        agent_id: agent.to_owned(),
        connector_id: connector.to_owned(),
        events: vec![McpEventBindingConfigFile {
            event_name: "telegram.bot.updates".to_owned(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["poll".to_owned()],
        }],
        tools: vec!["send_message".to_owned()],
    }
}

async fn tg_read_event_ids(host: &RuntimeHost, agent: &str) -> Result<Vec<String>> {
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

async fn tg_wait_until<F, Fut>(label: &str, mut cond: F) -> Result<()>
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

async fn tg_wait_for_fresh_idle_cycle(mock: &MockTelegramBotApi, label: &str) -> Result<()> {
    // Wait for two completed getUpdates calls so any collect already in flight with a prior
    // participant snapshot finishes AND a fresh cycle with the updated subscribers completes
    // before the test enqueues new updates.
    let before = mock.completed_get_updates();
    tg_wait_until(label, || async {
        Ok(mock.completed_get_updates() >= before + 2)
    })
    .await
}

async fn tg_wait_for_recovered_subscribers(
    host: &RuntimeHost,
    mock: &MockTelegramBotApi,
    expected_subscribers: usize,
    label: &str,
) -> Result<()> {
    tg_wait_until(label, || async {
        let diag = host.mcp_exclusive_source_diagnostics().await?;
        Ok(diag
            .streams
            .iter()
            .any(|s| s.active && s.active_subscribers == expected_subscribers))
    })
    .await?;
    tg_wait_for_fresh_idle_cycle(mock, label).await
}

async fn tg_wait_for_event_count(
    host: &RuntimeHost,
    agent: &str,
    expected: usize,
) -> Result<Vec<String>> {
    tg_wait_until(
        &format!("{agent} to have >= {expected} inbox entries"),
        || async { Ok(tg_read_event_ids(host, agent).await?.len() >= expected) },
    )
    .await?;
    tg_read_event_ids(host, agent).await
}

fn assert_no_secret_leaked(haystack: &str, label: &str) {
    assert!(
        !haystack.contains(TG_BOT_TOKEN),
        "{label} must never leak Telegram bot token"
    );
    assert!(
        !haystack.contains(TG_UPSTREAM_SECRET),
        "{label} must never leak raw upstream error description"
    );
}

#[test]
fn telegram_pinned_plugin_manifest_matches_fixture_digests() -> Result<()> {
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_event_plugin/fixtures/telegram-mcp");
    let pin_path = fixture_dir.join("plugin-pin.json");
    let raw = std::fs::read_to_string(&pin_path)
        .with_context(|| format!("missing pinned plugin record: {}", pin_path.display()))?;
    let pin: Value = serde_json::from_str(&raw)?;
    assert_eq!(pin["packageName"], "@holon-run/agentinbox-plugin-telegram");
    assert_eq!(pin["contractVersion"], 1);
    let commit = pin["sourceCommit"]
        .as_str()
        .context("sourceCommit must be a string")?;
    assert!(
        commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit()),
        "sourceCommit must be a full 40-char git commit SHA, got {commit:?}"
    );
    let files = pin["files"]
        .as_object()
        .context("files must be a filename -> sha256 map")?;
    let mut disk_js_files: Vec<String> = std::fs::read_dir(&fixture_dir)?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("js") {
                path.file_name()?.to_str().map(str::to_owned)
            } else {
                None
            }
        })
        .collect();
    disk_js_files.sort();
    let mut pinned_files: Vec<String> = files.keys().cloned().collect();
    pinned_files.sort();
    assert_eq!(
        disk_js_files, pinned_files,
        "fixture .js file set must exactly match plugin-pin.json files"
    );
    assert!(files.contains_key("server.js"));
    assert!(files.contains_key("events.js"));
    assert!(files.contains_key("bot_api.js"));
    for (name, expected_digest) in files {
        let bytes = std::fs::read(fixture_dir.join(name))
            .with_context(|| format!("missing pinned plugin file {name}"))?;
        let actual = format!("sha256:{:x}", Sha256::digest(&bytes));
        assert_eq!(
            expected_digest.as_str(),
            Some(actual.as_str()),
            "SHA-256 mismatch for pinned plugin file {name}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn telegram_real_plugin_aliases_chats_filter_change_no_match_pause_and_restart() -> Result<()>
{
    let scratch = tempfile::tempdir()?;
    let Some((launcher, _)) = resolve_node_and_plugin_entrypoint(scratch.path()).await? else {
        return Ok(());
    };

    let mock = MockTelegramBotApi::new(TG_BOT_ID, TG_BOT_TOKEN, "holon_ops_bot");
    let (api_base, _api_host, mock_srv) = spawn_mock_telegram_api(mock.clone()).await?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let mut creds = CredentialStoreFile::default();
    creds.profiles.insert(
        "tg-bot-cred".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, TG_BOT_TOKEN.into()),
    );
    save_credential_store_at(&credential_store_path(&config.home_dir), &creds)?;

    // Two aliases pointing to the SAME verified bot with identical installation scope, plus a
    // third alias with conflicting installation allowedUpdates.
    config.stored_config.connectors.instances.insert(
        "tg-ops".into(),
        telegram_stdio_connector(&launcher, &api_base, "tg-bot-cred", &[]),
    );
    config.stored_config.connectors.instances.insert(
        "tg-dev".into(),
        telegram_stdio_connector(&launcher, &api_base, "tg-bot-cred", &[]),
    );
    config.stored_config.connectors.instances.insert(
        "tg-scope-conflict".into(),
        telegram_stdio_connector(
            &launcher,
            &api_base,
            "tg-bot-cred",
            &[("TELEGRAM_ALLOWED_UPDATES", "message")],
        ),
    );
    config.stored_config.connectors.bindings.extend([
        grant_tg(TG_AGENT_A, "tg-ops"),
        grant_tg(TG_AGENT_B, "tg-dev"),
        grant_tg(TG_AGENT_C, "tg-ops"),
        grant_tg(TG_AGENT_D, "tg-dev"),
        grant_tg(TG_AGENT_D, "tg-scope-conflict"),
    ]);
    support::persist_reload_config(&mut config)?;

    let host = RuntimeHost::new(config.clone())?;
    host.mount_inbox().await?;
    for agent in [TG_AGENT_A, TG_AGENT_B, TG_AGENT_C, TG_AGENT_D] {
        host.create_named_agent(agent, None).await?;
    }

    // 1) Attach subscriptions across two aliases (`tg-ops` & `tg-dev`), two chats (-1001 & -1002),
    //    and two agents sharing the same chat (-1001: A & C).
    let sub_a = host
        .mcp_add_subscription(
            TG_AGENT_A,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg-ops".into()),
                arguments: serde_json::from_value(json!({ "chatId": "-1001" }))?,
                ..Default::default()
            },
        )
        .await?;
    // Verify `events/resolve` called `getMe` before any `getUpdates`.
    assert!(mock.get_me_count() >= 1);

    let sub_b = host
        .mcp_add_subscription(
            TG_AGENT_B,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg-dev".into()),
                arguments: serde_json::from_value(json!({ "chatId": "-1002" }))?,
                ..Default::default()
            },
        )
        .await?;
    let sub_c = host
        .mcp_add_subscription(
            TG_AGENT_C,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg-ops".into()),
                arguments: serde_json::from_value(json!({ "chatId": "-1001" }))?,
                ..Default::default()
            },
        )
        .await?;

    // Conflicting installation scope on the same verified bot MUST fail closed with conflict
    // rather than spawning a second poller.
    let conflict_err = host
        .mcp_add_subscription(
            TG_AGENT_D,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg-scope-conflict".into()),
                arguments: serde_json::from_value(json!({ "chatId": "-1009" }))?,
                ..Default::default()
            },
        )
        .await
        .expect_err("conflicting installation allowedUpdates must be rejected");
    assert!(
        conflict_err
            .to_string()
            .to_ascii_lowercase()
            .contains("conflict"),
        "expected source conflict error, got: {conflict_err}"
    );

    // Wait for a fresh idle getUpdates cycle after all 3 subscriptions attached.
    tg_wait_for_fresh_idle_cycle(&mock, "single poller active after alias attachments").await?;

    // Verify exactly ONE exclusive Source Host and ONE stream shared across aliases, with
    // verified upstream host + bot ID (no alias, no token, no chat ID).
    let diag = host.mcp_exclusive_source_diagnostics().await?;
    assert_eq!(diag.hosts.len(), 1, "aliases must share one Source Host");
    assert_eq!(diag.streams.len(), 1, "aliases must share one Stream");
    let host_key = &diag.hosts[0].exclusive_host_key;
    assert!(
        host_key.contains(&TG_BOT_ID.to_string()) && host_key.contains("telegram_bot"),
        "unexpected exclusive_host_key: {host_key}"
    );
    assert!(!host_key.contains("tg-ops") && !host_key.contains("tg-dev"));
    assert_no_secret_leaked(&serde_json::to_string(&diag)?, "exclusive diagnostics");

    // 2) Push two chats (-1001, -1002) + one unmatched chat (-1009999) in one batch.
    mock.enqueue_update(update_message(9001, -1001, "supergroup", "hello group 1"));
    mock.enqueue_update(update_message(9002, -1002, "supergroup", "hello group 2"));
    mock.enqueue_update(update_message(
        9003,
        -1009999,
        "supergroup",
        "unmatched chat",
    ));

    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_A, 1).await?,
        vec![format!("telegram:{TG_BOT_ID}:9001")]
    );
    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_C, 1).await?,
        vec![format!("telegram:{TG_BOT_ID}:9001")]
    );
    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_B, 1).await?,
        vec![format!("telegram:{TG_BOT_ID}:9002")]
    );

    // Wait until the unmatched update 9003 is confirmed upstream via offset = 9004.
    tg_wait_until(
        "offset advanced past unmatched update 9003 to 9004",
        || async {
            Ok(mock
                .get_updates_calls()
                .iter()
                .any(|c| c.offset == Some(9004)))
        },
    )
    .await?;

    // Agent A ACKs its entry; Agent C's unread entry remains independent.
    host.with_inbox(|store| store.ack_through(TG_AGENT_A, 1, Utc::now()))
        .await?;
    let c_unread = host
        .with_inbox(|store| Ok(store.agent_status(TG_AGENT_C)?.unread_count))
        .await?;
    assert_eq!(c_unread, 1, "A's ACK must not affect C");

    // Late subscriber Agent D joins for -1009999; later after restart we also verify a redelivery
    // of already-deduped 9003 never replays history to Agent D.
    let sub_d = host
        .mcp_add_subscription(
            TG_AGENT_D,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg-dev".into()),
                arguments: serde_json::from_value(json!({ "chatId": "-1009999" }))?,
                ..Default::default()
            },
        )
        .await?;
    assert!(
        tg_read_event_ids(&host, TG_AGENT_D).await?.is_empty(),
        "late subscriber must not receive historical unmatched update 9003"
    );

    // 3) Filter change: Agent A switches from all updates in -1001 to `edited_message` only.
    //    This MUST compile into A's downstream route and MUST NOT crop C's `message` updates.
    host.mcp_remove_subscription(TG_AGENT_A, &sub_a.binding_id)
        .await?;
    let sub_a2 = host
        .mcp_add_subscription(
            TG_AGENT_A,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg-ops".into()),
                arguments: serde_json::from_value(json!({
                    "chatId": "-1001",
                    "allowedUpdates": ["edited_message"]
                }))?,
                ..Default::default()
            },
        )
        .await?;
    tg_wait_for_fresh_idle_cycle(&mock, "poller settled after filter change").await?;

    mock.enqueue_update(update_message(
        9004,
        -1001,
        "supergroup",
        "plain message for C",
    ));
    mock.enqueue_update(update_edited_message(
        9005,
        -1001,
        "supergroup",
        "edited for A and C",
    ));

    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_C, 3).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:9001"),
            format!("telegram:{TG_BOT_ID}:9004"),
            format!("telegram:{TG_BOT_ID}:9005"),
        ]
    );
    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_A, 2).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:9001"),
            format!("telegram:{TG_BOT_ID}:9005"),
        ]
    );
    // Verify upstream `getUpdates` NEVER narrowed `allowed_updates` to A's subscription filter.
    assert!(
        mock.get_updates_calls()
            .iter()
            .all(|c| c.allowed_updates.is_empty()),
        "single subscription filter must never narrow installation allowed_updates"
    );

    // 4) Pause one subscription (A), verify C still receives; then pause all and verify host stops.
    let paused_a = host
        .mcp_pause_subscription(TG_AGENT_A, &sub_a2.binding_id)
        .await?;
    assert_eq!(paused_a.status, BindingStatus::Paused);
    tg_wait_for_fresh_idle_cycle(&mock, "collector observed idle poll after A paused").await?;
    mock.enqueue_update(update_edited_message(
        9006,
        -1001,
        "supergroup",
        "while A paused",
    ));
    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_C, 4).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:9001"),
            format!("telegram:{TG_BOT_ID}:9004"),
            format!("telegram:{TG_BOT_ID}:9005"),
            format!("telegram:{TG_BOT_ID}:9006"),
        ]
    );
    assert_eq!(tg_read_event_ids(&host, TG_AGENT_A).await?.len(), 2);

    // Wait until offset 9007 is confirmed upstream, then pause all remaining subscriptions.
    tg_wait_until("offset 9007 confirmed before full pause", || async {
        Ok(mock
            .get_updates_calls()
            .iter()
            .any(|c| c.offset == Some(9007)))
    })
    .await?;
    host.mcp_pause_subscription(TG_AGENT_B, &sub_b.binding_id)
        .await?;
    host.mcp_pause_subscription(TG_AGENT_C, &sub_c.binding_id)
        .await?;
    host.mcp_pause_subscription(TG_AGENT_D, &sub_d.binding_id)
        .await?;
    let diag_paused = host.mcp_exclusive_source_diagnostics().await?;
    assert!(
        diag_paused.hosts.is_empty(),
        "pausing all subscriptions must stop the exclusive Source Host"
    );
    let polls_while_paused = mock.get_updates_calls().len();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        mock.get_updates_calls().len(),
        polls_while_paused,
        "paused host must not issue getUpdates"
    );

    // Resume A, C, and D before restart.
    host.mcp_resume_subscription(TG_AGENT_A, &sub_a2.binding_id)
        .await?;
    host.mcp_resume_subscription(TG_AGENT_C, &sub_c.binding_id)
        .await?;
    host.mcp_resume_subscription(TG_AGENT_D, &sub_d.binding_id)
        .await?;
    tg_wait_until("resumed collector polled with offset 9007", || async {
        Ok(mock
            .get_updates_calls()
            .iter()
            .skip(polls_while_paused)
            .any(|c| c.offset == Some(9007)))
    })
    .await?;

    // 5) Full RuntimeHost restart over the same temp inbox.db: resumes from offset 9007,
    //    never duplicates committed 9006, and delivers 9007.
    host.shutdown().await?;
    let polls_before_restart = mock.get_updates_calls().len();

    let host2 = RuntimeHost::new(config.clone())?;
    host2.mount_inbox().await?;
    host2.spawn_mcp_subscriptions();

    // Wait for all 3 active persisted subscribers (A, C, D) to recover and complete a fresh poll
    // cycle at offset 9007 before enqueuing 9007 so no single early-recovered subscriber can
    // consume 9007 ahead of its peers.
    tg_wait_for_recovered_subscribers(&host2, &mock, 3, "host2 recovered A/C/D at offset 9007")
        .await?;
    let after_restart_polls: Vec<_> = mock
        .get_updates_calls()
        .into_iter()
        .skip(polls_before_restart)
        .collect();
    assert_eq!(
        after_restart_polls.first().and_then(|c| c.offset),
        Some(9007),
        "first getUpdates after restart must resume from committed offset 9007"
    );

    mock.enqueue_update(update_edited_message(
        9007,
        -1001,
        "supergroup",
        "after restart",
    ));

    assert_eq!(
        tg_wait_for_event_count(&host2, TG_AGENT_A, 3).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:9001"),
            format!("telegram:{TG_BOT_ID}:9005"),
            format!("telegram:{TG_BOT_ID}:9007"),
        ]
    );
    assert_eq!(
        tg_wait_for_event_count(&host2, TG_AGENT_C, 5).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:9001"),
            format!("telegram:{TG_BOT_ID}:9004"),
            format!("telegram:{TG_BOT_ID}:9005"),
            format!("telegram:{TG_BOT_ID}:9006"),
            format!("telegram:{TG_BOT_ID}:9007"),
        ]
    );
    // Ensure 9007 is confirmed upstream (offset 9008) and cleared from mock.queue before
    // simulating a cleared-cursor replay of lower update_id 9003.
    tg_wait_until(
        "offset 9008 confirmed before cleared-cursor replay",
        || async {
            Ok(mock
                .get_updates_calls()
                .iter()
                .any(|c| c.offset == Some(9008)))
        },
    )
    .await?;

    // 6) Verify redelivery dedup: even if cursor is cleared and Telegram replays already-committed
    //    unmatched update 9003 alongside a new 9008 for D, 9003 is deduped (never replayed to D)
    //    and only 9008 is delivered to D.
    host2.shutdown().await?;
    assert!(
        mock.queue_update_ids().is_empty(),
        "mock queue must be drained before replaying 9003 + 9008"
    );
    {
        let conn = rusqlite::Connection::open(config.runtime_db_path().with_file_name("inbox.db"))?;
        conn.execute(
            "UPDATE inbox_source_streams SET committed_cursor = NULL",
            [],
        )?;
    }

    let host3 = RuntimeHost::new(config.clone())?;
    host3.mount_inbox().await?;
    host3.spawn_mcp_subscriptions();
    tg_wait_for_recovered_subscribers(&host3, &mock, 3, "host3 recovered A/C/D before replay")
        .await?;

    mock.enqueue_update(update_message(
        9003,
        -1009999,
        "supergroup",
        "replayed unmatched 9003",
    ));
    mock.enqueue_update(update_message(
        9008,
        -1009999,
        "supergroup",
        "fresh update 9008 for D",
    ));

    assert_eq!(
        tg_wait_for_event_count(&host3, TG_AGENT_D, 1).await?,
        vec![format!("telegram:{TG_BOT_ID}:9008")],
        "replayed historical unmatched 9003 must be deduped; only fresh 9008 delivers to D"
    );

    // Single poller invariant across the entire lifecycle (aliases, filter edits, pause, restart).
    assert_eq!(
        mock.max_concurrent_get_updates(),
        1,
        "must never have more than one concurrent getUpdates poller"
    );

    host3.shutdown().await?;
    mock_srv.abort();
    Ok(())
}

#[tokio::test]
async fn telegram_real_plugin_pre_commit_failure_post_commit_restart_and_full_target() -> Result<()>
{
    let scratch = tempfile::tempdir()?;
    let Some((launcher, _)) = resolve_node_and_plugin_entrypoint(scratch.path()).await? else {
        return Ok(());
    };

    let mock = MockTelegramBotApi::new(TG_BOT_ID, TG_BOT_TOKEN, "holon_reliability_bot");
    let (api_base, _api_host, mock_srv) = spawn_mock_telegram_api(mock.clone()).await?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let mut creds = CredentialStoreFile::default();
    creds.profiles.insert(
        "tg-bot-cred".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, TG_BOT_TOKEN.into()),
    );
    save_credential_store_at(&credential_store_path(&config.home_dir), &creds)?;

    config.stored_config.connectors.instances.insert(
        "tg".into(),
        telegram_stdio_connector(&launcher, &api_base, "tg-bot-cred", &[]),
    );
    config
        .stored_config
        .connectors
        .bindings
        .extend([grant_tg(TG_AGENT_A, "tg"), grant_tg(TG_AGENT_B, "tg")]);
    support::persist_reload_config(&mut config)?;

    let tight_inbox = InboxConfig {
        max_unread_count: 1,
        max_pending_deliveries_per_stream: 4,
        ..InboxConfig::default()
    };
    let host1 = RuntimeHost::new(config.clone())?;
    host1.mount_inbox_with_config(tight_inbox.clone()).await?;
    host1.create_named_agent(TG_AGENT_A, None).await?;
    host1.create_named_agent(TG_AGENT_B, None).await?;

    let _sub_a = host1
        .mcp_add_subscription(
            TG_AGENT_A,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({ "chatId": "-1001" }))?,
                ..Default::default()
            },
        )
        .await?;
    let sub_b = host1
        .mcp_add_subscription(
            TG_AGENT_B,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({ "chatId": "-1001" }))?,
                ..Default::default()
            },
        )
        .await?;

    tg_wait_for_fresh_idle_cycle(&mock, "poller observed idle cycle before fault injection")
        .await?;

    // 1) Inject a real SQLite pre-commit transaction failure on `inbox_source_events`!
    let inbox_db_path = config.runtime_db_path().with_file_name("inbox.db");
    {
        let conn = rusqlite::Connection::open(&inbox_db_path)?;
        conn.execute_batch(
            "CREATE TRIGGER test_fail_source_commit
             BEFORE INSERT ON inbox_source_events
             BEGIN
                 SELECT RAISE(ABORT, 'injected_pre_commit_failure');
             END;",
        )?;
    }

    mock.enqueue_update(update_message(
        5001,
        -1001,
        "supergroup",
        "must not confirm before commit",
    ));

    tg_wait_until("pre-commit failure recorded on stream", || async {
        let diag = host1.mcp_exclusive_source_diagnostics().await?;
        Ok(diag.streams.iter().any(|s| s.commit_failures >= 1))
    })
    .await?;

    // Crucial invariant: offset MUST NOT have advanced to 5002 while commit failed, and update 5001
    // must still remain in Telegram's unconfirmed queue!
    assert!(
        mock.get_updates_calls().iter().all(|c| c.offset.is_none()),
        "failed pre-commit must never send a confirming offset upstream: {:?}",
        mock.get_updates_calls()
    );
    assert_eq!(
        mock.queue_update_ids(),
        vec![5001],
        "uncommitted update 5001 must remain unconfirmed in upstream queue"
    );
    assert!(tg_read_event_ids(&host1, TG_AGENT_A).await?.is_empty());
    assert!(tg_read_event_ids(&host1, TG_AGENT_B).await?.is_empty());

    // Clear the injected pre-commit failure; next poll retries with offset=None, commits 5001,
    // delivers to A & B, and ONLY THEN confirms upstream with offset=5002.
    {
        let conn = rusqlite::Connection::open(&inbox_db_path)?;
        conn.execute_batch("DROP TRIGGER test_fail_source_commit;")?;
    }

    assert_eq!(
        tg_wait_for_event_count(&host1, TG_AGENT_A, 1).await?,
        vec![format!("telegram:{TG_BOT_ID}:5001")]
    );
    assert_eq!(
        tg_wait_for_event_count(&host1, TG_AGENT_B, 1).await?,
        vec![format!("telegram:{TG_BOT_ID}:5001")]
    );
    tg_wait_until("offset 5002 sent only after durable commit", || async {
        Ok(mock
            .get_updates_calls()
            .iter()
            .any(|c| c.offset == Some(5002)))
    })
    .await?;

    // 2) Full target B (unread=1 == max_unread_count) MUST NOT block durable stream progress or A.
    host1
        .with_inbox(|store| store.ack_through(TG_AGENT_A, 1, Utc::now()))
        .await?;
    mock.enqueue_update(update_message(
        5002,
        -1001,
        "supergroup",
        "while B is full #1",
    ));
    assert_eq!(
        tg_wait_for_event_count(&host1, TG_AGENT_A, 2).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:5001"),
            format!("telegram:{TG_BOT_ID}:5002"),
        ]
    );
    tg_wait_until(
        "Agent B degraded on target quota while stream advanced to 5003",
        || async {
            let status = host1
                .mcp_subscription_status(TG_AGENT_B, &sub_b.binding_id)
                .await?;
            let offset_ok = mock
                .get_updates_calls()
                .iter()
                .any(|c| c.offset == Some(5003));
            Ok(status.status == BindingStatus::Degraded && offset_ok)
        },
    )
    .await?;

    // ACK A again and push 5003: stream continues advancing even while B still has 5002 pending!
    host1
        .with_inbox(|store| store.ack_through(TG_AGENT_A, 2, Utc::now()))
        .await?;
    mock.enqueue_update(update_message(
        5003,
        -1001,
        "supergroup",
        "while B is full #2",
    ));
    assert_eq!(
        tg_wait_for_event_count(&host1, TG_AGENT_A, 3).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:5001"),
            format!("telegram:{TG_BOT_ID}:5002"),
            format!("telegram:{TG_BOT_ID}:5003"),
        ]
    );
    tg_wait_until(
        "stream confirmed 5003 (offset 5004) with 2 pending rows for B",
        || async {
            let diag = host1.mcp_exclusive_source_diagnostics().await?;
            let offset_ok = mock
                .get_updates_calls()
                .iter()
                .any(|c| c.offset == Some(5004));
            Ok(offset_ok && diag.streams.iter().any(|s| s.pending_delivery_count == 2))
        },
    )
    .await?;

    // 3) Post-commit restart: shutdown while B still has pending [5002, 5003]; reopen with freed
    //    quota -> Boot 2 resumes at offset 5004, drains B's pending [5002, 5003] without
    //    duplicating A!
    host1.shutdown().await?;
    let polls_before_boot2 = mock.get_updates_calls().len();

    let host2 = RuntimeHost::new(config.clone())?;
    host2
        .mount_inbox_with_config(InboxConfig {
            max_unread_count: 10,
            ..InboxConfig::default()
        })
        .await?;
    host2.spawn_mcp_subscriptions();

    // Agent B drains [5002, 5003] in strict order; Agent A gets ZERO duplicates!
    assert_eq!(
        tg_wait_for_event_count(&host2, TG_AGENT_B, 3).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:5001"),
            format!("telegram:{TG_BOT_ID}:5002"),
            format!("telegram:{TG_BOT_ID}:5003"),
        ]
    );
    tg_wait_until(
        "Boot 2 drained pending rows and polled with offset 5004",
        || async {
            let diag = host2.mcp_exclusive_source_diagnostics().await?;
            let resumed_5004 = mock
                .get_updates_calls()
                .into_iter()
                .skip(polls_before_boot2)
                .any(|c| c.offset == Some(5004));
            Ok(resumed_5004 && diag.streams.iter().all(|s| s.pending_delivery_count == 0))
        },
    )
    .await?;
    assert_eq!(
        tg_read_event_ids(&host2, TG_AGENT_A).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:5001"),
            format!("telegram:{TG_BOT_ID}:5002"),
            format!("telegram:{TG_BOT_ID}:5003"),
        ],
        "post-commit restart must never duplicate entries for A"
    );

    // 4) Even if upstream replays already-committed 5003 on a cleared-cursor restart alongside
    //    fresh 5004, source dedup ensures neither A nor B receives a duplicate 5003.
    host2.shutdown().await?;
    assert!(
        mock.queue_update_ids().is_empty(),
        "mock queue must be drained before replaying 5003 + 5004"
    );
    {
        let conn = rusqlite::Connection::open(&inbox_db_path)?;
        conn.execute(
            "UPDATE inbox_source_streams SET committed_cursor = NULL",
            [],
        )?;
    }

    let host3 = RuntimeHost::new(config.clone())?;
    host3
        .mount_inbox_with_config(InboxConfig {
            max_unread_count: 10,
            ..InboxConfig::default()
        })
        .await?;
    host3.spawn_mcp_subscriptions();
    tg_wait_for_recovered_subscribers(&host3, &mock, 2, "host3 recovered A/B before replay")
        .await?;

    mock.enqueue_update(update_message(5003, -1001, "supergroup", "replayed 5003"));
    mock.enqueue_update(update_message(5004, -1001, "supergroup", "fresh 5004"));

    let expected_four = vec![
        format!("telegram:{TG_BOT_ID}:5001"),
        format!("telegram:{TG_BOT_ID}:5002"),
        format!("telegram:{TG_BOT_ID}:5003"),
        format!("telegram:{TG_BOT_ID}:5004"),
    ];
    assert_eq!(
        tg_wait_for_event_count(&host3, TG_AGENT_A, 4).await?,
        expected_four
    );
    assert_eq!(
        tg_wait_for_event_count(&host3, TG_AGENT_B, 4).await?,
        expected_four
    );
    assert_eq!(mock.max_concurrent_get_updates(), 1);

    host3.shutdown().await?;
    mock_srv.abort();
    Ok(())
}

#[tokio::test]
async fn telegram_real_plugin_409_conflict_backoff_recovery_and_expired_retention_gap_diagnostics(
) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let Some((launcher, _)) = resolve_node_and_plugin_entrypoint(scratch.path()).await? else {
        return Ok(());
    };

    let mock = MockTelegramBotApi::new(TG_BOT_ID, TG_BOT_TOKEN, "holon_diag_bot");
    let (api_base, api_host, mock_srv) = spawn_mock_telegram_api(mock.clone()).await?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let mut creds = CredentialStoreFile::default();
    creds.profiles.insert(
        "tg-bot-cred".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, TG_BOT_TOKEN.into()),
    );
    save_credential_store_at(&credential_store_path(&config.home_dir), &creds)?;

    config.stored_config.connectors.instances.insert(
        "tg".into(),
        telegram_stdio_connector(&launcher, &api_base, "tg-bot-cred", &[]),
    );
    config
        .stored_config
        .connectors
        .bindings
        .extend([grant_tg(TG_AGENT_A, "tg"), grant_tg(TG_AGENT_B, "tg")]);
    support::persist_reload_config(&mut config)?;

    let host = RuntimeHost::new(config.clone())?;
    host.mount_inbox().await?;
    host.create_named_agent(TG_AGENT_A, None).await?;
    host.create_named_agent(TG_AGENT_B, None).await?;

    let sub_a = host
        .mcp_add_subscription(
            TG_AGENT_A,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({ "chatId": "-1001" }))?,
                ..Default::default()
            },
        )
        .await?;
    let sub_b = host
        .mcp_add_subscription(
            TG_AGENT_B,
            McpSubscriptionAddRequest {
                event_name: "telegram.bot.updates".into(),
                connector_id: Some("tg".into()),
                arguments: serde_json::from_value(json!({ "chatId": "-1001" }))?,
                ..Default::default()
            },
        )
        .await?;

    // Wait for a fresh idle cycle after both A and B attached so 7001 cannot be consumed by an
    // earlier in-flight collect whose frozen participant snapshot included only A.
    tg_wait_for_fresh_idle_cycle(&mock, "poller settled with both A and B before 7001").await?;

    // Commit initial update 7001 so a valid cursor exists before 409 conflict.
    mock.enqueue_update(update_message(7001, -1001, "supergroup", "before 409"));
    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_A, 1).await?,
        vec![format!("telegram:{TG_BOT_ID}:7001")]
    );
    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_B, 1).await?,
        vec![format!("telegram:{TG_BOT_ID}:7001")]
    );
    tg_wait_until("offset 7002 reached before injecting 409", || async {
        Ok(mock
            .get_updates_calls()
            .iter()
            .any(|c| c.offset == Some(7002)))
    })
    .await?;

    let get_me_before_409 = mock.get_me_count();

    // 1) Inject 2 consecutive HTTP 409 conflicts (simulating an external consumer) followed by
    //    update 7002. Verify connection-level conflict backoff, independent diagnosis, zero token
    //    leakage, preserved cursor, no child respawn, and automatic recovery!
    mock.script_get_updates_status(StatusCode::CONFLICT);
    mock.script_get_updates_status(StatusCode::CONFLICT);
    mock.enqueue_update(update_message(
        7002,
        -1001,
        "supergroup",
        "recovered after 409",
    ));

    tg_wait_until(
        "409 conflict diagnosed at Source Host connection level",
        || async {
            let diag = host.mcp_exclusive_source_diagnostics().await?;
            Ok(diag.streams.iter().any(|s| {
                s.conflict_count >= 1
                    && s.backoff_active
                    && s.connection_error_code.as_deref() == Some("GET_UPDATES_CONFLICT")
            }))
        },
    )
    .await?;

    // Independent subscription doctor reports UpstreamConflict and leaks ZERO token/upstream text.
    let doctor_during_409 = host
        .mcp_subscription_diagnostics(TG_AGENT_A, Some(&sub_a.binding_id))
        .await?;
    assert_eq!(doctor_during_409.len(), 1);
    assert_eq!(
        doctor_during_409[0].diagnosis.reason_code,
        McpSubscriptionReasonCode::UpstreamConflict
    );
    assert_no_secret_leaked(
        &serde_json::to_string(&doctor_during_409)?,
        "doctor during 409",
    );
    let diag_during_409 = host.mcp_exclusive_source_diagnostics().await?;
    assert_no_secret_leaked(
        &serde_json::to_string(&diag_during_409)?,
        "diagnostics during 409",
    );

    // Wait for connection-level backoff to recover and deliver 7002 to both A and B.
    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_A, 2).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:7001"),
            format!("telegram:{TG_BOT_ID}:7002"),
        ]
    );
    assert_eq!(
        tg_wait_for_event_count(&host, TG_AGENT_B, 2).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:7001"),
            format!("telegram:{TG_BOT_ID}:7002"),
        ]
    );
    tg_wait_until(
        "Source Host cleared conflict backoff after recovery",
        || async {
            let diag = host.mcp_exclusive_source_diagnostics().await?;
            Ok(diag.streams.iter().any(|s| {
                s.conflict_count >= 2 && !s.backoff_active && s.connection_error_code.is_none()
            }))
        },
    )
    .await?;
    let doctor_after_409 = host
        .mcp_subscription_diagnostics(TG_AGENT_B, Some(&sub_b.binding_id))
        .await?;
    assert_eq!(
        doctor_after_409[0].diagnosis.reason_code,
        McpSubscriptionReasonCode::Healthy
    );
    // Connection stayed alive (no stdio child teardown/respawn on 409).
    assert_eq!(
        mock.get_me_count(),
        get_me_before_409,
        "409 conflict must backoff on the existing connection without respawning the plugin"
    );

    // Wait until 7002 is confirmed upstream (offset 7003) and removed from mock.queue before
    // simulating >24h retention expiry and a fresh update_id sequence starting at 1; otherwise an
    // unconfirmed 7002 still sitting in mock.queue ahead of update_id 1 would produce an unordered
    // [7002, 1] batch and legitimately halt the stream.
    tg_wait_until(
        "offset 7003 confirmed before retention expiry test",
        || async {
            Ok(mock
                .get_updates_calls()
                .iter()
                .any(|c| c.offset == Some(7003)))
        },
    )
    .await?;

    // 2) Retention expiry (> 24h): persist an aged v2 cursor (> 24h old) in inbox.db, restart,
    //    and verify the real plugin drops the expired offset, reports a non-replayable
    //    `upstream_retention_exceeded` gap, clears the expired cursor, and accepts a fresh
    //    update_id sequence (update_id = 1) without leaking tokens!
    host.shutdown().await?;
    assert!(
        mock.queue_update_ids().is_empty(),
        "mock queue must be empty after 7003 confirmation before starting fresh sequence"
    );

    let scope_input = serde_json::to_string(&json!([
        "telegram:v2",
        api_host,
        TG_BOT_ID.to_string(),
        "updates",
        []
    ]))?;
    let stream_scope = URL_SAFE_NO_PAD.encode(Sha256::digest(scope_input.as_bytes()));
    let expired_observed_at = Utc::now().timestamp_millis() - (25 * 60 * 60 * 1000);
    let expired_cursor = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!([
        2,
        stream_scope,
        7002,
        expired_observed_at
    ]))?);
    {
        let conn = rusqlite::Connection::open(config.runtime_db_path().with_file_name("inbox.db"))?;
        let updated = conn.execute(
            "UPDATE inbox_source_streams SET committed_cursor = ?1",
            rusqlite::params![expired_cursor],
        )?;
        assert_eq!(
            updated, 1,
            "expected exactly one persisted Telegram stream row"
        );
    }

    let polls_before_gap = mock.get_updates_calls().len();
    // First collect after expiry sees an empty queue (clearing expired cursor + recording gap).
    mock.script_get_updates_batch(vec![]);

    let host2 = RuntimeHost::new(config.clone())?;
    host2.mount_inbox().await?;
    host2.spawn_mcp_subscriptions();

    // Wait for both persisted subscribers (A and B) to recover AND for the expired-cursor gap to
    // commit before enqueuing the fresh update_id=1 sequence.
    tg_wait_until("gap_detected committed on recovered stream", || async {
        let diag = host2.mcp_exclusive_source_diagnostics().await?;
        Ok(diag
            .streams
            .iter()
            .any(|s| s.active && s.active_subscribers == 2 && s.gap_detected))
    })
    .await?;
    tg_wait_for_fresh_idle_cycle(&mock, "host2 settled with A/B after expired gap").await?;

    mock.enqueue_update(update_message(
        1,
        -1001,
        "supergroup",
        "new sequence after 24h gap",
    ));

    // Wait for the new update_id=1 to be delivered to both A and B.
    assert_eq!(
        tg_wait_for_event_count(&host2, TG_AGENT_A, 3).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:7001"),
            format!("telegram:{TG_BOT_ID}:7002"),
            format!("telegram:{TG_BOT_ID}:1"),
        ]
    );
    assert_eq!(
        tg_wait_for_event_count(&host2, TG_AGENT_B, 3).await?,
        vec![
            format!("telegram:{TG_BOT_ID}:7001"),
            format!("telegram:{TG_BOT_ID}:7002"),
            format!("telegram:{TG_BOT_ID}:1"),
        ]
    );

    let gap_polls: Vec<_> = mock
        .get_updates_calls()
        .into_iter()
        .skip(polls_before_gap)
        .collect();
    assert_eq!(
        gap_polls.first().and_then(|c| c.offset),
        None,
        "expired cursor (>24h) must omit stale offset on getUpdates"
    );

    let diag_gap = host2.mcp_exclusive_source_diagnostics().await?;
    assert_eq!(diag_gap.streams.len(), 1);
    assert!(
        diag_gap.streams[0].gap_detected,
        "gap_detected must be true"
    );
    assert_eq!(
        diag_gap.streams[0].last_gap_kind.as_deref(),
        Some("upstream_retention_exceeded")
    );
    assert_eq!(
        diag_gap.streams[0].last_gap_replayable,
        Some(false),
        "retention gap must be non-replayable"
    );

    let doctor_gap = host2
        .mcp_subscription_diagnostics(TG_AGENT_A, Some(&sub_a.binding_id))
        .await?;
    assert_eq!(doctor_gap.len(), 1);
    assert!(
        doctor_gap[0].gap_detected,
        "doctor must independently expose gap_detected"
    );
    assert_no_secret_leaked(&serde_json::to_string(&diag_gap)?, "diagnostics after gap");
    assert_no_secret_leaked(&serde_json::to_string(&doctor_gap)?, "doctor after gap");
    assert_eq!(mock.max_concurrent_get_updates(), 1);

    host2.shutdown().await?;
    mock_srv.abort();
    Ok(())
}
