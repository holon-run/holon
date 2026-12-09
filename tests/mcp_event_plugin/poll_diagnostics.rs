use super::*;
use std::{fs, path::Path};

#[tokio::test]
async fn stdio_mcp_poll_local_errors_have_no_rpc_code() -> Result<()> {
    assert_poll_diagnostics(&[
        ("connect-timeout", "MCP stdio connect: transport timed out"),
        ("decode", "MCP stdio events/poll: invalid protocol response"),
    ])
    .await
}

#[tokio::test]
async fn stdio_mcp_poll_unknown_errors_keep_only_the_rpc_code() -> Result<()> {
    let expected = "MCP stdio events/poll: JSON-RPC error -32000 (unknown cause)";
    assert_poll_diagnostics(&[("unknown", expected), ("uncategorized", expected)]).await
}

#[tokio::test]
async fn stdio_mcp_poll_known_errors_keep_only_safe_diagnostics() -> Result<()> {
    assert_poll_diagnostics(&[
        (
            "conflict",
            "MCP stdio events/poll: JSON-RPC error -32000 (Telegram getUpdates HTTP 409 conflict)",
        ),
        (
            "authentication",
            "MCP stdio events/poll: JSON-RPC error -32000 (Telegram getUpdates authentication failed)",
        ),
    ])
    .await
}

async fn assert_poll_diagnostics(cases: &[(&str, &str)]) -> Result<()> {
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
    let plugin =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_event_plugin/poll_diagnostics.py");
    let event_name = "telegram.bot.updates";
    let mut mcp_cfg = ConnectorConfigFile::default();
    for &(mode, _) in cases {
        let connected_flag = temp.path().join(format!("{mode}.connected"));
        mcp_cfg.instances.insert(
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
                        connected_flag.to_str().unwrap().into(),
                    ],
                },
                credential_profile: None,
                env: BTreeMap::new(),
                min_poll_interval_ms: Some(100),
                connect_timeout_ms: Some(1_500),
                request_timeout_ms: Some(2_000),
                close_timeout_ms: Some(500),
                idle_ttl_secs: None,
                session_scope: None,
                exclusive_keys: Vec::new(),
            },
        );
        mcp_cfg.bindings.push(ConnectorBindingConfigFile {
            agent_id: "default".into(),
            connector_id: mode.into(),
            events: vec![McpEventBindingConfigFile {
                event_name: event_name.into(),
                allowed_arguments: BTreeMap::new(),
                allowed_delivery: vec!["poll".into()],
            }],
            tools: Vec::new(),
        });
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
    for &(mode, expected) in cases {
        let added = expect_json(
            client
                .post(&subs_root)
                .bearer_auth(CONTROL_TOKEN)
                .json(
                    &json!({"installation_id": mode, "event_name": event_name, "delivery": "poll"}),
                )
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
