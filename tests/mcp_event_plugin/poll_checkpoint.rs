use super::*;
use anyhow::Context;
use holon::{host::RuntimeHost, provider::StubProvider};
use holon_inbox::{AgentStatus, BindingStatus};
use tokio::sync::{mpsc, oneshot};

pub(super) struct PollRequest {
    pub(super) params: Value,
    pub(super) reply: oneshot::Sender<Value>,
}

async fn next_poll(
    requests: &mut mpsc::UnboundedReceiver<PollRequest>,
    expected_cursor: Value,
) -> Result<PollRequest> {
    let request = tokio::time::timeout(Duration::from_secs(8), requests.recv())
        .await
        .context("waiting for next poll")?
        .context("fake plugin went away")?;
    assert_eq!(
        request.params.get("cursor"),
        Some(&expected_cursor),
        "cursor must be explicitly present, even when null"
    );
    Ok(request)
}

fn reply(request: PollRequest, page: Value) {
    assert!(
        request.reply.send(page).is_ok(),
        "poll stopped awaiting reply"
    );
}

async fn inbox_status(host: &RuntimeHost) -> Result<AgentStatus> {
    host.with_inbox(|store| store.agent_status("default")).await
}

fn empty_page() -> Value {
    json!({"events": [], "hasMore": false, "nextPollMs": 50})
}

fn page_without_checkpoint(mut page: Value, explicit_null: bool) -> Value {
    if explicit_null {
        page["cursor"] = Value::Null;
    }
    page
}

#[tokio::test]
async fn poll_pages_with_omitted_checkpoint() -> Result<()> {
    exercise_nullable_checkpoint(false).await
}

#[tokio::test]
async fn poll_pages_with_null_checkpoint() -> Result<()> {
    exercise_nullable_checkpoint(true).await
}

async fn exercise_nullable_checkpoint(explicit_null: bool) -> Result<()> {
    let (script, mut requests) = mpsc::unbounded_channel();
    let (mcp_base, mcp_server) = spawn_mock_mcp(MockMcpState {
        scripted_poll: Some(script),
        ..MockMcpState::default()
    })
    .await?;
    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    let connectors = &mut config.stored_config.connectors;
    connectors.instances.insert(
        "scripted".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp {
                url: format!("{mcp_base}/mcp"),
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(50),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(12_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    connectors.bindings.push(ConnectorBindingConfigFile {
        agent_id: "default".into(),
        connector_id: "scripted".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "github.pr.checks".into(),
            allowed_arguments: BTreeMap::from([("repo".into(), json!("holon-run/holon"))]),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec![],
    });
    let (host, base, server) = spawn_server_with_config(config.clone()).await?;
    let added = expect_json(
        Client::new()
            .post(format!(
                "{base}/api/control/agents/default/inbox/subscriptions"
            ))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "scripted",
                "event_name": "github.pr.checks",
                "arguments": { "repo": "holon-run/holon" },
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let id = added["binding_id"].as_str().context("missing binding id")?;

    // Holding the next response proves that the first empty page alone
    // changed health, without any entries or event wake progress.
    let mut request = next_poll(&mut requests, Value::Null).await?;
    for _ in 0..2 {
        reply(
            request,
            page_without_checkpoint(empty_page(), explicit_null),
        );
        request = next_poll(&mut requests, Value::Null).await?;
        let status = inbox_status(&host).await?;
        assert_eq!(status.bindings[0].status, BindingStatus::Active);
        assert_eq!(status.bindings[0].last_error, None);
        assert_eq!(status.head_position, 0);
        assert_eq!(status.eligible_wake_position, 0);
    }

    // A real decode failure in the client degrades this same binding.
    let mut invalid = empty_page();
    invalid["cursor"] = json!({"value": "synthetic-secret-marker"});
    let generation = inbox_status(&host).await?.bindings[0].generation;
    reply(request, invalid);
    request = next_poll(&mut requests, Value::Null).await?;
    let status = inbox_status(&host).await?;
    assert_eq!(status.bindings[0].status, BindingStatus::Degraded);
    assert_eq!(
        status.bindings[0].last_error.as_deref(),
        Some("events/poll.cursor: expected string or null, got object")
    );
    reply(
        request,
        page_without_checkpoint(empty_page(), explicit_null),
    );
    request = next_poll(&mut requests, Value::Null).await?;
    let status = inbox_status(&host).await?;
    assert_eq!(status.bindings[0].status, BindingStatus::Active);
    assert_eq!(status.bindings[0].generation, generation);
    assert_eq!(status.bindings[0].last_error, None);
    assert_eq!(status.eligible_wake_position, 0);

    let occurrence = page_without_checkpoint(
        json!({
            "events": [{
                "eventId": "checkpoint-event", "name": "github.pr.checks",
                "timestamp": "2026-12-03T12:05:00Z", "data": {"text": "synthetic event"}
            }],
            "hasMore": false, "nextPollMs": 50
        }),
        explicit_null,
    );
    for _ in 0..2 {
        reply(request, occurrence.clone());
        request = next_poll(&mut requests, Value::Null).await?;
        assert_eq!(inbox_status(&host).await?.head_position, 1);
    }

    reply(
        request,
        json!({
            "events": [], "cursor": "C1", "truncated": true,
            "hasMore": true, "nextPollMs": 60_000
        }),
    );
    request = next_poll(&mut requests, json!("C1")).await?;
    let mut keep = empty_page();
    keep["cursor"] = json!("");
    reply(request, keep);
    request = next_poll(&mut requests, json!("C1")).await?;

    // Abort the checkpoint UPDATE after event insertion, not before opening
    // the transaction. No event, wake progress, or clear may survive.
    let db = rusqlite::Connection::open(config.runtime_db_path().with_file_name("inbox.db"))?;
    db.execute_batch(
        "CREATE TRIGGER reject_test_clear BEFORE UPDATE OF remote_checkpoint ON inbox_bindings
         WHEN OLD.remote_checkpoint='C1' AND NEW.remote_checkpoint IS NULL
         BEGIN SELECT RAISE(ABORT, 'synthetic commit failure'); END;",
    )?;
    let mut clear = occurrence;
    clear["events"][0]["eventId"] = json!("retry-event");
    let wake_before = inbox_status(&host).await?.eligible_wake_position;
    reply(request, clear.clone());
    request = next_poll(&mut requests, json!("C1")).await?;
    let status = inbox_status(&host).await?;
    assert_eq!(status.head_position, 1);
    assert_eq!(status.eligible_wake_position, wake_before);
    assert_eq!(status.bindings[0].status, BindingStatus::Degraded);
    assert_eq!(
        host.mcp_subscription_status("default", id)
            .await?
            .remote_checkpoint
            .as_deref(),
        Some("C1")
    );
    db.execute_batch("DROP TRIGGER reject_test_clear;")?;
    drop(db);

    reply(request, clear);
    request = next_poll(&mut requests, Value::Null).await?;
    let status = inbox_status(&host).await?;
    assert_eq!(status.head_position, 2);
    assert!(status.bindings[0].gap_detected, "truncation remains sticky");
    assert_eq!(status.bindings[0].status, BindingStatus::Active);
    assert_eq!(status.bindings[0].last_error, None);
    assert_eq!(
        host.mcp_subscription_status("default", id)
            .await?
            .remote_checkpoint,
        None
    );

    // A second decode error forces the worker to reconnect and resume with
    // the committed null. Then replace the host and verify durable recovery.
    reply(request, json!({"events": [], "cursor": 7}));
    request = next_poll(&mut requests, Value::Null).await?;
    server.abort();
    host.shutdown().await?;
    drop(request);
    drop(host);
    let restarted = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    assert_eq!(
        restarted
            .mcp_subscription_status("default", id)
            .await?
            .connector_id,
        "scripted"
    );
    restarted.spawn_mcp_subscriptions();
    let first_after_restart = next_poll(&mut requests, Value::Null).await?;
    restarted.shutdown().await?;
    drop(first_after_restart);
    mcp_server.abort();
    Ok(())
}
