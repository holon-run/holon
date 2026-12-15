use super::{
    expect_json, spawn_server_with_config, TestConfigBuilder, CONTROL_TOKEN, STATEFUL_STDIO_MCP_PY,
};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::post,
    Json, Router,
};
use futures_util::{stream, StreamExt as _};
use holon::config::{
    persisted_config_path, save_persisted_config_at, ConnectorBindingConfigFile,
    ConnectorConfigFile, ConnectorInstanceConfigFile, ConnectorTransportConfigFile,
    ControlAuthMode, HolonConfigFile, McpEventBindingConfigFile, McpSessionScope,
};
use reqwest::Client;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    fs,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{net::TcpListener, process::Command, time::timeout};

/// Upgradeable fake stdio MCP server that captures its version marker once at
/// process startup (simulating a long-lived plugin binary loaded in memory)
/// and supports tools (`bump`) and `events/poll` (`demo.poll`).
const UPGRADEABLE_STDIO_MCP_PY: &str = r#"
import json, os, sys

VERSION = open(os.environ["VERSION_FILE"], "r", encoding="utf-8").read().strip()
LOG_PATH = os.environ["REQUEST_LOG"]
PID = os.getpid()
counter = 0

def log_req(kind, cursor):
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({"kind": kind, "pid": PID, "version": VERSION, "cursor": cursor}) + "\n")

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
    params = msg.get("params") or {}

    if method == "server/discover":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}, "extensions": {"io.modelcontextprotocol/events": {}}},
                "serverInfo": {"name": "upgradeable-stdio-mcp", "version": VERSION},
            },
        })
    elif method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {}, "extensions": {"io.modelcontextprotocol/events": {}}},
                "serverInfo": {"name": "upgradeable-stdio-mcp", "version": VERSION},
            },
        })
    elif method in ("notifications/initialized", "notifications/cancelled"):
        continue
    elif method == "tools/list":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": [{"name": "bump", "inputSchema": {"type": "object"}}]
            },
        })
    elif method == "tools/call":
        counter += 1
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "isError": False,
                "content": [{"type": "text", "text": f"{VERSION}:{PID}:{counter}"}],
                "structuredContent": {"pid": PID, "version": VERSION, "count": counter},
            },
        })
    elif method == "events/list":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "events": [
                    {"name": "demo.poll", "inputSchema": {"type": "object"}, "delivery": ["poll"]},
                ]
            },
        })
    elif method == "events/poll":
        cursor = params.get("cursor")
        log_req("poll", cursor)
        if VERSION == "v1":
            if cursor is None:
                events = [{
                    "eventId": "ev-poll-1",
                    "name": "demo.poll",
                    "timestamp": "2026-12-14T16:00:00Z",
                    "cursor": "poll-c1",
                    "data": {"seq": 1, "origin": "event-1"},
                    "_meta": {"io.holon.inbox": {"summary": "poll 1", "wakeClass": "quiet"}},
                }]
                next_cursor = "poll-c1"
            else:
                events = []
                next_cursor = cursor
        else:
            if cursor == "poll-c1":
                events = [
                    {
                        "eventId": "ev-poll-1",
                        "name": "demo.poll",
                        "timestamp": "2026-12-14T16:00:00Z",
                        "cursor": "poll-c1",
                        "data": {"seq": 1, "origin": "event-1"},
                        "_meta": {"io.holon.inbox": {"summary": "poll 1", "wakeClass": "quiet"}},
                    },
                    {
                        "eventId": "ev-poll-2",
                        "name": "demo.poll",
                        "timestamp": "2026-12-14T16:05:00Z",
                        "cursor": "poll-c2",
                        "data": {"version": VERSION, "pid": PID, "seq": 2},
                        "_meta": {"io.holon.inbox": {"summary": "poll v2", "wakeClass": "quiet"}},
                    },
                ]
                next_cursor = "poll-c2"
            else:
                events = []
                next_cursor = cursor or "poll-c2"
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "events": events,
                "cursor": next_cursor,
                "truncated": False,
                "hasMore": False,
                "nextPollMs": 80,
            },
        })
"#;

async fn run_connector_cli(
    home: &Path,
    base: &str,
    caller_agent: Option<&str>,
    args: &[&str],
) -> Result<Value> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_holon"));
    command
        .env_clear()
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env(
            "HOLON_HTTP_ADDR",
            base.strip_prefix("http://")
                .context("expected local HTTP base")?,
        )
        .env("HOLON_CONTROL_AUTH_MODE", "required")
        .env("HOLON_CONTROL_TOKEN", CONTROL_TOKEN)
        .current_dir(home)
        .kill_on_drop(true)
        .arg("connector")
        .args(args);
    if let Some(caller) = caller_agent {
        command
            .env("HOLON_CALLER_AGENT_ID", caller)
            .env("HOLON_CALLER_AUTHORITY_CLASS", "runtime_instruction");
    }
    let output = timeout(Duration::from_secs(15), command.output()).await??;
    ensure!(
        output.status.success(),
        "holon connector {:?} failed ({}): stderr={}",
        args,
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn read_request_log(path: &Path) -> Result<Vec<Value>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path)?;
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| Ok(serde_json::from_str::<Value>(line)?))
        .collect()
}

async fn read_binding_entries(client: &Client, base: &str, binding_id: &str) -> Result<Vec<Value>> {
    let page = expect_json(
        client
            .get(format!(
                "{base}/api/control/agents/default/inbox/entries?binding_id={binding_id}&group_by_key=false"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let mut details = Vec::new();
    for row in page["entries"].as_array().unwrap() {
        let entry_id = row["latest"]["entry"]["entry_id"].as_str().unwrap();
        let detail = expect_json(
            client
                .get(format!(
                    "{base}/api/control/agents/default/inbox/entries/{entry_id}"
                ))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        details.push(detail);
    }
    Ok(details)
}

#[tokio::test]
async fn connector_sessions_list_kill_and_peer_control_plane_contract() -> Result<()> {
    let make_stdio = |scope: McpSessionScope| ConnectorInstanceConfigFile {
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
        idle_ttl_secs: Some(60),
        session_scope: Some(scope),
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "pooled-per-agent".into(),
        make_stdio(McpSessionScope::PerAgent),
    );
    mcp_cfg
        .instances
        .insert("pooled-shared".into(), make_stdio(McpSessionScope::Shared));
    for agent_id in ["default", "agent-b"] {
        for connector_id in ["pooled-per-agent", "pooled-shared"] {
            mcp_cfg.bindings.push(ConnectorBindingConfigFile {
                agent_id: agent_id.into(),
                connector_id: connector_id.into(),
                events: vec![],
                tools: vec!["bump".into()],
            });
        }
    }

    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let cfg_path = persisted_config_path(&config.home_dir);
    let mut persisted = HolonConfigFile::default();
    persisted.connectors = mcp_cfg;
    save_persisted_config_at(&cfg_path, &persisted)?;

    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();

    // Establish two per-agent sessions and one shared session.
    let a1 = host
        .mcp_call_tool("default", "pooled-per-agent", "bump", None)
        .await?;
    let a2 = host
        .mcp_call_tool("default", "pooled-per-agent", "bump", None)
        .await?;
    let b1 = host
        .mcp_call_tool("agent-b", "pooled-per-agent", "bump", None)
        .await?;
    let sh1 = host
        .mcp_call_tool("default", "pooled-shared", "bump", None)
        .await?;

    let pid_a = a1.structured_content.as_ref().unwrap()["pid"]
        .as_u64()
        .unwrap();
    assert_eq!(a2.structured_content.as_ref().unwrap()["pid"], pid_a);
    let pid_b = b1.structured_content.as_ref().unwrap()["pid"]
        .as_u64()
        .unwrap();
    assert_ne!(pid_a, pid_b);
    let pid_shared = sh1.structured_content.as_ref().unwrap()["pid"]
        .as_u64()
        .unwrap();

    // Peer control-plane contract: no declaration, caller A, and caller B all
    // get the exact same admission decision and full session list when targeting
    // an explicit connector (never silently falling back to self-only).
    let sessions_url = format!("{base}/api/control/connectors/pooled-per-agent/sessions");
    for caller in [None, Some("default"), Some("agent-b")] {
        let mut req = client.get(&sessions_url).bearer_auth(CONTROL_TOKEN);
        if let Some(caller) = caller {
            req = req.header("x-holon-caller-agent-id", caller);
        }
        let body = expect_json(req.send().await?, StatusCode::OK).await?;
        assert_eq!(body["ok"], true);
        assert_eq!(body["connector_id"], "pooled-per-agent");
        assert!(body.get("agent_id").is_none());
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "caller={caller:?} body={body}");
    }

    // Explicit ?agent_id=agent-b filters to agent-b even when caller is default.
    let filtered = expect_json(
        client
            .get(format!("{sessions_url}?agent_id=agent-b"))
            .bearer_auth(CONTROL_TOKEN)
            .header("x-holon-caller-agent-id", "default")
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(filtered["agent_id"], "agent-b");
    let filtered_items = filtered["items"].as_array().unwrap();
    assert_eq!(filtered_items.len(), 1);
    let session_b = &filtered_items[0];
    let session_b_key = session_b["session_key"].as_str().unwrap().to_string();
    assert_eq!(session_b["connector_id"], "pooled-per-agent");
    assert_eq!(session_b["scope"], "per_agent");
    assert_eq!(session_b["agent_id"], "agent-b");
    assert_eq!(session_b["transport"], "stdio");
    assert_eq!(session_b["child_pid"], pid_b);
    assert_eq!(session_b["idle"], true);
    assert_eq!(session_b["in_flight"], false);
    assert_eq!(session_b["idle_ttl_secs"], 60);
    assert!(session_b["idle_for_secs"].as_u64().is_some());
    assert!(
        chrono::DateTime::parse_from_rfc3339(session_b["last_activity_at"].as_str().unwrap())
            .is_ok()
    );
    assert!(session_b["reuse_count"].as_u64().unwrap() >= 1);

    // Shared connector session reports scope="shared" with no agent_id.
    let shared_list = expect_json(
        client
            .get(format!(
                "{base}/api/control/connectors/pooled-shared/sessions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let shared_items = shared_list["items"].as_array().unwrap();
    assert_eq!(shared_items.len(), 1);
    assert_eq!(shared_items[0]["scope"], "shared");
    assert!(shared_items[0].get("agent_id").is_none());
    assert_eq!(shared_items[0]["child_pid"], pid_shared);
    let shared_key = shared_items[0]["session_key"].as_str().unwrap().to_string();

    // Real denials: unauthenticated -> 401, malformed caller -> 400, unknown connector -> 404.
    assert_eq!(
        client.get(&sessions_url).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(&sessions_url)
            .bearer_auth(CONTROL_TOKEN)
            .header("x-holon-caller-agent-id", "invalid caller!")
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .get(format!(
                "{base}/api/control/connectors/does-not-exist/sessions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );

    // Cross-connector kill is rejected with 404 and leaves the other connector untouched.
    let kill_url = format!("{base}/api/control/connectors/pooled-per-agent/sessions/kill");
    assert_eq!(
        client
            .post(&kill_url)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({ "session_key": shared_key }))
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        expect_json(
            client
                .get(format!(
                    "{base}/api/control/connectors/pooled-shared/sessions"
                ))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Peer kill: caller "default" terminates agent-b's session by exact session_key.
    let killed = expect_json(
        client
            .post(&kill_url)
            .bearer_auth(CONTROL_TOKEN)
            .header("x-holon-caller-agent-id", "default")
            .json(&json!({ "session_key": session_b_key }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(killed["ok"], true);
    assert_eq!(killed["connector_id"], "pooled-per-agent");
    assert_eq!(killed["session_key"], session_b_key);
    assert_eq!(killed["child_pid"], pid_b);
    assert_eq!(killed["killed"], true);

    // Killed session disappears from list; default's session remains intact.
    let after_kill = expect_json(
        client
            .get(&sessions_url)
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let remaining = after_kill["items"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["agent_id"], "default");
    assert_eq!(remaining[0]["child_pid"], pid_a);

    // Killing the same session_key again fails with 404.
    assert_eq!(
        client
            .post(&kill_url)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({ "session_key": session_b_key }))
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );

    // Next tool call by agent-b rebuilds a fresh session (new PID, count reset to 1),
    // while default still reuses its existing process.
    let b2 = host
        .mcp_call_tool("agent-b", "pooled-per-agent", "bump", None)
        .await?;
    assert_eq!(b2.structured_content.as_ref().unwrap()["count"], 1);
    assert_ne!(b2.structured_content.as_ref().unwrap()["pid"], pid_b);

    let a3 = host
        .mcp_call_tool("default", "pooled-per-agent", "bump", None)
        .await?;
    assert_eq!(a3.structured_content.as_ref().unwrap()["count"], 3);
    assert_eq!(a3.structured_content.as_ref().unwrap()["pid"], pid_a);

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn connector_restart_sessions_upgrades_pooled_and_poll_workers_preserving_state() -> Result<()>
{
    let scratch = tempfile::tempdir()?;
    let version_file = scratch.path().join("version.txt");
    let request_log = scratch.path().join("requests.jsonl");
    fs::write(&version_file, "v1")?;

    let mut env = BTreeMap::new();
    env.insert(
        "VERSION_FILE".into(),
        version_file.to_string_lossy().into_owned(),
    );
    env.insert(
        "REQUEST_LOG".into(),
        request_log.to_string_lossy().into_owned(),
    );

    let upgrade_connector = ConnectorInstanceConfigFile {
        enabled: true,
        description: Some("upgradeable stdio connector".into()),
        transport: ConnectorTransportConfigFile::Stdio {
            program: "python3".into(),
            args: vec!["-u".into(), "-c".into(), UPGRADEABLE_STDIO_MCP_PY.into()],
        },
        credential_profile: None,
        env,
        min_poll_interval_ms: Some(80),
        connect_timeout_ms: Some(5_000),
        request_timeout_ms: Some(5_000),
        close_timeout_ms: Some(2_000),
        idle_ttl_secs: Some(120),
        session_scope: Some(McpSessionScope::PerAgent),
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };
    let untouched_connector = ConnectorInstanceConfigFile {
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
        idle_ttl_secs: Some(120),
        session_scope: Some(McpSessionScope::PerAgent),
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg
        .instances
        .insert("upgrade-demo".into(), upgrade_connector);
    mcp_cfg
        .instances
        .insert("untouched-conn".into(), untouched_connector);
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "upgrade-demo".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "demo.poll".into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec!["bump".into()],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "agent-b".into(),
        connector_id: "upgrade-demo".into(),
        events: vec![],
        tools: vec!["bump".into()],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "untouched-conn".into(),
        events: vec![],
        tools: vec!["bump".into()],
    });

    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let home = config.home_dir.clone();
    let cfg_path = persisted_config_path(&home);
    let mut persisted = HolonConfigFile::default();
    persisted.connectors = mcp_cfg;
    save_persisted_config_at(&cfg_path, &persisted)?;
    let config_bytes_before = fs::read(&cfg_path)?;

    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();

    // Phase 1: Establish both pooled tool sessions (default + agent-b),
    // an unrelated connector session, and an active poll subscription worker on v1.
    let tool_default_v1 = host
        .mcp_call_tool("default", "upgrade-demo", "bump", None)
        .await?;
    let tool_b_v1 = host
        .mcp_call_tool("agent-b", "upgrade-demo", "bump", None)
        .await?;
    let untouched_v1 = host
        .mcp_call_tool("default", "untouched-conn", "bump", None)
        .await?;
    let pid_tool_default_v1 = tool_default_v1.structured_content.as_ref().unwrap()["pid"]
        .as_u64()
        .unwrap();
    let pid_tool_b_v1 = tool_b_v1.structured_content.as_ref().unwrap()["pid"]
        .as_u64()
        .unwrap();
    let pid_untouched = untouched_v1.structured_content.as_ref().unwrap()["pid"]
        .as_u64()
        .unwrap();
    assert_eq!(
        tool_default_v1.structured_content.as_ref().unwrap()["version"],
        "v1"
    );
    assert_eq!(
        tool_b_v1.structured_content.as_ref().unwrap()["version"],
        "v1"
    );

    let subs_root = format!("{base}/api/control/agents/default/inbox/subscriptions");
    let poll_added = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "upgrade-demo",
                "event_name": "demo.poll",
                "delivery": "poll"
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let poll_binding_id = poll_added["binding_id"].as_str().unwrap().to_string();

    let mut poll_status_v1 = Value::Null;
    for _ in 0..80 {
        poll_status_v1 = expect_json(
            client
                .get(format!("{subs_root}/{poll_binding_id}"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?["subscription"]
            .clone();
        if poll_status_v1["remote_checkpoint"] == "poll-c1" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        poll_status_v1["remote_checkpoint"], "poll-c1",
        "{poll_status_v1}"
    );
    let poll_gen_before = poll_status_v1["generation"].as_u64().unwrap();

    let poll_v1_entries = read_binding_entries(&client, &base, &poll_binding_id).await?;
    assert_eq!(poll_v1_entries.len(), 1);
    assert_eq!(poll_v1_entries[0]["payload"]["payload_json"]["seq"], 1);
    let logs_before = read_request_log(&request_log)?;
    let pid_poll_v1 = logs_before
        .iter()
        .find(|entry| entry["kind"] == "poll" && entry["version"] == "v1")
        .context("expected v1 poll request log")?["pid"]
        .as_u64()
        .unwrap();

    // Phase 2: Upgrade plugin on disk (v1 -> v2) without restarting daemon or editing config.json.
    fs::write(&version_file, "v2")?;

    // Before restart-sessions, the pooled process still serves v1 with the old PID.
    let tool_still_v1 = host
        .mcp_call_tool("default", "upgrade-demo", "bump", None)
        .await?;
    assert_eq!(
        tool_still_v1.structured_content.as_ref().unwrap()["version"],
        "v1"
    );
    assert_eq!(
        tool_still_v1.structured_content.as_ref().unwrap()["pid"],
        pid_tool_default_v1
    );

    // Execute restart-sessions via HTTP control plane (with a peer caller header).
    let restarted = expect_json(
        client
            .post(format!(
                "{base}/api/control/connectors/upgrade-demo/sessions/restart"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .header("x-holon-caller-agent-id", "agent-b")
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(restarted["ok"], true);
    assert_eq!(restarted["connector_id"], "upgrade-demo");
    assert_eq!(restarted["evicted_pooled_sessions"], 2);
    assert_eq!(restarted["stopped_subscription_workers"], 1);
    assert_eq!(restarted["restarted_subscription_workers"], 1);

    // Pooled sessions for upgrade-demo are immediately empty; config.json and
    // untouched-conn are unchanged.
    let empty_sessions = expect_json(
        client
            .get(format!(
                "{base}/api/control/connectors/upgrade-demo/sessions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(empty_sessions["items"].as_array().unwrap().is_empty());
    assert_eq!(fs::read(&cfg_path)?, config_bytes_before);

    let untouched_sessions = expect_json(
        client
            .get(format!(
                "{base}/api/control/connectors/untouched-conn/sessions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        untouched_sessions["items"][0]["child_pid"], pid_untouched,
        "unrelated connector session must not be evicted"
    );

    // Phase 3a: Evidence for pooled tool sessions — rebuilt on v2 with new PIDs.
    let tool_default_v2 = host
        .mcp_call_tool("default", "upgrade-demo", "bump", None)
        .await?;
    let tool_b_v2 = host
        .mcp_call_tool("agent-b", "upgrade-demo", "bump", None)
        .await?;
    assert_eq!(
        tool_default_v2.structured_content.as_ref().unwrap()["version"],
        "v2"
    );
    assert_eq!(
        tool_default_v2.structured_content.as_ref().unwrap()["count"],
        1
    );
    assert_ne!(
        tool_default_v2.structured_content.as_ref().unwrap()["pid"],
        pid_tool_default_v1
    );
    assert_eq!(
        tool_b_v2.structured_content.as_ref().unwrap()["version"],
        "v2"
    );
    assert_eq!(tool_b_v2.structured_content.as_ref().unwrap()["count"], 1);
    assert_ne!(
        tool_b_v2.structured_content.as_ref().unwrap()["pid"],
        pid_tool_b_v1
    );

    // Phase 3b: Evidence for poll subscription worker — restarted on v2 with a
    // new subprocess PID, resumed from remote_checkpoint without changing
    // generation, absorbed duplicate ev-poll-1, and delivered ev-poll-2.
    let mut poll_status_v2 = Value::Null;
    for _ in 0..80 {
        poll_status_v2 = expect_json(
            client
                .get(format!("{subs_root}/{poll_binding_id}"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?["subscription"]
            .clone();
        if poll_status_v2["remote_checkpoint"] == "poll-c2" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        poll_status_v2["remote_checkpoint"], "poll-c2",
        "{poll_status_v2}"
    );
    assert_eq!(
        poll_status_v2["generation"], poll_gen_before,
        "restart-sessions must not modify poll binding generation"
    );

    let poll_v2_entries = read_binding_entries(&client, &base, &poll_binding_id).await?;
    assert_eq!(
        poll_v2_entries.len(),
        2,
        "duplicate ev-poll-1 must be absorbed by existing dedup: {poll_v2_entries:?}"
    );
    assert_eq!(
        poll_v2_entries[1]["payload"]["payload_json"]["version"],
        "v2"
    );
    let pid_poll_v2 = poll_v2_entries[1]["payload"]["payload_json"]["pid"]
        .as_u64()
        .unwrap();
    assert_ne!(pid_poll_v2, pid_poll_v1);

    let logs = read_request_log(&request_log)?;
    assert!(
        logs.iter().any(|entry| {
            entry["kind"] == "poll"
                && entry["version"] == "v2"
                && entry["cursor"] == "poll-c1"
                && entry["pid"] == pid_poll_v2
        }),
        "expected v2 poll worker to resume from poll-c1; logs={logs:?}"
    );

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[derive(Default)]
struct UpgradeableHttpStreamState {
    version: Mutex<String>,
    next_session_id: AtomicU64,
    session_versions: Mutex<BTreeMap<String, String>>,
    stream_requests: Mutex<Vec<Value>>,
}

async fn upgradeable_http_mcp_handler(
    State(state): State<Arc<UpgradeableHttpStreamState>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let id = body.get("id").cloned().unwrap_or(json!(1));
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = body.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "server/discover" => {
            let version = state.version.lock().unwrap().clone();
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {
                        "tools": {},
                        "extensions": { "io.modelcontextprotocol/events": {} }
                    },
                    "serverInfo": { "name": "upgradeable-http-mcp", "version": version }
                }
            }))
            .into_response()
        }
        "initialize" => {
            let sid_num = state.next_session_id.fetch_add(1, Ordering::SeqCst) + 1;
            let sid = format!("http-sess-{sid_num}");
            let version = state.version.lock().unwrap().clone();
            state
                .session_versions
                .lock()
                .unwrap()
                .insert(sid.clone(), version.clone());
            (
                StatusCode::OK,
                [(header::HeaderName::from_static("mcp-session-id"), sid)],
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": {
                            "tools": {},
                            "extensions": { "io.modelcontextprotocol/events": {} }
                        },
                        "serverInfo": { "name": "upgradeable-http-mcp", "version": version }
                    }
                })),
            )
                .into_response()
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [{ "name": "whoami", "inputSchema": { "type": "object" } }]
            }
        }))
        .into_response(),
        "tools/call" => {
            let sid = headers
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let sid_num = state.next_session_id.fetch_add(1, Ordering::SeqCst) + 1;
                    let sid = format!("http-sess-{sid_num}");
                    let version = state.version.lock().unwrap().clone();
                    state
                        .session_versions
                        .lock()
                        .unwrap()
                        .insert(sid.clone(), version);
                    sid
                });
            let version = state
                .session_versions
                .lock()
                .unwrap()
                .get(&sid)
                .cloned()
                .unwrap_or_else(|| state.version.lock().unwrap().clone());
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "isError": false,
                    "content": [{ "type": "text", "text": format!("{version}:{sid}") }],
                    "structuredContent": { "version": version, "session_id": sid }
                }
            }))
            .into_response()
        }
        "events/list" => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "events": [{
                    "name": "demo.stream",
                    "inputSchema": { "type": "object" },
                    "delivery": ["stream"]
                }]
            }
        }))
        .into_response(),
        "events/stream" => {
            let conn_id = state.next_session_id.fetch_add(1, Ordering::SeqCst) + 1;
            let version = state.version.lock().unwrap().clone();
            let cursor = params
                .get("cursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            state.stream_requests.lock().unwrap().push(json!({
                "conn_id": conn_id,
                "version": version,
                "cursor": cursor,
            }));

            let mut frames: Vec<Result<SseEvent, Infallible>> = Vec::new();
            let active = json!({
                "jsonrpc": "2.0",
                "method": "notifications/events/active",
                "params": {
                    "_meta": { "io.modelcontextprotocol/subscriptionId": id },
                    "cursor": cursor.clone().unwrap_or_else(|| "stream-c0".into()),
                    "truncated": false,
                    "heartbeatMs": 500
                }
            });
            frames.push(Ok(SseEvent::default()
                .event("message")
                .data(active.to_string())));

            if version == "v1" && cursor.is_none() {
                let ev1 = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/events/event",
                    "params": {
                        "_meta": {
                            "io.modelcontextprotocol/subscriptionId": id,
                            "io.holon.inbox": { "summary": "stream 1", "wakeClass": "quiet" }
                        },
                        "eventId": "ev-stream-1",
                        "name": "demo.stream",
                        "timestamp": "2026-12-14T16:00:00Z",
                        "cursor": "stream-c1",
                        "data": { "seq": 1, "origin": "stream-event-1" }
                    }
                });
                frames.push(Ok(SseEvent::default()
                    .event("message")
                    .data(ev1.to_string())));
            } else if version != "v1" && cursor.as_deref() == Some("stream-c1") {
                let dup = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/events/event",
                    "params": {
                        "_meta": {
                            "io.modelcontextprotocol/subscriptionId": id,
                            "io.holon.inbox": { "summary": "stream 1", "wakeClass": "quiet" }
                        },
                        "eventId": "ev-stream-1",
                        "name": "demo.stream",
                        "timestamp": "2026-12-14T16:00:00Z",
                        "cursor": "stream-c1",
                        "data": { "seq": 1, "origin": "stream-event-1" }
                    }
                });
                let ev2 = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/events/event",
                    "params": {
                        "_meta": {
                            "io.modelcontextprotocol/subscriptionId": id,
                            "io.holon.inbox": { "summary": "stream v2", "wakeClass": "quiet" }
                        },
                        "eventId": "ev-stream-2",
                        "name": "demo.stream",
                        "timestamp": "2026-12-14T16:05:00Z",
                        "cursor": "stream-c2",
                        "data": { "version": version, "conn_id": conn_id, "seq": 2 }
                    }
                });
                frames.push(Ok(SseEvent::default()
                    .event("message")
                    .data(dup.to_string())));
                frames.push(Ok(SseEvent::default()
                    .event("message")
                    .data(ev2.to_string())));
            }

            // Keep the SSE response stream open until the worker cancels and drops it.
            let body_stream = stream::iter(frames).chain(stream::pending());
            Sse::new(body_stream)
                .keep_alive(KeepAlive::default())
                .into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn connector_restart_sessions_upgrades_stream_worker_and_http_pool_preserving_state(
) -> Result<()> {
    let state = Arc::new(UpgradeableHttpStreamState {
        version: Mutex::new("v1".into()),
        ..Default::default()
    });
    let app = Router::new()
        .route("/mcp", post(upgradeable_http_mcp_handler))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mock_base = format!("http://{}", listener.local_addr()?);
    let mock_server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "http-stream-demo".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: Some("upgradeable http stream connector".into()),
            transport: ConnectorTransportConfigFile::StreamableHttp {
                url: format!("{mock_base}/mcp"),
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: Some(120),
            session_scope: Some(McpSessionScope::PerAgent),
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "http-stream-demo".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "demo.stream".into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["stream".into()],
        }],
        tools: vec!["whoami".into()],
    });

    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let home = config.home_dir.clone();
    let cfg_path = persisted_config_path(&home);
    let mut persisted = HolonConfigFile::default();
    persisted.connectors = mcp_cfg;
    save_persisted_config_at(&cfg_path, &persisted)?;
    let config_bytes_before = fs::read(&cfg_path)?;

    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();

    // Open pooled HTTP tool session and open SSE stream subscription worker on v1.
    let tool_v1 = host
        .mcp_call_tool("default", "http-stream-demo", "whoami", None)
        .await?;
    assert_eq!(
        tool_v1.structured_content.as_ref().unwrap()["version"],
        "v1"
    );
    let tool_sid_v1 = tool_v1.structured_content.as_ref().unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    let subs_root = format!("{base}/api/control/agents/default/inbox/subscriptions");
    let stream_added = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "http-stream-demo",
                "event_name": "demo.stream",
                "delivery": "stream"
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let stream_binding_id = stream_added["binding_id"].as_str().unwrap().to_string();

    let mut stream_status_v1 = Value::Null;
    for _ in 0..80 {
        stream_status_v1 = expect_json(
            client
                .get(format!("{subs_root}/{stream_binding_id}"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?["subscription"]
            .clone();
        if stream_status_v1["remote_checkpoint"] == "stream-c1" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        stream_status_v1["remote_checkpoint"], "stream-c1",
        "{stream_status_v1}"
    );
    let stream_gen_before = stream_status_v1["generation"].as_u64().unwrap();

    let stream_v1_entries = read_binding_entries(&client, &base, &stream_binding_id).await?;
    assert_eq!(stream_v1_entries.len(), 1);
    assert_eq!(stream_v1_entries[0]["payload"]["payload_json"]["seq"], 1);
    let conn_stream_v1 = state
        .stream_requests
        .lock()
        .unwrap()
        .iter()
        .find(|entry| entry["version"] == "v1")
        .context("expected v1 stream request")?["conn_id"]
        .as_u64()
        .unwrap();

    // Flip server version to v2 without restarting daemon or editing config.json.
    *state.version.lock().unwrap() = "v2".into();

    // Call restart-sessions for http-stream-demo.
    let restarted = expect_json(
        client
            .post(format!(
                "{base}/api/control/connectors/http-stream-demo/sessions/restart"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(restarted["ok"], true);
    assert_eq!(restarted["connector_id"], "http-stream-demo");
    assert_eq!(restarted["evicted_pooled_sessions"], 1);
    assert_eq!(restarted["stopped_subscription_workers"], 1);
    assert_eq!(restarted["restarted_subscription_workers"], 1);
    assert_eq!(fs::read(&cfg_path)?, config_bytes_before);

    // Pooled HTTP session reconnects on v2 with a fresh session ID.
    let tool_v2 = host
        .mcp_call_tool("default", "http-stream-demo", "whoami", None)
        .await?;
    assert_eq!(
        tool_v2.structured_content.as_ref().unwrap()["version"],
        "v2"
    );
    assert_ne!(
        tool_v2.structured_content.as_ref().unwrap()["session_id"],
        tool_sid_v1
    );

    // Stream subscription worker reconnects on v2, resumes from stream-c1,
    // absorbs duplicate ev-stream-1, and delivers ev-stream-2 with unchanged generation.
    let mut stream_status_v2 = Value::Null;
    for _ in 0..80 {
        stream_status_v2 = expect_json(
            client
                .get(format!("{subs_root}/{stream_binding_id}"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?["subscription"]
            .clone();
        if stream_status_v2["remote_checkpoint"] == "stream-c2" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        stream_status_v2["remote_checkpoint"], "stream-c2",
        "{stream_status_v2}"
    );
    assert_eq!(
        stream_status_v2["generation"], stream_gen_before,
        "restart-sessions must not modify stream binding generation"
    );

    let stream_v2_entries = read_binding_entries(&client, &base, &stream_binding_id).await?;
    assert_eq!(
        stream_v2_entries.len(),
        2,
        "duplicate ev-stream-1 must be absorbed by existing dedup: {stream_v2_entries:?}"
    );
    assert_eq!(
        stream_v2_entries[1]["payload"]["payload_json"]["version"],
        "v2"
    );
    let conn_stream_v2 = stream_v2_entries[1]["payload"]["payload_json"]["conn_id"]
        .as_u64()
        .unwrap();
    assert_ne!(conn_stream_v2, conn_stream_v1);

    let stream_reqs = state.stream_requests.lock().unwrap().clone();
    assert!(
        stream_reqs.iter().any(|entry| {
            entry["version"] == "v2"
                && entry["cursor"] == "stream-c1"
                && entry["conn_id"] == conn_stream_v2
        }),
        "expected v2 stream worker to resume from stream-c1; stream_reqs={stream_reqs:?}"
    );

    host.shutdown().await?;
    server.abort();
    mock_server.abort();
    Ok(())
}

#[tokio::test]
async fn connector_cli_sessions_kill_and_restart_commands() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let version_file = scratch.path().join("version.txt");
    let request_log = scratch.path().join("requests.jsonl");
    fs::write(&version_file, "v1")?;

    let mut env = BTreeMap::new();
    env.insert(
        "VERSION_FILE".into(),
        version_file.to_string_lossy().into_owned(),
    );
    env.insert(
        "REQUEST_LOG".into(),
        request_log.to_string_lossy().into_owned(),
    );

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert(
        "cli-demo".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::Stdio {
                program: "python3".into(),
                args: vec!["-u".into(), "-c".into(), UPGRADEABLE_STDIO_MCP_PY.into()],
            },
            credential_profile: None,
            env,
            min_poll_interval_ms: Some(80),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: Some(120),
            session_scope: Some(McpSessionScope::PerAgent),
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "cli-demo".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "demo.poll".into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec!["bump".into()],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "agent-b".into(),
        connector_id: "cli-demo".into(),
        events: vec![],
        tools: vec!["bump".into()],
    });

    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let home = config.home_dir.clone();
    let cfg_path = persisted_config_path(&home);
    let mut persisted = HolonConfigFile::default();
    persisted.connectors = mcp_cfg;
    save_persisted_config_at(&cfg_path, &persisted)?;

    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;

    // Open pooled sessions for both agents and one poll subscription.
    let _ = host
        .mcp_call_tool("default", "cli-demo", "bump", None)
        .await?;
    let _ = host
        .mcp_call_tool("agent-b", "cli-demo", "bump", None)
        .await?;
    let client = Client::new();
    let _ = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/default/inbox/subscriptions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "cli-demo",
                "event_name": "demo.poll",
                "delivery": "poll"
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;

    // 1. `holon connector sessions cli-demo` with HOLON_CALLER_AGENT_ID=agent-b
    //    must still return BOTH agents' sessions (never implicitly self-only).
    let listed_all =
        run_connector_cli(&home, &base, Some("agent-b"), &["sessions", "cli-demo"]).await?;
    assert_eq!(listed_all["ok"], true);
    assert_eq!(listed_all["connector_id"], "cli-demo");
    assert_eq!(listed_all["items"].as_array().unwrap().len(), 2);

    // 2. Explicit `--agent default` filters to default even when caller is agent-b.
    let listed_default = run_connector_cli(
        &home,
        &base,
        Some("agent-b"),
        &["sessions", "cli-demo", "--agent", "default"],
    )
    .await?;
    let default_items = listed_default["items"].as_array().unwrap();
    assert_eq!(default_items.len(), 1);
    assert_eq!(default_items[0]["agent_id"], "default");
    let default_key = default_items[0]["session_key"]
        .as_str()
        .unwrap()
        .to_string();

    // 3. `holon connector session kill cli-demo <session-key>` kills default's session.
    let killed = run_connector_cli(
        &home,
        &base,
        Some("agent-b"),
        &["session", "kill", "cli-demo", &default_key],
    )
    .await?;
    assert_eq!(killed["ok"], true);
    assert_eq!(killed["killed"], true);
    assert_eq!(killed["session_key"], default_key);

    let after_kill = run_connector_cli(&home, &base, None, &["sessions", "cli-demo"]).await?;
    let remaining = after_kill["items"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["agent_id"], "agent-b");

    // 4. Upgrade version marker to v2 and run `holon connector restart-sessions cli-demo`.
    fs::write(&version_file, "v2")?;
    let restarted = run_connector_cli(
        &home,
        &base,
        Some("agent-b"),
        &["restart-sessions", "cli-demo"],
    )
    .await?;
    assert_eq!(restarted["ok"], true);
    assert_eq!(restarted["connector_id"], "cli-demo");
    assert_eq!(restarted["evicted_pooled_sessions"], 1);
    assert_eq!(restarted["stopped_subscription_workers"], 1);
    assert_eq!(restarted["restarted_subscription_workers"], 1);

    let after_restart = run_connector_cli(&home, &base, None, &["sessions", "cli-demo"]).await?;
    assert!(after_restart["items"].as_array().unwrap().is_empty());

    let call_v2 = run_connector_cli(
        &home,
        &base,
        Some("agent-b"),
        &["call", "cli-demo", "bump", "--agent", "default"],
    )
    .await?;
    assert_eq!(call_v2["structured_content"]["version"], "v2");

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn connector_restart_matches_exact_connector_id_and_serializes_concurrent_subscribe(
) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let version_file = scratch.path().join("version.txt");
    let request_log = scratch.path().join("requests.jsonl");
    fs::write(&version_file, "v1")?;

    let mut env = BTreeMap::new();
    env.insert(
        "VERSION_FILE".into(),
        version_file.to_string_lossy().into_owned(),
    );
    env.insert(
        "REQUEST_LOG".into(),
        request_log.to_string_lossy().into_owned(),
    );

    let make_upgradeable = || ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::Stdio {
            program: "python3".into(),
            args: vec!["-u".into(), "-c".into(), UPGRADEABLE_STDIO_MCP_PY.into()],
        },
        credential_profile: None,
        env: env.clone(),
        min_poll_interval_ms: Some(80),
        connect_timeout_ms: Some(5_000),
        request_timeout_ms: Some(5_000),
        close_timeout_ms: Some(2_000),
        idle_ttl_secs: Some(120),
        session_scope: Some(McpSessionScope::PerAgent),
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };

    let mut mcp_cfg = ConnectorConfigFile::default();
    mcp_cfg.instances.insert("bar".into(), make_upgradeable());
    mcp_cfg
        .instances
        .insert("foo|inst:bar".into(), make_upgradeable());
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "bar".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "demo.poll".into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec!["bump".into()],
    });
    mcp_cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "foo|inst:bar".into(),
        events: vec![],
        tools: vec!["bump".into()],
    });

    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let cfg_path = persisted_config_path(&config.home_dir);
    let mut persisted = HolonConfigFile::default();
    persisted.connectors = mcp_cfg;
    save_persisted_config_at(&cfg_path, &persisted)?;

    let (host, base, server) = spawn_server_with_config(config).await?;
    host.mount_inbox().await?;
    let client = Client::new();

    // Open pooled sessions on both "bar" and "foo|inst:bar".
    let bar_v1 = host.mcp_call_tool("default", "bar", "bump", None).await?;
    let pipe_v1 = host
        .mcp_call_tool("default", "foo|inst:bar", "bump", None)
        .await?;
    let pid_bar_v1 = bar_v1.structured_content.as_ref().unwrap()["pid"]
        .as_u64()
        .unwrap();
    let pid_pipe_v1 = pipe_v1.structured_content.as_ref().unwrap()["pid"]
        .as_u64()
        .unwrap();

    // Start an active poll subscription on "bar".
    let subs_root = format!("{base}/api/control/agents/default/inbox/subscriptions");
    let poll_added = expect_json(
        client
            .post(&subs_root)
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "bar",
                "event_name": "demo.poll",
                "delivery": "poll"
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let binding_id = poll_added["binding_id"].as_str().unwrap().to_string();

    for _ in 0..80 {
        let sub = expect_json(
            client
                .get(format!("{subs_root}/{binding_id}"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?["subscription"]
            .clone();
        if sub["remote_checkpoint"] == "poll-c1" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Flip plugin version to v2 and fire restart-sessions concurrently with a
    // repeat add_subscription on the same binding.
    fs::write(&version_file, "v2")?;
    let restart_fut = host.mcp_restart_connector_sessions("bar");
    let resub_fut = client
        .post(&subs_root)
        .bearer_auth(CONTROL_TOKEN)
        .json(&json!({
            "connector_id": "bar",
            "event_name": "demo.poll",
            "delivery": "poll"
        }))
        .send();
    let (restart_res, resub_res) = tokio::join!(restart_fut, resub_fut);
    let restart_res = restart_res?;
    let _ = expect_json(resub_res?, StatusCode::OK).await?;
    assert_eq!(restart_res.evicted_pooled_sessions, 1);
    assert_eq!(restart_res.stopped_subscription_workers, 1);
    assert_eq!(restart_res.restarted_subscription_workers, 1);

    // "foo|inst:bar" must NOT have been evicted by restarting "bar".
    let pipe_after = host
        .mcp_call_tool("default", "foo|inst:bar", "bump", None)
        .await?;
    assert_eq!(
        pipe_after.structured_content.as_ref().unwrap()["pid"],
        pid_pipe_v1
    );
    assert_eq!(pipe_after.structured_content.as_ref().unwrap()["count"], 2);
    assert_eq!(
        pipe_after.structured_content.as_ref().unwrap()["version"],
        "v1"
    );

    // "bar" pooled session was evicted and rebuilds on v2 with a new PID.
    let bar_v2 = host.mcp_call_tool("default", "bar", "bump", None).await?;
    assert_ne!(
        bar_v2.structured_content.as_ref().unwrap()["pid"],
        pid_bar_v1
    );
    assert_eq!(bar_v2.structured_content.as_ref().unwrap()["version"], "v2");

    // Subscription advances cleanly to poll-c2 on generation 1 without duplicate entries.
    let mut sub_v2 = Value::Null;
    for _ in 0..80 {
        sub_v2 = expect_json(
            client
                .get(format!("{subs_root}/{binding_id}"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?["subscription"]
            .clone();
        if sub_v2["remote_checkpoint"] == "poll-c2" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sub_v2["remote_checkpoint"], "poll-c2", "{sub_v2}");
    assert_eq!(sub_v2["generation"], 1);
    let entries = read_binding_entries(&client, &base, &binding_id).await?;
    assert_eq!(entries.len(), 2);

    host.shutdown().await?;
    server.abort();
    Ok(())
}
