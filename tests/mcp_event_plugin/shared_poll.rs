//! `poll_scope: shared` (#5364): one direct fetch connection per eligible
//! identical source, with per-binding authorization, delivery, and rollback.
use super::*;
use anyhow::{ensure, Context, Result};
use holon::{host::RuntimeHost, provider::StubProvider};
use holon_inbox::BindingStatus;
use std::{fs, path::PathBuf, time::Duration};

const AGENT_A: &str = "default";
const AGENT_B: &str = "other";
const AGENT_C: &str = "third";
const REPO_A: &str = "holon-run/holon";
const REPO_B: &str = "other/repo";
const EVENT: &str = "github.pr.activity";

// The shared-poll eligibility gate matches the program file name, so the
// fixture must be an executable script named exactly like the audited plugin.
const SHARED_POLL_FIXTURE_PY: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, sys

LOG = pathlib.Path(os.environ["SHARED_POLL_LOG"])
PAGES = pathlib.Path(os.environ["SHARED_POLL_PAGES"])
PID = os.getpid()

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
    if method in ("server/discover", "initialize"):
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2026-07-28" if method == "server/discover" else "2025-11-25",
                "capabilities": {"extensions": {"io.modelcontextprotocol/events": {}}},
                "serverInfo": {"name": "agentinbox-github-mcp", "version": "1.0.0"},
            },
        })
    elif method in ("notifications/initialized", "notifications/cancelled"):
        continue
    elif method == "events/list":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "events": [
                    {
                        "name": "github.pr.activity",
                        "inputSchema": {"type": "object"},
                        "delivery": ["poll"],
                    }
                ]
            },
        })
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
                        "served": len(page.get("events") or []),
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

fn write_shared_poll_fixture(scratch: &Path) -> Result<PathBuf> {
    let program = scratch.join("agentinbox-github-mcp");
    fs::write(&program, SHARED_POLL_FIXTURE_PY)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
    }
    Ok(program)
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

fn github_grant(agent: &str, repo: &str) -> ConnectorBindingConfigFile {
    ConnectorBindingConfigFile {
        agent_id: agent.into(),
        connector_id: "github".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: EVENT.into(),
            allowed_arguments: BTreeMap::from([("repo".into(), json!(repo))]),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: Vec::new(),
    }
}

fn event(id: u64) -> Value {
    json!({
        "eventId": format!("ev-{id}"),
        "name": EVENT,
        "timestamp": format!("2026-12-14T{:02}:{:02}:00Z", 16 + id / 60, id % 60),
        "data": {"seq": id},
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

async fn add_github_subscription(
    client: &Client,
    base: &str,
    agent: &str,
    repo: &str,
) -> Result<String> {
    let added = expect_json(
        client
            .post(format!(
                "{base}/api/control/agents/{agent}/inbox/subscriptions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "github",
                "event_name": EVENT,
                "delivery": "poll",
                "arguments": {"repo": repo},
            }))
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

async fn head_position(host: &RuntimeHost, agent: &str) -> Result<u64> {
    let owner = agent.to_string();
    Ok(host
        .with_inbox(move |store| store.agent_status(&owner))
        .await?
        .head_position)
}

// Seed the persisted set before starting the supervisor, so the first poll
// sees all N members rather than racing N independent add requests.
async fn run_two_pages(n: usize, scope: Option<McpSessionScope>) -> Result<Vec<Value>> {
    use holon_inbox::{
        mcp_subscription_binding_id, McpSubscriptionOptions, NotifyPolicy, ReadQuery,
    };
    let scratch = tempfile::tempdir()?;
    let program = write_shared_poll_fixture(scratch.path())?;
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
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "github".into(),
        shared_poll_connector(&program, &log, &pages, scope),
    );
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
                    config: json!({"connector_id": "github", "event_name": EVENT,
                    "delivery_mode": "poll", "arguments": args}),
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
    let copies = if scope.is_some() { 1 } else { n };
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
async fn shared_poll_two_pages_match_independent_delivery_for_one_ten_and_hundred() -> Result<()> {
    for n in [1, 10, 100] {
        let independent = run_two_pages(n, None).await?;
        assert_eq!(
            run_two_pages(n, Some(McpSessionScope::Shared)).await?,
            independent
        );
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
        shared_poll_connector(&program, &log, &pages, Some(McpSessionScope::Shared)),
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

    // Per-binding delivery: each inbox independently holds the full set.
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

    // Identical installation, event, and arguments share exactly one
    // fetch connection for both members.
    let pids_a = distinct_pids(&repo_a_entries);
    assert_eq!(pids_a.len(), 1, "repo A polls must share one process");
    // Divergent arguments never join the same group.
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
async fn per_agent_poll_scope_keeps_independent_workers() -> Result<()> {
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
    write_pages(&pages, big_page_pages())?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 111).await?;

    for (agent, id) in [(AGENT_A, &id_a), (AGENT_B, &id_b)] {
        let summary = host.mcp_subscription_status(agent, id).await?;
        assert_eq!(summary.status, BindingStatus::Active);
        assert_eq!(summary.remote_checkpoint.as_deref(), Some("C3"));
    }

    let entries = poll_entries(&log)?;
    let repo_a_entries = entries_for(&entries, REPO_A);
    let pids = distinct_pids(&repo_a_entries);
    assert_eq!(
        pids.len(),
        2,
        "default per-agent poll scope must keep one worker process per binding"
    );

    host.shutdown().await?;
    server.abort();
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
        shared_poll_connector(&program, &log, &pages, Some(McpSessionScope::Shared)),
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
    let mut updated = load_persisted_config_at(&path)?;
    updated
        .connectors
        .instances
        .get_mut("github")
        .unwrap()
        .description = Some("edited".into());
    save_persisted_config_at(&path, &updated)?;
    write_pages(&pages, json!({"C2": page(vec![event(112)], "C3", false)}))?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 12).await?;

    updated
        .connectors
        .instances
        .get_mut("github")
        .unwrap()
        .poll_scope = None;
    save_persisted_config_at(&path, &updated)?;
    write_pages(&pages, json!({"C3": page(vec![event(113)], "C4", false)}))?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 13).await?;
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
        CredentialProfileFile::new(CredentialKind::BearerToken, "first".into()),
    );
    save_credential_store_at(&path, &store)?;
    let mut installation =
        shared_poll_connector(&program, &log, &pages, Some(McpSessionScope::Shared));
    installation.credential_profile = Some("test".into());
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
        timeout(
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
        // The fetch's credential read is over, but the fixture still owns the response.
        ensure!(
            CredentialStoreLock::try_acquire(&path)?.is_some(),
            "fetch lock still held"
        );
        write_pages(&pages, initial_pages())?;
        let mut db = rusqlite::Connection::open(db_path)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // The empty C2 page doesn't advance the cursor. Make its commit observable
        // to the independent writer without going through the host's inbox mutex.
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
            CredentialProfileFile::new(CredentialKind::BearerToken, "second".into()),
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
        shared_poll_connector(&program, &log, &pages, Some(McpSessionScope::Shared)),
    );
    connectors.bindings.push(github_grant(AGENT_A, REPO_A));
    connectors.bindings.push(github_grant(AGENT_B, REPO_A));
    // The revocation step edits this file, so the grants must be durable
    // from the start, not only part of the in-memory startup config.
    save_persisted_config_at(&persisted_config_path(&home), &config.stored_config)?;
    let (host, base, server) = spawn_server_with_config(config).await?;
    host.create_named_agent(AGENT_B, None).await?;
    host.create_named_agent(AGENT_C, None).await?;
    let client = Client::new();

    let id_a = add_github_subscription(&client, &base, AGENT_A, REPO_A).await?;
    let id_b = add_github_subscription(&client, &base, AGENT_B, REPO_A).await?;
    wait_for_heads(&host, &[AGENT_A, AGENT_B], 11).await?;

    // Removing one member's grant retires only that member's binding.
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

    // The surviving member keeps receiving pages on the same connection.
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
        shared_poll_connector(&program, &log, &pages, Some(McpSessionScope::Shared)),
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

    // The fake plugin exits on the next poll: the shared connection dies.
    let mut dying = initial_pages();
    dying["C2"] = json!({"exit": true});
    write_pages(&pages, dying)?;
    wait_for_subscription_status(&host, AGENT_A, &id_a, BindingStatus::Degraded).await?;
    wait_for_subscription_status(&host, AGENT_B, &id_b, BindingStatus::Degraded).await?;

    // A fresh page plus a new connection restores both members.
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
        shared_poll_connector(&program, &log, &pages, Some(McpSessionScope::Shared)),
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

    // No shared state survives the restart: members resume from their own
    // persisted position, and the whole registered set batches the first read.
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
        shared_poll_connector(&program, &log, &pages, Some(McpSessionScope::Shared)),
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

    // Abort only member B's checkpoint advance inside its commit
    // transaction: no event insert and no position may survive.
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

    // Reconstruct from the exact durable state left by a partial fan-out.
    // Only the lagging member may replay C2. After catching up both should
    // share the next fetch, without copying progress between members.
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

    // Roll back to independent workers without rewriting the ledger.
    config
        .stored_config
        .connectors
        .instances
        .get_mut("github")
        .unwrap()
        .poll_scope = None;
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
        shared_poll_connector(&program, &log, &pages, Some(McpSessionScope::Shared)),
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
