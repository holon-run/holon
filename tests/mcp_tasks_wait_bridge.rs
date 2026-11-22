//! Opt-in vertical experiment: `make mcp-tasks-wait-mvp`.
//! The runtime sees an ordinary command task, never a foreign MCP task ID.
mod support;

use std::{
    io::Read,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use holon::{
    host::RuntimeHost,
    provider::{
        AgentProvider, ConversationMessage, ModelBlock, ModelToolCallKind, ProviderTurnRequest,
        ProviderTurnResponse,
    },
    types::{AuthorityClass, CommandTaskSpec, MessageKind, TaskStatus, WaitConditionStatus},
};
use serde_json::{json, Value};
use tokio::sync::{Mutex, Notify};

use support::{attach_default_workspace, eventually_for, TestConfigBuilder};

const BUDGET: Duration = Duration::from_secs(30);

fn quote(value: impl AsRef<std::ffi::OsStr>) -> String {
    format!(
        "'{}'",
        value.as_ref().to_string_lossy().replace('\'', "'\\''")
    )
}

struct FakeCi {
    directory: tempfile::TempDir,
    bins: PathBuf,
}

impl FakeCi {
    fn new() -> Result<Self> {
        let bins = PathBuf::from(
            std::env::var_os("HOLON_MCP_TASKS_MVP_BIN_DIR")
                .context("build fixtures and run this suite with make mcp-tasks-wait-mvp")?,
        );
        for binary in ["holon-mcp-tasks-mvp", "holon-mcp-ci-watch"] {
            ensure!(bins.join(binary).is_file(), "missing fixture {binary}");
        }
        let fixture = Self {
            directory: tempfile::tempdir()?,
            bins,
        };
        fixture.write(42, None)?;
        fixture.write(43, None)?;
        Ok(fixture)
    }

    fn snapshot(&self, run: u64) -> PathBuf {
        self.directory.path().join(format!("ci-{run}.json"))
    }

    fn write(&self, run: u64, conclusion: Option<&str>) -> Result<()> {
        let path = self.snapshot(run);
        let pending = path.with_extension("pending");
        std::fs::write(
            &pending,
            serde_json::to_vec(&json!({
                "resource": {
                    "repository": "holon-run/fake-ci", "run_id": run,
                    "run_attempt": 1, "head_sha": "a".repeat(40)
                },
                "status": if conclusion.is_some() { "completed" } else { "in_progress" },
                "conclusion": conclusion
            }))?,
        )?;
        std::fs::rename(pending, path)?;
        Ok(())
    }

    fn command(&self, run: u64) -> String {
        let args = json!({
            "resource": {
                "repository": "holon-run/fake-ci", "run_id": run,
                "run_attempt": 1, "head_sha": "a".repeat(40)
            },
            "request_key": format!("wait-bridge-{run}"), "timeout_ms": 60_000
        });
        [
            quote(self.bins.join("holon-mcp-ci-watch")),
            quote(self.bins.join("holon-mcp-tasks-mvp")),
            quote(self.directory.path().join(format!("tasks-{run}.sqlite"))),
            quote(self.snapshot(run)),
            quote(args.to_string()),
        ]
        .join(" ")
    }
}

struct WaitProvider {
    command: String,
    calls: AtomicUsize,
    owner: Mutex<Option<String>>,
    task: Mutex<Option<String>>,
    resumed_context: Mutex<String>,
    start: Notify,
}

impl WaitProvider {
    fn new(command: String) -> Self {
        Self {
            command,
            calls: AtomicUsize::new(0),
            owner: Mutex::new(None),
            task: Mutex::new(None),
            resumed_context: Mutex::new(String::new()),
            start: Notify::new(),
        }
    }

    fn tool(name: &str, input: Value) -> Vec<ModelBlock> {
        vec![ModelBlock::ToolUse {
            id: format!("mcp-wait-{name}"),
            name: name.into(),
            input,
            kind: ModelToolCallKind::Function,
            provider_data: None,
        }]
    }
}

#[async_trait]
impl AgentProvider for WaitProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let blocks = match call {
            1 => {
                self.start.notified().await;
                Self::tool(
                    "ExecCommand",
                    json!({"cmd": self.command, "yield_time_ms": 1}),
                )
            }
            2 => {
                let task = request
                    .conversation
                    .iter()
                    .filter_map(|message| match message {
                        ConversationMessage::UserToolResults(results) => Some(results),
                        _ => None,
                    })
                    .flatten()
                    .find_map(|result| {
                        result
                            .content
                            .lines()
                            .find_map(|line| line.strip_prefix("Task: "))
                    })
                    .context("ExecCommand did not promote the real MCP observer")?
                    .to_owned();
                *self.task.lock().await = Some(task.clone());
                Self::tool(
                    "WaitFor",
                    json!({
                        "wake": "task_result", "resource": task, "delivery": "silent",
                        "reason": "resume this work item when the fake CI observation completes"
                    }),
                )
            }
            3 => {
                *self.resumed_context.lock().await = format!("{:?}", request.conversation);
                Self::tool(
                    "CompleteWorkItem",
                    json!({"work_item_id": self.owner.lock().await.clone().context("missing owner")?}),
                )
            }
            4 => vec![ModelBlock::Text {
                text: "Fake CI observation result received; original work item resumed.".into(),
            }],
            _ => anyhow::bail!("unexpected model round {call}: {:?}", request.conversation),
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
    Success,
    Failure,
    Cancel,
    Unrelated,
}

async fn exercise(case: Case) -> Result<()> {
    let ci = FakeCi::new()?;
    let config = TestConfigBuilder::new().build();
    let provider = Arc::new(WaitProvider::new(ci.command(42)));
    let host = RuntimeHost::new_with_provider(config.config().clone(), provider.clone())?;
    let outcome = async {
        attach_default_workspace(&host).await?;
        let runtime = host.default_runtime().await?;
        let work = runtime
            .create_work_item("Observe local fake CI".into(), None, None, Vec::new())
            .await?;
        runtime.pick_work_item(work.id.clone()).await?;
        *provider.owner.lock().await = Some(work.id.clone());
        provider.start.notify_one();

        // Release fake CI only after the runtime committed an actual wait,
        // not after a provider merely emitted a WaitFor tool request.
        eventually_for(BUDGET, || {
            Ok(runtime
                .storage()
                .latest_wait_conditions_for_agent("default")?
                .iter()
                .any(|wait| {
                    wait.work_item_id.as_deref() == Some(work.id.as_str())
                        && wait.status == WaitConditionStatus::Active
                }))
        })
        .await?;
        let id = provider.task.lock().await.clone().context("missing task")?;
        let task = runtime
            .task_record(&id)
            .await?
            .context("missing task record")?;
        ensure!(task.work_item_id.as_deref() == Some(work.id.as_str()));
        ensure!(provider.calls.load(Ordering::SeqCst) == 2);
        let original_wait = runtime
            .storage()
            .latest_wait_conditions_for_agent("default")?
            .into_iter()
            .find(|wait| wait.work_item_id.as_deref() == Some(work.id.as_str()))
            .context("missing durable wait")?;

        if matches!(case, Case::Unrelated) {
            let other = runtime
                .schedule_command_task(
                    "Unrelated fake CI".into(),
                    CommandTaskSpec {
                        cmd: ci.command(43),
                        workdir: None,
                        shell: None,
                        login: false,
                        tty: false,
                        yield_time_ms: 1,
                        max_output_tokens: None,
                        accepts_input: false,
                        terminal_reentry: false,
                    },
                    AuthorityClass::OperatorInstruction,
                )
                .await?;
            ci.write(43, Some("success"))?;
            wait_for_task(&runtime, &other.id).await?;
            eventually_for(BUDGET, || {
                Ok(runtime
                    .storage()
                    .read_recent_messages(30)?
                    .iter()
                    .find(|message| message.task_id.as_deref() == Some(other.id.as_str()))
                    .is_some_and(|message| {
                        runtime
                            .storage()
                            .read_recent_queue_entries(30)
                            .is_ok_and(|entries| {
                                entries.iter().any(|entry| {
                                    entry.message_id == message.id
                                        && entry.status == holon::types::QueueEntryStatus::Processed
                                })
                            })
                    }))
            })
            .await?;
            ensure!(
                provider.calls.load(Ordering::SeqCst) == 2,
                "wrong task woke the model"
            );
            ensure!(runtime
                .storage()
                .latest_wait_conditions_for_agent("default")?
                .iter()
                .any(|wait| wait.id == original_wait.id
                    && wait.status == WaitConditionStatus::Active));
        }

        let expected = match case {
            Case::Cancel => {
                runtime
                    .stop_task(&id, &AuthorityClass::OperatorInstruction)
                    .await?;
                TaskStatus::Cancelled
            }
            Case::Failure => {
                ci.write(42, Some("failure"))?;
                TaskStatus::Failed
            }
            _ => {
                ci.write(42, Some("success"))?;
                TaskStatus::Completed
            }
        };
        wait_for_task(&runtime, &id).await?;
        eventually_for(BUDGET, || {
            Ok(runtime
                .storage()
                .read_recent_turns(30)?
                .iter()
                .any(|turn| turn.completed_work_item_ids.contains(&work.id)))
        })
        .await?;

        let task = runtime
            .task_record(&id)
            .await?
            .context("missing completed task")?;
        ensure!(task.status == expected, "unexpected task outcome: {task:?}");
        let messages = runtime.storage().read_recent_messages(30)?;
        let results: Vec<_> = messages
            .iter()
            .filter(|message| {
                message.kind == MessageKind::TaskResult
                    && message.task_id.as_deref() == Some(id.as_str())
            })
            .collect();
        ensure!(
            results.len() == 1,
            "expected exactly one canonical task result"
        );
        let settled_wait = runtime
            .storage()
            .latest_wait_conditions_for_agent("default")?
            .into_iter()
            .find(|wait| wait.id == original_wait.id)
            .context("missing original wait after continuation")?;
        ensure!(
            settled_wait.status != WaitConditionStatus::Active
                && settled_wait.trigger_message_id.as_deref() == Some(results[0].id.as_str()),
            "canonical result did not satisfy the original durable wait"
        );
        if !matches!(case, Case::Cancel) {
            let command = runtime
                .task_status_snapshot(&id)
                .await?
                .command
                .context("missing command status")?;
            let capture = command.output_capture.context("missing output capture")?;
            ensure!(!capture.truncated && capture.failure_code.is_none());
            let mut output = String::new();
            std::fs::File::open(
                command
                    .output_path
                    .context("missing confirmed output path")?,
            )?
            .take(16_384)
            .read_to_string(&mut output)?;
            let reports = output
                .lines()
                .filter(|line| line.starts_with('{'))
                .map(serde_json::from_str::<Value>)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            ensure!(
                reports.len() == 1,
                "missing or duplicate MCP terminal report"
            );
            let report = &reports[0];
            let mcp_id = report["mcp_task_id"].as_str().context("missing MCP ID")?;
            ensure!(!mcp_id.is_empty() && report["task"]["taskId"] == mcp_id);
            // CI failure completes the MCP observation but fails the local
            // command. Assert both layers instead of trusting only exit status.
            ensure!(report["task"]["status"] == "completed");
            let snapshot = &report["task"]["result"]["structuredContent"];
            let conclusion = if matches!(case, Case::Failure) {
                "failure"
            } else {
                "success"
            };
            ensure!(snapshot["status"] == "completed" && snapshot["conclusion"] == conclusion);
            ensure!(
                snapshot["resource"]
                    == json!({
                        "repository": "holon-run/fake-ci", "run_id": 42,
                        "run_attempt": 1, "head_sha": "a".repeat(40)
                    }),
                "MCP payload belongs to another CI run"
            );
            let received = provider.resumed_context.lock().await;
            ensure!(
                received.contains(mcp_id)
                    && received.contains("structuredContent")
                    && received.contains(conclusion),
                "resumed provider did not receive the MCP terminal evidence"
            );
        }
        let turns = runtime.storage().read_recent_turns(30)?;
        let resumed = turns
            .iter()
            .find(|turn| turn.input_message_ids.contains(&results[0].id))
            .context("task result did not reenter the model")?;
        ensure!(
            resumed.current_work_item_id.as_deref() == Some(work.id.as_str()),
            "result resumed the wrong work item"
        );
        ensure!(
            resumed.turn_id != original_wait.turn_id.as_deref().unwrap_or(""),
            "WaitFor must yield before a new result continuation"
        );
        ensure!(
            provider.calls.load(Ordering::SeqCst) == 4,
            "unexpected extra model rounds"
        );

        if matches!(case, Case::Cancel) {
            // Cancellation fences the local command. This does not assert that
            // an MCP tasks/cancel RPC reached the now-terminated fixture.
            ci.write(42, Some("success"))?;
            tokio::time::sleep(Duration::from_millis(200)).await;
            ensure!(
                provider.calls.load(Ordering::SeqCst) == 4,
                "late CI success woke a cancelled wait"
            );
            ensure!(
                runtime
                    .task_record(&id)
                    .await?
                    .context("missing task")?
                    .status
                    == TaskStatus::Cancelled
            );
        }
        Ok(())
    }
    .await;
    let shutdown = host.shutdown().await;
    outcome?;
    shutdown
}

async fn wait_for_task(runtime: &holon::runtime::RuntimeHandle, id: &str) -> Result<()> {
    tokio::time::timeout(BUDGET, async {
        loop {
            if runtime.task_record(id).await?.is_some_and(|task| {
                matches!(
                    task.status,
                    TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
                )
            }) {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("MCP observer command did not terminate")?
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
#[ignore = "build real stdio fixtures with make mcp-tasks-wait-mvp"]
fn fake_ci_success_resumes_original_work_item() -> Result<()> {
    run(Case::Success)
}

#[test]
#[ignore = "build real stdio fixtures with make mcp-tasks-wait-mvp"]
fn fake_ci_failure_is_not_success() -> Result<()> {
    run(Case::Failure)
}

#[test]
#[ignore = "build real stdio fixtures with make mcp-tasks-wait-mvp"]
fn cancelled_wait_ignores_late_ci_success() -> Result<()> {
    run(Case::Cancel)
}

#[test]
#[ignore = "build real stdio fixtures with make mcp-tasks-wait-mvp"]
fn unrelated_ci_result_does_not_wake_target_wait() -> Result<()> {
    run(Case::Unrelated)
}
