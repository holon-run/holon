use super::*;
use anyhow::Context;
use holon::{
    host::RuntimeHost,
    provider::{
        AgentProvider, ModelBlock, ModelToolCallKind, ProviderTurnRequest, ProviderTurnResponse,
        StubProvider,
    },
    types::{AgentStatus, MessageKind, WorkItemPlanStatus},
};
use tokio::sync::mpsc;

const PR_42_WAIT: &str = "waiting for PR #42 merge";
const PR_99_WAIT: &str = "waiting for PR #99 review";
const WAKE_REPORT: &str = "Subscription wake received.";
const RESUME_REPORT: &str = "Resumed the selected work item.";
const TIMEOUT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn mcp_subscription_wakes_work_item_after_wait_for_and_retires() -> Result<()> {
    subscription_wakes_waiting_work_items(&[PR_42_WAIT]).await
}

#[tokio::test]
async fn mcp_subscription_wake_projects_both_waiting_work_items_without_continue_active(
) -> Result<()> {
    subscription_wakes_waiting_work_items(&[PR_42_WAIT, PR_99_WAIT]).await
}

struct WaitingProvider {
    reasons: &'static [&'static str],
    calls: AtomicUsize,
    prompts: mpsc::UnboundedSender<String>,
}

#[async_trait::async_trait]
impl AgentProvider for WaitingProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let context = request
            .prompt_frame
            .context_blocks
            .iter()
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let _ = self.prompts.send(context);
        if let Some(reason) = self.reasons.get(call) {
            let mut response = StubProvider::new("").complete_turn(request).await?;
            response.blocks = vec![ModelBlock::ToolUse {
                id: format!("wait-for-subscription-{call}"),
                name: "WaitFor".into(),
                input: json!({"wake": "external", "delivery": "silent", "reason": reason}),
                kind: ModelToolCallKind::Function,
                provider_data: None,
            }];
            return Ok(response);
        }
        let text = if call == self.reasons.len() {
            WAKE_REPORT
        } else {
            RESUME_REPORT
        };
        StubProvider::new(text).complete_turn(request).await
    }
}

async fn subscription_wakes_waiting_work_items(reasons: &'static [&'static str]) -> Result<()> {
    let mcp = MockMcpState::default();
    let (mcp_base, mcp_server) = spawn_mock_mcp(mcp.clone()).await?;
    let mut config = TestConfigBuilder::new()
        .with_control_token(CONTROL_TOKEN)
        .build_retained();
    config.stored_config.connectors.instances.insert(
        "github-work".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp {
                url: format!("{mcp_base}/mcp"),
            },
            credential_profile: None,
            env: BTreeMap::new(),
            min_poll_interval_ms: Some(100),
            connect_timeout_ms: Some(5_000),
            request_timeout_ms: Some(5_000),
            close_timeout_ms: Some(2_000),
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    config
        .stored_config
        .connectors
        .bindings
        .push(ConnectorBindingConfigFile {
            agent_id: "default".into(),
            connector_id: "github-work".into(),
            events: vec![McpEventBindingConfigFile {
                event_name: "github.pr.checks".into(),
                allowed_arguments: BTreeMap::from([("repo".into(), json!("holon-run/holon"))]),
                allowed_delivery: vec!["poll".into()],
            }],
            tools: vec![],
        });

    let (prompts, mut received) = mpsc::unbounded_channel();
    let provider = Arc::new(WaitingProvider {
        reasons,
        calls: AtomicUsize::new(0),
        prompts,
    });
    std::fs::create_dir_all(&config.workspace_dir)?;
    support::init_git_repo(&config.workspace_dir)?;
    let host = RuntimeHost::new_with_provider(config, provider.clone())?;
    support::attach_default_workspace(&host).await?;
    host.mount_inbox().await?;
    host.spawn_inbox_wake_bridge();
    let runtime = host.default_runtime().await?;
    let (base, server) = support::spawn_server_for_host(host.clone()).await?;

    let mut waiting = Vec::new();
    for (index, &reason) in reasons.iter().enumerate() {
        let item = runtime
            .create_work_item(
                format!("MCP continuation fixture {index}"),
                Some(WorkItemPlanStatus::Ready),
                None,
                vec![],
            )
            .await?;
        next_prompt(&mut received, "work item should be admitted").await?;
        tokio::time::timeout(TIMEOUT, async {
            loop {
                let state = runtime.agent_state().await?;
                let active = runtime
                    .storage()
                    .active_wait_conditions_for_work_item("default", &item.id)?;
                if matches!(state.status, AgentStatus::AwakeIdle | AgentStatus::Asleep)
                    && state.current_run_id.is_none()
                    && active.iter().any(|wait| wait.waiting_for == reason)
                {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .with_context(|| format!("WaitFor should commit and yield {}: {reason}", item.id))??;
        waiting.push((item.id, reason));
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), reasons.len());
    for (id, reason) in &waiting {
        assert!(runtime
            .storage()
            .active_wait_conditions_for_work_item("default", id)?
            .iter()
            .any(|wait| wait.waiting_for == *reason));
    }

    // Install only after WaitFor settles, so the first poll cannot arrive early.
    mcp.poll_pages.lock().unwrap().push_back(json!({
        "events": [{
            "eventId": "terminal-42",
            "name": "github.pr.checks",
            "timestamp": "2026-12-03T12:01:00Z",
            "data": { "pr": 42, "merged": true },
            "_meta": { "io.holon.inbox": {
                "subject": "pr:42",
                "summary": "PR #42 merged",
                "wakeClass": "immediate",
                "lifecycle": { "terminal": true }
            } }
        }],
        "cursor": "terminal-checkpoint",
        "truncated": false,
        "hasMore": false
    }));
    let client = Client::new();
    let inbox = format!("{base}/api/control/agents/default/inbox");
    let subscription = expect_json(
        client
            .post(format!("{inbox}/subscriptions"))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({
                "connector_id": "github-work",
                "event_name": "github.pr.checks",
                "arguments": { "repo": "holon-run/holon" },
                "retire_on_terminal": true
            }))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let binding = subscription["binding_id"].as_str().context("binding ID")?;
    let context = next_prompt(
        &mut received,
        "terminal MCP event should drive a WakeHint turn",
    )
    .await?;
    tokio::time::timeout(TIMEOUT, async {
        loop {
            let id = binding.to_owned();
            let (status, binding) = host
                .with_inbox(move |store| {
                    Ok((
                        store.agent_status("default")?,
                        store.get_binding("default", &id)?,
                    ))
                })
                .await?;
            if status.discharged_position == 1
                && binding.is_some_and(|binding| {
                    binding.spec.status == holon_inbox::BindingStatus::Paused
                        && binding.remote_checkpoint.as_deref() == Some("terminal-checkpoint")
                })
                && runtime.agent_state().await?.current_run_id.is_none()
            {
                assert_eq!(status.unread_count, 1, "discharge must not acknowledge");
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("bridge discharge, wake turn settlement, and terminal retirement")??;
    assert!(runtime
        .storage()
        .read_recent_briefs(10)?
        .iter()
        .any(|brief| brief.text == WAKE_REPORT));

    assert!(
        tokio::time::timeout(Duration::from_millis(300), received.recv())
            .await
            .is_err(),
        "the unmatched wake must not ContinueActive either waiting work item"
    );
    let messages = runtime.storage().read_recent_messages(50)?;
    let ticks = messages
        .iter()
        .filter(|message| message.kind == MessageKind::SystemTick);
    let mut inbox_ticks = 0;
    for tick in ticks.filter_map(|message| message.metadata.as_ref()) {
        assert_ne!(tick["work_queue"]["reason"], "continue_active");
        if tick["wake_hint"]["source"] == "inbox_wake_bridge" {
            inbox_ticks += 1;
            assert!(tick["wake_hint"]["work_item_id"].is_null());
        }
    }
    assert_eq!(inbox_ticks, 1, "subscription wake must be agent-scoped");
    assert_eq!(mcp.poll_count.load(Ordering::SeqCst), 1);
    if waiting.len() == 2 {
        for (id, reason) in &waiting {
            assert!(
                context.contains(id.as_str()) && context.contains(*reason),
                "subscription wake prompt must project wait reason for {id}: {reason}"
            );
        }
    }

    let read = expect_json(
        client
            .get(format!("{inbox}/entries"))
            .bearer_auth(CONTROL_TOKEN)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    let entries = read["entries"].as_array().context("inbox entries")?;
    assert_eq!(entries.len(), 1);
    let entry = &entries[0]["latest"];
    assert_eq!(entry["external_event_id"], "terminal-42");
    assert_eq!(entry["subject"], "pr:42");
    assert_eq!(entry["provenance"]["terminal"], true);
    assert!(entry["acked_at"].is_null());

    // Use the same clearance as PickWorkItem after matching the read entry.
    let selected = &waiting[0].0;
    runtime
        .pick_work_item_with_reason_and_clear_blocker(
            selected.clone(),
            Some("PR #42 merged".into()),
            true,
        )
        .await?;
    let resumed = next_prompt(&mut received, "selected work item should resume").await?;
    assert!(resumed.contains(selected.as_str()));
    assert!(runtime
        .storage()
        .active_wait_conditions_for_work_item("default", selected)?
        .is_empty());
    if let Some((other, reason)) = waiting.get(1) {
        assert!(runtime
            .storage()
            .active_wait_conditions_for_work_item("default", other)?
            .iter()
            .any(|wait| wait.waiting_for == *reason));
    }
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if runtime
                .storage()
                .read_recent_briefs(10)?
                .iter()
                .any(|brief| {
                    brief.text == RESUME_REPORT
                        && brief.work_item_id.as_deref() == Some(selected.as_str())
                })
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("selected work item should publish its continuation report")??;
    let ack = expect_json(
        client
            .post(format!("{inbox}/ack"))
            .bearer_auth(CONTROL_TOKEN)
            .json(&json!({"through_position": 1}))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(ack["acked_count"], 1);

    host.shutdown().await?;
    server.abort();
    mcp_server.abort();
    Ok(())
}

async fn next_prompt(
    received: &mut mpsc::UnboundedReceiver<String>,
    expected: &str,
) -> Result<String> {
    tokio::time::timeout(TIMEOUT, received.recv())
        .await
        .context(expected.to_owned())?
        .context("provider prompt channel closed")
}
