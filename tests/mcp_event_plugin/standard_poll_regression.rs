//! Isolated standard-Poll regression tests for the candidate `0.2.0`
//! GitHub, Email, and ntfy MCP plugins (`#5620`).
//!
//! Uses real `RuntimeHost` + pinned `uxc-mcp` + built candidate plugins from
//! `tests/mcp_event_plugin/fixtures/exclusive-push/plugin-pin.json` against
//! local mock upstreams (zero external network, zero real credentials).
//! Asserts:
//! - Real end-to-end event delivery (`> 0`) for GitHub, Email, and ntfy Poll.
//! - Host RPC counts have `events/poll >= 1`, `events/resolve == 0`,
//!   `events/collect == 0`.
//! - Separate test-side active probes confirm all three candidate plugins do
//!   NOT register `events/resolve` or `events/collect` (`-32601`).

use super::*;
use anyhow::{ensure, Context, Result};
use axum::routing::get;
use chrono::Utc;
use holon::host::RuntimeHost;
use holon::mcp::{McpDeliveryPreference, McpSubscriptionAddRequest};
use holon_inbox::{BindingStatus, ReadQuery};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn resolve_node_bin() -> Result<PathBuf> {
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("node");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    anyhow::bail!("node is required on PATH to run candidate MCP plugin regression tests")
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn resolve_candidate_js(env_var: &str, label: &str) -> Result<(PathBuf, PathBuf)> {
    let raw = std::env::var_os(env_var).ok_or_else(|| {
        anyhow::anyhow!(
            "{env_var} is required for {label} regression (build pinned agentinbox plugin from \
             tests/mcp_event_plugin/fixtures/exclusive-push/plugin-pin.json; never skips silently)"
        )
    })?;
    let js_path = PathBuf::from(raw);
    ensure!(
        js_path.is_file(),
        "{env_var} does not exist: {}",
        js_path.display()
    );
    let node_bin = resolve_node_bin()?;
    Ok((node_bin, js_path))
}

fn create_poll_rpc_recording_launcher(
    dir: &Path,
    launcher_name: &str,
    node_bin: &Path,
    server_js: &Path,
    rpc_log_path: &Path,
) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let proxy_js = dir.join(format!("{launcher_name}.proxy.mjs"));
    let script = format!(
        r#"import {{ spawn }} from "node:child_process";
import {{ appendFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";

const logPath = {log_path};
const child = spawn({node_bin}, [{server_js}], {{
  stdio: ["pipe", "pipe", "inherit"],
  env: process.env,
}});
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", (line) => {{
  try {{
    const msg = JSON.parse(line);
    if (msg && typeof msg.method === "string") {{
      appendFileSync(logPath, JSON.stringify({{ method: msg.method }}) + "\n");
    }}
  }} catch {{}}
  if (!child.stdin.destroyed) {{
    child.stdin.write(line + "\n");
  }}
}});
rl.on("close", () => child.stdin.end());
child.stdout.pipe(process.stdout);
child.on("exit", (code, sig) => {{
  if (sig) process.kill(process.pid, sig);
  process.exit(code ?? 0);
}});
"#,
        log_path = serde_json::to_string(&rpc_log_path.display().to_string())?,
        node_bin = serde_json::to_string(&node_bin.display().to_string())?,
        server_js = serde_json::to_string(&server_js.display().to_string())?,
    );
    std::fs::write(&proxy_js, script)?;

    let launcher = dir.join(launcher_name);
    let wrapper = format!(
        "#!/bin/sh\nexec {} {}\n",
        sh_quote(&node_bin.display().to_string()),
        sh_quote(&proxy_js.display().to_string()),
    );
    std::fs::write(&launcher, wrapper)?;
    let mut perms = std::fs::metadata(&launcher)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&launcher, perms)?;
    Ok(launcher)
}

fn read_poll_rpc_counts(rpc_log_path: &Path) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    let Ok(raw) = std::fs::read_to_string(rpc_log_path) else {
        return counts;
    };
    for line in raw.lines() {
        if let Ok(val) = serde_json::from_str::<Value>(line) {
            if let Some(method) = val.get("method").and_then(Value::as_str) {
                *counts.entry(method.to_owned()).or_insert(0) += 1;
            }
        }
    }
    counts
}

async fn probe_poll_plugin_removed_methods(
    node_bin: &Path,
    server_js: &Path,
    env_vars: &[(&str, &str)],
    event_name: &str,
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
        .context("spawn candidate poll plugin for probe")?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout).lines();

    let mut counts = BTreeMap::new();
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
                "params": { "schemaVersion": 1, "name": event_name, "arguments": {} }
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
                "params": { "schemaVersion": 1, "streamId": "poll", "intakeArguments": {} }
            }),
            true,
        ),
    ];

    for (expected_id, method, payload, expect_not_found) in probes {
        *counts.entry(method.to_owned()).or_insert(0) += 1;
        stdin.write_all(payload.to_string().as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        let line = tokio::time::timeout(Duration::from_secs(5), reader.next_line())
            .await
            .context("timed out waiting for candidate poll probe response")??
            .context("candidate poll plugin closed stdout during probe")?;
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
                "candidate poll plugin ({event_name}) must return -32601 for {method}, got: {resp}"
            );
        } else {
            ensure!(
                resp.get("result").is_some(),
                "candidate poll plugin ({event_name}) must answer {method}: {resp}"
            );
        }
    }
    let _ = child.kill().await;
    Ok(counts)
}

async fn build_poll_host(home: &Path, connectors: ConnectorConfigFile) -> Result<RuntimeHost> {
    let mut persisted = HolonConfigFile::default();
    persisted.model.default = Some("openai/gpt-5.4".to_owned());
    persisted.connectors = connectors;
    save_persisted_config_at(&persisted_config_path(home), &persisted)?;
    let mut app_cfg = holon::config::AppConfig::load_with_home(Some(home.to_path_buf()))?;
    app_cfg.user_home_dir = None;
    app_cfg.default_model =
        holon::config::ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6")?;
    app_cfg.providers =
        holon::config::provider_registry_for_tests(None, Some("dummy"), home.join(".codex"));
    let host = RuntimeHost::new(app_cfg)?;
    host.mount_inbox().await?;
    Ok(host)
}

async fn poll_read_event_ids(host: &RuntimeHost, agent: &str) -> Result<Vec<String>> {
    let owner = agent.to_owned();
    host.with_inbox(move |store| {
        let page = store.read_entries(&owner, ReadQuery::default(), Utc::now())?;
        Ok(page
            .entries
            .into_iter()
            .filter_map(|e| e.latest.external_event_id)
            .collect())
    })
    .await
}

async fn poll_wait_for<F, Fut>(label: &str, timeout: Duration, mut cond: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if cond().await? {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("timed out waiting for: {label}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn github_candidate_poll_delivers_with_zero_legacy_rpcs_and_negative_probe() -> Result<()> {
    let (node_bin, server_js) = resolve_candidate_js("HOLON_TEST_GITHUB_POLL_MCP_JS", "github")?;
    let tmp = tempfile::tempdir()?;
    let rpc_log = tmp.path().join("rpc-github.jsonl");
    let launcher = create_poll_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-github-mcp",
        &node_bin,
        &server_js,
        &rpc_log,
    )?;

    let api_hits = Arc::new(AtomicUsize::new(0));
    let hits_for_route = api_hits.clone();
    let app = Router::new()
        .route(
            "/repos/holon-run/demo/events",
            get(move || {
                let hits = hits_for_route.clone();
                async move {
                    let hit = hits.fetch_add(1, Ordering::SeqCst);
                    if hit == 0 {
                        // First poll establishes the baseline watermark; second poll observes a new event.
                        (
                            StatusCode::OK,
                            Json(json!([
                                {
                                    "id": "5620000",
                                    "type": "IssuesEvent",
                                    "created_at": "2026-12-24T00:59:00Z",
                                    "actor": { "login": "tester" },
                                    "repo": { "name": "holon-run/demo" },
                                    "payload": {
                                        "action": "opened",
                                        "issue": {
                                            "number": 5619,
                                            "title": "Baseline event",
                                            "html_url": "https://github.com/holon-run/demo/issues/5619"
                                        }
                                    }
                                }
                            ])),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!([
                                {
                                    "id": "5620001",
                                    "type": "IssuesEvent",
                                    "created_at": "2026-12-24T01:00:00Z",
                                    "actor": { "login": "tester" },
                                    "repo": { "name": "holon-run/demo" },
                                    "payload": {
                                        "action": "opened",
                                        "issue": {
                                            "number": 5620,
                                            "title": "Candidate poll regression check",
                                            "html_url": "https://github.com/holon-run/demo/issues/5620"
                                        }
                                    }
                                }
                            ])),
                        )
                    }
                }
            }),
        )
        .route(
            "/repos/holon-run/demo/pulls",
            get(|| async { (StatusCode::OK, Json(json!([]))) }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let api_url = format!("http://{}", listener.local_addr()?);
    let api_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut env = BTreeMap::new();
    env.insert("GITHUB_API_URL".to_owned(), api_url.clone());
    env.insert("GITHUB_TOKEN".to_owned(), "fake-gh-5620-token".to_owned());
    let mut instances = BTreeMap::new();
    instances.insert(
        "gh-5620".to_owned(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: Some("candidate github poll".to_owned()),
            transport: ConnectorTransportConfigFile::Stdio {
                program: launcher.display().to_string(),
                args: Vec::new(),
            },
            credential_profile: None,
            env,
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(10_000),
            request_timeout_ms: Some(10_000),
            close_timeout_ms: Some(3_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![ConnectorBindingConfigFile {
            agent_id: "default".to_owned(),
            connector_id: "gh-5620".to_owned(),
            tools: Vec::new(),
            events: vec![McpEventBindingConfigFile {
                event_name: "github.repo.events".to_owned(),
                allowed_delivery: vec!["poll".to_owned()],
                allowed_arguments: BTreeMap::new(),
            }],
        }],
    };
    let host = build_poll_host(tmp.path(), connectors).await?;

    let added = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "github.repo.events".to_owned(),
                connector_id: Some("gh-5620".to_owned()),
                arguments: serde_json::from_value(json!({
                    "repo": "holon-run/demo",
                    "pollIntervalSecs": 1
                }))?,
                delivery: Some(McpDeliveryPreference::Poll),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(added.delivery_mode, "poll");

    poll_wait_for(
        "github-mcp@0.2.0 delivers real repo event",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let bid = added.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                let ids = poll_read_event_ids(&host, "default").await?;
                Ok(s.status == BindingStatus::Active && !ids.is_empty())
            }
        },
    )
    .await?;
    let delivered = poll_read_event_ids(&host, "default").await?.len();
    assert!(delivered >= 1);
    assert!(api_hits.load(Ordering::SeqCst) >= 1);

    let host_rpcs = read_poll_rpc_counts(&rpc_log);
    assert!(host_rpcs.get("events/poll").copied().unwrap_or(0) >= 1);
    assert_eq!(host_rpcs.get("events/resolve").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/collect").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/stream").copied().unwrap_or(0), 0);

    let probe_rpcs = probe_poll_plugin_removed_methods(
        &node_bin,
        &server_js,
        &[
            ("GITHUB_API_URL", &api_url),
            ("GITHUB_TOKEN", "fake-gh-5620-token"),
        ],
        "github.repo.events",
    )
    .await?;
    eprintln!(
        "[5620-evidence:github-poll] host_rpcs={host_rpcs:?} test_probe_rpcs={probe_rpcs:?} api_hits={} delivered={delivered}",
        api_hits.load(Ordering::SeqCst)
    );

    host.shutdown_mcp_host().await;
    api_task.abort();
    Ok(())
}

#[tokio::test]
async fn ntfy_candidate_poll_delivers_with_zero_legacy_rpcs_and_negative_probe() -> Result<()> {
    let (node_bin, server_js) = resolve_candidate_js("HOLON_TEST_NTFY_POLL_MCP_JS", "ntfy")?;
    let tmp = tempfile::tempdir()?;
    let rpc_log = tmp.path().join("rpc-ntfy.jsonl");
    let launcher = create_poll_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-ntfy-mcp",
        &node_bin,
        &server_js,
        &rpc_log,
    )?;

    let api_hits = Arc::new(AtomicUsize::new(0));
    let hits_for_route = api_hits.clone();
    let app = Router::new().route(
        "/alerts/json",
        get(move || {
            let hits = hits_for_route.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let line = json!({
                    "id": "ntfy5620ev1",
                    "time": 1766538000,
                    "event": "message",
                    "topic": "alerts",
                    "title": "5620 ntfy regression",
                    "message": "standard poll works",
                    "priority": 4
                })
                .to_string();
                (StatusCode::OK, format!("{line}\n"))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let api_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut env = BTreeMap::new();
    env.insert("NTFY_BASE_URL".to_owned(), base_url.clone());
    env.insert("NTFY_ALLOW_INSECURE_HTTP".to_owned(), "true".to_owned());
    env.insert("NTFY_TOPICS".to_owned(), "alerts".to_owned());
    let mut instances = BTreeMap::new();
    instances.insert(
        "ntfy-5620".to_owned(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: Some("candidate ntfy poll".to_owned()),
            transport: ConnectorTransportConfigFile::Stdio {
                program: launcher.display().to_string(),
                args: Vec::new(),
            },
            credential_profile: None,
            env,
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(10_000),
            request_timeout_ms: Some(10_000),
            close_timeout_ms: Some(3_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![ConnectorBindingConfigFile {
            agent_id: "default".to_owned(),
            connector_id: "ntfy-5620".to_owned(),
            tools: Vec::new(),
            events: vec![McpEventBindingConfigFile {
                event_name: "ntfy.message.received".to_owned(),
                allowed_delivery: vec!["poll".to_owned()],
                allowed_arguments: BTreeMap::new(),
            }],
        }],
    };
    let host = build_poll_host(tmp.path(), connectors).await?;

    let added = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "ntfy.message.received".to_owned(),
                connector_id: Some("ntfy-5620".to_owned()),
                arguments: serde_json::from_value(json!({
                    "topic": "alerts",
                    "initialFetchLimit": 5,
                    "pollIntervalSecs": 1
                }))?,
                delivery: Some(McpDeliveryPreference::Poll),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(added.delivery_mode, "poll");

    poll_wait_for(
        "ntfy-mcp@0.2.0 delivers real ntfy notification",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let bid = added.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                let ids = poll_read_event_ids(&host, "default").await?;
                Ok(s.status == BindingStatus::Active && !ids.is_empty())
            }
        },
    )
    .await?;
    let delivered = poll_read_event_ids(&host, "default").await?.len();
    assert!(delivered >= 1);

    let host_rpcs = read_poll_rpc_counts(&rpc_log);
    assert!(host_rpcs.get("events/poll").copied().unwrap_or(0) >= 1);
    assert_eq!(host_rpcs.get("events/resolve").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/collect").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/stream").copied().unwrap_or(0), 0);

    let probe_rpcs = probe_poll_plugin_removed_methods(
        &node_bin,
        &server_js,
        &[
            ("NTFY_BASE_URL", &base_url),
            ("NTFY_ALLOW_INSECURE_HTTP", "true"),
            ("NTFY_TOPICS", "alerts"),
        ],
        "ntfy.message.received",
    )
    .await?;
    eprintln!(
        "[5620-evidence:ntfy-poll] host_rpcs={host_rpcs:?} test_probe_rpcs={probe_rpcs:?} api_hits={} delivered={delivered}",
        api_hits.load(Ordering::SeqCst)
    );

    host.shutdown_mcp_host().await;
    api_task.abort();
    Ok(())
}

#[tokio::test]
async fn email_candidate_poll_delivers_with_zero_legacy_rpcs_and_negative_probe() -> Result<()> {
    let (node_bin, server_js) = resolve_candidate_js("HOLON_TEST_EMAIL_POLL_MCP_JS", "email")?;
    let tmp = tempfile::tempdir()?;
    let rpc_log = tmp.path().join("rpc-email.jsonl");
    let launcher = create_poll_rpc_recording_launcher(
        tmp.path(),
        "agentinbox-email-mcp",
        &node_bin,
        &server_js,
        &rpc_log,
    )?;

    // Generate an ephemeral self-signed localhost TLS cert so `email-mcp` can
    // talk HTTPS to a local mock JMAP server via `NODE_EXTRA_CA_CERTS`.
    let key_path = tmp.path().join("jmap.key");
    let cert_path = tmp.path().join("jmap.crt");
    let openssl_status = tokio::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-keyout",
            &key_path.display().to_string(),
            "-out",
            &cert_path.display().to_string(),
            "-days",
            "1",
            "-nodes",
            "-subj",
            "/CN=127.0.0.1",
            "-addext",
            "subjectAltName=IP:127.0.0.1,DNS:localhost",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .context("openssl is required to run isolated HTTPS JMAP mock server")?;
    ensure!(openssl_status.success(), "openssl cert generation failed");

    let jmap_server_js = tmp.path().join("mock-jmap-https.mjs");
    std::fs::write(
        &jmap_server_js,
        r#"import https from "node:https";
import fs from "node:fs";

const key = fs.readFileSync(process.argv[2]);
const cert = fs.readFileSync(process.argv[3]);

const server = https.createServer({ key, cert }, (req, res) => {
  const addr = server.address();
  const base = `https://127.0.0.1:${addr.port}`;
  if (req.method === "GET" && req.url === "/.well-known/jmap") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({
      capabilities: {
        "urn:ietf:params:jmap:core": { maxObjectsInGet: 500 },
        "urn:ietf:params:jmap:mail": {}
      },
      accounts: {
        "acct-5620": {
          name: "tester@example.test",
          isPersonal: true,
          isReadOnly: false,
          accountCapabilities: { "urn:ietf:params:jmap:mail": {} }
        }
      },
      primaryAccounts: { "urn:ietf:params:jmap:mail": "acct-5620" },
      apiUrl: `${base}/jmap/api`,
      downloadUrl: `${base}/jmap/download/{accountId}/{blobId}/{name}?type={type}`,
      uploadUrl: `${base}/jmap/upload/{accountId}`,
      state: "sess-1"
    }));
    return;
  }
  if (req.method === "POST" && req.url === "/jmap/api") {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const body = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      const responses = [];
      for (const [name, args, callId] of body.methodCalls || []) {
        if (name === "Mailbox/get") {
          responses.push(["Mailbox/get", {
            accountId: "acct-5620",
            state: "mb-1",
            list: [{ id: "mb-inbox", name: "INBOX", role: "inbox" }],
            notFound: []
          }, callId]);
        } else if (name === "Email/query") {
          responses.push(["Email/query", {
            accountId: "acct-5620",
            queryState: "q-1",
            canCalculateChanges: false,
            position: 0,
            ids: ["em-5620-1"]
          }, callId]);
        } else if (name === "Email/get") {
          responses.push(["Email/get", {
            accountId: "acct-5620",
            state: "em-state-1",
            list: [{
              id: "em-5620-1",
              threadId: "thr-5620-1",
              mailboxIds: { "mb-inbox": true },
              messageId: ["<msg-5620-1@example.test>"],
              subject: "5620 Email Poll Regression",
              from: [{ name: "Sender", email: "sender@example.test" }],
              to: [{ name: "Tester", email: "tester@example.test" }],
              receivedAt: "2026-12-24T01:05:00Z",
              preview: "Email poll works without legacy RPCs",
              size: 512,
              hasAttachment: false,
              attachments: []
            }],
            notFound: []
          }, callId]);
        } else if (name === "Email/changes") {
          responses.push(["Email/changes", {
            accountId: "acct-5620",
            oldState: args.sinceState || "em-state-1",
            newState: "em-state-1",
            hasMoreChanges: false,
            created: [],
            updated: [],
            destroyed: []
          }, callId]);
        }
      }
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ sessionState: "sess-1", methodResponses: responses }));
    });
    return;
  }
  res.writeHead(404);
  res.end();
});

server.listen(0, "127.0.0.1", () => {
  const addr = server.address();
  process.stdout.write(`READY ${addr.port}\n`);
});
"#,
    )?;

    let mut jmap_child = tokio::process::Command::new(&node_bin)
        .arg(&jmap_server_js)
        .arg(&key_path)
        .arg(&cert_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .context("spawn local mock HTTPS JMAP server")?;
    let mut jmap_stdout = BufReader::new(jmap_child.stdout.take().unwrap()).lines();
    let ready_line = tokio::time::timeout(Duration::from_secs(5), jmap_stdout.next_line())
        .await
        .context("timed out waiting for mock JMAP HTTPS server")??
        .context("mock JMAP server exited before READY")?;
    let port: u16 = ready_line
        .strip_prefix("READY ")
        .context("unexpected READY line from mock JMAP server")?
        .trim()
        .parse()?;
    let jmap_endpoint = format!("https://127.0.0.1:{port}/.well-known/jmap");

    let mut env = BTreeMap::new();
    env.insert("EMAIL_PROVIDER".to_owned(), "jmap".to_owned());
    env.insert("EMAIL_ACCOUNT_ID".to_owned(), "acct-5620".to_owned());
    env.insert("EMAIL_MAILBOX".to_owned(), "INBOX".to_owned());
    env.insert("EMAIL_JMAP_ENDPOINT".to_owned(), jmap_endpoint.clone());
    env.insert(
        "EMAIL_ACCESS_TOKEN".to_owned(),
        "fake-jmap-5620-token".to_owned(),
    );
    env.insert(
        "NODE_EXTRA_CA_CERTS".to_owned(),
        cert_path.display().to_string(),
    );

    let mut instances = BTreeMap::new();
    instances.insert(
        "email-5620".to_owned(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: Some("candidate email poll".to_owned()),
            transport: ConnectorTransportConfigFile::Stdio {
                program: launcher.display().to_string(),
                args: Vec::new(),
            },
            credential_profile: None,
            env,
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(10_000),
            request_timeout_ms: Some(10_000),
            close_timeout_ms: Some(3_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    let connectors = ConnectorConfigFile {
        instances,
        access: None,
        bindings: vec![ConnectorBindingConfigFile {
            agent_id: "default".to_owned(),
            connector_id: "email-5620".to_owned(),
            tools: Vec::new(),
            events: vec![McpEventBindingConfigFile {
                event_name: "email.message.received".to_owned(),
                allowed_delivery: vec!["poll".to_owned()],
                allowed_arguments: BTreeMap::new(),
            }],
        }],
    };
    let host = build_poll_host(tmp.path(), connectors).await?;

    let added = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "email.message.received".to_owned(),
                connector_id: Some("email-5620".to_owned()),
                arguments: serde_json::from_value(json!({
                    "provider": "jmap",
                    "mailbox": "INBOX",
                    "initialFetchLimit": 5,
                    "pollIntervalSecs": 1
                }))?,
                delivery: Some(McpDeliveryPreference::Poll),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(added.delivery_mode, "poll");

    poll_wait_for(
        "email-mcp@0.2.0 delivers real JMAP email event",
        Duration::from_secs(15),
        || {
            let host = host.clone();
            let bid = added.binding_id.clone();
            async move {
                let s = host.mcp_subscription_status("default", &bid).await?;
                if s.status == BindingStatus::Degraded {
                    anyhow::bail!("email-mcp subscription degraded: {:?}", s.last_error);
                }
                let ids = poll_read_event_ids(&host, "default").await?;
                Ok(s.status == BindingStatus::Active && !ids.is_empty())
            }
        },
    )
    .await?;
    let delivered = poll_read_event_ids(&host, "default").await?.len();
    assert!(delivered >= 1);

    let host_rpcs = read_poll_rpc_counts(&rpc_log);
    assert!(host_rpcs.get("events/poll").copied().unwrap_or(0) >= 1);
    assert_eq!(host_rpcs.get("events/resolve").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/collect").copied().unwrap_or(0), 0);
    assert_eq!(host_rpcs.get("events/stream").copied().unwrap_or(0), 0);

    let cert_str = cert_path.display().to_string();
    let probe_rpcs = probe_poll_plugin_removed_methods(
        &node_bin,
        &server_js,
        &[
            ("EMAIL_PROVIDER", "jmap"),
            ("EMAIL_ACCOUNT_ID", "acct-5620"),
            ("EMAIL_MAILBOX", "INBOX"),
            ("EMAIL_JMAP_ENDPOINT", &jmap_endpoint),
            ("EMAIL_ACCESS_TOKEN", "fake-jmap-5620-token"),
            ("NODE_EXTRA_CA_CERTS", &cert_str),
        ],
        "email.message.received",
    )
    .await?;
    eprintln!(
        "[5620-evidence:email-poll] host_rpcs={host_rpcs:?} test_probe_rpcs={probe_rpcs:?} delivered={delivered}"
    );

    host.shutdown_mcp_host().await;
    let _ = jmap_child.kill().await;
    Ok(())
}
