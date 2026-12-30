//! Replayable Source Stream (#5554): automatic coalesced fetching for verified
//! GitHub replayable event sources (official Registry packages and audited
//! stdio launches) with explicit sharing boundaries, independent per-binding
//! progress/delivery/recovery, and backward-compatible legacy `poll_scope`.
use super::*;
use anyhow::{ensure, Context, Result};
use holon::{
    config::{ConnectorPackageProtocol, ConnectorPackageSource},
    host::RuntimeHost,
    mcp::packages::{
        LockFileEntry, McpConfigFieldSpec, McpConfigFieldType, McpPackageSpec, PackageLock,
        PACKAGE_LOCK_FILE, PACKAGE_STORE_DIR,
    },
    provider::StubProvider,
};
use holon_inbox::{BindingFilters, BindingStatus, EventFilter, EventMatch, ReadQuery};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, time::Duration};

const AGENT_A: &str = "default";
const AGENT_B: &str = "other";
const AGENT_C: &str = "third";
const REPO_A: &str = "holon-run/holon";
const REPO_B: &str = "other/repo";
const EVENT: &str = "github.pr.activity";

const SHARED_POLL_FIXTURE_PY: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, sys

LOG = pathlib.Path(os.environ["SHARED_POLL_LOG"])
PAGES = pathlib.Path(os.environ["SHARED_POLL_PAGES"])
SERVER_NAME = os.environ.get("MOCK_SERVER_NAME", "agentinbox-github-mcp")
CONSUMPTION_MODE = os.environ.get("MOCK_CONSUMPTION_MODE", "verified")
PID = os.getpid()

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def descriptor():
    desc = {
        "name": "github.pr.activity",
        "inputSchema": {"type": "object"},
        "delivery": ["poll"],
    }
    if CONSUMPTION_MODE == "verified":
        desc["_meta"] = {
            "io.holon.consumption": {
                "schemaVersion": 1,
                "mode": "replayable",
                "recovery": "cursor_replay",
            }
        }
    elif CONSUMPTION_MODE == "no_recovery":
        desc["_meta"] = {
            "io.holon.consumption": {
                "schemaVersion": 1,
                "mode": "replayable",
            }
        }
    return desc

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method in ("server/discover", "initialize"):
        result = {
            "protocolVersion": "2026-07-28" if method == "server/discover" else "2025-11-25",
            "capabilities": {"extensions": {"io.modelcontextprotocol/events": {}}},
        }
        if SERVER_NAME:
            result["serverInfo"] = {"name": SERVER_NAME, "version": "1.0.0"}
        send({"jsonrpc": "2.0", "id": req_id, "result": result})
    elif method in ("notifications/initialized", "notifications/cancelled"):
        continue
    elif method == "events/list":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"events": [descriptor()]}})
    elif method == "events/poll":
        params = msg.get("params") or {}
        cursor = params.get("cursor")
        key = "null" if cursor is None else str(cursor)
        pages = json.loads(PAGES.read_text(encoding="utf-8"))
        page = pages.get(key) or {
            "events": [],
            "cursor": cursor,
            "hasMore": False,
            "nextPollMs": 40,
        }
        with LOG.open("a", encoding="utf-8") as fh:
            fh.write(
                json.dumps(
                    {
                        "pid": PID,
                        "cursor": key,
                        "repo": (params.get("arguments") or {}).get("repo"),
                        "arguments": params.get("arguments") or {},
                        "served": len(page.get("events") or []),
                        "hasToken": bool(os.environ.get("GITHUB_TOKEN")),
                    }
                )
                + "\n"
            )
        if page.get("exit"):
            sys.exit(0)
        gate = page.pop("gateRepo", None)
        if gate and gate == (params.get("arguments") or {}).get("repo"):
            import socket
            with socket.socket(socket.AF_UNIX) as barrier:
                barrier.settimeout(5)
                barrier.connect(str(PAGES.with_suffix(".gate")))
                if barrier.recv(1) != b"1":
                    sys.exit(1)
        send({"jsonrpc": "2.0", "id": req_id, "result": page})
    else:
        send({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": "unexpected method"}})
"#;

fn write_named_fixture(scratch: &Path, filename: &str) -> Result<PathBuf> {
    let program = scratch.join(filename);
    fs::write(&program, SHARED_POLL_FIXTURE_PY)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
    }
    Ok(program)
}

fn write_shared_poll_fixture(scratch: &Path) -> Result<PathBuf> {
    write_named_fixture(scratch, "agentinbox-github-mcp")
}

fn shared_poll_connector(
    program: &Path,
    log: &Path,
    pages: &Path,
    poll_scope: Option<McpSessionScope>,
) -> ConnectorInstanceConfigFile {
    ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::Stdio {
            program: program.to_string_lossy().into_owned(),
            args: Vec::new(),
        },
        credential_profile: None,
        env: BTreeMap::from([
            ("SHARED_POLL_LOG".into(), log.to_string_lossy().into_owned()),
            (
                "SHARED_POLL_PAGES".into(),
                pages.to_string_lossy().into_owned(),
            ),
        ]),
        min_poll_interval_ms: Some(40),
        connect_timeout_ms: Some(5_000),
        request_timeout_ms: Some(5_000),
        close_timeout_ms: Some(2_000),
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope,
        exclusive_keys: Vec::new(),
    }
}

fn install_github_registry_package(
    home_dir: &Path,
    source: ConnectorPackageSource,
    package_id: &str,
    version: &str,
    program: &Path,
    log: &Path,
    pages: &Path,
    session_scope: Option<McpSessionScope>,
    poll_scope: Option<McpSessionScope>,
) -> Result<ConnectorInstanceConfigFile> {
    let dir = home_dir
        .join(PACKAGE_STORE_DIR)
        .join(source.as_str())
        .join(package_id)
        .join(version);
    fs::create_dir_all(&dir)?;
    let command_str = program.to_string_lossy().into_owned();
    let manifest_text = format!(
        "formatVersion: 1\nid: {package_id}\nversion: {version}\nname: GitHub MCP\nsummary: Official GitHub MCP event plugin\nprotocol: mcp\ntransport: stdio\ncommand: {}\nargs: []\nconfig:\n  - name: log_path\n    type: string\n    env: SHARED_POLL_LOG\n    required: true\n  - name: pages_path\n    type: string\n    env: SHARED_POLL_PAGES\n    required: true\nrequires:\n  capabilities:\n    - mcp\n    - mcp-stdio\n",
        serde_json::to_string(&command_str)?,
    );
    let manifest_bytes = manifest_text.as_bytes();
    fs::write(dir.join("connector.yaml"), manifest_bytes)?;
    let sha = format!("{:x}", Sha256::digest(manifest_bytes));
    let lock = PackageLock {
        schema: 1,
        source,
        origin: "https://holon.run".to_owned(),
        id: package_id.to_owned(),
        version: version.to_owned(),
        name: "GitHub MCP".to_owned(),
        summary: "Official GitHub MCP event plugin".to_owned(),
        protocol: "mcp".to_owned(),
        base_url: String::new(),
        api_schema: None,
        auth_type: String::new(),
        auth: None,
        mcp: Some(McpPackageSpec {
            transport: "stdio".to_owned(),
            command: program.to_string_lossy().into_owned(),
            args: Vec::new(),
            config: vec![
                McpConfigFieldSpec {
                    name: "log_path".to_owned(),
                    field_type: McpConfigFieldType::String,
                    env: "SHARED_POLL_LOG".to_owned(),
                    required: true,
                    values: Vec::new(),
                    default: None,
                },
                McpConfigFieldSpec {
                    name: "pages_path".to_owned(),
                    field_type: McpConfigFieldType::String,
                    env: "SHARED_POLL_PAGES".to_owned(),
                    required: true,
                    values: Vec::new(),
                    default: None,
                },
            ],
            credentials: Vec::new(),
            permissions: Vec::new(),
        }),
        remote_mcp: None,
        capabilities: vec!["mcp".to_owned(), "mcp-stdio".to_owned()],
        description: None,
        files: vec![LockFileEntry {
            path: format!("{package_id}/{version}/connector.yaml"),
            bytes: manifest_bytes.len() as u64,
            sha256: sha,
        }],
        installed_at: chrono::Utc::now(),
    };
    fs::write(
        dir.join(PACKAGE_LOCK_FILE),
        serde_json::to_vec_pretty(&lock)?,
    )?;

    Ok(ConnectorInstanceConfigFile {
        enabled: true,
        description: Some("Official GitHub Registry package".to_owned()),
        transport: ConnectorTransportConfigFile::Package {
            source,
            id: package_id.to_owned(),
            version: version.to_owned(),
            protocol: Some(ConnectorPackageProtocol::Mcp),
            mcp_transport: None,
            config: BTreeMap::from([
                ("log_path".into(), log.to_string_lossy().into_owned()),
                ("pages_path".into(), pages.to_string_lossy().into_owned()),
            ]),
            allow_launch: true,
        },
        credential_profile: None,
        env: BTreeMap::new(),
        min_poll_interval_ms: Some(40),
        connect_timeout_ms: Some(5_000),
        request_timeout_ms: Some(5_000),
        close_timeout_ms: Some(2_000),
        idle_ttl_secs: None,
        session_scope,
        poll_scope,
        exclusive_keys: Vec::new(),
    })
}

fn github_grant_for(agent: &str, connector_id: &str, repo: &str) -> ConnectorBindingConfigFile {
    ConnectorBindingConfigFile {
        agent_id: agent.into(),
        connector_id: connector_id.into(),
        events: vec![McpEventBindingConfigFile {
            event_name: EVENT.into(),
            allowed_arguments: BTreeMap::from([("repo".into(), json!(repo))]),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: Vec::new(),
    }
}

fn github_grant(agent: &str, repo: &str) -> ConnectorBindingConfigFile {
    github_grant_for(agent, "github", repo)
}

fn event(id: u64) -> Value {
    json!({
        "eventId": format!("ev-{id}"),
        "name": EVENT,
        "timestamp": format!("2026-12-14T{:02}:{:02}:00Z", 16 + id / 60, id % 60),
        "data": {"seq": id},
    })
}

fn event_with_group_key(id: u64, group_key: &str) -> Value {
    json!({
        "eventId": format!("ev-{id}"),
        "name": EVENT,
        "timestamp": format!("2026-12-14T{:02}:{:02}:00Z", 16 + id / 60, id % 60),
        "data": {"seq": id},
        "_meta": {
            "io.holon.inbox": {
                "groupKey": group_key,
                "wakeClass": "immediate"
            }
        }
    })
}

fn page(events: Vec<Value>, cursor: &str, has_more: bool) -> Value {
    json!({"events": events, "cursor": cursor, "hasMore": has_more, "nextPollMs": 40})
}

fn write_pages(path: &Path, pages: Value) -> Result<()> {
    let staging = path.with_extension("new");
    fs::write(&staging, serde_json::to_vec(&pages)?)?;
    fs::rename(staging, path)?;
    Ok(())
}

fn initial_pages() -> Value {
    json!({
        "null": page(vec![event(1)], "C1", false),
        "C1": page((2..=11).map(event).collect(), "C2", false),
        "C2": page(Vec::new(), "C2", false),
    })
}

fn big_page_pages() -> Value {
    json!({
        "null": page(vec![event(1)], "C1", false),
        "C1": page((2..=11).map(event).collect(), "C2", false),
        "C2": page((12..=111).map(event).collect(), "C3", true),
        "C3": page(Vec::new(), "C3", false),
    })
}

fn poll_entries(path: &Path) -> Result<Vec<Value>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    Ok(text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?)
}

fn entries_for(entries: &[Value], repo: &str) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| entry["repo"].as_str() == Some(repo))
        .cloned()
        .collect()
}

fn distinct_pids(entries: &[Value]) -> Vec<i64> {
    let mut pids: Vec<i64> = entries
        .iter()
        .filter_map(|entry| entry["pid"].as_i64())
        .collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

async fn wait_for_heads(host: &RuntimeHost, agents: &[&str], expected: u64) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let mut heads = Vec::new();
        for agent in agents {
            let owner = agent.to_string();
            heads.push(
                host.with_inbox(move |store| store.agent_status(&owner))
                    .await?
                    .head_position,
            );
        }
        if heads.iter().all(|&head| head >= expected) {
            return Ok(());
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "inbox heads {heads:?} did not reach {expected}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_subscription_status(
    host: &RuntimeHost,
    agent: &str,
    binding_id: &str,
    expected: BindingStatus,
) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let summary = host.mcp_subscription_status(agent, binding_id).await?;
        if summary.status == expected {
            return Ok(());
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "subscription {agent}/{binding_id} stayed at {:?}, expected {expected:?}",
            summary.status
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn add_github_subscription_with(
    client: &Client,
    base: &str,
    agent: &str,
    connector_id: &str,
    arguments: Value,
    filters: Option<BindingFilters>,
) -> Result<String> {
    let mut body = json!({
        "connector_id": connector_id,
        "event_name": EVENT,
        "delivery": "poll",
        "arguments": arguments,
    });
    if let Some(filters) = filters {
        body["filters"] = serde_json::to_value(filters)?;
    }
    let added = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/{agent}/inbox/subscriptions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&body)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    added["binding_id"]
        .as_str()
        .context("missing binding id")
        .map(str::to_string)
}

async fn add_github_subscription(
    client: &Client,
    base: &str,
    agent: &str,
    repo: &str,
) -> Result<String> {
    add_github_subscription_with(client, base, agent, "github", json!({"repo": repo}), None).await
}

async fn head_position(host: &RuntimeHost, agent: &str) -> Result<u64> {
    let owner = agent.to_string();
    Ok(host
        .with_inbox(move |store| store.agent_status(&owner))
        .await?
        .head_position)
}

#[derive(Clone, Copy)]
enum LaunchShape {
    OfficialRegistryPackage,
    OfficialNpxRunner,
    DirectStdioBinary,
}

// Seed the persisted set before starting the supervisor, so the first poll
// sees all N members rather than racing N independent add requests.
async fn run_two_pages(
    n: usize,
    shape: LaunchShape,
    session_scope: Option<McpSessionScope>,
    poll_scope: Option<McpSessionScope>,
) -> Result<Vec<Value>> {
    use holon_inbox::{mcp_subscription_binding_id, McpSubscriptionOptions, NotifyPolicy};
    let scratch = tempfile::tempdir()?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    let mut last = page(vec![event(1), event(2)], "head", false);
    last["nextPollMs"] = json!(120_000);
    last["truncated"] = json!(true);
    write_pages(
        &pages,
        json!({
            "null": page(vec![event(1)], "opaque", true),
            "opaque": last,
        }),
    )?;
    let mut config = TestConfigBuilder::new().build_retained();
    let instance = match shape {
        LaunchShape::OfficialRegistryPackage => {
            let program = write_named_fixture(scratch.path(), "mock-registry-github-bin")?;
            install_github_registry_package(
                &config.home_dir,
                ConnectorPackageSource::Official,
                "github-mcp",
                "1.0.0",
                &program,
                &log,
                &pages,
                session_scope,
                poll_scope,
            )?
        }
        LaunchShape::OfficialNpxRunner => {
            let npx = write_named_fixture(scratch.path(), "npx")?;
            let mut inst = shared_poll_connector(&npx, &log, &pages, poll_scope);
            inst.transport = ConnectorTransportConfigFile::Stdio {
                program: npx.to_string_lossy().into_owned(),
                args: vec![
                    "-y".to_owned(),
                    "@holon-run/agentinbox-plugin-github@1.0.0".to_owned(),
                ],
            };
            inst.session_scope = session_scope;
            inst
        }
        LaunchShape::DirectStdioBinary => {
            let program = write_shared_poll_fixture(scratch.path())?;
            let mut inst = shared_poll_connector(&program, &log, &pages, poll_scope);
            inst.session_scope = session_scope;
            inst
        }
    };
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert("github".into(), instance);
    let owners: Vec<_> = (0..n).map(|i| format!("subscriber-{i}")).collect();
    connectors
        .bindings
        .extend(owners.iter().map(|agent| github_grant(agent, REPO_A)));
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let seeds = owners.clone();
    host.with_inbox(move |store| {
        let args = json!({"repo": REPO_A});
        for owner in seeds {
            let id = mcp_subscription_binding_id(&owner, "github", EVENT, &args.to_string());
            store.ensure_mcp_subscription_binding(
                &owner,
                &id,
                McpSubscriptionOptions {
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    config: json!({
                        "connector_id": "github",
                        "event_name": EVENT,
                        "delivery_mode": "poll",
                        "arguments": args
                    }),
                },
                chrono::Utc::now(),
            )?;
        }
        Ok(())
    })
    .await?;
    host.spawn_mcp_subscriptions();
    wait_for_heads(
        &host,
        &owners.iter().map(String::as_str).collect::<Vec<_>>(),
        2,
    )
    .await?;
    let results = host
        .with_inbox(move |store| {
            let mut results = Vec::new();
            for owner in owners {
                let bindings = store.list_mcp_subscription_bindings(&owner)?;
                assert_eq!(bindings[0].remote_checkpoint.as_deref(), Some("head"));
                assert!(bindings[0].gap_detected);
                let page = store.read_entries(&owner, ReadQuery::default(), chrono::Utc::now())?;
                assert_eq!(page.entries.len(), 2);
                let mut rows = Vec::new();
                for (i, entry) in page.entries.into_iter().enumerate() {
                    let e = entry.latest;
                    assert_eq!(e.binding_id, bindings[0].spec.binding_id);
                    assert_eq!(e.external_event_id, Some(format!("ev-{}", i + 1)));
                    let detail = store.read_entry_detail(&owner, &e.entry.entry_id)?;
                    rows.push(json!([
                        e.entry.position,
                        e.external_event_id,
                        e.wake_class,
                        e.source,
                        detail.payload.unwrap().payload_sha256
                    ]));
                }
                results.push(json!(rows));
            }
            Ok(results)
        })
        .await?;
    host.shutdown().await?;
    let polls = poll_entries(&log)?;
    let copies = if poll_scope == Some(McpSessionScope::PerAgent) {
        n
    } else {
        1
    };
    assert_eq!(polls.len(), 2 * copies);
    for cursor in ["null", "opaque"] {
        assert_eq!(
            polls.iter().filter(|p| p["cursor"] == cursor).count(),
            copies
        );
    }
    Ok(results)
}

#[tokio::test]
async fn replayable_stream_official_registry_two_pages_match_isolated_for_one_ten_and_hundred(
) -> Result<()> {
    for n in [1, 10, 100] {
        // Explicit legacy `per_agent` stays isolated (2 * n fetches) as ground truth.
        let isolated = run_two_pages(
            n,
            LaunchShape::OfficialRegistryPackage,
            None,
            Some(McpSessionScope::PerAgent),
        )
        .await?;
        // No `poll_scope` on Official Registry package automatically coalesces to exactly 2 pages.
        let coalesced = run_two_pages(n, LaunchShape::OfficialRegistryPackage, None, None).await?;
        assert_eq!(coalesced, isolated);
    }

    // Switching tool `session_scope` does not alter fetch count (2 pages) or delivery results.
    let expected = run_two_pages(
        10,
        LaunchShape::OfficialRegistryPackage,
        Some(McpSessionScope::PerAgent),
        None,
    )
    .await?;
    assert_eq!(
        run_two_pages(
            10,
            LaunchShape::OfficialRegistryPackage,
            Some(McpSessionScope::Shared),
            None,
        )
        .await?,
        expected
    );

    // Official `npx -y @holon-run/agentinbox-plugin-github@1.0.0` preset launch and direct
    // `agentinbox-github-mcp` binary also coalesce without `poll_scope`.
    assert_eq!(
        run_two_pages(10, LaunchShape::OfficialNpxRunner, None, None).await?,
        expected
    );
    assert_eq!(
        run_two_pages(10, LaunchShape::DirectStdioBinary, None, None).await?,
        expected
    );
    Ok(())
}

#[tokio::test]
async fn replayable_stream_boundaries_separate_instances_queries_auth_and_share_local_filters(
) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    write_pages(
        &pages,
        json!({
            "null": page(
                vec![
                    event_with_group_key(1, "alpha"),
                    event_with_group_key(2, "beta"),
                ],
                "C1",
                false,
            ),
            "C1": page(Vec::new(), "C1", false),
        }),
    )?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "github-a".into(),
        shared_poll_connector(&program, &log, &pages, None),
    );
    connectors.instances.insert(
        "github-b".into(),
        shared_poll_connector(&program, &log, &pages, None),
    );
    connectors
        .bindings
        .push(github_grant_for(AGENT_A, "github-a", REPO_A));
    connectors
        .bindings
        .push(github_grant_for(AGENT_B, "github-a", REPO_A));
    connectors
        .bindings
        .push(github_grant_for(AGENT_C, "github-b", REPO_A));

    let (host, base, server) = spawn_server_with_config(config).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_C, None).await?;
    host.create_named_agent("ungranted", None).await?;
    let client = Client::new();

    // Unauthorized agent is rejected and never joins any Stream.
    let denied = client
        .post(format!(
            "{base}/api/control/agents/ungranted/inbox/subscriptions"
        ))
        .bearer_auth(CONTROL_TOKEN)
        .json(&json!({
            "connector_id": "github-a",
            "event_name": EVENT,
            "delivery": "poll",
            "arguments": {"repo": REPO_A},
        }))
        .send()
        .await?;
    assert!(!denied.status().is_success());

    // Local delivery filters differ, upstream arguments match (ignoring key order):
    // A and B must share ONE Stream while receiving only their own filtered events.
    let filter_alpha = BindingFilters {
        receive: Some(EventFilter {
            include: Some(EventMatch {
                group_key: Some(vec!["alpha".to_owned()]),
                ..Default::default()
            }),
            exclude: None,
        }),
        wake: None,
    };
    let filter_beta = BindingFilters {
        receive: Some(EventFilter {
            include: Some(EventMatch {
                group_key: Some(vec!["beta".to_owned()]),
                ..Default::default()
            }),
            exclude: None,
        }),
        wake: None,
    };

    let _id_a = add_github_subscription_with(
        &client,
        &base,
        AGENT_A,
        "github-a",
        json!({"repo": REPO_A, "state": "open"}),
        Some(filter_alpha),
    )
    .await?;
    let _id_b = add_github_subscription_with(
        &client,
        &base,
        AGENT_B,
        "github-a",
        json!({"state": "open", "repo": REPO_A}),
        Some(filter_beta),
    )
    .await?;
    // Different upstream filter (`state: "all"`) on the same instance must NOT merge.
    let _id_a_all = add_github_subscription_with(
        &client,
        &base,
        AGENT_A,
        "github-a",
        json!({"repo": REPO_A, "state": "all"}),
        None,
    )
    .await?;
    // Different connector instance (`github-b`) with identical upstream args must NOT merge.
    let _id_c = add_github_subscription_with(
        &client,
        &base,
        AGENT_C,
        "github-b",
        json!({"repo": REPO_A, "state": "open"}),
        None,
    )
    .await?;

    // Wait for A (1 filtered + 2 from `state:all` = 3), B (1 filtered), C (2 unfiltered).
    wait_for_heads(&host, &[AGENT_A], 3).await?;
    wait_for_heads(&host, &[AGENT_B], 1).await?;
    wait_for_heads(&host, &[AGENT_C], 2).await?;

    // Push a second page once A and B are both aligned at C1 so we can observe coalescing.
    write_pages(
        &pages,
        json!({
            "C1": page(
                vec![
                    event_with_group_key(3, "alpha"),
                    event_with_group_key(4, "beta"),
                ],
                "C2",
                false,
            ),
            "C2": page(Vec::new(), "C2", false),
        }),
    )?;
    wait_for_heads(&host, &[AGENT_A], 6).await?;
    wait_for_heads(&host, &[AGENT_B], 2).await?;
    wait_for_heads(&host, &[AGENT_C], 4).await?;

    // Verify local filter isolation for B (received ONLY beta events ev-2 and ev-4).
    let b_events = host
        .with_inbox(|store| {
            let page = store.read_entries(AGENT_B, ReadQuery::default(), chrono::Utc::now())?;
            Ok(page
                .entries
                .into_iter()
                .filter_map(|e| e.latest.external_event_id)
                .collect::<Vec<_>>())
        })
        .await?;
    assert_eq!(b_events, vec!["ev-2", "ev-4"]);
    assert_eq!(head_position(&host, "ungranted").await?, 0);

    let entries = poll_entries(&log)?;
    let state_open: Vec<Value> = entries
        .iter()
        .filter(|e| e["arguments"]["state"] == "open")
        .cloned()
        .collect();
    let state_all: Vec<Value> = entries
        .iter()
        .filter(|e| e["arguments"]["state"] == "all")
        .cloned()
        .collect();
    // 2 PIDs for `state:open` (github-a shared by A+B, plus github-b for C) and 1 distinct PID for `state:all`.
    assert_eq!(distinct_pids(&state_open).len(), 2);
    assert_eq!(distinct_pids(&state_all).len(), 1);
    assert_eq!(distinct_pids(&entries).len(), 3);
    // On cursor C1 for `state:open`, exactly 2 fetches (1 for github-a shared by A+B, 1 for github-b), never 3.
    let c1_open_fetches = state_open
        .iter()
        .filter(|e| e["cursor"] == "C1" && e["served"] == 2)
        .count();
    assert_eq!(c1_open_fetches, 2);

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn unknown_source_other_package_and_disguised_same_name_binary_stay_isolated() -> Result<()> {
    enum Case {
        DisguisedMissingMeta,
        DisguisedMissingRecovery,
        DisguisedWrongServerName,
        UnknownThirdPartyBinary,
        OfficialNonGitHubPackage,
    }
    for case in [
        Case::DisguisedMissingMeta,
        Case::DisguisedMissingRecovery,
        Case::DisguisedWrongServerName,
        Case::UnknownThirdPartyBinary,
        Case::OfficialNonGitHubPackage,
    ] {
        let scratch = tempfile::tempdir()?;
        let log = scratch.path().join("polls.jsonl");
        let pages = scratch.path().join("pages.json");
        write_pages(&pages, initial_pages())?;

        let mut config = TestConfigBuilder::new()
            .with_control_token(CONTROL_TOKEN)
            .build_retained();
        let instance = match case {
            Case::DisguisedMissingMeta => {
                let program = write_shared_poll_fixture(scratch.path())?;
                let mut inst = shared_poll_connector(&program, &log, &pages, None);
                inst.env
                    .insert("MOCK_CONSUMPTION_MODE".into(), "omitted".into());
                inst
            }
            Case::DisguisedMissingRecovery => {
                let program = write_shared_poll_fixture(scratch.path())?;
                let mut inst = shared_poll_connector(&program, &log, &pages, None);
                inst.env
                    .insert("MOCK_CONSUMPTION_MODE".into(), "no_recovery".into());
                inst
            }
            Case::DisguisedWrongServerName => {
                let program = write_shared_poll_fixture(scratch.path())?;
                let mut inst = shared_poll_connector(&program, &log, &pages, None);
                inst.env
                    .insert("MOCK_SERVER_NAME".into(), "impostor-mcp".into());
                inst
            }
            Case::UnknownThirdPartyBinary => {
                let program = write_named_fixture(scratch.path(), "third-party-github-mcp")?;
                shared_poll_connector(&program, &log, &pages, None)
            }
            Case::OfficialNonGitHubPackage => {
                let program = write_named_fixture(scratch.path(), "other-official-mcp-bin")?;
                install_github_registry_package(
                    &config.home_dir,
                    ConnectorPackageSource::Official,
                    "other-mcp",
                    "1.0.0",
                    &program,
                    &log,
                    &pages,
                    None,
                    None,
                )?
            }
        };
        let connectors = &mut config.stored_config.connectors;
        connectors.instances.insert("github".into(), instance);
        connectors.bindings.push(github_grant(AGENT_A, REPO_A));
        connectors.bindings.push(github_grant(AGENT_B, REPO_A));

        let (host, base, server) = spawn_server_with_config(config).await?;
        host.create_named_agent(AGENT_B, None).await?;
        let client = Client::new();
        let _id_a = add_github_subscription(&client, &base, AGENT_A, REPO_A).await?;
        let _id_b = add_github_subscription(&client, &base, AGENT_B, REPO_A).await?;
        wait_for_heads(&host, &[AGENT_A, AGENT_B], 11).await?;

        let entries = poll_entries(&log)?;
        let pids = distinct_pids(&entries_for(&entries, REPO_A));
        assert_eq!(
            pids.len(),
            2,
            "unverified/disguised/unknown/custom source must stay isolated per subscription"
        );

        host.shutdown().await?;
        server.abort();
    }
    Ok(())
}

#[tokio::test]
async fn shared_poll_fetches_identical_sources_from_one_connection() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    write_pages(&pages, initial_pages())?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "github".into(),
        shared_poll_connector(&program, &log, &pages, None),
    );
    connectors.bindings.push(github_grant(AGENT_A, REPO_A));
    connectors.bindings.push(github_grant(AGENT_B, REPO_A));
    connectors.bindings.push(github_grant(AGENT_C, REPO_B));
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_C, None).await?;
    let client = Client::new();

    let id_a = add_github_subscription(&client, &base, AGENT_A, REPO_A).await?;
    let id_b = add_github_subscription(&client, &base, AGENT_B, REPO_A).await?;
    let id_c = add_github_subscription(&client, &base, AGENT_C, REPO_B).await?;

    wait_for_heads(&host, &[AGENT_A, AGENT_B, AGENT_C], 11).await?;
    write_pages(&pages, big_page_pages())?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B, AGENT_C], 111).await?;

    for (agent, id) in [(AGENT_A, &id_a), (AGENT_B, &id_b), (AGENT_C, &id_c)] {
        let summary = host.mcp_subscription_status(agent, id).await?;
        assert_eq!(summary.status, BindingStatus::Active);
        assert_eq!(summary.last_error, None);
        assert_eq!(summary.remote_checkpoint.as_deref(), Some("C3"));
    }

    let entries = poll_entries(&log)?;
    assert!(!entries.is_empty(), "no events/poll requests were logged");
    let repo_a_entries = entries_for(&entries, REPO_A);
    let repo_b_entries = entries_for(&entries, REPO_B);
    assert!(!repo_a_entries.is_empty() && !repo_b_entries.is_empty());
    assert_eq!(
        repo_a_entries
            .iter()
            .filter(|e| e["cursor"] == "C2" && e["served"] == 100)
            .count(),
        1,
        "late joins must coalesce after catching up"
    );

    let pids_a = distinct_pids(&repo_a_entries);
    assert_eq!(pids_a.len(), 1, "repo A polls must share one process");
    let pids_b = distinct_pids(&repo_b_entries);
    assert_eq!(pids_b.len(), 1, "repo B polls must share one process");
    assert_ne!(
        pids_a[0], pids_b[0],
        "different arguments must not share a connection"
    );

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn legacy_poll_scope_configs_round_trip_and_restart_preserve_per_agent_isolation(
) -> Result<()> {
    for (legacy_scope, expected_pids, expect_persisted_field) in [
        (None, 1usize, false),
        (Some(McpSessionScope::Shared), 1usize, false),
        (Some(McpSessionScope::PerAgent), 2usize, true),
    ] {
        let scratch = tempfile::tempdir()?;
        let program = write_shared_poll_fixture(scratch.path())?;
        let log = scratch.path().join("polls.jsonl");
        let pages = scratch.path().join("pages.json");
        write_pages(&pages, initial_pages())?;

        let mut config = TestConfigBuilder::new()
            .with_control_token(CONTROL_TOKEN)
            .build_retained();
        let path = persisted_config_path(&config.home_dir);
        let connectors = &mut config.stored_config.connectors;
        connectors.instances.insert(
            "github".into(),
            shared_poll_connector(&program, &log, &pages, legacy_scope),
        );
        connectors.bindings.push(github_grant(AGENT_A, REPO_A));
        connectors.bindings.push(github_grant(AGENT_B, REPO_A));
        save_persisted_config_at(&path, &config.stored_config)?;

        // Round-trip save after an unrelated edit and verify persisted JSON.
        let mut reloaded = load_persisted_config_at(&path)?;
        reloaded
            .connectors
            .instances
            .get_mut("github")
            .unwrap()
            .description = Some("round-tripped".into());
        save_persisted_config_at(&path, &reloaded)?;
        let raw_json: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
        let saved_poll_scope = raw_json["connectors"]["instances"]["github"].get("poll_scope");
        if expect_persisted_field {
            assert_eq!(saved_poll_scope, Some(&json!("per_agent")));
        } else {
            assert!(saved_poll_scope.is_none());
        }

        // First boot + subscribe.
        config.stored_config = load_persisted_config_at(&path)?;
        let (host, base, server) = spawn_server_with_config(config.clone()).await?;
        host.create_named_agent(AGENT_B, None).await?;
        let client = Client::new();
        let id_a = add_github_subscription(&client, &base, AGENT_A, REPO_A).await?;
        let id_b = add_github_subscription(&client, &base, AGENT_B, REPO_A).await?;
        wait_for_heads(&host, &[AGENT_A, AGENT_B], 11).await?;
        server.abort();
        host.shutdown().await?;
        drop(host);
        let pre_restart_entries = poll_entries(&log)?;
        let pre_restart_pids = distinct_pids(&entries_for(&pre_restart_entries, REPO_A));
        assert_eq!(
            pre_restart_pids.len(),
            expected_pids,
            "pre-restart must preserve legacy poll_scope={legacy_scope:?} behavior (pre_restart_pids={pre_restart_pids:?})"
        );
        let before_restart = pre_restart_entries.len();

        // Daemon restart must preserve exact isolation/coalescing behavior.
        write_pages(&pages, big_page_pages())?;
        config.stored_config = load_persisted_config_at(&path)?;
        let restarted =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
        restarted.spawn_mcp_subscriptions();
        wait_for_heads(&restarted, &[AGENT_A, AGENT_B], 111).await?;
        for (agent, id) in [(AGENT_A, &id_a), (AGENT_B, &id_b)] {
            let summary = restarted.mcp_subscription_status(agent, id).await?;
            assert_eq!(summary.status, BindingStatus::Active);
            assert_eq!(summary.remote_checkpoint.as_deref(), Some("C3"));
        }
        restarted.shutdown().await?;

        let entries = poll_entries(&log)?;
        let after = entries_for(&entries[before_restart..], REPO_A);
        let post_restart_pids = distinct_pids(&after);
        assert_eq!(
            post_restart_pids.len(),
            expected_pids,
            "restart must preserve legacy poll_scope={legacy_scope:?} behavior (pre_restart_pids={pre_restart_pids:?}, post_restart_pids={post_restart_pids:?})"
        );
    }
    Ok(())
}

#[tokio::test]
async fn shared_poll_live_edit_regroups_then_falls_back_from_durable_cursors() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    write_pages(&pages, initial_pages())?;
    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let path = persisted_config_path(&config.home_dir);
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "github".into(),
        shared_poll_connector(&program, &log, &pages, None),
    );
    for agent in [AGENT_A, AGENT_B] {
        connectors.bindings.push(github_grant(agent, REPO_A));
    }
    save_persisted_config_at(&path, &config.stored_config)?;
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.create_named_agent(AGENT_B, None).await?;
    let client = Client::new();
    for agent in [AGENT_A, AGENT_B] {
        add_github_subscription(&client, &base, agent, REPO_A).await?;
    }
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 11).await?;

    // Toggling tool `session_scope` does NOT split or restart the Replayable Stream.
    let mut updated = load_persisted_config_at(&path)?;
    updated
        .connectors
        .instances
        .get_mut("github")
        .unwrap()
        .session_scope = Some(McpSessionScope::Shared);
    save_persisted_config_at(&path, &updated)?;
    write_pages(&pages, json!({"C2": page(vec![event(112)], "C3", false)}))?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 12).await?;
    assert_eq!(
        distinct_pids(&poll_entries(&log)?).len(),
        1,
        "switching tool session_scope must keep the same stream connection"
    );

    // Editing an effective collection field (`env`) opens a new Stream connection.
    updated
        .connectors
        .instances
        .get_mut("github")
        .unwrap()
        .env
        .insert("EXTRA_ENV".into(), "v2".into());
    save_persisted_config_at(&path, &updated)?;
    write_pages(&pages, json!({"C3": page(vec![event(113)], "C4", false)}))?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 13).await?;
    assert_eq!(distinct_pids(&poll_entries(&log)?).len(), 2);

    // Explicit legacy `poll_scope: per_agent` isolates into independent workers.
    updated
        .connectors
        .instances
        .get_mut("github")
        .unwrap()
        .poll_scope = Some(McpSessionScope::PerAgent);
    save_persisted_config_at(&path, &updated)?;
    write_pages(&pages, json!({"C4": page(vec![event(114)], "C5", false)}))?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 14).await?;
    host.shutdown().await?;
    server.abort();
    let entries = poll_entries(&log)?;
    // Old and new shared connections, then two independent connections.
    assert_eq!(distinct_pids(&entries).len(), 4);
    Ok(())
}

#[tokio::test]
async fn shared_poll_credential_rotation_waits_for_inbox_commit() -> Result<()> {
    use holon::config::CredentialStoreLock;
    use tokio::{io::AsyncWriteExt, net::UnixListener, time::timeout};

    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    let gate = UnixListener::bind(pages.with_extension("gate"))?;
    let mut gated = initial_pages();
    gated["C2"]["gateRepo"] = json!(REPO_A);
    write_pages(&pages, gated)?;
    let mut fixture = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build();
    let config = fixture.config_mut();
    let path = credential_store_path(&config.home_dir);
    let mut store = CredentialStoreFile::default();
    store.profiles.insert(
        "test".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, "ghp_secret_first_00001".into()),
    );
    save_credential_store_at(&path, &store)?;
    let mut installation = shared_poll_connector(&program, &log, &pages, None);
    installation.credential_profile = Some("test".into());
    installation
        .env
        .insert("GITHUB_TOKEN".into(), "{{secret}}".into());
    config
        .stored_config
        .connectors
        .instances
        .insert("github".into(), installation);
    config
        .stored_config
        .connectors
        .bindings
        .push(github_grant(AGENT_A, REPO_A));
    let db_path = config.runtime_db_path().with_file_name("inbox.db");
    let start = std::time::Instant::now();
    let (host, base, server) = timeout(
        Duration::from_secs(20),
        spawn_server_with_config(config.clone()),
    )
    .await
    .with_context(|| format!("startup before C2, elapsed {:?}", start.elapsed()))??;
    let mut phase = "subscribe";
    let result: Result<()> = async {
        let binding_id = timeout(
            Duration::from_secs(20),
            add_github_subscription(&Client::new(), &base, AGENT_A, REPO_A),
        )
        .await??;
        phase = "first C2 request";
        let (mut response, _) = timeout(Duration::from_secs(20), gate.accept()).await??;
        let requests = entries_for(&poll_entries(&log)?, REPO_A);
        let first = requests.last().context("missing poll")?;
        ensure!(first["cursor"] == "C2" && first["served"] == 0);
        ensure!(requests.iter().filter(|e| e["cursor"] == "C2").count() == 1);
        ensure!(timeout(Duration::from_secs(5), head_position(&host, AGENT_A)).await?? == 11);
        ensure!(
            CredentialStoreLock::try_acquire(&path)?.is_some(),
            "fetch lock still held"
        );
        write_pages(&pages, initial_pages())?;
        let mut db = rusqlite::Connection::open(db_path)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE c2_commits (binding_id TEXT);
             CREATE TRIGGER record_c2 AFTER UPDATE OF remote_checkpoint ON inbox_bindings
             WHEN OLD.remote_checkpoint='C2' AND NEW.remote_checkpoint='C2'
             BEGIN INSERT INTO c2_commits VALUES (NEW.binding_id); END;",
        )?;
        phase = "commit contention";
        timeout(Duration::from_secs(5), response.write_all(b"1")).await??;
        timeout(Duration::from_secs(5), async {
            while CredentialStoreLock::try_acquire(&path)?.is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        ensure!(
            entries_for(&poll_entries(&log)?, REPO_A) == requests,
            "unexpected next fetch"
        );
        ensure!(
            CredentialStoreLock::try_acquire(&path)?.is_none(),
            "commit lock released early"
        );
        tx.commit()?;

        phase = "writer after SQLite release";
        let guard = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(guard) = CredentialStoreLock::try_acquire(&path)? {
                    return Ok::<_, anyhow::Error>(guard);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await??;
        let committed: bool =
            db.query_row("SELECT EXISTS(SELECT 1 FROM c2_commits)", [], |r| r.get(0))?;
        ensure!(committed, "writer acquired before C2 commit");
        store.profiles.insert(
            "test".into(),
            CredentialProfileFile::new(
                CredentialKind::BearerToken,
                "ghp_secret_second_00002".into(),
            ),
        );
        save_credential_store_at(&path, &store)?;
        write_pages(&pages, json!({"C2": page(vec![event(112)], "C3", false)}))?;
        drop(guard);

        phase = "rotated C2 to C3";
        timeout(
            Duration::from_secs(20),
            wait_for_heads(&host, &[AGENT_A], 12),
        )
        .await??;
        ensure!(timeout(Duration::from_secs(5), head_position(&host, AGENT_A)).await?? == 12);
        let entries = entries_for(&poll_entries(&log)?, REPO_A);
        ensure!(distinct_pids(&entries).len() == 2);
        ensure!(entries
            .iter()
            .any(|e| e["pid"] != first["pid"] && e["cursor"] == "C2" && e["served"] == 1));

        // Diagnostics and status never leak credential material.
        let status_json =
            serde_json::to_string(&host.mcp_subscription_status(AGENT_A, &binding_id).await?)?;
        let diag_json = serde_json::to_string(
            &host
                .mcp_subscription_diagnostics(AGENT_A, Some(&binding_id))
                .await?,
        )?;
        for secret in ["ghp_secret_first_00001", "ghp_secret_second_00002"] {
            ensure!(!status_json.contains(secret), "status leaked secret");
            ensure!(!diag_json.contains(secret), "diagnostics leaked secret");
        }
        Ok(())
    }
    .await
    .with_context(|| format!("{phase} (cursor C2, elapsed {:?})", start.elapsed()));
    let shutdown = timeout(Duration::from_secs(5), host.shutdown()).await;
    server.abort();
    result?;
    shutdown.with_context(|| format!("shutdown after C2, elapsed {:?}", start.elapsed()))??;
    Ok(())
}

#[tokio::test]
async fn shared_poll_midflight_credential_rotation_fences_stale_page() -> Result<()> {
    use tokio::{io::AsyncWriteExt, net::UnixListener, time::timeout};

    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    let gate = UnixListener::bind(pages.with_extension("gate"))?;
    let mut gated = initial_pages();
    // Gated C2 page carries a stale-credential event (`ev-999`) that MUST NOT be committed
    // once the credential rotates while the poll is in flight.
    gated["C2"] = json!({
        "events": [event(999)],
        "cursor": "C_STALE",
        "hasMore": false,
        "nextPollMs": 40,
        "gateRepo": REPO_A
    });
    write_pages(&pages, gated)?;

    let mut fixture = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build();
    let config = fixture.config_mut();
    let cred_path = credential_store_path(&config.home_dir);
    let mut store = CredentialStoreFile::default();
    store.profiles.insert(
        "test".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, "ghp_secret_old_11111".into()),
    );
    save_credential_store_at(&cred_path, &store)?;
    let mut installation = shared_poll_connector(&program, &log, &pages, None);
    installation.credential_profile = Some("test".into());
    installation
        .env
        .insert("GITHUB_TOKEN".into(), "{{secret}}".into());
    config
        .stored_config
        .connectors
        .instances
        .insert("github".into(), installation);
    config
        .stored_config
        .connectors
        .bindings
        .push(github_grant(AGENT_A, REPO_A));

    let (host, base, server) = spawn_server_with_config(config.clone()).await?;
    let binding_id = add_github_subscription(&Client::new(), &base, AGENT_A, REPO_A).await?;
    let (mut response, _) = timeout(Duration::from_secs(20), gate.accept()).await??;
    assert_eq!(head_position(&host, AGENT_A).await?, 11);

    // Rotate credential BEFORE releasing the gated in-flight response.
    store.profiles.insert(
        "test".into(),
        CredentialProfileFile::new(CredentialKind::BearerToken, "ghp_secret_new_22222".into()),
    );
    save_credential_store_at(&cred_path, &store)?;
    // Next fetch under the new credential returns event 112 (C2 -> C3).
    write_pages(&pages, json!({"C2": page(vec![event(112)], "C3", false)}))?;
    response.write_all(b"1").await?;

    wait_for_heads(&host, &[AGENT_A], 12).await?;
    let event_ids = host
        .with_inbox(|store| {
            let page = store.read_entries(AGENT_A, ReadQuery::default(), chrono::Utc::now())?;
            Ok(page
                .entries
                .into_iter()
                .filter_map(|e| e.latest.external_event_id)
                .collect::<Vec<_>>())
        })
        .await?;
    assert!(
        !event_ids.iter().any(|id| id == "ev-999"),
        "stale event fetched before credential rotation must never be committed: {event_ids:?}"
    );
    assert!(event_ids.iter().any(|id| id == "ev-112"));
    let summary = host.mcp_subscription_status(AGENT_A, &binding_id).await?;
    assert_eq!(summary.remote_checkpoint.as_deref(), Some("C3"));

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn shared_poll_revocation_retires_only_the_revoked_member() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    write_pages(&pages, initial_pages())?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let home = config.home_dir.clone();
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "github".into(),
        shared_poll_connector(&program, &log, &pages, None),
    );
    connectors.bindings.push(github_grant(AGENT_A, REPO_A));
    connectors.bindings.push(github_grant(AGENT_B, REPO_A));
    save_persisted_config_at(&persisted_config_path(&home), &config.stored_config)?;
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_C, None).await?;
    let client = Client::new();

    let id_a = add_github_subscription(&client, &base, AGENT_A, REPO_A).await?;
    let id_b = add_github_subscription(&client, &base, AGENT_B, REPO_A).await?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 11).await?;

    let config_path = persisted_config_path(&home);
    let mut revoked = load_persisted_config_at(&config_path)?;
    revoked
        .connectors
        .bindings
        .retain(|binding| binding.agent_id != AGENT_B);
    save_persisted_config_at(&config_path, &revoked)?;

    wait_for_subscription_status(&host, AGENT_B, &id_b, BindingStatus::Paused).await?;
    let retired = host.mcp_subscription_status(AGENT_B, &id_b).await?;
    assert_eq!(
        retired.stop_reason,
        Some(holon_inbox::BindingStopReason::AuthorizationRevoked)
    );
    assert_eq!(
        retired.last_error.as_deref(),
        Some("revoked: grant removed or installation unavailable")
    );
    let survivor = host.mcp_subscription_status(AGENT_A, &id_a).await?;
    assert_eq!(survivor.status, BindingStatus::Active);

    let mut updated = initial_pages();
    updated["C2"] = page(vec![event(112)], "C3", false);
    updated["C3"] = page(Vec::new(), "C3", false);
    write_pages(&pages, updated)?;
    wait_for_heads(&host, &[AGENT_A], 12).await?;
    assert_eq!(head_position(&host, AGENT_B).await?, 11);

    let entries = poll_entries(&log)?;
    let pids = distinct_pids(&entries_for(&entries, REPO_A));
    assert_eq!(
        pids.len(),
        1,
        "the group connection must survive a member's retirement"
    );
    revoked
        .connectors
        .bindings
        .push(github_grant(AGENT_B, REPO_A));
    save_persisted_config_at(&config_path, &revoked)?;
    let restored = add_github_subscription(&client, &base, AGENT_B, REPO_A).await?;
    assert_eq!(restored, id_b);
    wait_for_subscription_status(&host, AGENT_B, &restored, BindingStatus::Active).await?;
    assert!(
        host.mcp_subscription_status(AGENT_B, &restored)
            .await?
            .generation
            > retired.generation
    );
    assert_eq!(head_position(&host, AGENT_A).await?, 12);

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn shared_poll_disconnect_degrades_members_and_recovers_on_reconnect() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    write_pages(&pages, initial_pages())?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "github".into(),
        shared_poll_connector(&program, &log, &pages, None),
    );
    connectors.bindings.push(github_grant(AGENT_A, REPO_A));
    connectors.bindings.push(github_grant(AGENT_B, REPO_A));
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_C, None).await?;
    let client = Client::new();

    let id_a = add_github_subscription(&client, &base, AGENT_A, REPO_A).await?;
    let id_b = add_github_subscription(&client, &base, AGENT_B, REPO_A).await?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 11).await?;

    let mut dying = initial_pages();
    dying["C2"] = json!({"exit": true});
    write_pages(&pages, dying)?;
    wait_for_subscription_status(&host, AGENT_A, &id_a, BindingStatus::Degraded).await?;
    wait_for_subscription_status(&host, AGENT_B, &id_b, BindingStatus::Degraded).await?;

    let mut recovered = initial_pages();
    recovered["C2"] = page(Vec::new(), "C2", false);
    write_pages(&pages, recovered)?;
    wait_for_subscription_status(&host, AGENT_A, &id_a, BindingStatus::Active).await?;
    wait_for_subscription_status(&host, AGENT_B, &id_b, BindingStatus::Active).await?;

    let mut resumed = initial_pages();
    resumed["C2"] = page(vec![event(112)], "C3", false);
    resumed["C3"] = page(Vec::new(), "C3", false);
    write_pages(&pages, resumed)?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 12).await?;

    let entries = poll_entries(&log)?;
    let pids = distinct_pids(&entries_for(&entries, REPO_A));
    assert!(
        pids.len() >= 2,
        "recovery must happen on a replacement connection"
    );

    host.shutdown().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn shared_poll_restart_resumes_per_binding_and_batches_one_fetch() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    write_pages(&pages, initial_pages())?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "github".into(),
        shared_poll_connector(&program, &log, &pages, None),
    );
    connectors.bindings.push(github_grant(AGENT_A, REPO_A));
    connectors.bindings.push(github_grant(AGENT_B, REPO_A));
    let (host, base, server) = spawn_server_with_config(config.clone()).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_C, None).await?;
    let client = Client::new();

    let id_a = add_github_subscription(&client, &base, AGENT_A, REPO_A).await?;
    let id_b = add_github_subscription(&client, &base, AGENT_B, REPO_A).await?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 11).await?;

    server.abort();
    host.shutdown().await?;
    drop(host);

    write_pages(&pages, big_page_pages())?;
    let before_restart = poll_entries(&log)?.len();
    let restarted = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    restarted.spawn_mcp_subscriptions();
    wait_for_heads(&restarted, &[AGENT_A, AGENT_B], 111).await?;

    for (agent, id) in [(AGENT_A, &id_a), (AGENT_B, &id_b)] {
        let summary = restarted.mcp_subscription_status(agent, id).await?;
        assert_eq!(summary.status, BindingStatus::Active);
        assert_eq!(summary.remote_checkpoint.as_deref(), Some("C3"));
    }

    let entries = poll_entries(&log)?;
    let before_pids = distinct_pids(&entries[..before_restart]);
    let after = &entries[before_restart..];
    assert!(!after.is_empty(), "no polls after restart");
    let after_pids = distinct_pids(after);
    assert_eq!(after_pids.len(), 1, "restart must use one connection");
    assert!(
        before_pids.iter().all(|pid| !after_pids.contains(pid)),
        "restart must open a fresh process"
    );
    let batched = after
        .iter()
        .filter(|entry| entry["cursor"].as_str() == Some("C2"))
        .count();
    assert_eq!(
        batched, 1,
        "both resumed members must share one 100-event fetch"
    );

    restarted.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn shared_poll_partial_commit_failure_rolls_back_and_resumes() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");
    write_pages(&pages, initial_pages())?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "github".into(),
        shared_poll_connector(&program, &log, &pages, None),
    );
    connectors.bindings.push(github_grant(AGENT_A, REPO_A));
    connectors.bindings.push(github_grant(AGENT_B, REPO_A));
    let (host, base, server) = spawn_server_with_config(config.clone()).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_C, None).await?;
    let client = Client::new();

    let id_a = add_github_subscription(&client, &base, AGENT_A, REPO_A).await?;
    let id_b = add_github_subscription(&client, &base, AGENT_B, REPO_A).await?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 11).await?;

    let db = rusqlite::Connection::open(config.runtime_db_path().with_file_name("inbox.db"))?;
    db.execute_batch(&format!(
        "CREATE TRIGGER reject_shared_batch BEFORE UPDATE OF remote_checkpoint ON inbox_bindings
         WHEN NEW.binding_id='{id_b}' AND OLD.remote_checkpoint='C2' AND NEW.remote_checkpoint='C3'
         BEGIN SELECT RAISE(ABORT, 'synthetic partial commit failure'); END;"
    ))?;

    let mut advanced = initial_pages();
    advanced["C2"] = page(vec![event(112)], "C3", false);
    advanced["C3"] = page(Vec::new(), "C3", false);
    write_pages(&pages, advanced)?;
    wait_for_heads(&host, &[AGENT_A], 12).await?;

    wait_for_subscription_status(&host, AGENT_B, &id_b, BindingStatus::Degraded).await?;
    let failed = host.mcp_subscription_status(AGENT_B, &id_b).await?;
    assert_eq!(failed.remote_checkpoint.as_deref(), Some("C2"));
    assert_eq!(head_position(&host, AGENT_B).await?, 11);
    assert_eq!(
        host.mcp_subscription_status(AGENT_A, &id_a)
            .await?
            .remote_checkpoint
            .as_deref(),
        Some("C3")
    );

    server.abort();
    host.shutdown().await?;
    drop(host);
    db.execute_batch("DROP TRIGGER reject_shared_batch;")?;
    drop(db);
    let before = poll_entries(&log)?.len();
    let host =
        RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("unused")))?;
    host.spawn_mcp_subscriptions();
    wait_for_heads(&host, &[AGENT_B], 12).await?;
    let resumed = host.mcp_subscription_status(AGENT_B, &id_b).await?;
    assert_eq!(resumed.status, BindingStatus::Active);
    assert_eq!(resumed.remote_checkpoint.as_deref(), Some("C3"));
    assert_eq!(head_position(&host, AGENT_A).await?, 12);

    let mut next = initial_pages();
    next["C3"] = page(vec![event(113)], "C4", false);
    write_pages(&pages, next)?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 13).await?;
    host.shutdown().await?;
    drop(host);
    let entries = poll_entries(&log)?;
    let resumed = &entries[before..];
    assert_eq!(distinct_pids(resumed).len(), 1);
    assert_eq!(resumed.iter().filter(|e| e["cursor"] == "C2").count(), 1);
    assert_eq!(
        resumed
            .iter()
            .filter(|e| e["cursor"] == "C3" && e["served"] == 1)
            .count(),
        1
    );

    // Explicit legacy `per_agent` isolates without rewriting the ledger.
    config
        .stored_config
        .connectors
        .instances
        .get_mut("github")
        .unwrap()
        .poll_scope = Some(McpSessionScope::PerAgent);
    write_pages(&pages, json!({"C4": page(vec![event(114)], "C5", false)}))?;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    host.spawn_mcp_subscriptions();
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 14).await?;
    host.shutdown().await?;
    let rollback = poll_entries(&log)?;
    assert_eq!(distinct_pids(&rollback[entries.len()..]).len(), 2);
    Ok(())
}

#[tokio::test]
async fn shared_poll_terminal_and_ttl_retire_independently_without_affecting_peers() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
    let log = scratch.path().join("polls.jsonl");
    let pages = scratch.path().join("pages.json");

    let terminal_event = |id: u64| {
        json!({
            "eventId": format!("ev-{id}"),
            "name": EVENT,
            "timestamp": "2026-12-12T00:00:00Z",
            "data": {"id": id, "state": "merged"},
            "_meta": {
                "io.holon.inbox": {
                    "subject": format!("pr:{id}"),
                    "summary": format!("terminal event {id}"),
                    "wakeClass": "immediate",
                    "lifecycle": { "terminal": true }
                }
            }
        })
    };

    write_pages(
        &pages,
        json!({
            "null": {
                "events": [event(1)],
                "cursor": "C1",
                "hasMore": false,
                "truncated": true,
                "nextPollMs": 40
            },
            "C1": page(vec![], "C1", false)
        }),
    )?;

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "github".into(),
        shared_poll_connector(&program, &log, &pages, None),
    );
    connectors.bindings.push(github_grant(AGENT_A, REPO_A));
    connectors.bindings.push(github_grant(AGENT_B, REPO_A));
    connectors.bindings.push(github_grant(AGENT_C, REPO_A));

    let (host, base, server) = spawn_server_with_config(config).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_C, None).await?;
    let client = Client::new();

    let add_with = |agent: &str, body: Value| {
        let client = &client;
        let base = &base;
        let agent = agent.to_string();
        async move {
            let added = expect_json(
                client
                    .post(format!(
                        "{base}/api/control/agents/{agent}/inbox/subscriptions"
                    ))
                    .bearer_auth(CONTROL_TOKEN)
                    .json(&body)
                    .send()
                    .await?,
                StatusCode::OK,
            )
            .await?;
            Ok::<String, anyhow::Error>(added["binding_id"].as_str().unwrap().to_string())
        }
    };

    let id_a = add_with(
        AGENT_A,
        json!({
            "connector_id": "github",
            "event_name": EVENT,
            "arguments": {"repo": REPO_A},
            "delivery": "poll",
            "retire_on_terminal": true
        }),
    )
    .await?;
    let id_b = add_with(
        AGENT_B,
        json!({
            "connector_id": "github",
            "event_name": EVENT,
            "arguments": {"repo": REPO_A},
            "delivery": "poll",
            "retire_on_terminal": false
        }),
    )
    .await?;
    let id_c = add_with(
        AGENT_C,
        json!({
            "connector_id": "github",
            "event_name": EVENT,
            "arguments": {"repo": REPO_A},
            "delivery": "poll",
            "retire_on_terminal": false,
            "ttl_ms": 900
        }),
    )
    .await?;

    wait_for_heads(&host, &[AGENT_A, AGENT_B, AGENT_C], 1).await?;

    write_pages(
        &pages,
        json!({
            "null": page(vec![event(1)], "C1", false),
            "C1": page(vec![terminal_event(2)], "C2", false),
            "C2": page(vec![], "C2", false)
        }),
    )?;

    wait_for_heads(&host, &[AGENT_A, AGENT_B, AGENT_C], 2).await?;
    wait_for_subscription_status(&host, AGENT_A, &id_a, BindingStatus::Paused).await?;

    let sub_a = host.mcp_subscription_status(AGENT_A, &id_a).await?;
    assert_eq!(sub_a.status, BindingStatus::Paused);
    assert_eq!(
        sub_a.stop_reason,
        Some(holon_inbox::BindingStopReason::RetiredOnTerminal)
    );
    assert_eq!(sub_a.last_error, None);
    assert_eq!(sub_a.remote_checkpoint.as_deref(), Some("C2"));
    assert!(
        sub_a.gap_detected,
        "gap_detected must survive terminal retirement"
    );

    let sub_b = host.mcp_subscription_status(AGENT_B, &id_b).await?;
    assert_eq!(sub_b.status, BindingStatus::Active);
    assert_eq!(sub_b.stop_reason, None);

    wait_for_subscription_status(&host, AGENT_C, &id_c, BindingStatus::Paused).await?;
    let sub_c = host.mcp_subscription_status(AGENT_C, &id_c).await?;
    assert_eq!(sub_c.status, BindingStatus::Paused);
    assert_eq!(
        sub_c.stop_reason,
        Some(holon_inbox::BindingStopReason::Expired)
    );
    assert_eq!(sub_c.last_error, None);
    assert_eq!(sub_c.remote_checkpoint.as_deref(), Some("C2"));

    write_pages(
        &pages,
        json!({
            "null": page(vec![event(1)], "C1", false),
            "C1": page(vec![terminal_event(2)], "C2", false),
            "C2": page(vec![event(3)], "C3", false),
            "C3": page(vec![], "C3", false)
        }),
    )?;
    wait_for_heads(&host, &[AGENT_B], 3).await?;
    assert_eq!(head_position(&host, AGENT_A).await?, 2);
    assert_eq!(head_position(&host, AGENT_C).await?, 2);
    assert_eq!(
        host.mcp_subscription_status(AGENT_B, &id_b)
            .await?
            .remote_checkpoint
            .as_deref(),
        Some("C3")
    );

    for agent in [AGENT_A, AGENT_C] {
        let entries = expect_json(
            client
                .get(format!("{base}/api/control/agents/{agent}/inbox/entries"))
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        let ids: Vec<&str> = entries["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["latest"]["entry"]["entry_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 2, "{agent} committed entries preserved");
        let ack = expect_json(
            client
                .post(format!("{base}/api/control/agents/{agent}/inbox/ack"))
                .bearer_auth(CONTROL_TOKEN)
                .json(&json!({ "entry_ids": ids }))
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        assert_eq!(ack["acked_count"], 2, "{agent} ACK preserved");
    }

    let entries = poll_entries(&log)?;
    assert_eq!(
        distinct_pids(&entries_for(&entries, REPO_A)).len(),
        1,
        "shared poll group connection must survive individual member retirements"
    );

    host.shutdown().await?;
    server.abort();
    Ok(())
}
