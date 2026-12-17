use super::*;
use chrono::Utc;
use holon_inbox::{
    BindingKind, BindingScope, BindingSpec, BindingStatus, McpSubscriptionFailureKind as Failure,
    NotifyPolicy,
};

#[tokio::test]
async fn subscription_diagnosis_is_scoped_redacted_and_read_only() -> Result<()> {
    let upstream = MockMcpState::default();
    let (mock_base, mock_server) = spawn_mock_mcp(upstream.clone()).await?;
    let fixture = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build();
    let mut config = fixture.config().clone();
    config.stored_config.connectors.instances.insert(
        "known".into(),
        serde_json::from_value(json!({
            "transport": "streamable_http",
            "url": format!("{mock_base}/mcp"),
        }))?,
    );
    let db_path = config.runtime_db_path().with_file_name("inbox.db");
    let (host, base, server) = spawn_server_with_config(config).await?;
    let now = Utc::now();
    host.with_inbox(move |store| {
        for (id, connector, evidence) in [
            ("bad", "known", None),
            ("healthy", "known", None),
            ("missing", "absent", None),
            (
                "credentials",
                "known",
                Some(Failure::CredentialsUnavailable),
            ),
            ("network", "known", Some(Failure::TemporaryNetworkFailure)),
            ("conflict", "known", Some(Failure::UpstreamConflict)),
            ("unknown", "known", None),
        ] {
            store.upsert_binding(
                &BindingSpec {
                    binding_id: id.into(),
                    owner_agent_id: "default".into(),
                    kind: BindingKind::McpSubscription,
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    status: BindingStatus::Active,
                    config: json!({
                        "connector_id": connector,
                        "event_name": "github.pr.checks",
                        "delivery_mode": "poll",
                        "arguments": {"opaque": "synthetic-argument-secret"}
                    }),
                },
                now,
            )?;
            if id != "healthy" {
                store.set_mcp_subscription_failure(
                    BindingScope {
                        owner_agent_id: "default",
                        binding_id: id,
                        generation: 1,
                    },
                    "HTTP 409 synthetic-raw-error-secret",
                    evidence,
                    now,
                )?;
            }
        }
        Ok(())
    })
    .await?;
    let db = rusqlite::Connection::open(db_path)?;
    db.execute(
        "UPDATE inbox_bindings SET config_json='invalid synthetic-config-secret' WHERE binding_id='bad'",
        [],
    )?;
    db.execute(
        "UPDATE inbox_bindings SET remote_checkpoint='synthetic-checkpoint-secret' WHERE binding_id='network'",
        [],
    )?;
    let version = || db.pragma_query_value(None, "data_version", |row| row.get::<_, u64>(0));
    let before = version()?;
    let root = format!("{base}/api/control/agents/default/inbox/subscriptions");
    let client = Client::new();
    let query = |path: String| {
        let client = &client;
        async move {
            expect_json(
                client
                    .get(path)
                    .query(&[("view", "diagnosis")])
                    .bearer_auth(CONTROL_TOKEN)
                    .send()
                    .await?,
                StatusCode::OK,
            )
            .await
        }
    };
    let list = query(root.clone()).await?;
    assert_eq!(list, query(root.clone()).await?);
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 7);
    for (id, reason, recovery) in [
        ("bad", "invalid_configuration", "not_possible"),
        ("healthy", "healthy", "not_needed"),
        ("missing", "missing_reference", "not_possible"),
        ("credentials", "credentials_unavailable", "possible"),
        ("network", "temporary_network_failure", "possible"),
        ("conflict", "upstream_conflict", "unknown"),
        ("unknown", "unknown", "unknown"),
    ] {
        let detail = query(format!("{root}/{id}")).await?;
        let item = items.iter().find(|item| item["binding_id"] == id).unwrap();
        assert_eq!(detail["subscription"], *item);
        assert_eq!(item["generation"], 1);
        assert_eq!(item["diagnosis"]["reason_code"], reason, "{id}");
        assert_eq!(item["diagnosis"]["automatic_recovery"], recovery, "{id}");
        assert!(item["diagnosis"]["next_step"].is_string());
        assert_eq!(item["has_checkpoint"], id == "network");
        if matches!(id, "bad" | "missing" | "conflict") {
            let guidance = item["diagnosis"]["rebuild_guidance"].as_str().unwrap();
            for expected in ["checkpoint", "replay or miss", "generation", "unknown"] {
                assert!(guidance.contains(expected));
            }
        }
    }
    let json = list.to_string();
    for redacted in [
        "argument-secret",
        "config-secret",
        "raw-error-secret",
        "checkpoint-secret",
        "remote_checkpoint",
        "last_error",
        "\"arguments\":",
    ] {
        assert!(!json.contains(redacted));
    }
    assert_eq!(version()?, before, "diagnosis must not write to the ledger");
    assert_eq!(upstream.poll_count.load(Ordering::SeqCst), 0);
    assert_eq!(upstream.upstream_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        client
            .get(format!("{root}?view=diagnosis"))
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    expect_json(
        client
            .get(format!(
                "{base}/api/control/agents/other/inbox/subscriptions/healthy"
            ))
            .query(&[("view", "diagnosis")])
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::NOT_FOUND,
    )
    .await?;

    host.with_inbox(move |store| {
        store.set_binding_status(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "network",
                generation: 1,
            },
            BindingStatus::Active,
            Utc::now(),
        )
    })
    .await?;
    let recovered = query(format!("{root}/network")).await?;
    assert_eq!(recovered["subscription"]["has_checkpoint"], true);
    assert_eq!(
        recovered["subscription"]["diagnosis"]["reason_code"],
        "healthy"
    );
    server.abort();
    mock_server.abort();
    Ok(())
}

#[tokio::test]
async fn subscription_stop_reasons_and_doctor_cli_api_contract() -> Result<()> {
    use holon_inbox::BindingStopReason;

    let upstream = MockMcpState::default();
    let (mock_base, mock_server) = spawn_mock_mcp(upstream).await?;
    let mut config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let home = config.home_dir.clone();
    let db_path = config.runtime_db_path().with_file_name("inbox.db");
    config.stored_config.connectors.instances.insert(
        "known".into(),
        serde_json::from_value(json!({
            "transport": "streamable_http",
            "url": format!("{mock_base}/mcp"),
        }))?,
    );
    let (host, base, server) = spawn_server_with_config(config).await?;
    let now = Utc::now();

    host.with_inbox(move |store| {
        let make_binding = |store: &mut holon_inbox::InboxStore, id: &str, connector: &str| {
            store.upsert_binding(
                &BindingSpec {
                    binding_id: id.into(),
                    owner_agent_id: "default".into(),
                    kind: BindingKind::McpSubscription,
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    status: BindingStatus::Active,
                    config: json!({
                        "connector_id": connector,
                        "event_name": "github.pr.activity",
                        "delivery_mode": "poll",
                        "arguments": {"repo": "holon-run/holon", "number": 5491}
                    }),
                },
                now,
            )
        };

        // 1. Normal terminal retirement (connector later removed -> still retired_on_terminal, NOT missing_reference)
        make_binding(store, "retired-terminal-removed-conn", "removed-conn")?;
        store.ingest_poll_page(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "retired-terminal-removed-conn",
                generation: 1,
            },
            &[],
            Some("c-gap"),
            true,
            now,
        )?;
        store.retire_mcp_subscription_binding(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "retired-terminal-removed-conn",
                generation: 1,
            },
            Some(BindingStopReason::RetiredOnTerminal),
            None,
            now,
        )?;

        // 2. TTL expiry (connector later removed -> still expired, NOT missing_reference)
        make_binding(store, "expired-removed-conn", "removed-conn")?;
        store.retire_mcp_subscription_binding(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "expired-removed-conn",
                generation: 1,
            },
            Some(BindingStopReason::Expired),
            None,
            now,
        )?;

        // 3. Authorization revoked (visible alert, prompts checking installation and grant)
        make_binding(store, "auth-revoked-known", "known")?;
        store.retire_mcp_subscription_binding(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "auth-revoked-known",
                generation: 1,
            },
            Some(BindingStopReason::AuthorizationRevoked),
            Some("revoked: grant removed or installation unavailable"),
            now,
        )?;

        make_binding(store, "auth-revoked-removed-conn", "removed-conn")?;
        store.retire_mcp_subscription_binding(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "auth-revoked-removed-conn",
                generation: 1,
            },
            Some(BindingStopReason::AuthorizationRevoked),
            Some("revoked: grant removed or installation unavailable"),
            now,
        )?;

        // 4. Explicit sub remove (revoked + stop_reason=revoked, connector later removed)
        make_binding(store, "explicit-revoked-removed-conn", "removed-conn")?;
        store.bump_or_revoke_binding_generation(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "explicit-revoked-removed-conn",
                generation: 1,
            },
            BindingStatus::Revoked,
            now,
        )?;

        // 5. Unknown pause (connector exists, no stop_reason) -> stays unknown + not_possible
        make_binding(store, "unknown-paused", "known")?;
        store.set_binding_status(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "unknown-paused",
                generation: 1,
            },
            BindingStatus::Paused,
            now,
        )?;

        // 6. Real runtime fault control (degraded + stop_reason=None + failure_kind)
        make_binding(store, "real-fault", "known")?;
        store.set_mcp_subscription_failure(
            BindingScope {
                owner_agent_id: "default",
                binding_id: "real-fault",
                generation: 1,
            },
            "HTTP 503 upstream failure",
            Some(Failure::TemporaryNetworkFailure),
            now,
        )?;

        Ok(())
    })
    .await?;

    // Also simulate a legacy pre-v8 revoked row (status='revoked', stop_reason=NULL, connector removed)
    let db = rusqlite::Connection::open(db_path)?;
    db.execute(
        "INSERT INTO inbox_bindings
            (binding_id, owner_agent_id, kind, generation, status, stop_reason, config_json,
             created_at, updated_at)
         VALUES ('legacy-revoked-removed-conn', 'default', 'mcp_subscription', 2, 'revoked', NULL,
                 ?1, '2026-12-16T00:00:00Z', '2026-12-16T00:00:00Z')",
        [r#"{"connector_id":"removed-conn","event_name":"github.pr.activity","delivery_mode":"poll"}"#],
    )?;
    drop(db);

    let run_cli = |args: &[&str]| {
        let home = home.clone();
        let addr = base.trim_start_matches("http://").to_string();
        let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        async move {
            let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_holon"))
                .env_clear()
                .env("HOME", &home)
                .env("HOLON_HOME", &home)
                .env("HOLON_HTTP_ADDR", addr)
                .env("HOLON_CONTROL_TOKEN", CONTROL_TOKEN)
                .env("HOLON_MODEL", "openai/gpt-5.4")
                .current_dir(&home)
                .kill_on_drop(true)
                .args(&args)
                .output()
                .await?;
            assert!(
                output.status.success(),
                "CLI {:?} failed: stderr={}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
            Ok::<_, anyhow::Error>(String::from_utf8(output.stdout)?)
        }
    };

    // 1. CLI `holon inbox status`
    let inbox_status: Value =
        serde_json::from_str(&run_cli(&["inbox", "status", "--agent", "default"]).await?)?;
    let status_bindings = inbox_status["bindings"].as_array().unwrap();
    let status_of = |id: &str| {
        status_bindings
            .iter()
            .find(|b| b["binding_id"] == id)
            .unwrap_or_else(|| panic!("missing {id} in inbox status: {inbox_status}"))
    };

    // 2. CLI `holon inbox sub list`
    let sub_list: Value =
        serde_json::from_str(&run_cli(&["inbox", "sub", "--agent", "default", "list"]).await?)?;
    let list_items = sub_list["items"].as_array().unwrap();
    let list_of = |id: &str| {
        list_items
            .iter()
            .find(|b| b["binding_id"] == id)
            .unwrap_or_else(|| panic!("missing {id} in sub list: {sub_list}"))
    };

    // 3. CLI `holon inbox sub doctor --json` and HTTP `?view=diagnosis`
    let doctor_json: Value = serde_json::from_str(
        &run_cli(&["inbox", "sub", "--agent", "default", "doctor", "--json"]).await?,
    )?;
    let doctor_items = doctor_json["items"].as_array().unwrap();
    let doctor_of = |id: &str| {
        doctor_items
            .iter()
            .find(|b| b["binding_id"] == id)
            .unwrap_or_else(|| panic!("missing {id} in doctor: {doctor_json}"))
    };

    let http_doctor = expect_json(
        Client::new()
            .get(format!(
                "{base}/api/control/agents/default/inbox/subscriptions?view=diagnosis"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(http_doctor, doctor_json);

    let contract_cases = [
        (
            "retired-terminal-removed-conn",
            "paused",
            Some("retired_on_terminal"),
            None,
            "retired_on_terminal",
            "not_needed",
            false,
            true,
        ),
        (
            "expired-removed-conn",
            "paused",
            Some("expired"),
            None,
            "expired",
            "not_needed",
            false,
            false,
        ),
        (
            "auth-revoked-known",
            "paused",
            Some("authorization_revoked"),
            Some("revoked: grant removed or installation unavailable"),
            "authorization_revoked",
            "not_possible",
            true,
            false,
        ),
        (
            "auth-revoked-removed-conn",
            "paused",
            Some("authorization_revoked"),
            Some("revoked: grant removed or installation unavailable"),
            "authorization_revoked",
            "not_possible",
            true,
            false,
        ),
        (
            "explicit-revoked-removed-conn",
            "revoked",
            Some("revoked"),
            None,
            "revoked",
            "not_needed",
            false,
            false,
        ),
        (
            "legacy-revoked-removed-conn",
            "revoked",
            None,
            None,
            "revoked",
            "not_needed",
            false,
            false,
        ),
        (
            "unknown-paused",
            "paused",
            None,
            None,
            "unknown",
            "not_possible",
            true,
            false,
        ),
        (
            "real-fault",
            "degraded",
            None,
            Some("HTTP 503 upstream failure"),
            "temporary_network_failure",
            "possible",
            false,
            false,
        ),
    ];

    for (
        id,
        expected_status,
        expected_stop_reason,
        expected_last_error,
        expected_doctor_reason,
        expected_recovery,
        expect_rebuild_guidance,
        expected_gap,
    ) in contract_cases
    {
        let st = status_of(id);
        let li = list_of(id);
        let dr = doctor_of(id);

        assert_eq!(st["status"], expected_status, "inbox status {id}");
        assert_eq!(li["status"], expected_status, "sub list {id}");
        assert_eq!(dr["status"], expected_status, "doctor {id}");

        assert_eq!(
            st["stop_reason"].as_str(),
            expected_stop_reason,
            "inbox status stop_reason {id}"
        );
        assert_eq!(
            li["stop_reason"].as_str(),
            expected_stop_reason,
            "sub list stop_reason {id}"
        );
        assert_eq!(
            dr["stop_reason"].as_str(),
            expected_stop_reason,
            "doctor stop_reason {id}"
        );

        assert_eq!(
            st["last_error"].as_str(),
            expected_last_error,
            "inbox status last_error {id}"
        );
        assert_eq!(
            li["last_error"].as_str(),
            expected_last_error,
            "sub list last_error {id}"
        );

        assert_eq!(dr["gap_detected"], expected_gap, "doctor gap_detected {id}");
        assert_eq!(
            dr["diagnosis"]["reason_code"], expected_doctor_reason,
            "doctor reason_code {id}"
        );
        assert_eq!(
            dr["diagnosis"]["automatic_recovery"], expected_recovery,
            "doctor automatic_recovery {id}"
        );
        assert_eq!(
            dr["diagnosis"].get("rebuild_guidance").is_some(),
            expect_rebuild_guidance,
            "doctor rebuild_guidance presence {id}"
        );
    }

    // 4. Human-readable `holon inbox sub doctor` output check
    let doctor_human = run_cli(&["inbox", "sub", "--agent", "default", "doctor"]).await?;
    assert!(doctor_human.contains("retired-terminal-removed-conn  paused (retired_on_terminal)"));
    assert!(doctor_human.contains("reason: retired_on_terminal  automatic_recovery: not_needed"));
    assert!(doctor_human.contains("reason: expired  automatic_recovery: not_needed"));
    assert!(
        doctor_human.contains("reason: authorization_revoked  automatic_recovery: not_possible")
    );
    assert!(doctor_human.contains("reason: revoked  automatic_recovery: not_needed"));

    host.shutdown().await?;
    server.abort();
    mock_server.abort();
    Ok(())
}
