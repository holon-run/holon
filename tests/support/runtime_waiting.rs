#![allow(dead_code, unused_imports)]

// Shared runtime integration fixtures and test implementations.
// Domain-focused suites in sibling files call into these functions so coverage
// stays grouped by runtime contract without duplicating the heavy setup layer.
//
// This file now focuses on domain-specific test logic, while reusable
// provider implementations and shared harness helpers have been moved to
// runtime_providers.rs and runtime_helpers.rs respectively.

use crate::support::runtime_helpers::ready_agent_summary;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use holon::{
    config::{AppConfig, ControlAuthMode},
    host::RuntimeHost,
    ingress::{WakeDisposition, WakeHint},
    provider::{
        AgentProvider, ConversationMessage, ModelBlock, ProviderTurnRequest, ProviderTurnResponse,
        StubProvider,
    },
    system::{WorkspaceAccessMode, WorkspaceProjectionKind},
    tool::{ToolCall, ToolError, ToolRegistry, ToolResult},
    types::{
        AgentKind, AgentProfilePreset, AgentStatus, AuthorityClass, BriefKind,
        CallbackDeliveryMode, ChildAgentPhase, ClosureOutcome, CommandTaskSpec, ControlAction,
        ExternalTriggerStatus, FailureArtifactCategory, MessageBody, MessageEnvelope, MessageKind,
        MessageOrigin, OperatorNotificationBoundary, OperatorTransportBinding,
        OperatorTransportBindingStatus, OperatorTransportCapabilities,
        OperatorTransportDeliveryAuth, OperatorTransportDeliveryAuthKind, Priority,
        QueueEntryStatus, TaskStatus, TodoItem, TodoItemState, TokenUsage, TranscriptEntry,
        TranscriptEntryKind, TurnNoBriefReason, TurnTerminalKind, WaitConditionKind, WaitingReason,
        WorkItemPlanStatus, WorkItemState,
    },
};
use serde_json::json;
use tokio::sync::{Mutex, Notify};

use tokio::time::{sleep, timeout, Duration};

use crate::support::runtime_compaction_providers::MaxOutputRecoveryProvider;
use crate::support::runtime_helpers::{
    aggressive_compaction_config, git, init_git_repo, operator_transport_binding,
    parse_tool_result_value, test_config, wait_for_worktree_presence, wait_until, wait_until_async,
    wait_until_async_for,
};
use crate::support::runtime_providers::{
    DelayedTextProvider, DelegatedBoundaryProvider, FileEditingProvider, LongShellProvider,
    RecordingPromptProvider, RuntimeFailureProvider, ShellProvider,
    SleepOnlyCompletionAfterTextProvider, TerminalResultBriefProvider, ToolErrorProvider,
    ToolUsingProvider, TruncatedShellReinjectionProvider, UseWorkspaceProvider,
    VerboseRuntimeFailureProvider, WakeHintProvider, WorktreeCapturingProvider,
    WorktreeLifecycleProvider,
};
use crate::support::{
    attach_default_workspace, eventually, eventually_async, eventually_for, TestConfigBuilder,
};

// ============================================================================
// Runtime waiting and reactivation domain test support

fn admitted_operator_prompt(
    agent_id: impl Into<String>,
    text: impl Into<String>,
) -> MessageEnvelope {
    MessageEnvelope::new(
        agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
    .with_admission(
        holon::types::MessageDeliverySurface::CliPrompt,
        holon::types::AdmissionContext::LocalProcess,
    )
}

async fn wait_for_completed_turn(
    runtime: &holon::runtime::RuntimeHandle,
    message_id: &str,
) -> Result<()> {
    // Poll the resident terminal before opening canonical readers: repeated
    // schema loading must not contend with the actor this fixture observes.
    wait_until_async(|| async {
        if !runtime
            .agent_state()
            .await?
            .last_turn_terminal
            .as_ref()
            .is_some_and(|terminal| terminal.kind == TurnTerminalKind::Completed)
        {
            return Ok(false);
        }
        Ok(runtime.storage().read_recent_turns(20)?.iter().any(|turn| {
            turn.input_message_ids.iter().any(|id| id == message_id)
                && turn
                    .terminal
                    .as_ref()
                    .is_some_and(|terminal| terminal.kind == TurnTerminalKind::Completed)
        }))
    })
    .await
    .map_err(|error| {
        error.context(format!(
            "message {message_id} did not settle; data_dir={:?}; agent={:?}; turns={:?}; queue={:?}",
            runtime.storage().data_dir(),
            runtime
                .storage()
                .read_agent()
                .map(|agent| agent.map(|agent| (agent.status, agent.last_runtime_failure))),
            runtime.storage().read_recent_turns(5),
            runtime.storage().read_recent_queue_entries(5),
        ))
    })
}

async fn invoke_new_subagent(
    runtime: &holon::runtime::RuntimeHandle,
    message: String,
    authority_class: AuthorityClass,
    template: Option<String>,
    model_request: Option<holon::types::AgentModelRequest>,
) -> Result<holon::types::AgentInvocationReceipt> {
    let registry = ToolRegistry::new(std::path::PathBuf::new());
    let caller_agent_id = ready_agent_summary(runtime)
        .await?
        .identity
        .agent_id
        .clone();
    let (result, _) = registry
        .execute(
            runtime,
            &caller_agent_id,
            &authority_class,
            &ToolCall {
                id: "invoke-private-child".into(),
                name: "InvokeAgent".into(),
                input: serde_json::json!({
                    "target": {
                        "kind": "new_subagent",
                        "template": template,
                        "workspace_mode": "inherit",
                        "model": model_request,
                    },
                    "initial_message": message,
                }),
            },
        )
        .await?;
    let value = result
        .envelope
        .result
        .ok_or_else(|| anyhow::anyhow!("InvokeAgent returned no result"))?;
    Ok(serde_json::from_value(value)?)
}

struct WaitForDispatchProvider {
    calls: Mutex<usize>,
    assistant_text: Option<&'static str>,
}

impl WaitForDispatchProvider {
    fn new(assistant_text: Option<&'static str>) -> Self {
        Self {
            calls: Mutex::new(0),
            assistant_text,
        }
    }

    async fn calls(&self) -> usize {
        *self.calls.lock().await
    }
}

#[async_trait]
impl AgentProvider for WaitForDispatchProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        if *calls > 1 {
            anyhow::bail!("WaitFor should complete the turn without another provider call");
        }
        assert!(
            request.tools.iter().any(|tool| tool.name == "WaitFor"),
            "WaitFor must be exposed to the provider tool surface"
        );
        for text in std::iter::once(request.prompt_frame.system_prompt.as_str()).chain(
            request
                .prompt_frame
                .system_blocks
                .iter()
                .chain(&request.prompt_frame.context_blocks)
                .map(|block| block.text.as_str()),
        ) {
            assert!(!text.contains("Default external ingress:"));
            assert!(!text.contains("/api/callbacks/"));
        }

        let mut blocks = Vec::new();
        if let Some(text) = self.assistant_text {
            blocks.push(ModelBlock::Text { text: text.into() });
        }
        blocks.push(ModelBlock::ToolUse {
            id: "wait-for-dispatch".into(),
            name: "WaitFor".into(),
            input: json!({
                "reason": "waiting for PR checks",
                "wake": "external",
                "delivery": "silent",
                "resource": "github:holon-run/holon#2237"
            }),
            kind: holon::provider::ModelToolCallKind::Function,
            provider_data: None,
        });

        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 5,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueuedTaskResultWaitMode {
    QueuedReentry,
    LiveConsumption,
}

struct QueuedTaskResultWaitProvider {
    calls: Mutex<usize>,
    task_id: Mutex<Option<String>>,
    release_path: PathBuf,
    wait_request_entered: Notify,
    allow_wait: Notify,
    mode: QueuedTaskResultWaitMode,
}

impl QueuedTaskResultWaitProvider {
    fn new(release_path: PathBuf) -> Self {
        Self {
            calls: Mutex::new(0),
            task_id: Mutex::new(None),
            release_path,
            wait_request_entered: Notify::new(),
            allow_wait: Notify::new(),
            mode: QueuedTaskResultWaitMode::QueuedReentry,
        }
    }

    fn for_live_consumption(release_path: PathBuf) -> Self {
        Self {
            mode: QueuedTaskResultWaitMode::LiveConsumption,
            ..Self::new(release_path)
        }
    }

    async fn wait_at_request_gate(&self) -> Result<()> {
        self.wait_request_entered.notify_one();
        timeout(Duration::from_secs(10), self.allow_wait.notified())
            .await
            .map_err(|_| anyhow::anyhow!("timed out releasing the task-result provider request"))?;
        Ok(())
    }

    async fn calls(&self) -> usize {
        *self.calls.lock().await
    }

    async fn task_id(&self) -> Option<String> {
        self.task_id.lock().await.clone()
    }
}

#[async_trait]
impl AgentProvider for QueuedTaskResultWaitProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let call = *calls;
        drop(calls);

        let blocks = match call {
            1 => vec![ModelBlock::ToolUse {
                id: "promote-background-command".into(),
                name: "ExecCommand".into(),
                input: json!({
                    "cmd": format!(
                        "while [ ! -f '{}' ]; do sleep 0.01; done; printf background_done",
                        self.release_path.display()
                    ),
                    "yield_time_ms": 100
                }),
                kind: holon::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            2 => {
                let task_id = request
                    .conversation
                    .iter()
                    .find_map(|message| match message {
                        ConversationMessage::UserToolResults(results) => results
                            .iter()
                            .find_map(|result| {
                                result
                                    .content
                                    .lines()
                                    .find_map(|line| line.strip_prefix("Task: "))
                            })
                            .map(str::to_string),
                        _ => None,
                    })
                    .expect("promoted command receipt should include the task id");
                *self.task_id.lock().await = Some(task_id);
                if self.mode == QueuedTaskResultWaitMode::LiveConsumption {
                    self.wait_at_request_gate().await?;
                }
                vec![ModelBlock::ToolUse {
                    id: "wait-for-background-completion".into(),
                    name: "ExecCommand".into(),
                    input: json!({
                        "cmd": "true",
                        "yield_time_ms": 2_000
                    }),
                    kind: holon::provider::ModelToolCallKind::Function,
                    provider_data: None,
                }]
            }
            3 => {
                if self.mode == QueuedTaskResultWaitMode::QueuedReentry {
                    self.wait_at_request_gate().await?;
                } else {
                    assert!(
                        request.conversation.iter().any(|message| matches!(
                            message,
                            ConversationMessage::UserText(text)
                                if text.contains("Current live input batch")
                                    && text.contains("background_done")
                        )),
                        "the task result must reach the provider before the late WaitFor"
                    );
                    self.wait_at_request_gate().await?;
                }
                vec![ModelBlock::ToolUse {
                    id: "wait-for-queued-task-result".into(),
                    name: "WaitFor".into(),
                    input: json!({
                        "reason": "consume the completed background command result",
                        "wake": "task_result",
                        "delivery": "silent",
                        "resource": self
                            .task_id
                            .lock()
                            .await
                            .clone()
                            .expect("task id should be captured before WaitFor")
                    }),
                    kind: holon::provider::ModelToolCallKind::Function,
                    provider_data: None,
                }]
            }
            4 => {
                if self.mode == QueuedTaskResultWaitMode::LiveConsumption {
                    let receipt = request
                        .conversation
                        .iter()
                        .filter_map(|message| match message {
                            ConversationMessage::UserToolResults(results) => Some(results),
                            _ => None,
                        })
                        .flatten()
                        .find(|result| result.tool_use_id == "wait-for-queued-task-result")
                        .expect("the late WaitFor receipt must reach the same turn");
                    assert!(!receipt.is_error, "{}", receipt.content);
                    let receipt: serde_json::Value = serde_json::from_str(&receipt.content)?;
                    assert_eq!(
                        receipt["result"]["disposition"],
                        "task_result_already_admitted"
                    );
                    assert_eq!(receipt["result"]["continuation"], "continue_turn");
                    assert_eq!(
                        receipt["result"]["task_id"].as_str(),
                        self.task_id.lock().await.as_deref()
                    );
                }
                vec![ModelBlock::Text {
                    text: "background command result observed".into(),
                }]
            }
            _ => anyhow::bail!("unexpected provider call {call}"),
        };

        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 5,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

pub async fn tool_only_wait_for_persists_turn_without_result_brief() -> Result<()> {
    let provider = Arc::new(WaitForDispatchProvider::new(None));
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    let runtime = host.default_runtime().await?;
    let triggers = runtime.runtime_db().external_triggers();
    assert!(triggers.latest_for_agent("default")?.is_empty());
    let message = runtime
        .enqueue(admitted_operator_prompt("default", "wait for the checks"))
        .await?;

    wait_until(|| {
        Ok(runtime
            .storage()
            .read_recent_turns(10)?
            .iter()
            .any(|turn| turn.input_message_ids.contains(&message.id) && turn.terminal.is_some()))
    })
    .await?;

    assert_eq!(provider.calls().await, 1);
    let waits = runtime
        .storage()
        .active_wait_conditions_for_agent("default")?;
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].kind, WaitConditionKind::External);
    assert!(matches!(
        waits[0].wake_sources.as_slice(),
        [holon::types::WakeSource::ExternalIngress {
            external_trigger_id: None
        }]
    ));
    assert_eq!(waits[0].waiting_for, "waiting for PR checks");
    assert_eq!(
        waits[0].subject_ref.as_deref(),
        Some("github:holon-run/holon#2237")
    );

    let turns = runtime.storage().read_recent_turns(10)?;
    let turn = turns
        .iter()
        .find(|turn| turn.input_message_ids.contains(&message.id))
        .expect("tool-only WaitFor turn should be persisted");
    assert_eq!(
        turn.terminal.as_ref().map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Completed)
    );
    assert!(turn.produced_brief_ids.is_empty());
    assert_eq!(turn.waiting_condition_ids, vec![waits[0].id.clone()]);

    let briefs = runtime.storage().read_recent_briefs(10)?;
    assert!(briefs.iter().all(|brief| {
        brief.related_message_id.as_deref() != Some(message.id.as_str())
            || brief.kind != BriefKind::Result
    }));
    let events = runtime.recent_events(100).await?;
    assert!(events.iter().all(|event| {
        event.kind != "brief_created"
            || event.data["related_message_id"].as_str() != Some(message.id.as_str())
    }));

    assert!(triggers.latest_for_agent("default")?.is_empty());
    runtime
        .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
        .await?;
    assert_eq!(triggers.latest_for_agent("default")?.len(), 1);
    Ok(())
}

pub async fn silent_wait_for_with_assistant_text_does_not_publish_brief() -> Result<()> {
    const DELIVERY: &str = "Checks are still running; I will wait for an update.";

    let provider = Arc::new(WaitForDispatchProvider::new(Some(DELIVERY)));
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    let runtime = host.default_runtime().await?;
    let message = runtime
        .enqueue(admitted_operator_prompt(
            "default",
            "wait for the checks and tell me",
        ))
        .await?;

    wait_until(|| {
        Ok(runtime
            .storage()
            .read_recent_turns(10)?
            .iter()
            .any(|turn| turn.input_message_ids.contains(&message.id) && turn.terminal.is_some()))
    })
    .await?;

    assert_eq!(provider.calls().await, 1);
    let waits = runtime
        .storage()
        .active_wait_conditions_for_agent("default")?;
    assert_eq!(waits.len(), 1);

    let briefs = runtime.storage().read_recent_briefs(10)?;
    let result_briefs = briefs
        .iter()
        .filter(|brief| {
            brief.kind == BriefKind::Result
                && brief.related_message_id.as_deref() == Some(message.id.as_str())
        })
        .collect::<Vec<_>>();
    assert!(result_briefs.is_empty());

    let turns = runtime.storage().read_recent_turns(10)?;
    let turn = turns
        .iter()
        .find(|turn| turn.input_message_ids.contains(&message.id))
        .expect("text plus WaitFor turn should be persisted");
    assert!(turn.produced_brief_ids.is_empty());
    assert_eq!(turn.waiting_condition_ids, vec![waits[0].id.clone()]);
    assert_eq!(
        turn.terminal.as_ref().map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Completed)
    );
    let events = runtime.recent_events(100).await?;
    assert!(events.iter().all(|event| {
        event.kind != "brief_created"
            || event.data["related_message_id"].as_str() != Some(message.id.as_str())
    }));

    Ok(())
}

pub async fn queued_task_result_wait_settles_tool_only_turn_and_reenters_model() -> Result<()> {
    let gate = tempfile::tempdir()?;
    let release_path = gate.path().join("release");
    let provider = Arc::new(QueuedTaskResultWaitProvider::new(release_path.clone()));
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;
    let message = runtime
        .enqueue(admitted_operator_prompt(
            "default",
            "wait for the promoted command result",
        ))
        .await?;

    // Release the command only after the third request passes the P2 safe point,
    // then hold WaitFor until its canonical result is durably queued.
    timeout(
        Duration::from_secs(10),
        provider.wait_request_entered.notified(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for the queued-result provider request"))?;
    let task_id = provider
        .task_id()
        .await
        .expect("provider should capture the promoted task id");
    std::fs::write(&release_path, b"release")?;
    wait_until_async_for(Duration::from_secs(10), || async {
        let Some(task) = runtime.task_record(&task_id).await? else {
            return Ok(false);
        };
        if task.status != TaskStatus::Completed
            || task
                .detail
                .as_ref()
                .and_then(|detail| detail.get("terminal_snapshot_ready"))
                .and_then(serde_json::Value::as_bool)
                != Some(true)
        {
            return Ok(false);
        }
        let Some(result_message_id) = task.parent_message_id.as_deref() else {
            return Ok(false);
        };
        let Some(result_message) = runtime.storage().read_message_by_id(result_message_id)? else {
            return Ok(false);
        };
        Ok(result_message.kind == MessageKind::TaskResult
            && result_message.task_id.as_deref() == Some(task_id.as_str())
            && runtime
                .storage()
                .latest_queue_entries()?
                .iter()
                .any(|entry| {
                    entry.message_id == result_message_id
                        && entry.status == QueueEntryStatus::Queued
                }))
    })
    .await?;
    provider.allow_wait.notify_one();

    eventually_for(Duration::from_secs(10), || {
        let queue_entries = runtime.storage().read_recent_queue_entries(20)?;
        Ok(queue_entries.iter().any(|entry| {
            entry.message_id == message.id && entry.status == QueueEntryStatus::Processed
        }))
    })
    .await
    .map_err(|error| {
        anyhow::anyhow!(
            "operator queue did not settle: {error}; queue={:?}; turns={:?}; transcript={:?}; events={:?}",
            runtime.storage().read_recent_queue_entries(5),
            runtime.storage().read_recent_turns(5),
            runtime.storage().read_recent_transcript(8),
            runtime.storage().read_recent_events(8),
        )
    })?;

    let task_result = runtime
        .storage()
        .read_recent_messages(20)?
        .into_iter()
        .find(|message| {
            message.kind == MessageKind::TaskResult
                && message.task_id.as_deref() == Some(task_id.as_str())
        })
        .expect("background command should enqueue its task result");

    eventually_for(Duration::from_secs(10), || {
        let queue_entries = runtime.storage().read_recent_queue_entries(20)?;
        Ok(queue_entries.iter().any(|entry| {
            entry.message_id == task_result.id && entry.status == QueueEntryStatus::Processed
        }))
    })
    .await
    .map_err(|error| {
        anyhow::anyhow!(
            "task-result queue did not settle: {error}; queue={:?}; turns={:?}; transcript={:?}; events={:?}",
            runtime.storage().read_recent_queue_entries(5),
            runtime.storage().read_recent_turns(5),
            runtime.storage().read_recent_transcript(8),
            runtime.storage().read_recent_events(8),
        )
    })?;

    assert_eq!(provider.calls().await, 4);
    let turns = runtime.storage().read_recent_turns(20)?;
    let operator_turn = turns
        .iter()
        .find(|turn| turn.input_message_ids.contains(&message.id))
        .expect("operator turn should settle");
    assert!(operator_turn.produced_brief_ids.is_empty());
    assert_eq!(
        operator_turn
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.no_brief_reason.as_ref()),
        Some(&TurnNoBriefReason::ToolOnlyWait)
    );

    let reducer_turn = turns
        .iter()
        .find(|turn| turn.input_message_ids.contains(&task_result.id))
        .expect("queued task result should re-enter the model");
    assert!(!reducer_turn.produced_brief_ids.is_empty());
    assert!(reducer_turn
        .terminal
        .as_ref()
        .and_then(|terminal| terminal.no_brief_reason.as_ref())
        .is_none());

    Ok(())
}

pub async fn live_task_result_consumption_continues_after_late_wait_for() -> Result<()> {
    let gate = tempfile::tempdir()?;
    let release_path = gate.path().join("release");
    let provider = Arc::new(QueuedTaskResultWaitProvider::for_live_consumption(
        release_path.clone(),
    ));
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;
    let message = runtime
        .enqueue(admitted_operator_prompt(
            "default",
            "consume the promoted command result before requesting a wait",
        ))
        .await?;

    // Hold round two until the canonical result is queued, then let its `true`
    // tool reach the safe point that attaches the result before round three.
    timeout(
        Duration::from_secs(10),
        provider.wait_request_entered.notified(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for the live-result provider request"))?;
    let task_id = provider
        .task_id()
        .await
        .expect("provider should capture the promoted task id");
    std::fs::write(&release_path, b"release")?;
    wait_until_async_for(Duration::from_secs(10), || async {
        let Some(task) = runtime.task_record(&task_id).await? else {
            return Ok(false);
        };
        if task.status != TaskStatus::Completed
            || task
                .detail
                .as_ref()
                .and_then(|detail| detail.get("terminal_snapshot_ready"))
                .and_then(serde_json::Value::as_bool)
                != Some(true)
        {
            return Ok(false);
        }
        let Some(result_message_id) = task.parent_message_id.as_deref() else {
            return Ok(false);
        };
        let Some(result_message) = runtime.storage().read_message_by_id(result_message_id)? else {
            return Ok(false);
        };
        Ok(result_message.kind == MessageKind::TaskResult
            && result_message.task_id.as_deref() == Some(task_id.as_str())
            && runtime
                .storage()
                .latest_queue_entries()?
                .iter()
                .any(|entry| {
                    entry.message_id == result_message_id
                        && entry.status == QueueEntryStatus::Queued
                }))
    })
    .await?;
    let task = runtime
        .task_record(&task_id)
        .await?
        .expect("the completed task should remain available");
    let result_message_id = task
        .parent_message_id
        .expect("the terminal snapshot should identify its canonical result");
    provider.allow_wait.notify_one();

    timeout(
        Duration::from_secs(10),
        provider.wait_request_entered.notified(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("timed out observing the canonical live-result admission"))?;
    // Pause before the late WaitFor so admission is checked independently of
    // terminal settlement, without relying on the Interjected queue status.
    let database = rusqlite::Connection::open_with_flags(
        host.config().runtime_db_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let read_canonical_evidence = || -> Result<(serde_json::Value, serde_json::Value)> {
        let (settlement, attempt): (String, String) = database.query_row(
            "SELECT settlements.payload_json, attempts.payload_json
             FROM task_result_settlements settlements
             JOIN execution_protocol_attempts attempts
               ON attempts.agent_id = settlements.agent_id
              AND attempts.attempt_id = settlements.activation_id
             WHERE settlements.message_id = ?1",
            [&result_message_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((
            serde_json::from_str(&settlement)?,
            serde_json::from_str(&attempt)?,
        ))
    };
    let (admission, admitted_attempt) = read_canonical_evidence()?;
    assert_eq!(admission["state"], "caller_admitted");
    assert!(admission["admitted_at"].is_string());
    assert_eq!(
        admitted_attempt["source_message_id"].as_str(),
        Some(message.id.as_str())
    );
    provider.allow_wait.notify_one();

    eventually_for(Duration::from_secs(10), || {
        Ok(runtime
            .storage()
            .latest_queue_entries()?
            .iter()
            .any(|entry| {
                entry.message_id == message.id && entry.status == QueueEntryStatus::Processed
            }))
    })
    .await?;
    assert_eq!(provider.calls().await, 4);
    assert_eq!(
        runtime
            .storage()
            .latest_queue_entries()?
            .iter()
            .find(|entry| entry.message_id == result_message_id)
            .map(|entry| &entry.status),
        Some(&QueueEntryStatus::Interjected),
        "a same-turn consumed result must not require a Processed queue entry"
    );

    let turns = runtime.storage().read_recent_turns(20)?;
    assert_eq!(
        turns.len(),
        1,
        "no separate task-result turn should be opened"
    );
    let operator_turn = &turns[0];
    assert!(operator_turn.input_message_ids.contains(&message.id));
    assert!(operator_turn.input_message_ids.contains(&result_message_id));
    assert_eq!(
        operator_turn
            .terminal
            .as_ref()
            .map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Completed)
    );
    assert!(!operator_turn.produced_brief_ids.is_empty());
    assert!(operator_turn.waiting_condition_ids.is_empty());
    assert!(runtime
        .storage()
        .latest_wait_conditions_for_agent("default")?
        .is_empty());
    assert_eq!(operator_turn.live_input_batches.len(), 1);
    let batch = &operator_turn.live_input_batches[0];
    assert_eq!(batch.safe_point.provider_round, 3);
    assert!(batch.ordinary_message_ids.is_empty());
    assert_eq!(batch.items.len(), 1);
    assert_eq!(batch.items[0].message_id, result_message_id);

    let (settlement, attempt) = read_canonical_evidence()?;
    assert_eq!(settlement["state"], "settled");
    assert_eq!(settlement["disposition"], "model_delivered");
    assert_eq!(settlement["activation_id"], admission["activation_id"]);
    assert_eq!(settlement["result_identity"], admission["result_identity"]);
    assert_eq!(attempt["attempt_id"], admitted_attempt["attempt_id"]);
    assert_eq!(
        settlement["activation_id"].as_str(),
        Some(batch.activation_id.as_str())
    );
    assert_eq!(
        batch.result_identities,
        vec![settlement["result_identity"]
            .as_str()
            .expect("the settlement must identify the consumed result")
            .to_string()]
    );
    assert_eq!(attempt["state"], "settled");
    assert_eq!(
        attempt["source_message_id"].as_str(),
        Some(message.id.as_str())
    );
    assert_eq!(
        attempt["turn_id"].as_str(),
        Some(operator_turn.turn_id.as_str())
    );
    Ok(())
}

pub async fn turn_execution_boundary_persists_queue_transcript_and_briefs() -> Result<()> {
    let host = RuntimeHost::new_with_provider(
        test_config(),
        Arc::new(StubProvider::new("turn boundary result")),
    )?;
    let runtime = host.default_runtime().await?;

    let message = runtime
        .enqueue(admitted_operator_prompt(
            "default",
            "exercise the turn boundary",
        ))
        .await?;

    wait_for_completed_turn(&runtime, &message.id).await?;

    let queue_entries = runtime.storage().read_recent_queue_entries(20)?;
    let statuses = queue_entries
        .iter()
        .filter(|entry| entry.message_id == message.id)
        .map(|entry| entry.status.clone())
        .collect::<Vec<_>>();
    assert_eq!(statuses, vec![QueueEntryStatus::Processed]);

    let transcript = runtime.storage().read_recent_transcript(20)?;
    assert!(transcript.iter().any(|entry| {
        entry.kind == TranscriptEntryKind::IncomingMessage
            && entry.related_message_id.as_deref() == Some(message.id.as_str())
            && entry.data["body"].is_null()
            && entry.data["metadata"].is_null()
            && entry.data["delivery_surface"] == "cli_prompt"
            && entry.data["admission_context"] == "local_process"
    }));
    assert!(transcript.iter().any(|entry| {
        entry.kind == TranscriptEntryKind::AssistantRound && entry.round == Some(1)
    }));

    let briefs = runtime.recent_briefs(10).await?;
    assert!(!briefs.iter().any(|brief| {
        brief.kind == BriefKind::Ack
            && brief.related_message_id.as_deref() == Some(message.id.as_str())
    }));
    assert!(briefs.iter().any(|brief| {
        brief.kind == BriefKind::Result
            && brief.related_message_id.as_deref() == Some(message.id.as_str())
            && brief.text == "turn boundary result"
    }));

    let events = runtime.recent_events(100).await?;
    assert!(events.iter().any(|event| {
        event.kind == "message_acknowledged"
            && event.data["message_id"].as_str() == Some(message.id.as_str())
            && event.data["summary"].as_str() == Some("Queued work: exercise the turn boundary")
    }));
    let terminal_event = events
        .iter()
        .find(|event| event.kind == "turn_terminal")
        .expect("turn terminal event should be recorded");
    assert_eq!(terminal_event.data["kind"].as_str(), Some("completed"));
    assert_eq!(
        terminal_event.data["last_assistant_message"].as_str(),
        Some("turn boundary result")
    );

    Ok(())
}

pub async fn message_processing_creates_briefs_and_sleeps() -> Result<()> {
    let host =
        RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("stub result")))?;
    let runtime = host.default_runtime().await?;

    let message = admitted_operator_prompt("default", "hello");
    runtime.enqueue(message.clone()).await?;
    wait_for_completed_turn(&runtime, &message.id).await?;

    let briefs = runtime.recent_briefs(10).await?;
    assert_eq!(briefs.len(), 1);
    assert_eq!(briefs[0].kind, BriefKind::Result);
    assert_eq!(briefs[0].text, "stub result");

    let events = runtime.recent_events(100).await?;
    assert!(events.iter().any(|event| {
        event.kind == "message_acknowledged"
            && event.data["message_id"].as_str() == Some(message.id.as_str())
            && event.data["summary"].as_str() == Some("Queued work: hello")
    }));

    let session = runtime.agent_state().await?;
    assert_eq!(session.status, AgentStatus::Asleep);
    Ok(())
}

/// A settled turn keeps its terminal identity in the terminal record.
///
/// Callers that wait for a turn to finish must use `last_turn_terminal` rather
/// than requiring an active `current_turn_id`.
pub async fn settled_turn_retains_terminal_turn_identity() -> Result<()> {
    let host =
        RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("stub result")))?;
    let runtime = host.default_runtime().await?;

    let message = admitted_operator_prompt("default", "settle this turn");
    runtime.enqueue(message.clone()).await?;

    wait_until_async_for(Duration::from_secs(15), || async {
        let state = runtime.agent_state().await?;
        Ok(state
            .last_turn_terminal
            .as_ref()
            .is_some_and(|terminal| terminal.kind == TurnTerminalKind::Completed))
    })
    .await?;

    let state = runtime.agent_state().await?;
    let terminal = state
        .last_turn_terminal
        .as_ref()
        .expect("settled turn keeps its terminal record");
    assert_eq!(terminal.kind, TurnTerminalKind::Completed);
    assert_eq!(
        state.current_turn_id.as_deref(),
        None,
        "a settled turn clears the active current turn"
    );
    assert_eq!(state.pending, 0, "a settled turn drains the queue");
    assert!(
        state.current_run_id.is_none(),
        "a settled turn leaves no active run"
    );
    Ok(())
}

pub async fn terminal_brief_uses_last_assistant_message_without_terminal_delivery_round(
) -> Result<()> {
    let host = RuntimeHost::new_with_provider(
        test_config(),
        Arc::new(TerminalResultBriefProvider::new()),
    )?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

    let message = admitted_operator_prompt("default", "write and verify a file");
    runtime.enqueue(message.clone()).await?;

    eventually_for(Duration::from_secs(15), || {
        let briefs = runtime.storage().read_recent_briefs(10)?;
        Ok(briefs.iter().any(|brief| {
            brief.related_message_id.as_deref() == Some(message.id.as_str())
                && brief
                    .text
                    .contains("Verification is complete. I'll package the final answer now.")
        }))
    })
    .await?;

    let briefs = runtime.recent_briefs(10).await?;
    assert_eq!(briefs.len(), 1);
    assert_eq!(briefs[0].kind, BriefKind::Result);
    assert_eq!(
        briefs[0].text,
        "Verification is complete. I'll package the final answer now."
    );
    assert_eq!(
        briefs[0].citations,
        Some(vec![holon::types::Citation {
            url: "https://example.com/verification".into(),
            title: Some("Verification source".into()),
        }])
    );
    assert!(
        !briefs[0]
            .text
            .contains("Let me create a summary document of what was changed."),
        "persisted result brief should come from the terminal turn, not a tool-round preamble: {}",
        briefs[0].text
    );
    let events = runtime.recent_events(100).await?;
    assert!(events.iter().any(|event| {
        event.kind == "message_acknowledged"
            && event.data["message_id"].as_str() == Some(message.id.as_str())
            && event.data["summary"].as_str() == Some("Queued work: write and verify a file")
    }));
    let terminal_event = events
        .iter()
        .find(|event| event.kind == "turn_terminal")
        .expect("turn terminal event should be recorded");
    assert_eq!(
        terminal_event
            .data
            .get("kind")
            .and_then(|value| value.as_str()),
        Some("completed")
    );
    assert_eq!(
        terminal_event
            .data
            .get("last_assistant_message")
            .and_then(|value| value.as_str()),
        Some("Verification is complete. I'll package the final answer now.")
    );
    assert!(
        events
            .iter()
            .all(|event| event.kind != "terminal_delivery_round_completed"),
        "terminal-delivery round events should no longer be emitted"
    );
    Ok(())
}

pub async fn sleep_only_completion_keeps_last_assistant_message_from_previous_round() -> Result<()>
{
    let host = RuntimeHost::new_with_provider(
        test_config(),
        Arc::new(SleepOnlyCompletionAfterTextProvider::new()),
    )?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

    let message = admitted_operator_prompt("default", "write a file and then sleep");
    runtime.enqueue(message.clone()).await?;

    eventually_for(Duration::from_secs(30), || {
        let briefs = runtime.storage().read_recent_briefs(10)?;
        Ok(briefs.iter().any(|brief| {
            brief.related_message_id.as_deref() == Some(message.id.as_str())
                && brief
                    .text
                    .contains("Updated notes/result.txt and verified the requested change.")
        }))
    })
    .await?;

    let briefs = runtime.recent_briefs(10).await?;
    let result_brief = briefs
        .iter()
        .find(|brief| {
            brief.related_message_id.as_deref() == Some(message.id.as_str())
                && brief.kind == BriefKind::Result
        })
        .expect("result brief should exist");
    assert_eq!(
        result_brief.text,
        "Updated notes/result.txt and verified the requested change."
    );

    let events = runtime.recent_events(20).await?;
    let terminal_event = events
        .iter()
        .find(|event| event.kind == "turn_terminal")
        .expect("turn terminal event should be recorded");
    assert_eq!(
        terminal_event
            .data
            .get("last_assistant_message")
            .and_then(|value| value.as_str()),
        Some("Updated notes/result.txt and verified the requested change.")
    );

    Ok(())
}

pub async fn update_work_item_creates_and_updates_persisted_snapshot() -> Result<()> {
    let host =
        RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ignored")))?;
    let runtime = host.default_runtime().await?;

    let created = runtime
        .create_work_item(
            "Ship work-item runtime foundation".into(),
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await?;
    assert!(created.id.starts_with("work_"));
    assert_eq!(created.plan_status, WorkItemPlanStatus::NeedsInput);

    let updated = runtime
        .update_work_item_fields(
            created.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("queued follow-up after CI".into())),
        )
        .await?;

    let latest = runtime.latest_work_item(&created.id).await?.unwrap();
    assert_eq!(latest.id, created.id);
    assert_eq!(latest.state, WorkItemState::Open);
    assert_eq!(latest.plan_status, WorkItemPlanStatus::NeedsInput);
    assert_eq!(
        latest.blocked_by.as_deref(),
        Some("queued follow-up after CI")
    );
    assert_eq!(updated.created_at, created.created_at);
    assert!(updated.updated_at >= created.updated_at);
    Ok(())
}

pub async fn update_work_item_replaces_latest_plan_snapshot_for_existing_work_item() -> Result<()> {
    let host =
        RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ignored")))?;
    let runtime = host.default_runtime().await?;

    let work_item = runtime
        .create_work_item(
            "Stabilize work item todo projection".into(),
            None,
            None,
            Vec::new(),
        )
        .await?;

    runtime
        .update_work_item_fields(
            work_item.id.clone(),
            None,
            None,
            None,
            Some(vec![TodoItem {
                text: "persist work-item store".into(),
                state: TodoItemState::Completed,
            }]),
            None,
        )
        .await?;

    let updated = runtime
        .update_work_item_fields(
            work_item.id.clone(),
            None,
            None,
            None,
            Some(vec![
                TodoItem {
                    text: "persist work-item store".into(),
                    state: TodoItemState::Completed,
                },
                TodoItem {
                    text: "project work queue into prompt".into(),
                    state: TodoItemState::InProgress,
                },
            ]),
            None,
        )
        .await?;

    let latest = runtime.latest_work_item(&work_item.id).await?.unwrap();
    assert_eq!(latest.todo_list.len(), 2);
    assert_eq!(
        latest.todo_list[1],
        TodoItem {
            text: "project work queue into prompt".into(),
            state: TodoItemState::InProgress
        }
    );
    assert_eq!(latest.updated_at, updated.updated_at);
    Ok(())
}

pub async fn timer_tick_wakes_sleeping_session() -> Result<()> {
    let host =
        RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("timer result")))?;
    let runtime = host.default_runtime().await?;
    runtime
        .schedule_timer(50, None, Some("timer fired".into()))
        .await?;

    wait_until_async_for(Duration::from_secs(10), || {
        let runtime = runtime.clone();
        async move {
            Ok(runtime
                .recent_briefs(10)
                .await?
                .iter()
                .any(|brief| brief.text.contains("timer result")))
        }
    })
    .await?;
    let briefs = runtime.recent_briefs(10).await?;
    assert!(briefs
        .iter()
        .any(|brief| brief.text.contains("timer result")));
    Ok(())
}

pub async fn wake_hint_coalesces_while_running_and_reenters_once() -> Result<()> {
    let provider = Arc::new(WakeHintProvider::new());
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    // Settle startup bootstrap and initial context resources before enqueuing
    // so the test does not race startup recovery under concurrent test load.
    let runtime = host
        .default_runtime_bootstrapped_observed(None)
        .await
        .context("default runtime bootstrap failed")?;
    runtime.await_initial_resources().await;

    runtime
        .enqueue(admitted_operator_prompt("default", "do the first turn"))
        .await
        .with_context(|| {
            format!(
                "enqueue first turn failed (accepts_execution_admission={}, last_runtime_failure={:?})",
                runtime.accepts_execution_admission(),
                runtime
                    .storage()
                    .read_agent()
                    .ok()
                    .flatten()
                    .and_then(|state| state.last_runtime_failure)
            )
        })?;

    tokio::time::timeout(Duration::from_secs(10), provider.wait_for_first_call())
        .await
        .context("timed out waiting for first provider call")?;
    // Re-acquire the active runtime instance from the host after waiting on the
    // shared provider barrier: if the earlier generation exited on a transient
    // retryable error and host recovery replaced it, the old handle's admission
    // is intentionally closed while the replacement instance runs turn 1.
    let runtime = host
        .default_runtime()
        .await
        .context("failed to resolve active default runtime before wake hints")?;
    let first = runtime
        .submit_wake_hint(WakeHint {
            agent_id: "default".into(),
            reason: "pr changed".into(),
            description: None,
            scope: None,
            external_trigger_id: None,
            source: Some("github".into()),
            resource: None,
            body: None,
            content_type: None,
            correlation_id: Some("corr-1".into()),
            causation_id: None,
        })
        .await
        .with_context(|| {
            format!(
                "first submit_wake_hint failed (accepts_execution_admission={}, last_runtime_failure={:?})",
                runtime.accepts_execution_admission(),
                runtime
                    .storage()
                    .read_agent()
                    .ok()
                    .flatten()
                    .and_then(|state| state.last_runtime_failure)
            )
        })?;
    let second = runtime
        .submit_wake_hint(WakeHint {
            agent_id: "default".into(),
            reason: "ci changed".into(),
            description: None,
            scope: None,
            external_trigger_id: None,
            source: Some("ci".into()),
            resource: None,
            body: None,
            content_type: None,
            correlation_id: Some("corr-2".into()),
            causation_id: None,
        })
        .await
        .with_context(|| {
            format!(
                "second submit_wake_hint failed (accepts_execution_admission={}, last_runtime_failure={:?})",
                runtime.accepts_execution_admission(),
                runtime
                    .storage()
                    .read_agent()
                    .ok()
                    .flatten()
                    .and_then(|state| state.last_runtime_failure)
            )
        })?;
    assert_eq!(first, WakeDisposition::Coalesced);
    assert_eq!(second, WakeDisposition::Coalesced);
    provider.release_first_call();

    wait_until_async_for(Duration::from_secs(10), || async {
        if provider.calls().await != 2 {
            return Ok(false);
        }
        let state = runtime.storage().read_agent()?;
        Ok(state
            .and_then(|state| state.last_continuation)
            .is_some_and(|continuation| {
                continuation.class == holon::types::ContinuationClass::ResumeExpectedWait
                    && continuation.model_reentry
            }))
    })
    .await?;

    let messages = runtime.storage().read_recent_messages(20)?;
    let state = runtime
        .storage()
        .read_agent()?
        .expect("agent state should exist");
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.kind == MessageKind::SystemTick)
            .count(),
        1
    );
    assert!(state.pending_wake_hint.is_none());
    assert!(state
        .last_continuation
        .as_ref()
        .is_some_and(|continuation| {
            continuation.class == holon::types::ContinuationClass::ResumeExpectedWait
                && continuation.model_reentry
        }));

    host.shutdown().await?;
    Ok(())
}

pub async fn stopped_agent_ignores_wake_hint() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let runtime = host.default_runtime().await?;
    runtime.control(ControlAction::Stop).await?;

    let disposition = runtime
        .submit_wake_hint(WakeHint {
            agent_id: "default".into(),
            reason: "something changed".into(),
            description: None,
            scope: None,
            external_trigger_id: None,
            source: Some("watcher".into()),
            resource: None,
            body: None,
            content_type: None,
            correlation_id: None,
            causation_id: None,
        })
        .await?;
    assert_eq!(disposition, WakeDisposition::Ignored);

    sleep(Duration::from_millis(150)).await;
    let state = runtime.agent_state().await?;
    let messages = runtime.storage().read_recent_messages(10)?;
    assert_eq!(state.status, AgentStatus::Stopped);
    assert!(state.pending_wake_hint.is_none());
    assert!(messages
        .iter()
        .all(|message| message.kind != MessageKind::SystemTick));
    Ok(())
}

pub async fn multi_session_state_is_isolated() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(DelayedTextProvider))?;
    host.create_named_agent("alpha", None).await?;
    host.create_named_agent("beta", None).await?;
    let a = host.get_or_create_agent("alpha").await?;
    let b = host.get_or_create_agent("beta").await?;

    let alpha_message = admitted_operator_prompt("alpha", "alpha");
    a.enqueue(alpha_message.clone()).await?;
    let beta_message = admitted_operator_prompt("beta", "beta");
    b.enqueue(beta_message.clone()).await?;
    for (runtime, message) in [(&a, &alpha_message), (&b, &beta_message)] {
        wait_until(|| {
            let turns = runtime.storage().read_recent_turns(10)?;
            let queue = runtime.storage().read_recent_queue_entries(10)?;
            Ok(turns.iter().any(|turn| {
                turn.input_message_ids.contains(&message.id) && turn.terminal.is_some()
            }) && queue.iter().any(|entry| {
                entry.message_id == message.id && entry.status == QueueEntryStatus::Processed
            }))
        })
        .await?;
    }

    let alpha_briefs = a.recent_briefs(10).await?;
    let beta_briefs = b.recent_briefs(10).await?;
    assert_eq!(alpha_briefs.len(), 1);
    assert_eq!(beta_briefs.len(), 1);
    assert_eq!(alpha_briefs[0].agent_id, "alpha");
    assert_eq!(beta_briefs[0].agent_id, "beta");

    let alpha_events = a.recent_events(100).await?;
    let beta_events = b.recent_events(100).await?;
    assert!(alpha_events.iter().any(|event| {
        event.kind == "message_acknowledged"
            && event.data["message_id"].as_str() == Some(alpha_message.id.as_str())
            && event.data["summary"].as_str() == Some("Queued work: alpha")
    }));
    assert!(beta_events.iter().any(|event| {
        event.kind == "message_acknowledged"
            && event.data["message_id"].as_str() == Some(beta_message.id.as_str())
            && event.data["summary"].as_str() == Some("Queued work: beta")
    }));
    Ok(())
}

pub async fn notify_operator_records_default_public_and_private_child_targets() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let default_runtime = host.default_runtime().await?;

    let default_notification = default_runtime
        .notify_operator("\nDefault operator note\nsecond line".into())
        .await?;
    let default_value = serde_json::to_value(default_notification)?;
    assert_eq!(
        default_value["target_operator_boundary"],
        "primary_operator"
    );
    assert_eq!(default_value["summary"], "Default operator note");

    host.create_named_agent("public-agent", None).await?;
    let public_runtime = host.get_public_agent("public-agent").await?;
    let public_notification = public_runtime
        .notify_operator("Public named note".into())
        .await?;
    let public_value = serde_json::to_value(public_notification)?;
    assert_eq!(public_value["target_operator_boundary"], "primary_operator");
    assert_eq!(public_value["agent_id"], "public-agent");

    let spawned = invoke_new_subagent(
        &default_runtime,
        "child prompt".into(),
        AuthorityClass::OperatorInstruction,
        None,
        None,
    )
    .await?;
    let child_runtime = host.get_or_create_agent(&spawned.agent_id).await?;
    let child_notification = child_runtime
        .notify_operator("Child needs supervision visibility".into())
        .await?;
    let child_value = serde_json::to_value(child_notification)?;
    assert_eq!(child_value["target_operator_boundary"], "parent_supervisor");
    assert_eq!(child_value["agent_id"], "default");
    assert_eq!(child_value["requested_by_agent_id"], spawned.agent_id);
    assert_eq!(child_value["target_parent_agent_id"], "default");

    let child_notifications = child_runtime.recent_operator_notifications(10).await?;
    assert_eq!(
        child_notifications[0].target_operator_boundary,
        OperatorNotificationBoundary::ParentSupervisor
    );
    let parent_notifications = default_runtime.recent_operator_notifications(10).await?;
    assert!(parent_notifications.iter().any(|notification| {
        notification.requested_by_agent_id == spawned.agent_id
            && notification.target_operator_boundary
                == OperatorNotificationBoundary::ParentSupervisor
    }));
    eventually_for(Duration::from_secs(10), || {
        let events = child_runtime.storage().read_recent_events(200)?;
        Ok(events
            .iter()
            .any(|event| event.kind == "operator_notification_requested"))
    })
    .await?;
    let events = child_runtime.storage().read_recent_events(200)?;
    assert!(events
        .iter()
        .any(|event| event.kind == "operator_notification_requested"));
    let summary = ready_agent_summary(&child_runtime).await?;
    assert_ne!(
        summary.closure.waiting_reason,
        Some(WaitingReason::AwaitingOperatorInput)
    );
    Ok(())
}

pub async fn notify_operator_is_not_in_model_facing_registry() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let runtime = host.default_runtime().await?;
    let registry = ToolRegistry::new(runtime.workspace_root());

    assert!(!registry
        .tool_specs()?
        .iter()
        .any(|tool| tool.name == "NotifyOperator"));

    let prompt = runtime
        .preview_prompt(
            "check tool visibility".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    assert!(!prompt.rendered_system_prompt.contains("NotifyOperator"));

    let error = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &ToolCall {
                id: "notify-rejected".into(),
                name: "NotifyOperator".into(),
                input: json!({ "message": "Operator FYI" }),
            },
        )
        .await
        .expect_err("model-facing registry should not execute NotifyOperator");
    assert!(error.to_string().contains("unknown_tool"));
    assert!(runtime.recent_operator_notifications(10).await?.is_empty());
    Ok(())
}

pub async fn notify_operator_prefers_reply_route_for_delivery() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let runtime = host.default_runtime().await?;

    runtime
        .upsert_operator_transport_binding(operator_transport_binding(
            "opbind-z-ingress",
            "route-ingress-default",
        ))
        .await?;
    runtime
        .upsert_operator_transport_binding(operator_transport_binding(
            "opbind-a-default",
            "route-default",
        ))
        .await?;

    let mut inbound = admitted_operator_prompt("default", "route preference check");
    inbound.metadata = Some(json!({
        "operator_transport": {
            "binding_id": "opbind-z-ingress",
            "reply_route_id": "route-reply-preferred"
        }
    }));
    runtime.enqueue(inbound).await?;
    wait_until_async(|| {
        let runtime = runtime.clone();
        async move {
            Ok(runtime
                .storage()
                .read_recent_events(200)?
                .iter()
                .any(|event| event.kind == "message_processing_started"))
        }
    })
    .await?;

    let notify_result = runtime
        .notify_operator("reply-route route check".into())
        .await?;
    let records = runtime.recent_operator_delivery_records(10).await?;
    let record = records
        .into_iter()
        .find(|record| record.output_event_id == notify_result.notification_id)
        .expect("delivery record should be stored");
    assert_eq!(record.binding_id, "opbind-z-ingress");
    assert_eq!(record.route_id, "route-reply-preferred");

    Ok(())
}

pub async fn notify_operator_ignores_reply_route_when_binding_no_longer_matches() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let runtime = host.default_runtime().await?;

    runtime
        .upsert_operator_transport_binding(operator_transport_binding(
            "opbind-z-ingress",
            "route-ingress-default",
        ))
        .await?;
    runtime
        .upsert_operator_transport_binding(operator_transport_binding(
            "opbind-a-default",
            "route-default",
        ))
        .await?;

    let mut inbound = admitted_operator_prompt("default", "route mismatch fallback check");
    inbound.metadata = Some(json!({
        "operator_transport": {
            "binding_id": "opbind-z-ingress",
            "reply_route_id": "route-reply-preferred"
        }
    }));
    runtime.enqueue(inbound).await?;
    wait_until_async(|| {
        let runtime = runtime.clone();
        async move {
            Ok(runtime
                .storage()
                .read_recent_events(200)?
                .iter()
                .any(|event| event.kind == "message_processing_started"))
        }
    })
    .await?;

    let mut stopped_binding =
        operator_transport_binding("opbind-z-ingress", "route-ingress-default");
    stopped_binding.status = OperatorTransportBindingStatus::Revoked;
    runtime
        .storage()
        .append_operator_transport_binding(&stopped_binding)?;

    let notify_result = runtime
        .notify_operator("reply-route binding mismatch fallback".into())
        .await?;
    let records = runtime.recent_operator_delivery_records(10).await?;
    let record = records
        .into_iter()
        .find(|record| record.output_event_id == notify_result.notification_id)
        .expect("delivery record should be stored");
    assert_eq!(record.binding_id, "opbind-a-default");
    assert_eq!(record.route_id, "route-default");

    Ok(())
}

pub async fn notify_operator_falls_back_to_default_route_without_reply_route() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let runtime = host.default_runtime().await?;

    runtime
        .upsert_operator_transport_binding(operator_transport_binding(
            "opbind-default",
            "route-default",
        ))
        .await?;

    let mut inbound = admitted_operator_prompt("default", "default route fallback check");
    inbound.metadata = Some(json!({
        "operator_transport": {
            "binding_id": "opbind-default"
        }
    }));
    runtime.enqueue(inbound).await?;
    wait_until_async(|| {
        let runtime = runtime.clone();
        async move {
            Ok(runtime
                .storage()
                .read_recent_events(200)?
                .iter()
                .any(|event| event.kind == "message_processing_started"))
        }
    })
    .await?;

    let notify_result = runtime
        .notify_operator("fallback route check".into())
        .await?;
    let records = runtime.recent_operator_delivery_records(10).await?;
    let record = records
        .into_iter()
        .find(|record| record.output_event_id == notify_result.notification_id)
        .expect("delivery record should be stored");
    assert_eq!(record.binding_id, "opbind-default");
    assert_eq!(record.route_id, "route-default");

    Ok(())
}

pub async fn agent_summary_last_turn_token_usage_survives_transcript_windowing() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(ToolUsingProvider::new()))?;
    let runtime = host.default_runtime().await?;

    let message = runtime
        .enqueue(admitted_operator_prompt("default", "inspect session state"))
        .await?;
    wait_for_completed_turn(&runtime, &message.id).await?;

    for i in 0..60 {
        runtime
            .storage()
            .append_transcript_entry(&TranscriptEntry::new(
                "default",
                TranscriptEntryKind::IncomingMessage,
                None,
                None,
                json!({ "noise": i }),
            ))?;
    }

    let persisted = runtime.storage().read_agent()?.expect("agent should exist");
    assert_eq!(
        persisted.last_turn_token_usage,
        Some(TokenUsage::new(100, 50))
    );

    let summary = ready_agent_summary(&runtime).await?;
    assert_eq!(
        summary.token_usage.last_turn,
        Some(TokenUsage::new(100, 50))
    );
    Ok(())
}

pub async fn stopped_agent_cannot_recreate_default_external_ingress() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let runtime = host.default_runtime().await?;
    let capability = runtime
        .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
        .await?;

    // Keep the instance loaded so rejection must come from lifecycle posture,
    // not host unload closing execution admission.
    runtime.control(ControlAction::Stop).await?;
    assert_eq!(runtime.agent_state().await?.status, AgentStatus::Stopped);
    let error = runtime
        .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
        .await
        .expect_err("stopped agent must not mint another ingress capability");
    assert!(error.to_string().contains("stopped"));

    let descriptors = runtime.latest_external_triggers().await?;
    assert_eq!(descriptors.len(), 1);
    assert_eq!(
        descriptors[0].external_trigger_id,
        capability.external_trigger_id
    );
    assert_eq!(descriptors[0].status, ExternalTriggerStatus::Revoked);

    runtime.control(ControlAction::Start).await?;
    let restarted = runtime
        .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
        .await?;
    assert_ne!(
        restarted.external_trigger_id,
        capability.external_trigger_id
    );
    host.shutdown().await?;
    Ok(())
}

pub async fn default_external_ingress_register_and_revoke_state() -> Result<()> {
    let host = RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ok")))?;
    let runtime = host.default_runtime().await?;
    let registry = ToolRegistry::new(runtime.workspace_root());
    let before = ready_agent_summary(&runtime).await?;
    assert!(before.active_wait_conditions.is_empty());
    assert_ne!(before.closure.outcome, ClosureOutcome::Waiting);

    let create_error = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &ToolCall {
                id: "tool-create-external-trigger-rejected".into(),
                name: "CreateExternalTrigger".into(),
                input: json!({
                    "description": "wait for CI callback",
                    "source": "github",
                    "delivery_mode": "enqueue_message"
                }),
            },
        )
        .await
        .expect_err("ordinary agent tools should not expose CreateExternalTrigger");
    assert!(create_error.to_string().contains("unknown_tool"));

    let capability = runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await?;
    let trigger_url = capability.trigger_url.as_str();
    let callback_token = trigger_url
        .rsplit('/')
        .next()
        .expect("trigger url should end with a token");

    let descriptors = runtime.latest_external_triggers().await?;
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].status, ExternalTriggerStatus::Active);

    let summary = ready_agent_summary(&runtime).await?;
    assert!(summary.active_wait_conditions.is_empty());
    assert_eq!(summary.closure.outcome, before.closure.outcome);
    assert_eq!(
        summary.closure.waiting_reason,
        before.closure.waiting_reason
    );
    assert_eq!(summary.active_external_triggers.len(), 1);
    assert_ne!(summary.closure.outcome, ClosureOutcome::Waiting);
    assert_ne!(
        summary.closure.waiting_reason,
        Some(WaitingReason::AwaitingExternalChange)
    );
    let summary_json = serde_json::to_string(&summary)?;
    assert!(!summary_json.contains(callback_token));
    assert!(!summary_json.contains(trigger_url));

    let (state_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &ToolCall {
                id: "tool-get-state".into(),
                name: "GetAgent".into(),
                input: json!({}),
            },
        )
        .await?;
    let state_text = state_result.content_text()?;
    assert!(!state_text.contains("active_external_triggers"));
    assert!(state_result.envelope.result.as_ref().unwrap()["agent"]["identity"].is_object());
    assert!(!state_text.contains(callback_token));
    assert!(!state_text.contains(trigger_url));

    let cancel_error = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &ToolCall {
                id: "tool-cancel-external-trigger-rejected".into(),
                name: "CancelExternalTrigger".into(),
                input: json!({
                    "external_trigger_id": capability.external_trigger_id
                }),
            },
        )
        .await
        .expect_err("ordinary agent tools should not expose CancelExternalTrigger");
    assert!(cancel_error.to_string().contains("unknown_tool"));

    let cancelled = runtime
        .revoke_external_trigger(&capability.external_trigger_id)
        .await?;
    assert_eq!(cancelled.status, ExternalTriggerStatus::Revoked);
    eventually_for(Duration::from_secs(10), || {
        let events = runtime.storage().read_recent_events(200)?;
        Ok(events
            .iter()
            .any(|event| event.kind == "external_trigger_revoked"))
    })
    .await?;
    let events = runtime.storage().read_recent_events(200)?;
    let cancelled_event = events
        .iter()
        .rev()
        .find(|event| event.kind == "external_trigger_revoked")
        .expect("external_trigger_revoked event");
    assert!(cancelled_event.data["external_trigger_id"].is_string());

    let descriptors = runtime.latest_external_triggers().await?;
    assert!(ready_agent_summary(&runtime)
        .await?
        .active_wait_conditions
        .is_empty());
    let revoked_descriptor = descriptors
        .iter()
        .find(|descriptor| descriptor.external_trigger_id == capability.external_trigger_id)
        .expect("revoked external trigger descriptor");
    assert_eq!(revoked_descriptor.status, ExternalTriggerStatus::Revoked);
    wait_until_async_for(Duration::from_secs(10), || {
        let runtime = runtime.clone();
        let external_trigger_id = capability.external_trigger_id.clone();
        async move {
            let summary = ready_agent_summary(&runtime).await?;
            Ok(summary
                .active_external_triggers
                .iter()
                .all(|trigger| trigger.external_trigger_id != external_trigger_id))
        }
    })
    .await?;
    let summary = ready_agent_summary(&runtime).await?;
    assert!(summary
        .active_external_triggers
        .iter()
        .all(|trigger| trigger.external_trigger_id != capability.external_trigger_id));
    let summary_value = serde_json::to_value(&summary)?;
    assert!(summary_value["active_external_triggers"].is_array());
    Ok(())
}

pub async fn timer_wait_surfaces_waiting_reason() -> Result<()> {
    let host =
        RuntimeHost::new_with_provider(test_config(), Arc::new(StubProvider::new("ignored")))?;
    let runtime = host.default_runtime().await?;

    runtime
        .schedule_timer(5_000, None, Some("wait for time".into()))
        .await?;

    let summary = ready_agent_summary(&runtime).await?;
    assert_eq!(summary.closure.outcome, ClosureOutcome::Waiting);
    assert_eq!(
        summary.closure.waiting_reason,
        Some(WaitingReason::AwaitingTimer)
    );
    Ok(())
}

pub async fn sleep_only_completion_preserves_brief_after_max_output_recovery() -> anyhow::Result<()>
{
    let provider = Arc::new(MaxOutputRecoveryProvider::new());
    let host = RuntimeHost::new_with_provider(test_config(), provider.clone())?;
    attach_default_workspace(&host).await?;
    let runtime = host.default_runtime().await?;

    // Send a prompt that will trigger max-output recovery followed by Sleep-only completion
    runtime
        .enqueue(admitted_operator_prompt(
            "default",
            "Generate a comprehensive technical report covering multiple domains. \
             Include detailed sections on: 1) System architecture patterns 2) Data flow strategies \
             3) Security considerations 4) Performance optimization 5) Monitoring approaches. \
             After completing your analysis, finish with Sleep.",
        ))
        .await?;

    // Wait for the agent to complete
    wait_until(|| {
        let agent = runtime.storage().read_agent()?.expect("agent should exist");
        Ok(agent.status == AgentStatus::Asleep)
    })
    .await?;

    // Verify that the brief was preserved despite max-output recovery + Sleep-only completion
    let briefs = runtime.storage().read_recent_briefs(10)?;
    let last_brief = briefs.last();

    assert!(
        last_brief.is_some(),
        "brief should be preserved after max-output recovery and Sleep-only completion"
    );

    let brief_text = last_brief.map(|b| b.text.as_str()).unwrap_or("");
    assert!(!brief_text.is_empty(), "brief should not be empty");

    // Verify the brief contains expected content from the max-output recovery
    assert!(
        brief_text.contains("analysis")
            || brief_text.contains("report")
            || brief_text.contains("architecture"),
        "brief should contain relevant content from the generated analysis, got: {}",
        brief_text
    );

    // Verify that max-output recovery was triggered
    let events = runtime.storage().read_recent_events(50)?;
    let recovery_events: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "max_output_tokens_recovery")
        .collect();

    assert!(
        !recovery_events.is_empty(),
        "max-output recovery should have been triggered"
    );

    Ok(())
}

// Minimal provider that simulates max-output recovery followed by Sleep-only completion
