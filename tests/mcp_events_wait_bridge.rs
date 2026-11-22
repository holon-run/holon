//! Opt-in prototype: real MCP stdio -> durable inbox -> existing external wait.
//! The trusted test driver is NOT a production event ingress or atomic adapter.
#[allow(dead_code)]
#[path = "../examples/mcp-tasks-mvp/src/event_host.rs"]
mod event_host;
mod support;

use std::{
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use event_host::{Inbox, Page, Subscription};
use holon::{
    host::RuntimeHost,
    ingress::WakeHint,
    provider::{
        AgentProvider, ModelBlock, ModelToolCallKind, ProviderTurnRequest, ProviderTurnResponse,
    },
    types::{CallbackDeliveryMode, MessageBody, WaitConditionStatus},
};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    sync::{Mutex, Notify},
    time::timeout,
};

use support::{attach_default_workspace, eventually_for, TestConfigBuilder};
const BUDGET: Duration = Duration::from_secs(30);

/// Small independent wire client: exercises the public JSON contract, not Rust types.
struct Mcp {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    sequence: u64,
}

impl Mcp {
    async fn open(db: &Path, fixture: &Path) -> Result<Self> {
        let directory = std::env::var_os("HOLON_MCP_TASKS_MVP_BIN_DIR")
            .context("run make mcp-events-wait-mvp to build the fixture")?;
        let binary = Path::new(&directory).join("holon-mcp-events");
        ensure!(binary.is_file(), "missing compiled event fixture");
        let mut child = tokio::process::Command::new(binary)
            .args([db, fixture])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().context("stdin")?;
        let output = BufReader::new(child.stdout.take().context("stdout")?);
        let mut session = Self {
            child,
            input,
            output,
            sequence: 0,
        };
        session
            .rpc(
                "initialize",
                json!({
                    "protocolVersion":"2025-11-25",
                    "capabilities":{}, "clientInfo":{"name":"holon-event-wire-test","version":"0.1"}
                }),
            )
            .await?;
        session
            .input
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await?;
        session.input.flush().await?;
        Ok(session)
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.sequence += 1;
        let id = self.sequence;
        timeout(BUDGET, async {
            let mut message = serde_json::to_vec(
                &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            )?;
            message.push(b'\n');
            self.input.write_all(&message).await?;
            self.input.flush().await?;
            loop {
                let mut line = String::new();
                ensure!(self.output.read_line(&mut line).await? > 0, "MCP EOF");
                ensure!(line.len() < 1024 * 1024, "oversized test response");
                let response: Value = serde_json::from_str(&line)?;
                if response["id"] == id {
                    ensure!(response.get("error").is_none(), "MCP error: {response}");
                    return Ok::<_, anyhow::Error>(response["result"].clone());
                }
            }
        })
        .await
        .context("MCP RPC timeout")?
    }

    async fn tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let result = self
            .rpc("tools/call", json!({"name":name,"arguments":arguments}))
            .await?;
        ensure!(result["isError"] != true, "tool failed: {result}");
        result
            .get("structuredContent")
            .cloned()
            .context("missing structuredContent")
    }

    async fn close(mut self) -> Result<()> {
        self.child.start_kill()?;
        timeout(BUDGET, self.child.wait()).await??;
        Ok(())
    }
}

struct WaitProvider {
    calls: AtomicUsize,
    start: Notify,
    handle: String,
    owner: Mutex<Option<String>>,
    received: Mutex<String>,
}

#[async_trait]
impl AgentProvider for WaitProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let blocks = match call {
            1 => {
                self.start.notified().await;
                vec![ModelBlock::ToolUse {
                    id: "event-wait".into(),
                    name: "WaitFor".into(),
                    input: json!({"wake":"external","resource":self.handle,"delivery":"silent",
                        "reason":"wait for the host-owned event subscription"}),
                    kind: ModelToolCallKind::Function,
                    provider_data: None,
                }]
            }
            2 => {
                *self.received.lock().await = format!("{:?}", request.conversation);
                vec![ModelBlock::ToolUse {
                    id: "complete-event-wait".into(),
                    name: "CompleteWorkItem".into(),
                    input: json!({"work_item_id":self.owner.lock().await.clone().context("owner")?}),
                    kind: ModelToolCallKind::Function,
                    provider_data: None,
                }]
            }
            3 => vec![ModelBlock::Text {
                text: "Event received by original waiting work item.".into(),
            }],
            _ => anyhow::bail!("unexpected model round {call}"),
        };
        Ok(ProviderTurnResponse {
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 5,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
            material: Default::default(),
        })
    }
}

#[derive(Clone, Copy)]
enum Case {
    Early,
    Failure,
    Cancel,
}

async fn exercise(case: Case) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("events.json");
    std::fs::write(&fixture, b"[]")?;
    let mut mcp = Mcp::open(&dir.path().join("plugin.sqlite"), &fixture).await?;
    let descriptor = mcp.tool("holon.events.describe", json!({})).await?;
    let sub: Subscription = serde_json::from_value(
        mcp.tool(
            "holon.events.ensure",
            json!({
                "request_key":"observe-42", "source_id":"fake-ci","subject":"run/42/attempt/1"
            }),
        )
        .await?,
    )?;
    let mut inbox = Inbox::open(&dir.path().join("host.sqlite"), "default", "local-fixture")?;
    let handle = inbox.attach(&descriptor, &sub)?;
    let conclusion = if matches!(case, Case::Failure) {
        "failure"
    } else {
        "success"
    };
    let event = json!({
        "event_id":"event-42","source_id":"fake-ci","event_type":"ci.completed",
        "subject":sub.subject,"occurred_at":"2026-11-08T00:00:00Z","data":{"conclusion":conclusion}
    });
    if matches!(case, Case::Early) {
        std::fs::write(&fixture, serde_json::to_vec(&json!([event]))?)?;
        let page: Page = serde_json::from_value(mcp.tool("holon.events.read", json!({
            "subscription_id":sub.subscription_id,"generation":sub.generation,"after":0,"limit":100
        })).await?)?;
        inbox.accept(&handle, &page)?;
    }
    let provider = Arc::new(WaitProvider {
        calls: AtomicUsize::new(0),
        start: Notify::new(),
        handle: handle.clone(),
        owner: Mutex::new(None),
        received: Mutex::new(String::new()),
    });
    let config = TestConfigBuilder::new().build();
    let host = RuntimeHost::new_with_provider(config.config().clone(), provider.clone())?;
    let outcome =
        async {
            attach_default_workspace(&host).await?;
            let runtime = host.default_runtime().await?;
            let ingress = runtime
                .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
                .await?;
            let work = runtime
                .create_work_item("Wait for plugin event".into(), None, None, Vec::new())
                .await?;
            *provider.owner.lock().await = Some(work.id.clone());
            runtime.pick_work_item(work.id.clone()).await?;
            provider.start.notify_one();
            eventually_for(BUDGET, || {
                Ok(runtime
                    .storage()
                    .latest_wait_conditions_for_agent("default")?
                    .iter()
                    .any(|wait| {
                        wait.work_item_id.as_deref() == Some(&work.id)
                            && wait.status == WaitConditionStatus::Active
                    }))
            })
            .await?;
            let wait = runtime
                .storage()
                .latest_wait_conditions_for_agent("default")?
                .into_iter()
                .find(|wait| {
                    wait.work_item_id.as_deref() == Some(&work.id)
                        && wait.status == WaitConditionStatus::Active
                })
                .context("durable wait")?;
            inbox.bind(&handle, &wait.id, "ci.completed", 0)?;
            ensure!(
                provider.calls.load(Ordering::SeqCst) == 1,
                "model polled during wait"
            );
            if matches!(case, Case::Cancel) {
                inbox.settle(&handle, &wait.id, true)?;
                runtime
                    .complete_work_item(work.id.clone(), Vec::new())
                    .await?;
            }
            if !matches!(case, Case::Early) {
                // Include an unrelated subject: the plugin must not deliver it here.
                let mut other = event.clone();
                other["event_id"] = json!("event-43");
                other["subject"] = json!("run/43/attempt/1");
                let pending = dir.path().join("events.pending");
                std::fs::write(&pending, serde_json::to_vec(&json!([other, event]))?)?;
                std::fs::rename(pending, &fixture)?;
            }
            let page: Page = serde_json::from_value(mcp.tool("holon.events.read", json!({
            "subscription_id":sub.subscription_id,"generation":sub.generation,"after":0,"limit":100
        })).await?)?;
            ensure!(page.events.len() == 1, "wrong subject reached subscription");
            let through = inbox.accept(&handle, &page)?;
            mcp.tool("holon.events.ack", json!({
            "subscription_id":sub.subscription_id,"generation":sub.generation,"through":through
        })).await?;
            if let Some(event) = inbox.ready(&handle, &wait.id)? {
                // Trusted test-only mapping, made AFTER inbox validation. No plugin
                // input can name an agent, trigger or wait. This check+submit is NOT
                // one runtime transaction; production integration remains in the RFC.
                ensure!(runtime
                    .storage()
                    .latest_wait_conditions_for_agent("default")?
                    .iter()
                    .any(|current| current.id == wait.id
                        && current.status == WaitConditionStatus::Active));
                runtime
                    .submit_wake_hint(WakeHint {
                        agent_id: "default".into(),
                        reason: "host accepted a matching plugin event".into(),
                        description: None,
                        source: Some("local-event-fixture".into()),
                        scope: None,
                        external_trigger_id: Some(ingress.external_trigger_id),
                        resource: Some(handle.clone()),
                        body: Some(MessageBody::Json {
                            value: serde_json::to_value(event)?,
                        }),
                        content_type: Some("application/json".into()),
                        correlation_id: Some(wait.id.clone()),
                        causation_id: None,
                    })
                    .await?;
                eventually_for(BUDGET, || {
                    Ok(runtime
                        .storage()
                        .read_recent_turns(20)?
                        .iter()
                        .any(|turn| turn.completed_work_item_ids.contains(&work.id)))
                })
                .await?;
                let settled = runtime
                    .storage()
                    .latest_wait_conditions_for_agent("default")?
                    .into_iter()
                    .find(|current| current.id == wait.id)
                    .context("settled wait")?;
                ensure!(
                    settled.status != WaitConditionStatus::Active
                        && settled.trigger_message_id.is_some()
                );
                let message = runtime
                    .storage()
                    .read_recent_messages(30)?
                    .into_iter()
                    .find(|message| Some(&message.id) == settled.trigger_message_id.as_ref())
                    .context("wake message")?;
                ensure!(message.work_item_id.as_deref() == Some(work.id.as_str()));
                let received = provider.received.lock().await;
                ensure!(
                    received.contains("event-42") && received.contains(conclusion),
                    "event missing from resumed context"
                );
                inbox.settle(&handle, &wait.id, false)?;
                ensure!(provider.calls.load(Ordering::SeqCst) == 3);
            } else {
                ensure!(matches!(case, Case::Cancel), "lost event");
                ensure!(provider.calls.load(Ordering::SeqCst) == 1);
            }
            // Replayed deliveries cannot create another wake, including after cancel.
            inbox.accept(&handle, &page)?;
            ensure!(inbox.ready(&handle, &wait.id)?.is_none());
            Ok::<_, anyhow::Error>(())
        }
        .await;
    let shutdown = host.shutdown().await;
    let closed = mcp.close().await;
    outcome?;
    shutdown?;
    closed
}

fn run(case: Case) -> Result<()> {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(exercise(case))
        })?
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[test]
#[ignore = "build stdio fixture with make mcp-events-wait-mvp"]
fn event_before_wait_resumes_original_owner_without_mcp_task() -> Result<()> {
    run(Case::Early)
}

#[test]
#[ignore = "build stdio fixture with make mcp-events-wait-mvp"]
fn failure_event_after_wait_preserves_payload_and_owner() -> Result<()> {
    run(Case::Failure)
}

#[test]
#[ignore = "build stdio fixture with make mcp-events-wait-mvp"]
fn cancelled_binding_ignores_late_event_and_duplicate() -> Result<()> {
    run(Case::Cancel)
}

#[test]
fn standard_poll_event_received_before_wait_resumes_original_work_item() -> Result<()> {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(standard_poll_wait())
        })?
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

async fn standard_poll_wait() -> Result<()> {
    use holon::event_inbox::{mcp::Plugin, Binding, Inbox as RuntimeInbox};
    use tokio::process::Command;

    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.json");
    let db = dir.path().join("event-inbox.sqlite");
    std::fs::write(&source, "[]")?;
    let owner = "default/test-incarnation";
    let handle = "event-inbox:example-issues";
    let installation = "example-issues";
    let mut cmd = Command::new("python3");
    cmd.env_clear()
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/mcp_events/poll_plugin.py"
        ))
        .arg(&source);
    let mut plugin = Plugin::connect(installation.into(), cmd).await?;
    let mut inbox = RuntimeInbox::open(&db)?;
    inbox.bind(
        handle,
        &Binding {
            owner: owner.into(),
            installation: installation.into(),
            name: "issue.opened".into(),
            arguments: serde_json::from_value(json!({"repo":"example/project"}))?,
        },
    )?;
    ensure!(plugin.poll(&mut inbox, owner, handle).await?.inserted == 0);
    std::fs::write(
        &source,
        serde_json::to_vec(&json!([{
            "eventId":"sample-issue-42","name":"issue.opened",
            "timestamp":"2026-11-22T16:00:00Z",
            "data":{"repo":"example/project","number":42}
        }]))?,
    )?;
    ensure!(plugin.poll(&mut inbox, owner, handle).await?.inserted == 1);
    drop(plugin);
    drop(inbox);

    let provider = Arc::new(WaitProvider {
        calls: AtomicUsize::new(0),
        start: Notify::new(),
        handle: handle.into(),
        owner: Mutex::new(None),
        received: Mutex::new(String::new()),
    });
    let config = TestConfigBuilder::new().build();
    let host = RuntimeHost::new_with_provider(config.config().clone(), provider.clone())?;
    let result = async {
        attach_default_workspace(&host).await?;
        let runtime = host.default_runtime().await?;
        let ingress = runtime
            .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
            .await?;
        let work = runtime
            .create_work_item(
                "Wait for MCP Events poll delivery".into(),
                None,
                None,
                Vec::new(),
            )
            .await?;
        *provider.owner.lock().await = Some(work.id.clone());
        runtime.pick_work_item(work.id.clone()).await?;
        provider.start.notify_one();
        eventually_for(BUDGET, || {
            Ok(runtime
                .storage()
                .latest_wait_conditions_for_agent("default")?
                .iter()
                .any(|wait| {
                    wait.work_item_id.as_deref() == Some(&work.id)
                        && wait.status == WaitConditionStatus::Active
                }))
        })
        .await?;
        ensure!(
            provider.calls.load(Ordering::SeqCst) == 1,
            "model polled during wait"
        );

        let inbox = RuntimeInbox::open(&db)?;
        let pending = inbox.pending_notifications(owner, handle)?;
        ensure!(pending.len() == 1 && pending[0].event.event_id == "sample-issue-42");
        let position = pending[0].position;
        // Test host adapter only. The plugin supplies neither the routing
        // capability nor a wait ID; the wake carries a receipt, not event data.
        runtime
            .submit_wake_hint(WakeHint {
                agent_id: "default".into(),
                reason: "MCP Events inbox receipt pending".into(),
                description: None,
                source: Some("mcp-events-poll-test".into()),
                scope: None,
                external_trigger_id: Some(ingress.external_trigger_id),
                resource: Some(handle.into()),
                body: Some(MessageBody::Json {
                    value: json!({"inbox_position":position}),
                }),
                content_type: Some("application/json".into()),
                correlation_id: None,
                causation_id: None,
            })
            .await?;
        inbox.mark_notified(owner, handle, position)?;
        eventually_for(BUDGET, || {
            Ok(runtime
                .storage()
                .read_recent_turns(20)?
                .iter()
                .any(|turn| turn.completed_work_item_ids.contains(&work.id)))
        })
        .await?;
        ensure!(provider.received.lock().await.contains("inbox_position"));
        ensure!(!inbox.list(owner, handle, 0)?[0].consumed);
        inbox.ack(owner, handle, position)?;
        ensure!(inbox.list(owner, handle, 0)?[0].consumed);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let shutdown = host.shutdown().await;
    result?;
    shutdown
}
