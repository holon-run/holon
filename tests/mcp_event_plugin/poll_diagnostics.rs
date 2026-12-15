use super::*;
use anyhow::Context;
use holon_inbox::BindingStatus;
use std::{fs, path::Path};

#[tokio::test]
async fn stdio_mcp_poll_local_errors_have_no_rpc_code() -> Result<()> {
    assert_poll_diagnostics(&[
        (
            "connect-timeout",
            "MCP stdio connect: transport timed out",
            "unknown",
        ),
        (
            "decode",
            "MCP stdio events/poll: invalid protocol response",
            "unknown",
        ),
    ])
    .await
}

#[tokio::test]
async fn stdio_mcp_poll_unknown_errors_keep_only_the_rpc_code() -> Result<()> {
    let expected = "MCP stdio events/poll: JSON-RPC error -32000 (unknown cause)";
    assert_poll_diagnostics(&[
        ("unknown", expected, "unknown"),
        ("uncategorized", expected, "unknown"),
        ("invalid", expected, "unknown"),
    ])
    .await
}

#[tokio::test]
async fn stdio_mcp_poll_known_errors_keep_only_safe_diagnostics() -> Result<()> {
    assert_poll_diagnostics(&[
        (
            "conflict",
            "MCP stdio events/poll: JSON-RPC error -32000 (Telegram getUpdates HTTP 409 conflict)",
            "upstream_conflict",
        ),
        (
            "authentication",
            "MCP stdio events/poll: JSON-RPC error -32000 (Telegram getUpdates authentication failed)",
            "credentials_unavailable",
        ),
    ])
    .await
}

async fn assert_poll_diagnostics(cases: &[(&str, &str, &str)]) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let log_path = temp.path().join("trace.log");
    let log = fs::File::create(&log_path)?;
    // The test uses Tokio's current-thread runtime, so the server and worker
    // tasks inherit this per-thread subscriber without impacting other tests.
    let _trace = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || log.try_clone().expect("clone trace log"))
            .finish(),
    );
    let event_name = "telegram.bot.updates";
    let mut mcp_cfg = ConnectorConfigFile::default();
    for &(mode, _, _) in cases {
        configure_fixture(&mut mcp_cfg, temp.path(), mode);
    }

    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let home = config.home_dir.clone();
    config.stored_config.connectors = mcp_cfg;
    let (host, base, server) = spawn_server_with_config(config).await?;
    let client = Client::new();
    let subs_root = format!("{base}/api/control/agents/default/inbox/subscriptions");

    let mut summaries = Vec::new();
    for &(mode, expected, reason) in cases {
        let added = expect_json(
            client
                .post(&subs_root)
                .bearer_auth(CONTROL_TOKEN)
                .json(&json!({"connector_id": mode, "event_name": event_name, "delivery": "poll"}))
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        let id = added["binding_id"].as_str().expect("subscription ID");
        let persisted = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let id = id.to_owned();
                let binding = host
                    .with_inbox(move |store| store.get_binding("default", &id))
                    .await?
                    .expect("persisted binding");
                if let Some(summary) = binding.last_error {
                    return Ok::<_, anyhow::Error>(summary);
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await??;
        assert_safe(&persisted, "persisted summary");
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_holon"))
            .env_clear()
            .env("HOME", &home)
            .env("HOLON_HOME", &home)
            .env("HOLON_HTTP_ADDR", base.trim_start_matches("http://"))
            .env("HOLON_CONTROL_TOKEN", CONTROL_TOKEN)
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .current_dir(&home)
            .kill_on_drop(true)
            .args(["inbox", "sub", "--agent", "default", "status", id])
            .output()
            .await?;
        assert_safe(&String::from_utf8_lossy(&output.stdout), "status stdout");
        assert_safe(&String::from_utf8_lossy(&output.stderr), "status stderr");
        assert!(output.status.success(), "CLI status failed ({mode})");
        let body: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(body["subscription"]["status"], "degraded", "{mode}");
        let diagnosis = expect_json(
            client
                .get(format!("{subs_root}/{id}"))
                .query(&[("view", "diagnosis")])
                .bearer_auth(CONTROL_TOKEN)
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?;
        assert_safe(&diagnosis.to_string(), "diagnosis response");
        assert_eq!(
            diagnosis["subscription"]["diagnosis"]["reason_code"], reason,
            "diagnosis reason ({mode})"
        );
        summaries.push((mode, expected, persisted, body));
    }

    host.shutdown().await?;
    server.abort();
    let logs = fs::read_to_string(log_path)?;
    // The embedded literal executor does not log the spawn; the handshake
    // confirms the transport's own logs reached this subscriber.
    assert!(
        logs.lines()
            .any(|line| line.contains("Connected to") && line.contains("poll-diagnostics-fixture")),
        "no MCP handshake logs captured"
    );
    assert_safe(&logs, "trace logs");
    for (mode, expected, persisted, body) in summaries {
        assert_eq!(persisted, expected, "persisted summary ({mode})");
        assert_eq!(
            body["subscription"]["last_error"], expected,
            "CLI status ({mode})"
        );
    }
    Ok(())
}

fn configure_fixture(config: &mut ConnectorConfigFile, dir: &Path, mode: &str) {
    let plugin =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_event_plugin/poll_diagnostics.py");
    config.instances.insert(
        mode.into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::Stdio {
                program: "python3".into(),
                args: vec![
                    "-u".into(),
                    plugin.to_str().unwrap().into(),
                    mode.into(),
                    dir.join(format!("{mode}.connected"))
                        .to_str()
                        .unwrap()
                        .into(),
                ],
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(1_500),
            request_timeout_ms: Some(if mode == "scripted" { 12_000 } else { 2_000 }),
            close_timeout_ms: Some(500),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    config.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: mode.into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "telegram.bot.updates".into(),
            allowed_arguments: BTreeMap::new(),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: Vec::new(),
    });
}

#[tokio::test]
async fn stdio_mcp_poll_conflicts_keep_the_client_and_recover_without_a_duplicate_wake(
) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    configure_fixture(&mut config.stored_config.connectors, dir, "scripted");
    let (host, base, server) = spawn_server_with_config(config).await?;
    let added = expect_json(
        Client::new()
            .post(format!(
                "{base}/api/control/agents/default/inbox/subscriptions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "scripted", "event_name": "telegram.bot.updates", "delivery": "poll"
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let id = added["binding_id"].as_str().context("missing binding ID")?;
    let occurrence = json!({"result": {
        "events": [{
            "eventId": "fixture-update", "name": "telegram.bot.updates",
            "timestamp": "2026-12-03T12:05:00Z", "data": {"text": "synthetic event"}
        }],
        "cursor": "C1"
    }});
    let empty = |cursor: Value| json!({"result": {"events": [], "cursor": cursor}});
    let failure = |category: &str| {
        json!({"error": {
            "code": -32000, "message": "synthetic HTTP 409", "data": {"code": category}
        }})
    };
    let inbox = || host.with_inbox(|store| store.agent_status("default"));
    let process = wait_for_fixture_poll(dir, 0, Value::Null).await?;
    reply_to_fixture_poll(dir, 0, &occurrence)?;
    assert_eq!(wait_for_fixture_poll(dir, 1, json!("C1")).await?, process);
    let initial = inbox().await?;
    assert_eq!(initial.head_position, 1);
    assert!(initial.eligible_wake_position > 0);

    for index in 1..=2 {
        reply_to_fixture_poll(dir, index, &failure("GET_UPDATES_CONFLICT"))?;
        assert_eq!(
            wait_for_fixture_poll(dir, index + 1, json!("C1")).await?,
            process,
            "validated conflicts must not restart stdio"
        );
        let binding = host.mcp_subscription_status("default", id).await?;
        assert_eq!(binding.status, BindingStatus::Degraded);
        assert_eq!(
            binding.last_error.as_deref(),
            Some("MCP stdio events/poll: JSON-RPC error -32000 (Telegram getUpdates HTTP 409 conflict)")
        );
        assert_eq!(binding.remote_checkpoint.as_deref(), Some("C1"));
        let status = inbox().await?;
        assert_eq!(status.head_position, initial.head_position);
        assert_eq!(
            status.eligible_wake_position,
            initial.eligible_wake_position
        );
    }

    reply_to_fixture_poll(dir, 3, &empty(json!("")))?;
    assert_eq!(wait_for_fixture_poll(dir, 4, json!("C1")).await?, process);
    let recovered = host.mcp_subscription_status("default", id).await?;
    assert_eq!(recovered.status, BindingStatus::Active);
    assert_eq!(recovered.last_error, None);
    assert_eq!(recovered.remote_checkpoint.as_deref(), Some("C1"));

    reply_to_fixture_poll(dir, 4, &occurrence)?;
    assert_eq!(wait_for_fixture_poll(dir, 5, json!("C1")).await?, process);
    let replayed = inbox().await?;
    assert_eq!(replayed.head_position, initial.head_position);
    assert_eq!(
        replayed.eligible_wake_position,
        initial.eligible_wake_position
    );

    reply_to_fixture_poll(dir, 5, &failure("UNRECOGNIZED_FAILURE"))?;
    let reconnected = wait_for_fixture_poll(dir, 6, json!("C1")).await?;
    assert_ne!(
        reconnected, process,
        "unknown errors keep the old retry path"
    );
    assert_eq!(
        host.mcp_subscription_status("default", id)
            .await?
            .last_error
            .as_deref(),
        Some("MCP stdio events/poll: JSON-RPC error -32000 (unknown cause)")
    );
    reply_to_fixture_poll(dir, 6, &empty(Value::Null))?;
    assert_eq!(
        wait_for_fixture_poll(dir, 7, Value::Null).await?,
        reconnected
    );
    reply_to_fixture_poll(dir, 7, &json!("disconnect"))?;
    assert_ne!(
        wait_for_fixture_poll(dir, 8, Value::Null).await?,
        reconnected,
        "a real disconnect still reconnects"
    );
    let disconnected = host.mcp_subscription_status("default", id).await?;
    assert_eq!(disconnected.status, BindingStatus::Degraded);
    assert_eq!(disconnected.remote_checkpoint, None);

    host.shutdown().await?;
    server.abort();
    Ok(())
}

async fn wait_for_fixture_poll(dir: &Path, index: usize, cursor: Value) -> Result<String> {
    let path = dir.join("scripted.polls");
    let poll = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match fs::read_to_string(&path) {
                Ok(log) => {
                    if let Some(line) = log.split_terminator('\n').nth(index) {
                        if let Ok(poll) = serde_json::from_str::<Value>(line) {
                            return Ok::<_, anyhow::Error>(poll);
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .with_context(|| format!("waiting for scripted stdio poll {index}"))??;
    assert_eq!(poll.get("cursor"), Some(&cursor), "poll {index}");
    Ok(poll["process"]
        .as_str()
        .context("missing process ID")?
        .into())
}

fn reply_to_fixture_poll(dir: &Path, index: usize, response: &Value) -> Result<()> {
    let staged = dir.join("reply.tmp");
    fs::write(&staged, serde_json::to_vec(response)?)?;
    fs::rename(staged, dir.join(format!("scripted.reply-{index}")))?;
    Ok(())
}

fn assert_safe(output: &str, surface: &str) {
    for forbidden in [
        "SYNTHETIC_5028_",
        "https://example.invalid/poll?",
        "Authorization: Bearer",
    ] {
        assert!(
            !output.contains(forbidden),
            "{surface} exposed untrusted text"
        );
    }
}
