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
