use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use tempfile::{tempdir, TempDir};
use tokio::sync::Mutex;

use crate::{
    context::ContextConfig,
    provider::StubProvider,
    system::{process::ProcessOutput, RunningProcess, RunningProcessExitStatus, StopSignal},
    types::CallbackDeliveryMode,
};

use super::*;
include!("producer_tests.rs");
include!("producer_source_tests.rs");

#[derive(Clone)]
struct FakeRunningProcess {
    status: Arc<Mutex<Option<RunningProcessExitStatus>>>,
    stop_status: RunningProcessExitStatus,
    wait_status: RunningProcessExitStatus,
    try_status_error: Option<String>,
    stdin: Arc<Mutex<Vec<u8>>>,
    stop_signals: Arc<Mutex<Vec<StopSignal>>>,
}

impl FakeRunningProcess {
    fn pending() -> Self {
        Self {
            status: Arc::new(Mutex::new(None)),
            stop_status: RunningProcessExitStatus::new(Some(143), None),
            wait_status: RunningProcessExitStatus::new(Some(143), None),
            try_status_error: None,
            stdin: Arc::new(Mutex::new(Vec::new())),
            stop_signals: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn completed(code: i32) -> Self {
        Self {
            status: Arc::new(Mutex::new(Some(RunningProcessExitStatus::new(
                Some(code),
                None,
            )))),
            ..Self::pending()
        }
    }

    fn failing_status(error: impl Into<String>) -> Self {
        Self {
            try_status_error: Some(error.into()),
            ..Self::pending()
        }
    }
}

#[async_trait]
impl RunningProcess for FakeRunningProcess {
    fn id(&self) -> String {
        "fake-process".into()
    }

    fn take_stdout(&mut self) -> Option<Box<dyn ProcessOutput>> {
        None
    }

    fn take_stderr(&mut self) -> Option<Box<dyn ProcessOutput>> {
        None
    }

    async fn write_stdin(&mut self, data: &[u8]) -> Result<()> {
        self.stdin.lock().await.extend_from_slice(data);
        Ok(())
    }

    async fn wait(&mut self) -> Result<RunningProcessExitStatus> {
        if let Some(status) = self.status.lock().await.clone() {
            return Ok(status);
        }
        Ok(self.wait_status.clone())
    }

    async fn try_status(&mut self) -> Result<Option<RunningProcessExitStatus>> {
        if let Some(error) = self.try_status_error.as_ref() {
            return Err(anyhow::anyhow!(error.clone()));
        }
        Ok(self.status.lock().await.clone())
    }

    async fn stop(&mut self, signal: StopSignal) -> Result<()> {
        self.stop_signals.lock().await.push(signal);
        *self.status.lock().await = Some(self.stop_status.clone());
        Ok(())
    }
}

fn test_runtime() -> (TempDir, TempDir, RuntimeHandle) {
    test_runtime_with_context(ContextConfig::default())
}

fn test_runtime_with_context(context: ContextConfig) -> (TempDir, TempDir, RuntimeHandle) {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context,
    )
    .unwrap();
    crate::runtime::tests::support::isolate_test_user_home(&runtime);
    (home, workspace, runtime)
}

#[tokio::test]
async fn persisted_tool_artifacts_are_private() {
    let (_home, _workspace, runtime) = test_runtime();
    let path = runtime
        .persist_tool_text_artifact("tool-result", "SECRET=1")
        .await
        .unwrap();
    let path = std::path::PathBuf::from(path);
    assert_eq!(std::fs::read(&path).unwrap(), b"SECRET=1");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "tool artifacts must stay private");
        let dir_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            dir_mode, 0o700,
            "the tool artifact directory must stay private"
        );
    }
}

fn command_spec(accepts_input: bool, terminal_reentry: bool) -> CommandTaskSpec {
    CommandTaskSpec {
        cmd: "fake command".into(),
        workdir: None,
        shell: None,
        login: true,
        tty: false,
        yield_time_ms: 10,
        max_output_tokens: None,
        accepts_input,
        terminal_reentry,
    }
}

async fn resolved_command(runtime: &RuntimeHandle, spec: &CommandTaskSpec) -> ResolvedCommandTask {
    runtime.resolve_command_task(spec).await.unwrap()
}

fn running_command(process: FakeRunningProcess, stdout: &str, stderr: &str) -> RunningCommand {
    let (tx, rx) = mpsc::channel(OUTPUT_CHANNEL_CAPACITY);
    if !stdout.is_empty() {
        tx.try_send(OutputChunk {
            stream: OutputStream::Stdout,
            text: stdout.into(),
            bytes: stdout.as_bytes().to_vec(),
        })
        .unwrap();
    }
    if !stderr.is_empty() {
        tx.try_send(OutputChunk {
            stream: OutputStream::Stderr,
            text: stderr.into(),
            bytes: stderr.as_bytes().to_vec(),
        })
        .unwrap();
    }
    drop(tx);

    RunningCommand {
        process: Box::new(process),
        process_responsibility: None,
        output_rx: rx,
        reader_handles: Vec::new(),
        trace: None,
    }
}

fn traced_running_command(
    process: FakeRunningProcess,
    stdout: &str,
    stderr: &str,
    parent: &crate::observability::TraceContext,
    tool_name: &str,
) -> RunningCommand {
    let mut running = running_command(process, stdout, stderr);
    running.trace = Some(RunningCommandTrace {
        child_process_context: parent.child(),
        output_collect_context: parent.child(),
        parent_span_id: parent.span_id.clone(),
        started_at: Utc::now(),
        tool_name: tool_name.to_string(),
    });
    running
}

fn task_record(
    id: &str,
    status: TaskStatus,
    summary: &str,
    resolved: &ResolvedCommandTask,
    accepts_input: bool,
    terminal_reentry: bool,
) -> TaskRecord {
    let spec = command_spec(accepts_input, terminal_reentry);
    TaskRecord {
        id: id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: status.clone(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some(summary.into()),
        detail: Some(command_task_detail(
            resolved,
            false,
            &CapturedOutput::default(),
            None,
            None,
            matches!(
                status,
                TaskStatus::Completed
                    | TaskStatus::Failed
                    | TaskStatus::Cancelled
                    | TaskStatus::Interrupted
            ),
        )),
        recovery: Some(TaskRecoverySpec::CommandTask {
            summary: summary.into(),
            spec,
            authority_class: AuthorityClass::OperatorInstruction,
            promoted_from_exec_command: false,
        }),
    }
}

async fn wait_for_latest_task(
    runtime: &RuntimeHandle,
    task_id: &str,
    expected: TaskStatus,
) -> TaskRecord {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(task) = runtime.inner.storage.latest_task_record(task_id).unwrap() {
            if task.status == expected {
                return task;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "task {task_id} did not reach {expected:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn assert_output_file_contains(path: &Path, expected: &str) {
    let content = std::fs::read_to_string(path).expect("output file should be readable");
    assert!(
        content.contains(expected),
        "output file did not contain {expected:?}: {content:?}"
    );
}

fn resolved_env(resolved: &ResolvedCommandTask) -> BTreeMap<String, String> {
    resolved.env.iter().cloned().collect()
}

#[test]
fn command_trace_records_distinct_process_and_output_completion() {
    let parent = crate::observability::TraceContext::new_root(true);
    let mut running = traced_running_command(
        FakeRunningProcess::completed(0),
        "",
        "",
        &parent,
        crate::tool::names::EXEC_COMMAND,
    );
    let started_at = Utc::now();
    running.trace.as_mut().expect("trace").started_at = started_at;

    record_command_trace(
        &mut running,
        started_at + chrono::Duration::milliseconds(5),
        started_at + chrono::Duration::milliseconds(8),
        crate::observability::TraceSpanStatus::Ok,
        "completed",
    );

    let trace = crate::observability::recent_trace(&parent.trace_id).expect("trace");
    let child_process = trace
        .spans
        .iter()
        .find(|span| span.name == "holon.tool.child_process")
        .expect("child process span");
    let output_collect = trace
        .spans
        .iter()
        .find(|span| span.name == "holon.tool.output_collect")
        .expect("output collect span");
    assert_eq!(
        child_process.parent_span_id.as_deref(),
        Some(parent.span_id.as_str())
    );
    assert_eq!(
        output_collect.parent_span_id.as_deref(),
        Some(parent.span_id.as_str())
    );
    assert_ne!(child_process.span_id, output_collect.span_id);
    assert_eq!(child_process.duration_us, 5_000);
    assert_eq!(output_collect.duration_us, 8_000);
    assert_eq!(
        child_process.attributes.tool_name.as_deref(),
        Some(crate::tool::names::EXEC_COMMAND)
    );
    assert_eq!(
        output_collect.attributes.outcome.as_deref(),
        Some("completed")
    );
}

#[tokio::test]
async fn cancelled_registration_receiver_keeps_rejected_original_process_cleanup_owned() {
    let (_home, _workspace, runtime) = test_runtime();
    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let process = FakeRunningProcess::pending();
    let stop_signals = process.stop_signals.clone();
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation.state.status = crate::types::AgentStatus::Stopped;
    mutation
        .persist_state(&runtime.inner.storage)
        .await
        .unwrap();
    // The factory owns/registers the worker before its returned future is
    // ever polled. Owner remains held so registration cannot beat Stop.
    let receiver = runtime.register_command_task(
        "rejected original process".into(),
        resolved,
        running_command(process, "", ""),
        AuthorityClass::OperatorInstruction,
        false,
        CapturedOutput::default(),
    );
    drop(receiver);
    tokio::task::yield_now().await;
    assert!(stop_signals.lock().await.is_empty());
    drop(mutation);
    runtime.inner.control_cancellations.drain().await.unwrap();
    assert_eq!(*stop_signals.lock().await, vec![StopSignal::Force]);
    assert!(runtime.inner.task_handles.lock().await.is_empty());
}

#[tokio::test]
async fn real_turnless_command_terminal_retains_result_fence() {
    let (_home, _workspace, runtime) = test_runtime();
    let task = runtime
        .schedule_command_task(
            "turnless command".into(),
            CommandTaskSpec {
                cmd: "printf turnless-command-result".into(),
                shell: Some("sh".into()),
                login: false,
                ..command_spec(false, true)
            },
            AuthorityClass::RuntimeInstruction,
        )
        .await
        .unwrap();
    let detail = task.detail.as_ref().unwrap();
    assert!(detail.get("parent_turn_id").is_none());
    assert!(detail.get("rejoin_obligation_id").is_none());
    assert!(detail.get("rejoin_generation").is_none());
    let generation = TaskRecord::creator_generation(&task.id, detail).unwrap();
    let creation_fence = task.rejoin_fence().unwrap();
    assert_eq!(
        creation_fence.source,
        crate::domain::execution_protocol::TaskRejoinSource::CommandCreation {
            command_creation_id: task.id.clone(),
        }
    );
    assert_eq!(
        runtime
            .runtime_db()
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM command_task_creation_sources
             WHERE command_creation_id=?1 AND task_id=?1 AND agent_id=?2
               AND identity_incarnation=?3 AND rejoin_generation=?4",
                rusqlite::params![
                    task.id,
                    task.agent_id,
                    runtime.inner.identity_incarnation,
                    generation
                ],
                |row| row.get::<_, usize>(0),
            )
            .unwrap(),
        1
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let latest = loop {
        if let Some(latest) = runtime.inner.storage.latest_task_record(&task.id).unwrap() {
            // SQL completion precedes publication; the original ACK releases the handle.
            if latest.status == TaskStatus::Completed
                && !runtime
                    .inner
                    .task_handles
                    .lock()
                    .await
                    .contains_key(&task.id)
            {
                break latest;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "task {} did not complete terminal publication",
            task.id
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let captured = runtime.task_status_snapshot(&task.id).await.unwrap();
    assert_eq!(captured.status, latest.status);
    assert_eq!(captured.parent_message_id, latest.parent_message_id);
    let result = runtime
        .storage()
        .read_message_by_id(latest.parent_message_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    let fence = latest.rejoin_fence().unwrap();
    assert_eq!(fence, creation_fence);
    assert_eq!(fence.obligation_id, task.id);
    assert_eq!(fence.generation, generation);
    assert_eq!(result.task_id.as_deref(), Some(task.id.as_str()));
    assert_eq!(latest.work_item_id, task.work_item_id);
    assert_eq!(result.work_item_id, task.work_item_id);
    assert!(matches!(&result.origin, MessageOrigin::Task { task_id } if task_id == &task.id));
    assert!(result.turn_id.is_some());
    assert_eq!(
        latest.detail.as_ref().unwrap()["result_execution_turn_id"],
        result.turn_id.as_deref().unwrap()
    );
    let metadata = result.metadata.as_ref().unwrap();
    assert_eq!(metadata["task_detail"]["command_creation_id"], task.id);
    assert!(metadata["task_detail"].get("parent_turn_id").is_none());
    assert_eq!(
        metadata["task_detail"]["result_execution_turn_id"],
        result.turn_id.as_deref().unwrap()
    );
    assert!(metadata["task_detail"]
        .get("rejoin_obligation_id")
        .is_none());
    assert!(metadata["task_detail"].get("rejoin_generation").is_none());
    assert_eq!(
        TaskRecord::creator_generation(&task.id, &metadata["task_detail"]),
        Some(generation)
    );
    let settlement = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&result.id)
        .unwrap()
        .unwrap();
    assert_eq!(settlement.source, fence.source);
    assert_eq!(settlement.rejoin_generation, generation);
    assert_eq!(settlement.work_item_id, task.work_item_id);
    assert_eq!(settlement.message_id, result.id);
    assert_eq!(settlement.task_id, task.id);
    assert_eq!(
        settlement.state,
        crate::runtime_db::task_result_settlement::TaskResultSettlementState::PersistedPending
    );
}

#[tokio::test]
async fn bound_command_without_canonical_parent_cannot_mint_creation_source() -> Result<()> {
    let (_home, _workspace, runtime) = test_runtime();
    {
        // Publish the bound-turn posture through the OCC mutation owner so
        // the published root stays observable to later reservations; the
        // Turn record itself remains absent, which is the premise under
        // test. A raw guard persist diverges the published root and trips
        // the private-candidate capture guard on the next reservation.
        let mut mutation = runtime.begin_mutation().await?;
        mutation.state.current_turn_id = Some("missing-original-parent".into());
        mutation.persist_state(&runtime.inner.storage).await?;
    }
    let process = FakeRunningProcess::pending();
    let resolved = resolved_command(&runtime, &command_spec(false, false)).await;
    let result = runtime
        .register_command_task(
            "Bound Command without canonical parent".into(),
            resolved,
            running_command(process, "", ""),
            AuthorityClass::OperatorInstruction,
            false,
            CapturedOutput::default(),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(
        runtime.runtime_db().connection()?.query_row(
            "SELECT COUNT(*) FROM command_task_creation_sources WHERE agent_id='default'",
            [],
            |row| row.get::<_, usize>(0),
        )?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn real_command_terminal_preserves_creation_fence_and_wait_reentry() {
    use crate::{
        domain::execution_protocol::ExecutionSourceIdentity,
        runtime::{
            scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor},
            WaitForWakeKind,
        },
        runtime_db::task_result_settlement::{
            TaskResultSettlementDisposition, TaskResultSettlementState,
        },
        types::{QueueEntryRecord, QueueEntryStatus, WaitConditionStatus},
    };

    for (exit_status, status) in [(0, TaskStatus::Completed), (7, TaskStatus::Failed)] {
        let (_home, workspace, runtime) = test_runtime();
        let creator_message = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "create bound Command".into(),
            },
        );
        runtime.enqueue(creator_message).await.unwrap();
        let RunLoopPoll::Message(creator) = SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
        else {
            panic!("Command creator must be actually claimed");
        };
        runtime
            .begin_dispatch_turn(
                &creator.message,
                None,
                None,
                creator.dispatch_plan.execution_admission_provenance.clone(),
                &creator.dispatch_plan.prior_closure,
            )
            .await
            .unwrap();
        let parent_turn_id = runtime
            .agent_state()
            .await
            .unwrap()
            .current_turn_id
            .unwrap();
        let spec = CommandTaskSpec {
            cmd: format!(
                "while [ ! -f command-release ]; do sleep 0.01; done; \
                 printf command-terminal-result; exit {exit_status}"
            ),
            shell: Some("sh".into()),
            login: false,
            yield_time_ms: 0,
            ..command_spec(false, false)
        };
        let result = runtime
            .execute_exec_command(
                spec,
                ExecCommandDuplicatePolicy::ReuseRunning,
                &AuthorityClass::OperatorInstruction,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let ExecCommandOutcome::PromotedToTask { task_handle, .. } = result.outcome else {
            panic!("gated real command must become a managed task");
        };
        let created = runtime
            .task_record(&task_handle.task_id)
            .await
            .unwrap()
            .unwrap();
        let creation_fence = created.rejoin_fence().unwrap();
        assert_eq!(
            creation_fence.source.parent_turn_id().unwrap(),
            parent_turn_id
        );
        assert_eq!(creation_fence.obligation_id, created.id);
        assert_eq!(creation_fence.generation, 1);

        let registration = runtime
            .register_wait_for(
                "default",
                None,
                WaitForWakeKind::TaskResult,
                Some(created.id.clone()),
                "wait for real command termination".into(),
                None,
            )
            .await
            .unwrap();
        crate::runtime::tests::support::finish_claimed_test_run(&runtime).await;
        let creator_terminal =
            crate::runtime::tests::support::terminal_transition_from_started_turn(
                &runtime,
                &creator.message,
            );
        runtime
            .commit_queue_terminal_settlement(
                QueueEntryRecord {
                    message_id: creator.message.id.clone(),
                    agent_id: creator.message.agent_id.clone(),
                    priority: creator.message.priority.clone(),
                    status: QueueEntryStatus::Processed,
                    created_at: creator.message.created_at,
                    updated_at: Utc::now(),
                },
                Vec::new(),
                true,
                Some(&creator_terminal),
            )
            .await
            .unwrap();
        std::fs::write(workspace.path().join("command-release"), "").unwrap();
        let latest = wait_for_latest_task(&runtime, &created.id, status).await;
        assert_eq!(latest.rejoin_fence().unwrap(), creation_fence);
        let result_message_id = latest.parent_message_id.as_deref().unwrap();
        let result_message = runtime
            .storage()
            .read_message_by_id(result_message_id)
            .unwrap()
            .unwrap();
        assert_eq!(result_message.kind, MessageKind::TaskResult);
        assert!(result_message.turn_id.is_some());
        assert_ne!(
            result_message.turn_id.as_deref(),
            Some(parent_turn_id.as_str())
        );
        let metadata = result_message.metadata.as_ref().unwrap();
        assert_eq!(metadata["task_id"], created.id);
        assert_eq!(
            metadata["task_detail"]["parent_turn_id"],
            creation_fence.source.parent_turn_id().unwrap()
        );
        assert!(metadata["task_detail"]
            .get("rejoin_obligation_id")
            .is_none());
        assert!(metadata["task_detail"].get("rejoin_generation").is_none());
        assert_eq!(
            TaskRecord::creator_generation(&created.id, &metadata["task_detail"]),
            Some(creation_fence.generation)
        );
        let settlement = runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(result_message_id)
            .unwrap()
            .unwrap();
        assert_eq!(settlement.task_id, created.id);
        assert_eq!(settlement.message_id, result_message.id);
        assert_eq!(settlement.source, creation_fence.source);
        assert_eq!(settlement.rejoin_generation, creation_fence.generation);
        assert_eq!(
            settlement.state,
            TaskResultSettlementState::PersistedPending
        );
        let condition = runtime
            .storage()
            .latest_wait_conditions()
            .unwrap()
            .into_iter()
            .find(|condition| condition.id == registration.condition.id)
            .unwrap();
        assert_eq!(condition.status, WaitConditionStatus::Triggered);
        assert_eq!(condition.trigger_message_id(), Some(result_message_id));

        let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
        else {
            panic!("real command result must resume its explicit waiter");
        };
        assert_eq!(scheduled.message.id, result_message.id);
        assert!(scheduled.scheduler_decision.model_reentry);
        let execution = runtime
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        assert!(matches!(
            &execution.open_attempt().unwrap().source.identity,
            ExecutionSourceIdentity::TriggeredWait { .. }
        ));
        let message = scheduled.message;
        let terminal = runtime
            .process_message_with_plan_deferred(
                message.clone(),
                scheduled.dispatch_plan,
                &scheduled.scheduler_decision,
            )
            .await
            .unwrap();
        assert!(runtime
            .commit_queue_terminal_settlement(
                QueueEntryRecord {
                    message_id: message.id.clone(),
                    agent_id: message.agent_id,
                    priority: message.priority,
                    status: QueueEntryStatus::Processed,
                    created_at: message.created_at,
                    updated_at: Utc::now(),
                },
                Vec::new(),
                true,
                Some(&terminal),
            )
            .await
            .unwrap());
        let settled = runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(result_message_id)
            .unwrap()
            .unwrap();
        assert_eq!(settled.result_identity, settlement.result_identity);
        assert_eq!(settled.source, creation_fence.source);
        assert_eq!(settled.state, TaskResultSettlementState::Settled);
        assert_eq!(
            settled.disposition,
            Some(TaskResultSettlementDisposition::ModelDelivered)
        );
        assert_eq!(
            runtime
                .task_record(&created.id)
                .await
                .unwrap()
                .unwrap()
                .rejoin_fence()
                .unwrap(),
            creation_fence
        );
        let turns = runtime.storage().read_recent_turns(1).unwrap();
        assert_eq!(turns[0].turn_id, result_message.turn_id.unwrap());
        assert!(turns[0].input_message_ids.contains(&message.id));
        assert!(turns[0].terminal.is_some());
    }
}

#[tokio::test]
async fn real_command_final_wait_report_does_not_suppress_exact_wait_reentry() {
    Box::pin(real_command_final_wait_report_reentry_case(false)).await;
}

#[tokio::test]
async fn real_command_final_wait_report_preserves_same_owner_task_result_reentry() {
    Box::pin(real_command_final_wait_report_reentry_case(true)).await;
}

async fn real_command_final_wait_report_reentry_case(work_item_owned: bool) {
    use crate::{
        domain::execution_protocol::{
            ExecutionAttemptState, ExecutionBinding, ExecutionSourceIdentity,
        },
        provider::{
            AgentProvider, ConversationMessage, ModelBlock, ModelToolCallKind, ProviderTurnRequest,
            ProviderTurnResponse,
        },
        runtime::scheduler_executor::{RunLoopPoll, ScheduledMessage, SchedulerDecisionExecutor},
        runtime_db::task_result_settlement::{
            TaskResultSettlementDisposition, TaskResultSettlementState,
        },
        types::{
            AdmissionContext, BriefKind, MessageDeliverySurface, QueueEntryRecord,
            QueueEntryStatus, ToolExecutionStatus, WaitConditionKind, WaitConditionStatus,
            WakeSource,
        },
    };

    const WAIT_REPORT: &str = "Waiting for the gated command to finish.";

    #[derive(Default)]
    struct FinalWaitCommandProvider {
        calls: Mutex<usize>,
        task_id: Mutex<Option<String>>,
    }

    #[async_trait]
    impl AgentProvider for FinalWaitCommandProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            let mut calls = self.calls.lock().await;
            *calls += 1;
            let blocks = match *calls {
                1 => {
                    assert!(request.tools.iter().any(|tool| tool.name == "ExecCommand"));
                    vec![ModelBlock::ToolUse {
                        id: "final-wait-command".into(),
                        name: "ExecCommand".into(),
                        input: json!({
                            "cmd": "while [ ! -f command-final-wait-release ]; do sleep 0.01; done; printf command-final-wait-output",
                            "shell": "sh",
                            "login": false,
                            "yield_time_ms": 0
                        }),
                        kind: ModelToolCallKind::Function,
                        provider_data: None,
                    }]
                }
                2 => {
                    assert!(request.tools.iter().any(|tool| tool.name == "WaitFor"));
                    let result = request
                        .conversation
                        .iter()
                        .filter_map(|message| match message {
                            ConversationMessage::UserToolResults(results) => Some(results),
                            _ => None,
                        })
                        .flatten()
                        .find(|result| result.tool_use_id == "final-wait-command")
                        .expect("ExecCommand must return its real managed task");
                    assert!(!result.is_error, "{}", result.content);
                    let task_id = result
                        .content
                        .lines()
                        .find_map(|line| line.strip_prefix("Task: "))
                        .expect("gated command must be promoted")
                        .to_string();
                    *self.task_id.lock().await = Some(task_id.clone());
                    vec![ModelBlock::ToolUse {
                        id: "final-wait-exact-task".into(),
                        name: "WaitFor".into(),
                        input: json!({
                            "wake": "task_result",
                            "resource": task_id,
                            "reason": "wait for the real gated command",
                            "delivery": "final"
                        }),
                        kind: ModelToolCallKind::Function,
                        provider_data: None,
                    }]
                }
                3 => vec![ModelBlock::Text {
                    text: WAIT_REPORT.into(),
                }],
                4 => vec![ModelBlock::Text {
                    text: "The command completed after the waiting report.".into(),
                }],
                _ => panic!("command exact wait must reenter the provider only once"),
            };
            Ok(ProviderTurnResponse {
                normalized_token_usage: None,
                blocks,
                stop_reason: None,
                input_tokens: 10,
                output_tokens: 10,
                cache_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            })
        }
    }

    async fn process_claimed(runtime: &RuntimeHandle, scheduled: ScheduledMessage) {
        let message = scheduled.message;
        let terminal = runtime
            .process_message_with_plan_deferred(
                message.clone(),
                scheduled.dispatch_plan,
                &scheduled.scheduler_decision,
            )
            .await
            .unwrap();
        assert_eq!(
            terminal.terminal.kind,
            crate::types::TurnTerminalKind::Completed,
            "unexpected command lifecycle terminal: {:#?}",
            terminal.terminal
        );
        assert!(runtime
            .commit_queue_terminal_settlement(
                QueueEntryRecord {
                    message_id: message.id,
                    agent_id: message.agent_id,
                    priority: message.priority,
                    status: QueueEntryStatus::Processed,
                    created_at: message.created_at,
                    updated_at: Utc::now(),
                },
                Vec::new(),
                true,
                Some(&terminal),
            )
            .await
            .unwrap());
    }

    Box::pin(async {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let provider = Arc::new(FinalWaitCommandProvider::default());
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider.clone(),
            "default".into(),
            ContextConfig {
                // Exercise lifecycle settlement, not continuation prompt-budget limits.
                prompt_budget_estimated_tokens: 128_000,
                turn_projection_min_budget: 128_000,
                turn_projection_max_budget: 128_000,
                compaction_trigger_estimated_tokens: 128_000,
                ..crate::runtime::tests::support::context_config()
            },
        )
        .unwrap();
        crate::runtime::tests::support::isolate_test_user_home(&runtime);
        let work_item = if work_item_owned {
            Some(
                runtime
                    .create_work_item("command final wait owner".into(), None, None, Vec::new())
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let expected_work_item_id = work_item.as_ref().map(|record| record.id.as_str());
        let mut creation_message = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("control".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "Run the gated command and publish a final waiting report.".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        );
        creation_message.work_item_id = work_item.as_ref().map(|record| record.id.clone());
        runtime.enqueue(creation_message.clone()).await.unwrap();
        let RunLoopPoll::Message(creation) = SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
        else {
            panic!("operator input must start the command creation turn");
        };
        assert_eq!(creation.message.id, creation_message.id);
        Box::pin(process_claimed(&runtime, creation)).await;
        assert_eq!(*provider.calls.lock().await, 3);

        let task_id = provider.task_id.lock().await.clone().unwrap();
        let created = wait_for_latest_task(&runtime, &task_id, TaskStatus::Running).await;
        assert_eq!(created.status, TaskStatus::Running);
        assert_eq!(created.work_item_id.as_deref(), expected_work_item_id);
        let creation_fence = created.rejoin_fence().unwrap();
        assert_eq!(creation_fence.obligation_id, task_id);
        assert_eq!(creation_fence.generation, 1);
        let creation_turn = runtime
            .storage()
            .read_turn_by_id(creation_fence.source.parent_turn_id().unwrap())
            .unwrap()
            .unwrap();
        assert!(creation_turn
            .input_message_ids
            .contains(&creation_message.id));
        assert!(creation_turn.terminal.is_some());
        let briefs = runtime
            .storage()
            .read_briefs_by_ids(&creation_turn.produced_brief_ids)
            .unwrap();
        let reports = briefs
            .iter()
            .filter(|brief| brief.kind == BriefKind::Result && brief.text == WAIT_REPORT)
            .collect::<Vec<_>>();
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports[0].turn_id.as_deref(),
            Some(creation_fence.source.parent_turn_id().unwrap())
        );
        assert!(reports[0].finalizes_assistant_round_id.is_some());
        let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
        assert_eq!(
            tools
                .iter()
                .filter(|tool| {
                    tool.tool_name == "WaitFor" && tool.status == ToolExecutionStatus::Success
                })
                .count(),
            1
        );
        let waits = runtime
            .storage()
            .active_wait_conditions_for_agent("default")
            .unwrap();
        assert_eq!(waits.len(), 1);
        let wait = &waits[0];
        assert_eq!(wait.kind, WaitConditionKind::Task);
        assert_eq!(wait.status, WaitConditionStatus::Active);
        assert_eq!(wait.work_item_id.as_deref(), expected_work_item_id);
        assert_eq!(
            wait.turn_id.as_deref(),
            Some(creation_fence.source.parent_turn_id().unwrap())
        );
        assert!(wait.wake_sources.iter().any(|source| {
            matches!(source, WakeSource::TaskResult { task_id: exact } if exact == &task_id)
        }));

        std::fs::write(workspace.path().join("command-final-wait-release"), "").unwrap();
        let latest = wait_for_latest_task(&runtime, &task_id, TaskStatus::Completed).await;
        assert_eq!(latest.rejoin_fence().unwrap(), creation_fence);
        assert_eq!(latest.work_item_id.as_deref(), expected_work_item_id);
        let result_message_id = latest.parent_message_id.as_ref().unwrap();
        let pending = runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(result_message_id)
            .unwrap()
            .unwrap();
        assert_eq!(pending.state, TaskResultSettlementState::PersistedPending);
        assert_eq!(pending.task_id, task_id);
        assert_eq!(pending.source, creation_fence.source);
        let triggered = runtime
            .storage()
            .latest_wait_conditions()
            .unwrap()
            .into_iter()
            .find(|condition| condition.id == wait.id)
            .unwrap();
        assert_eq!(triggered.status, WaitConditionStatus::Triggered);
        assert_eq!(
            triggered.trigger_message_id(),
            Some(result_message_id.as_str())
        );

        let RunLoopPoll::Message(reentry) = SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
        else {
            panic!("final waiting report must not suppress the command's exact waiter");
        };
        assert_eq!(reentry.message.id, *result_message_id);
        assert_eq!(reentry.message.kind, MessageKind::TaskResult);
        assert_eq!(
            reentry.message.work_item_id.as_deref(),
            expected_work_item_id
        );
        assert!(reentry.scheduler_decision.model_reentry);
        let execution = runtime
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        let attempt = execution.open_attempt().unwrap();
        assert_eq!(attempt.state, ExecutionAttemptState::Open);
        assert_eq!(attempt.source_message_id.as_ref(), Some(result_message_id));
        if let Some(work_item_id) = expected_work_item_id {
            assert_eq!(
                attempt.admitted_fences.rejoin.as_ref(),
                Some(&creation_fence)
            );
            assert!(matches!(
                &attempt.source.identity,
                ExecutionSourceIdentity::TaskResult {
                    task_id: claimed_task_id,
                    result_message_id: claimed_message_id,
                } if claimed_task_id == &task_id && claimed_message_id == result_message_id
            ));
            assert_eq!(
                attempt.binding,
                ExecutionBinding::for_work_item("default", work_item_id)
            );
        } else {
            assert_eq!(attempt.admitted_fences.rejoin, None);
            assert!(matches!(
                &attempt.source.identity,
                ExecutionSourceIdentity::TriggeredWait { wait_id, trigger_message_id, .. }
                    if wait_id == &wait.id && trigger_message_id == result_message_id
            ));
        }
        let resolved = runtime
            .storage()
            .latest_wait_conditions()
            .unwrap()
            .into_iter()
            .find(|condition| condition.id == wait.id)
            .unwrap();
        assert_eq!(resolved.status, WaitConditionStatus::Resolved);
        assert_eq!(
            resolved.trigger_message_id(),
            Some(result_message_id.as_str())
        );
        assert_eq!(resolved.work_item_id.as_deref(), expected_work_item_id);
        assert_eq!(resolved.turn_id, wait.turn_id);
        assert!(resolved.wake_sources.iter().any(|source| {
            matches!(source, WakeSource::TaskResult { task_id: exact } if exact == &task_id)
        }));
        Box::pin(process_claimed(&runtime, reentry)).await;
        assert_eq!(*provider.calls.lock().await, 4);

        let settled = runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(result_message_id)
            .unwrap()
            .unwrap();
        assert_eq!(settled.result_identity, pending.result_identity);
        assert_eq!(settled.task_id, task_id);
        assert_eq!(settled.source, creation_fence.source);
        assert_eq!(settled.rejoin_generation, creation_fence.generation);
        assert_eq!(settled.state, TaskResultSettlementState::Settled);
        assert_eq!(
            settled.disposition,
            Some(TaskResultSettlementDisposition::ModelDelivered)
        );
        assert_eq!(
            runtime
                .task_record(&task_id)
                .await
                .unwrap()
                .unwrap()
                .rejoin_fence()
                .unwrap(),
            creation_fence
        );
        let turns = runtime.storage().read_recent_turns(10).unwrap();
        assert_eq!(
            turns
                .iter()
                .filter(|turn| turn.input_message_ids.contains(result_message_id))
                .count(),
            1
        );
        let result_turn = turns
            .iter()
            .find(|turn| turn.input_message_ids.contains(result_message_id))
            .unwrap();
        assert_ne!(
            result_turn.turn_id,
            creation_fence.source.parent_turn_id().unwrap()
        );
        assert!(result_turn.terminal.is_some());
        assert!(matches!(
            SchedulerDecisionExecutor::new(&runtime)
                .poll()
                .await
                .unwrap(),
            RunLoopPoll::Idle
        ));
        assert_eq!(*provider.calls.lock().await, 4);
    })
    .await;
}

#[tokio::test]
async fn command_task_retention_truncation_does_not_fail_execution() {
    let (_home, host) = crate::runtime::http_test_support::test_host();
    let runtime = host.default_runtime().await.unwrap();
    let (service, monitor, samples) = host.start_low_disk_monitor_fixture().await;
    let spec = command_spec(false, false);
    let mut resolved = resolved_command(&runtime, &spec).await;
    let policy = CommandTaskOutputPolicy {
        retention_bytes: 4 * 1024,
        execution_quota_bytes: 64 * 1024,
    };
    resolved.output_policy = policy;
    let stdout = "A".repeat(3_000);
    let stderr = "Z".repeat(3_000);
    let task = runtime
        .register_command_task(
            "bounded output".into(),
            resolved,
            running_command(FakeRunningProcess::completed(0), &stdout, &stderr),
            AuthorityClass::OperatorInstruction,
            false,
            CapturedOutput::new(policy),
        )
        .await
        .unwrap();

    let latest = wait_for_latest_task(&runtime, &task.id, TaskStatus::Completed).await;
    let detail = latest.detail.as_ref().expect("terminal detail");
    let capture = detail["output_capture"]
        .as_object()
        .expect("output capture");
    assert_eq!(capture["emitted_bytes"].as_u64(), Some(6_000));
    assert_eq!(capture["decoded_bytes"].as_u64(), Some(6_000));
    assert_eq!(capture["retained_bytes"].as_u64(), Some(3_840));
    assert_eq!(capture["dropped_bytes"].as_u64(), Some(2_160));
    assert_eq!(capture["truncated"].as_bool(), Some(true));
    assert!(capture.get("failure_code").is_none());
    service.request_shutdown().unwrap();
    monitor.await.unwrap();
    assert_eq!(samples.load(std::sync::atomic::Ordering::SeqCst), 1);

    let output_path = detail["output_path"].as_str().expect("output path");
    assert!(Path::new(output_path).is_absolute());
    let status = runtime.task_status_snapshot(&task.id).await.unwrap();
    assert_eq!(
        status
            .command
            .as_ref()
            .and_then(|command| command.output_path.as_deref()),
        Some(output_path)
    );
    let artifact = tokio::fs::read(output_path).await.unwrap();
    assert!(artifact.len() as u64 <= policy.retention_bytes);
    assert!(artifact.starts_with(&"A".repeat(2_816).into_bytes()));
    assert!(artifact.ends_with(&"Z".repeat(1_024).into_bytes()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = std::fs::metadata(output_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "command output captures must stay private");
    }
}

#[tokio::test]
async fn promoted_command_task_seeds_bounded_raw_head_and_tail() {
    let (_home, _workspace, runtime) = test_runtime();
    let spec = command_spec(false, false);
    let mut resolved = resolved_command(&runtime, &spec).await;
    let policy = CommandTaskOutputPolicy {
        retention_bytes: 4 * 1024,
        execution_quota_bytes: 64 * 1024,
    };
    resolved.output_policy = policy;
    let mut captured = CapturedOutput::new(policy);
    captured.push(&OutputChunk {
        stream: OutputStream::Stdout,
        text: "A".repeat(3_000),
        bytes: vec![b'A'; 3_000],
    });
    captured.push(&OutputChunk {
        stream: OutputStream::Stderr,
        text: "Z".repeat(3_000),
        bytes: vec![b'Z'; 3_000],
    });
    let task = runtime
        .register_command_task(
            "promoted bounded output".into(),
            resolved,
            running_command(FakeRunningProcess::completed(0), "", ""),
            AuthorityClass::OperatorInstruction,
            true,
            captured,
        )
        .await
        .unwrap();

    let latest = wait_for_latest_task(&runtime, &task.id, TaskStatus::Completed).await;
    let detail = latest.detail.as_ref().expect("terminal detail");
    assert_eq!(
        detail["output_capture"]["emitted_bytes"].as_u64(),
        Some(6_000)
    );
    assert_eq!(
        detail["output_capture"]["dropped_bytes"].as_u64(),
        Some(2_160)
    );
    let output_path = detail["output_path"].as_str().expect("output path");
    let artifact = tokio::fs::read(output_path).await.unwrap();
    assert!(artifact.len() as u64 <= policy.retention_bytes);
    assert!(artifact.starts_with(&"A".repeat(2_816).into_bytes()));
    assert!(artifact.ends_with(&"Z".repeat(1_024).into_bytes()));
}

#[test]
fn dropped_bytes_use_raw_emitted_bytes_not_lossy_utf8_size() {
    let policy = CommandTaskOutputPolicy {
        retention_bytes: 4 * 1024,
        execution_quota_bytes: 64 * 1024,
    };
    let bytes = vec![0xff; 3];
    let mut captured = CapturedOutput::new(policy);
    captured.push(&OutputChunk {
        stream: OutputStream::Stdout,
        text: String::from_utf8_lossy(&bytes).into_owned(),
        bytes,
    });
    captured.apply_persistence(1, true);

    assert_eq!(captured.emitted_bytes, 3);
    assert_eq!(captured.decoded_bytes, 9);
    assert_eq!(captured.dropped_bytes, 2);
}

#[test]
fn output_write_error_classification_uses_the_os_error() {
    let full = classify_output_write_error(&std::io::Error::from_raw_os_error(libc::ENOSPC));
    let io = classify_output_write_error(&std::io::Error::from_raw_os_error(libc::EIO));

    assert_eq!(full.code, CommandTaskOutputFailureCode::LowDiskSpace);
    assert!(full.message.contains("filesystem is full"));
    assert_eq!(
        io.code,
        CommandTaskOutputFailureCode::OutputPersistenceFailed
    );
}

#[test]
fn legacy_output_capture_disk_waterline_evidence_remains_readable() {
    let historical = json!({
        "emitted_bytes": 100,
        "decoded_bytes": 100,
        "retained_bytes": 0,
        "dropped_bytes": 100,
        "retention_limit_bytes": 4096,
        "execution_quota_bytes": 65536,
        "truncated": true,
        "failure_code": "low_disk_space",
        "available_disk_bytes": 500,
        "required_free_disk_bytes": 1000,
    });
    let snapshot: CommandTaskOutputCaptureSnapshot =
        serde_json::from_value(historical.clone()).unwrap();

    assert_eq!(
        snapshot.failure_code,
        Some(CommandTaskOutputFailureCode::LowDiskSpace)
    );
    assert_eq!(snapshot.available_disk_bytes, Some(500));
    assert_eq!(snapshot.required_free_disk_bytes, Some(1000));
    assert_eq!(serde_json::to_value(snapshot).unwrap(), historical);
}

#[tokio::test]
async fn command_task_execution_output_quota_is_a_typed_failure() {
    let (_home, host) = crate::runtime::http_test_support::test_host();
    let runtime = host.default_runtime().await.unwrap();
    let (service, monitor, samples) = host.start_low_disk_monitor_fixture().await;
    let spec = command_spec(false, false);
    let mut resolved = resolved_command(&runtime, &spec).await;
    let policy = CommandTaskOutputPolicy {
        retention_bytes: 4 * 1024,
        execution_quota_bytes: 4 * 1024,
    };
    resolved.output_policy = policy;
    let stdout = "Q".repeat(8 * 1024);
    let process = FakeRunningProcess::pending();
    let task = runtime
        .register_command_task(
            "quota output".into(),
            resolved,
            running_command(process.clone(), &stdout, ""),
            AuthorityClass::OperatorInstruction,
            false,
            CapturedOutput::new(policy),
        )
        .await
        .unwrap();

    let latest = wait_for_latest_task(&runtime, &task.id, TaskStatus::Failed).await;
    let detail = latest.detail.as_ref().expect("terminal detail");
    assert_eq!(
        detail["output_capture"]["failure_code"].as_str(),
        Some("output_limit_exceeded")
    );
    assert_eq!(
        detail["output_capture"]["emitted_bytes"].as_u64(),
        Some(8 * 1024)
    );
    assert!(detail["error"]
        .as_str()
        .expect("typed output failure")
        .contains("execution output quota"));
    assert_eq!(
        process.stop_signals.lock().await.as_slice(),
        [StopSignal::Graceful]
    );
    service.request_shutdown().unwrap();
    monitor.await.unwrap();
    assert_eq!(samples.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn command_task_output_open_errno_is_typed_and_serves_bounded_fallback() {
    let (_home, _workspace, runtime) = test_runtime();
    let mut spec = command_spec(false, false);
    spec.max_output_tokens = Some(256);
    let stdout = format!("drained output: {}", "x".repeat(32 * 1024));
    for (errno, code) in [
        (libc::ENOSPC, CommandTaskOutputFailureCode::LowDiskSpace),
        (
            libc::EIO,
            CommandTaskOutputFailureCode::OutputPersistenceFailed,
        ),
    ] {
        let mut resolved = resolved_command(&runtime, &spec).await;
        resolved.output_open_errno = Some(errno);
        let policy = resolved.output_policy;
        let process = FakeRunningProcess::pending();
        let task = runtime
            .register_command_task(
                format!("failed output open ({errno})"),
                resolved,
                running_command(process.clone(), &stdout, ""),
                AuthorityClass::OperatorInstruction,
                false,
                CapturedOutput::new(policy),
            )
            .await
            .unwrap();

        wait_for_latest_task(&runtime, &task.id, TaskStatus::Failed).await;
        assert_eq!(
            process.stop_signals.lock().await.as_slice(),
            [StopSignal::Graceful]
        );
        let output = runtime.task_output(&task.id, false, 0).await.unwrap().task;
        let capture = output.output_capture.unwrap();
        assert_eq!(capture.failure_code, Some(code));
        assert_eq!(capture.emitted_bytes, stdout.len() as u64);
        assert_eq!(capture.retained_bytes, 0);
        assert!(capture.truncated);
        assert_eq!(capture.available_disk_bytes, None);
        assert_eq!(capture.required_free_disk_bytes, None);
        assert!(output.output_artifact.is_none());
        assert!(output.output_preview.starts_with("drained output: "));
        assert!(output.output_preview.len() < stdout.len());
    }
}

#[tokio::test]
async fn command_task_output_open_failure_still_drains_and_serves_fallback() {
    let (home, _workspace, runtime) = test_runtime();
    tokio::fs::write(home.path().join("task-output"), b"not a directory")
        .await
        .unwrap();
    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let task = runtime
        .register_command_task(
            "failed output open".into(),
            resolved,
            running_command(
                FakeRunningProcess::pending(),
                "stdout survived persistence failure",
                "",
            ),
            AuthorityClass::OperatorInstruction,
            false,
            CapturedOutput::default(),
        )
        .await
        .unwrap();

    let latest = wait_for_latest_task(&runtime, &task.id, TaskStatus::Failed).await;
    assert_eq!(
        latest.detail.as_ref().unwrap()["output_capture"]["failure_code"].as_str(),
        Some("output_persistence_failed")
    );
    assert!(task.detail.as_ref().unwrap()["output_path"].is_null());
    assert!(latest.detail.as_ref().unwrap()["output_path"].is_null());
    assert_eq!(
        latest.detail.as_ref().unwrap()["output_capture"]["emitted_bytes"].as_u64(),
        Some(35)
    );
    let output = runtime.task_output(&task.id, false, 0).await.unwrap();
    assert!(output
        .task
        .output_preview
        .contains("stdout survived persistence failure"));
    assert!(output.task.artifacts.is_empty());
    assert_eq!(output.task.output_artifact, None);
    assert!(!output
        .task
        .failure_artifact
        .as_ref()
        .unwrap()
        .metadata
        .contains_key("output_path"));
    assert_eq!(
        output
            .task
            .output_capture
            .as_ref()
            .and_then(|capture| capture.failure_code),
        Some(CommandTaskOutputFailureCode::OutputPersistenceFailed)
    );
    let status = runtime.task_status_snapshot(&task.id).await.unwrap();
    assert!(status.command.unwrap().output_path.is_none());
    let messages = runtime.storage().read_recent_messages(20).unwrap();
    let message = messages
        .iter()
        .find(|message| {
            message.kind == MessageKind::TaskResult
                && message.task_id.as_deref() == Some(task.id.as_str())
        })
        .unwrap();
    assert!(matches!(
        &message.body,
        MessageBody::Text { text } if text.contains("output_path: unavailable")
    ));
}

#[tokio::test]
async fn command_task_missing_output_file_keeps_summary_without_artifact() {
    let (_home, _workspace, runtime) = test_runtime();
    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let policy = resolved.output_policy;
    let task = runtime
        .register_command_task(
            "removed output file".into(),
            resolved,
            running_command(FakeRunningProcess::completed(7), "summary survives", ""),
            AuthorityClass::OperatorInstruction,
            false,
            CapturedOutput::new(policy),
        )
        .await
        .unwrap();
    let latest = wait_for_latest_task(&runtime, &task.id, TaskStatus::Failed).await;
    let path = latest.detail.as_ref().unwrap()["output_path"]
        .as_str()
        .unwrap();
    let available = runtime.task_output(&task.id, false, 0).await.unwrap();
    let artifact = available.task.output_artifact.expect("available artifact");
    assert_eq!(available.task.artifacts[artifact].path, path);
    assert_eq!(
        available.task.failure_artifact.unwrap().metadata["output_path"],
        path
    );
    tokio::fs::remove_file(path).await.unwrap();

    let output = runtime.task_output(&task.id, false, 0).await.unwrap();
    assert!(output.task.output_preview.contains("summary survives"));
    assert!(output.task.artifacts.is_empty());
    assert_eq!(output.task.output_artifact, None);
    assert!(!output
        .task
        .failure_artifact
        .unwrap()
        .metadata
        .contains_key("output_path"));
}

#[tokio::test]
async fn command_resolution_exposes_holon_agent_environment() {
    let (home, _workspace, runtime) = test_runtime();
    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let env = resolved_env(&resolved);
    let expected_home = home.path().to_string_lossy().into_owned();

    assert_eq!(env.get("HOLON_RUNTIME").map(String::as_str), Some("1"));
    assert_eq!(
        env.get("HOLON_AGENT_ID").map(String::as_str),
        Some("default")
    );
    assert_eq!(env.get("HOLON_AGENT_HOME"), Some(&expected_home));
    assert!(!env.contains_key("HOLON_EXTERNAL_TRIGGER_URL"));
    assert!(!env.contains_key("HOLON_EXTERNAL_TRIGGER_SCOPE"));
    assert!(!env.contains_key("HOLON_EXTERNAL_TRIGGER_DELIVERY_MODE"));
}

// --- command-task host HOLON_* isolation (#4937 AC3) ---

/// Host keys a long-lived `holon serve` may carry that a command task
/// must never inherit when the current turn does not set them.
const COMMAND_HOST_POLLUTION: &[&str] = &[
    "HOLON_CONTROL_TOKEN",
    "HOLON_EXTERNAL_TRIGGER_URL",
    "HOLON_CALLER_SOURCE_WORK_ITEM_ID",
    "HOLON_CALLER_SOURCE_TASK_ID",
];

/// Deployment keys polluted in the host environment: stripped like any
/// other `HOLON_*` key, then re-injected with this runtime's effective
/// values (#4937 review).
const COMMAND_DEPLOYMENT_POLLUTION: &[&str] =
    &["HOLON_HOME", "HOLON_SOCKET_PATH", "HOLON_HTTP_ADDR"];

struct CommandEnvGuard {
    snapshots: Vec<(String, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

/// Uses the crate-wide env lock so other env-mutating tests cannot
/// observe this pollution concurrently.
fn pollute_command_host_env() -> CommandEnvGuard {
    let lock = crate::test_env::lock_env();
    let mut snapshots = Vec::new();
    for key in COMMAND_HOST_POLLUTION
        .iter()
        .chain(COMMAND_DEPLOYMENT_POLLUTION)
    {
        snapshots.push((key.to_string(), std::env::var_os(key)));
        std::env::set_var(key, "host-polluted");
    }
    CommandEnvGuard {
        snapshots,
        _lock: lock,
    }
}

impl Drop for CommandEnvGuard {
    fn drop(&mut self) {
        for (key, original) in &self.snapshots {
            match original {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[tokio::test]
async fn command_task_env_strips_host_holon_keys_and_keeps_turn_values() {
    let (home, _workspace, runtime) = test_runtime();
    let _guard = pollute_command_host_env();

    let spec = CommandTaskSpec {
        cmd: "env".into(),
        workdir: None,
        shell: None,
        login: false,
        tty: false,
        yield_time_ms: 10,
        max_output_tokens: None,
        accepts_input: false,
        terminal_reentry: false,
    };
    let resolved = resolved_command(&runtime, &spec).await;
    let mut running = runtime
        .start_command_process(&resolved, None, crate::tool::names::EXEC_COMMAND)
        .await
        .expect("start command process");

    let mut output = String::new();
    while let Some(chunk) = running.output_rx.recv().await {
        output.push_str(&chunk.text);
    }
    let status = running
        .process
        .wait()
        .await
        .expect("wait for command process");
    assert!(status.success(), "env dump failed: {status}");

    let seen: std::collections::BTreeMap<String, String> = output
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();

    // The agent without work item, task, or trigger keeps only the
    // current agent/turn values; polluted host keys must not pass through.
    for key in COMMAND_HOST_POLLUTION {
        assert!(
            !seen.contains_key(*key),
            "command task inherited polluted host key `{key}`: {seen:?}"
        );
    }
    assert_eq!(seen.get("HOLON_RUNTIME").map(String::as_str), Some("1"));
    assert_eq!(
        seen.get("HOLON_AGENT_ID").map(String::as_str),
        Some("default")
    );
    let expected_home = home.path().to_string_lossy().into_owned();
    assert_eq!(
        seen.get("HOLON_AGENT_HOME").map(String::as_str),
        Some(expected_home.as_str())
    );
    // Deployment keys are stripped from the host and re-injected with
    // this runtime's effective values; unconfigured keys stay absent.
    assert_eq!(
        seen.get("HOLON_HOME").map(String::as_str),
        Some(expected_home.as_str())
    );
    assert!(!seen.contains_key("HOLON_SOCKET_PATH"));
    assert!(!seen.contains_key("HOLON_HTTP_ADDR"));
    assert!(!seen.contains_key("HOLON_CALLER_AGENT_ID"));
    assert!(!seen.contains_key("HOLON_EXTERNAL_TRIGGER_URL"));
    assert!(seen.contains_key("PATH"));
}

#[tokio::test]
async fn command_resolution_injects_runtime_deployment_env() {
    let (home, _workspace, runtime) = test_runtime();
    let _guard = pollute_command_host_env();

    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let env = resolved_env(&resolved);
    let expected_home = home.path().to_string_lossy().into_owned();

    // The polluted host HOLON_HOME is stripped and replaced with this
    // runtime's effective home, so a nested `holon` CLI targets this
    // runtime instead of a wrong default home (#4937).
    assert_eq!(env.get("HOLON_HOME"), Some(&expected_home));
    // Socket/http deployment keys are injected only when configured; the
    // test runtime configures neither, so the polluted values stay gone.
    assert!(!env.contains_key("HOLON_SOCKET_PATH"));
    assert!(!env.contains_key("HOLON_HTTP_ADDR"));
}

#[tokio::test]
async fn command_resolution_exposes_external_trigger_url_when_available() {
    let (_home, _workspace, runtime) = test_runtime();
    let capability = runtime
        .default_external_trigger(CallbackDeliveryMode::EnqueueMessage)
        .await
        .unwrap();

    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let env = resolved_env(&resolved);

    assert_eq!(
        env.get("HOLON_EXTERNAL_TRIGGER_URL"),
        Some(&capability.trigger_url)
    );
    assert!(!env.contains_key("HOLON_EXTERNAL_TRIGGER_SCOPE"));
    assert!(!env.contains_key("HOLON_EXTERNAL_TRIGGER_DELIVERY_MODE"));
}

#[tokio::test]
async fn command_resolution_includes_agent_external_trigger_url() {
    let (_home, _workspace, runtime) = test_runtime();
    let work = runtime
        .create_work_item("wait for scoped callback".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    let capability = runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await
        .unwrap();

    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let env = resolved_env(&resolved);

    assert_eq!(
        env.get("HOLON_EXTERNAL_TRIGGER_URL").map(String::as_str),
        Some(capability.trigger_url.as_str())
    );
}

#[tokio::test]
async fn cancellation_after_partial_output_persists_terminal_detail() {
    let (_home, _workspace, runtime) = test_runtime();
    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let tool_context = crate::observability::TraceContext::new_root(true);
    let process = FakeRunningProcess::pending();
    let task = runtime
        .register_command_task(
            "cancel with output".into(),
            resolved,
            traced_running_command(
                process.clone(),
                "partial stdout\n",
                "partial stderr\n",
                &tool_context,
                crate::tool::names::EXEC_COMMAND,
            ),
            AuthorityClass::OperatorInstruction,
            false,
            CapturedOutput::default(),
        )
        .await
        .unwrap();

    let handle = {
        let mut handles = runtime.inner.task_handles.lock().await;
        match handles.get_mut(&task.id) {
            Some(ManagedTaskHandle::Command(handle)) => handle
                .cancel_tx
                .take()
                .expect("command task should expose cancel sender"),
            _ => panic!("command task handle should exist"),
        }
    };
    handle.send(()).unwrap();

    let latest = wait_for_latest_task(&runtime, &task.id, TaskStatus::Cancelled).await;
    let detail = latest.detail.as_ref().expect("terminal detail");
    assert_eq!(detail["terminal_snapshot_ready"].as_bool(), Some(true));
    assert_eq!(detail["cancel_requested"].as_bool(), Some(true));
    assert_eq!(
        detail["cancelled_reason"].as_str(),
        Some("cancel_requested")
    );
    assert_eq!(
        process.stop_signals.lock().await.as_slice(),
        [StopSignal::Graceful]
    );
    assert_eq!(detail["force_stop_requested"].as_bool(), None);
    assert!(detail["output_summary"]
        .as_str()
        .expect("output summary")
        .contains("partial stdout"));
    let output_path = detail["output_path"].as_str().expect("output path");
    assert_output_file_contains(Path::new(output_path), "partial stderr");

    let trace = crate::observability::recent_trace(&tool_context.trace_id).expect("command trace");
    for name in ["holon.tool.child_process", "holon.tool.output_collect"] {
        let span = trace
            .spans
            .iter()
            .find(|span| span.name == name)
            .unwrap_or_else(|| panic!("missing {name} span"));
        assert_eq!(
            span.parent_span_id.as_deref(),
            Some(tool_context.span_id.as_str())
        );
        assert_eq!(span.status, crate::observability::TraceSpanStatus::Error);
        assert_eq!(span.attributes.outcome.as_deref(), Some("cancelled"));
    }
}

#[tokio::test]
async fn force_stop_persists_distinct_cancel_metadata() {
    let (_home, _workspace, runtime) = test_runtime();
    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let process = FakeRunningProcess::pending();
    let task = runtime
        .register_command_task(
            "force stop with output".into(),
            resolved,
            running_command(process.clone(), "before force stop\n", ""),
            AuthorityClass::OperatorInstruction,
            false,
            CapturedOutput::default(),
        )
        .await
        .unwrap();

    let handle = {
        let mut handles = runtime.inner.task_handles.lock().await;
        match handles.get_mut(&task.id) {
            Some(ManagedTaskHandle::Command(handle)) => handle
                .force_stop_tx
                .take()
                .expect("command task should expose force-stop sender"),
            _ => panic!("command task handle should exist"),
        }
    };
    handle.send(()).unwrap();

    let latest = wait_for_latest_task(&runtime, &task.id, TaskStatus::Cancelled).await;
    let detail = latest.detail.as_ref().expect("terminal detail");
    assert_eq!(detail["cancel_requested"].as_bool(), Some(true));
    assert_eq!(detail["force_stop_requested"].as_bool(), Some(true));
    assert_eq!(
        detail["cancelled_reason"].as_str(),
        Some("force_stop_requested")
    );
    assert_eq!(
        process.stop_signals.lock().await.as_slice(),
        [StopSignal::Force]
    );
    assert!(detail["output_summary"]
        .as_str()
        .expect("output summary")
        .contains("before force stop"));
}

#[tokio::test]
async fn process_poll_failure_cleans_handle_and_persists_failed_terminal_state() {
    let (_home, _workspace, runtime) = test_runtime();
    let spec = command_spec(false, false);
    let resolved = resolved_command(&runtime, &spec).await;
    let task = runtime
        .register_command_task(
            "poll failure".into(),
            resolved,
            running_command(FakeRunningProcess::failing_status("poll exploded"), "", ""),
            AuthorityClass::OperatorInstruction,
            false,
            CapturedOutput::default(),
        )
        .await
        .unwrap();

    let latest = wait_for_latest_task(&runtime, &task.id, TaskStatus::Failed).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if !runtime
                .inner
                .task_handles
                .lock()
                .await
                .contains_key(&task.id)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("task handle should be removed after failed terminal state is persisted");
    let detail = latest.detail.as_ref().expect("failed detail");
    assert_eq!(detail["terminal_snapshot_ready"].as_bool(), Some(true));
    assert!(detail["error"]
        .as_str()
        .expect("failure error")
        .contains("failed to query command status"));

    let events = runtime.inner.storage.read_recent_events(20).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "command_task_terminal_persisted"
            && event.data["task_id"].as_str() == Some(task.id.as_str())
            && event.data["status"].as_str() == Some("failed")
    }));
    assert!(!events
        .iter()
        .any(|event| event.kind == "command_task_running_persisted"));
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                event.kind == "task_status_updated"
                    && event.data["task_id"].as_str() == Some(task.id.as_str())
                    && event.data["status"].as_str() == Some("running")
            })
            .count(),
        1
    );
}

#[tokio::test]
async fn task_input_rejects_terminal_command_task_without_dropping_input_metadata() {
    let (_home, _workspace, runtime) = test_runtime();
    let spec = command_spec(true, false);
    let mut resolved = resolved_command(&runtime, &spec).await;
    resolved.output_path = runtime.command_task_output_path("terminal-input").unwrap();
    let task = task_record(
        "terminal-input",
        TaskStatus::Completed,
        "terminal input",
        &resolved,
        true,
        false,
    );
    runtime.inner.storage.append_task(&task).unwrap();
    runtime.inner.runtime_db.tasks().upsert(&task).unwrap();

    let result = runtime.task_input(&task.id, "hello\n").await.unwrap();

    assert!(!result.accepted_input);
    assert_eq!(result.task.status, TaskStatus::Completed);
    assert_eq!(result.input_target, None);
    assert_eq!(result.bytes_written, None);
    assert_eq!(
        result.summary_text.as_deref(),
        Some("task is not currently accepting input")
    );
    assert_eq!(
        result
            .task
            .command
            .as_ref()
            .and_then(|command| command.accepts_input),
        Some(false)
    );
    assert_eq!(
        result
            .task
            .command
            .as_ref()
            .and_then(|command| command.output_path.as_ref())
            .map(String::as_str),
        None
    );
}

#[tokio::test]
async fn resolve_command_task_rejects_nonexistent_workdir() {
    let (_home, workspace, runtime) = test_runtime();
    let nonexistent = workspace.path().join("does").join("not").join("exist");

    let mut spec = command_spec(false, false);
    spec.workdir = Some(nonexistent.to_string_lossy().into_owned());

    let result = runtime.resolve_command_task(&spec).await;
    assert!(
        result.is_err(),
        "resolving a command task with a nonexistent workdir should fail"
    );
    let err = result.unwrap_err();
    let tool_error = crate::tool::tool_error_from_anyhow(&err);
    assert_eq!(tool_error.kind, "workdir_not_found");
    assert!(
        tool_error
            .recovery_hint
            .as_deref()
            .is_some_and(|hint| hint.contains("existing directory")),
        "recovery hint should mention using an existing directory: {tool_error:?}"
    );
}

#[tokio::test]
async fn resolve_command_task_accepts_workdir_outside_execution_root() {
    let (_home, workspace, runtime) = test_runtime();
    // Create a directory outside the workspace root
    let outside_dir = workspace.path().parent().unwrap().join("outside_cwd");
    std::fs::create_dir_all(&outside_dir).unwrap();

    let mut spec = command_spec(false, false);
    spec.workdir = Some(outside_dir.to_string_lossy().into_owned());

    let resolved = resolved_command(&runtime, &spec).await;
    // The resolved workdir should point to the external directory, not the workspace root
    let resolved_canonical = std::fs::canonicalize(&resolved.workdir).unwrap();
    let outside_canonical = std::fs::canonicalize(&outside_dir).unwrap();
    assert_eq!(
        resolved_canonical, outside_canonical,
        "workdir outside execution_root should be accepted and resolve to the requested directory"
    );
    assert_ne!(
        resolved.workdir,
        workspace.path(),
        "workdir should not fall back to workspace root"
    );
}

#[tokio::test]
async fn command_trigger_projection_uses_prepared_root_and_retains_url_material() {
    let (_home, _workspace, runtime) = test_runtime();
    let capability = runtime
        .default_external_trigger(CallbackDeliveryMode::EnqueueMessage)
        .await
        .unwrap();
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE external_triggers RENAME TO command_trigger_forbidden; ALTER TABLE timers RENAME TO command_timers_forbidden; ALTER TABLE timer_wakes RENAME TO command_wakes_forbidden")?;
        Ok(())
    }).unwrap();
    let resolved = resolved_command(&runtime, &command_spec(false, false)).await;
    assert_eq!(
        resolved_env(&resolved).get("HOLON_EXTERNAL_TRIGGER_URL"),
        Some(&capability.trigger_url)
    );
    drop(resolved);
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE command_wakes_forbidden RENAME TO timer_wakes; ALTER TABLE command_timers_forbidden RENAME TO timers; ALTER TABLE command_trigger_forbidden RENAME TO external_triggers")?;
        Ok(())
    }).unwrap();
}
