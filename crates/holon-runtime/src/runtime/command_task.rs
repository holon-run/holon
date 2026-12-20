use std::{path::PathBuf, time::Duration};

use anyhow::{anyhow, Context, Result};
use serde_json::json;
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
#[error("foreground command executor unwound before task handoff")]
pub(crate) struct ForegroundCommandPanic;

#[derive(Debug, thiserror::Error)]
#[error("foreground command executor exited with unknown external outcome")]
pub(crate) struct ForegroundCommandExit {
    pub binding: Option<super::WorkItemExecutionBinding>,
    pub pending: crate::types::ToolExecutionRecord,
}

pub(crate) struct ExecCommandExecution {
    pub result: ExecCommandResult,
    pub capture: Option<crate::tool::spec::ExecCommandStreamCapture>,
}

enum ForegroundOutcome {
    Finished(ExecCommandExecution),
    Promote(RunningCommand, CapturedOutput),
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static COMMAND_EXIT: (bool, std::sync::Arc<tokio::sync::Barrier>);
}

#[cfg(test)]
async fn inject_command_exit(spawned: bool) {
    if let Ok((after_spawn, barrier)) = COMMAND_EXIT.try_with(Clone::clone) {
        if after_spawn == spawned {
            barrier.wait().await;
            barrier.wait().await;
            panic!("injected foreground command owner exit");
        }
    }
}

use crate::{
    system::{
        command_output::{
            read_output, BoundedOutputBuffer, BoundedOutputFile, OutputChunk, OutputStream,
        },
        process::ProcessNotStarted,
        CaptureSpec, ExecutionScopeKind, ExecutionSnapshot, ProcessEnvPolicy, ProcessHost,
        ProcessPurpose, ProcessRequest, ProgramInvocation, RunningProcess,
        RunningProcessExitStatus, StdioSpec, StopSignal,
    },
    tool::helpers::{
        command_cost_diagnostics, command_digest, command_display, command_preview,
        effective_tool_output_tokens, output_char_budget, truncate_output_with_flag, truncate_text,
    },
    tool::ToolError,
    types::{
        AuthorityClass, CommandCostDiagnostics, CommandTaskOutputCaptureSnapshot,
        CommandTaskOutputFailureCode, CommandTaskOutputPolicy, CommandTaskSpec,
        CommandTaskStatusSnapshot, ExecCommandDuplicatePolicy, ExecCommandOutcome,
        ExecCommandResult, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        TaskHandle, TaskKind, TaskRecord, TaskRecoverySpec, TaskStatus, ToolArtifactRef,
        HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV, HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV, HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
    },
};

use super::{task_state_reducer, RuntimeHandle};

#[path = "command_process_exit.rs"]
mod process_exit;
mod producer_actor;
mod producer_maintenance;
pub(super) use process_exit::OriginalCommandProcessExit;
pub(crate) use producer_actor::{execute_original_command_terminal, OriginalCommandTerminalRead};
pub(crate) use producer_maintenance::{FrozenCommandTaskTerminal, OriginalCommandTaskProducer};
#[path = "managed_process.rs"]
mod managed_process;
pub(super) use managed_process::OriginalManagedProcess;

const OUTPUT_CHANNEL_CAPACITY: usize = 64;
const INPUT_CHANNEL_CAPACITY: usize = 16;
const DEFAULT_STREAM_RETAINED_BYTES: usize = 8 * 1024 * 1024;
const COMBINED_TAIL_CHAR_LIMIT: usize = 256_000;
const PROCESS_STATUS_POLL_INTERVAL: Duration = Duration::from_millis(25);
// After the main process exits, only give readers a short grace period to
// deliver already-buffered output. Background children may inherit stdout/stderr
// and keep the pipes open long after the foreground command has completed.
const COLLECT_OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_millis(100);

pub(super) enum ManagedTaskHandle {
    Async(super::control_cancellation::SharedControlTaskHandle),
    Command(CommandTaskHandle),
}

pub(super) struct CommandTaskHandle {
    pub(super) cancel_tx: Option<super::control_cancellation::SharedControlSignal>,
    pub(super) force_stop_tx: Option<super::control_cancellation::SharedControlSignal>,
    pub(super) input_tx: mpsc::Sender<CommandTaskInputRequest>,
    pub(super) control_lease: Option<std::sync::Arc<super::control_cancellation::ControlJoinLease>>,
}

impl ManagedTaskHandle {
    pub(super) fn control_lease(
        &self,
    ) -> Option<std::sync::Arc<super::control_cancellation::ControlJoinLease>> {
        match self {
            Self::Async(handle) => Some(handle.lease()),
            Self::Command(handle) => handle.control_lease.clone(),
        }
    }
}

pub(super) struct CommandTaskInputRequest {
    pub(super) text: String,
    pub(super) response_tx: oneshot::Sender<Result<u64, String>>,
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedCommandTask {
    spec: CommandTaskSpec,
    workdir: PathBuf,
    output_path: PathBuf,
    execution: ExecutionSnapshot,
    env: Vec<(String, String)>,
    output_policy: CommandTaskOutputPolicy,
    #[cfg(test)]
    output_open_errno: Option<i32>,
}

impl ResolvedCommandTask {
    async fn open_output_file(
        &self,
        system: &crate::system::LocalSystem,
    ) -> Result<tokio::fs::File> {
        #[cfg(test)]
        if let Some(errno) = self.output_open_errno {
            return Err(std::io::Error::from_raw_os_error(errno))
                .context("failed to open command output");
        }
        system.open_output_file(&self.output_path).await
    }
}

pub(super) struct RunningCommand {
    process: Box<dyn RunningProcess>,
    process_responsibility: Option<std::sync::Arc<OriginalManagedProcess>>,
    output_rx: mpsc::Receiver<OutputChunk>,
    reader_handles: Vec<super::join_once::JoinOnce<()>>,
    trace: Option<RunningCommandTrace>,
}

impl RunningCommand {
    fn record_process_exit(&self) {
        if let Some(original) = &self.process_responsibility {
            original.record_successful_exit();
        }
    }
}

struct RunningCommandTrace {
    child_process_context: crate::observability::TraceContext,
    output_collect_context: crate::observability::TraceContext,
    parent_span_id: String,
    started_at: chrono::DateTime<chrono::Utc>,
    tool_name: String,
}

struct CommandTaskRunOutcome {
    cancelled: bool,
    cancel_requested: bool,
    force_stop_requested: bool,
    exit_status: RunningProcessExitStatus,
    process_completed_at: chrono::DateTime<chrono::Utc>,
    output_completed_at: chrono::DateTime<chrono::Utc>,
    output_failure: Option<CommandTaskOutputFailure>,
}

#[derive(Debug, Default)]
struct StreamCapture {
    retained: String,
    head_preview: String,
    head_preview_chars: usize,
    max_retained_bytes: usize,
    total_chars: usize,
    newline_count: usize,
    ends_with_newline: bool,
    capture_truncated: bool,
}

impl StreamCapture {
    fn new(max_retained_bytes: usize) -> Self {
        Self {
            max_retained_bytes,
            ..Self::default()
        }
    }

    fn effective_max_retained_bytes(&self) -> usize {
        if self.max_retained_bytes > 0 {
            self.max_retained_bytes
        } else {
            DEFAULT_STREAM_RETAINED_BYTES
        }
    }

    fn is_empty(&self) -> bool {
        self.total_chars == 0
    }

    fn total_lines(&self) -> usize {
        if self.total_chars == 0 {
            0
        } else if self.ends_with_newline {
            self.newline_count
        } else {
            self.newline_count.saturating_add(1)
        }
    }

    fn push(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.total_chars = self.total_chars.saturating_add(chunk.chars().count());
        self.newline_count = self
            .newline_count
            .saturating_add(chunk.bytes().filter(|&b| b == b'\n').count());
        self.ends_with_newline = chunk.ends_with('\n');

        let preview_remaining = holon_domain::EXEC_COMMAND_PERSISTED_PREVIEW_MAX_CHARS
            .saturating_sub(self.head_preview_chars);
        if preview_remaining > 0 {
            for ch in chunk.chars().take(preview_remaining) {
                self.head_preview.push(ch);
                self.head_preview_chars += 1;
            }
        }

        let max_bytes = self.effective_max_retained_bytes();
        if !self.capture_truncated && self.retained.len().saturating_add(chunk.len()) <= max_bytes {
            self.retained.push_str(chunk);
        } else {
            self.capture_truncated = true;
            push_tail_bytes(&mut self.retained, chunk, max_bytes);
        }
    }

    fn head_prefix(&self, max_chars: usize) -> String {
        self.head_preview.chars().take(max_chars).collect()
    }
}

#[derive(Debug, Default)]
struct CapturedOutput {
    stdout: StreamCapture,
    stderr: StreamCapture,
    combined: String,
    output_file_opened: bool,
    emitted_bytes: u64,
    decoded_bytes: u64,
    retained_bytes: u64,
    dropped_bytes: u64,
    retention_limit_bytes: u64,
    execution_quota_bytes: u64,
    truncated: bool,
    pending_output: Option<BoundedOutputBuffer>,
    output_failure: Option<CommandTaskOutputFailure>,
}

#[derive(Debug, Clone)]
struct CommandTaskOutputFailure {
    code: CommandTaskOutputFailureCode,
    message: String,
}

struct CommandTaskMatch {
    id: String,
    kind: String,
    status: crate::types::TaskStatus,
    summary: Option<String>,
    command: Option<CommandTaskStatusSnapshot>,
}

impl CapturedOutput {
    fn new(policy: CommandTaskOutputPolicy) -> Self {
        let max_stream_bytes = usize::try_from(policy.retention_bytes).unwrap_or(usize::MAX);
        Self {
            stdout: StreamCapture::new(max_stream_bytes),
            stderr: StreamCapture::new(max_stream_bytes),
            pending_output: Some(BoundedOutputBuffer::new(policy.retention_bytes)),
            retention_limit_bytes: policy.retention_bytes,
            execution_quota_bytes: policy.execution_quota_bytes,
            ..Self::default()
        }
    }

    fn push(&mut self, chunk: &OutputChunk) {
        self.emitted_bytes = self.emitted_bytes.saturating_add(chunk.bytes.len() as u64);
        self.decoded_bytes = self.decoded_bytes.saturating_add(chunk.text.len() as u64);
        push_tail(&mut self.combined, &chunk.text, COMBINED_TAIL_CHAR_LIMIT);
        match chunk.stream {
            OutputStream::Stdout => self.stdout.push(&chunk.text),
            OutputStream::Stderr => self.stderr.push(&chunk.text),
        }
        if let Some(pending) = &mut self.pending_output {
            pending.push(&chunk.bytes);
        }
    }

    fn apply_persistence(&mut self, retained_bytes: u64, truncated: bool) {
        self.retained_bytes = retained_bytes;
        self.dropped_bytes = self.emitted_bytes.saturating_sub(retained_bytes);
        self.truncated = truncated || self.dropped_bytes > 0;
    }

    fn fail(&mut self, failure: CommandTaskOutputFailure) {
        self.output_failure = Some(failure);
    }

    fn output_capture_snapshot(&self) -> CommandTaskOutputCaptureSnapshot {
        CommandTaskOutputCaptureSnapshot {
            emitted_bytes: self.emitted_bytes,
            decoded_bytes: self.decoded_bytes,
            retained_bytes: self.retained_bytes,
            dropped_bytes: self.dropped_bytes,
            retention_limit_bytes: self.retention_limit_bytes,
            execution_quota_bytes: self.execution_quota_bytes,
            truncated: self.truncated,
            failure_code: self.output_failure.as_ref().map(|failure| failure.code),
            // Legacy evidence is still readable, but new capture does not sample the filesystem.
            available_disk_bytes: None,
            required_free_disk_bytes: None,
        }
    }

    fn initial_output(&self, max_output_tokens: Option<u64>) -> Option<String> {
        self.initial_output_with_flag(max_output_tokens).0
    }

    fn initial_output_with_flag(&self, max_output_tokens: Option<u64>) -> (Option<String>, bool) {
        if self.combined.trim().is_empty() {
            (None, false)
        } else {
            let (output, truncated) = truncate_output_with_flag(
                &self.combined,
                max_output_tokens.map(|value| value as usize),
            );
            (Some(output), truncated)
        }
    }

    fn summary(&self, max_output_tokens: Option<u64>) -> Option<String> {
        self.summary_with_flag(max_output_tokens).0
    }

    fn summary_with_flag(&self, max_output_tokens: Option<u64>) -> (Option<String>, bool) {
        let stdout = self.stdout.retained.trim();
        let stderr = self.stderr.retained.trim();
        if stdout.is_empty() && stderr.is_empty() {
            return (None, false);
        }
        let content = match (stdout.is_empty(), stderr.is_empty()) {
            (false, true) => stdout.to_string(),
            (true, false) => format!("stderr:\n{stderr}"),
            (false, false) => format!("stdout:\n{stdout}\n\nstderr:\n{stderr}"),
            (true, true) => String::new(),
        };
        let (summary, truncated) =
            truncate_output_with_flag(&content, max_output_tokens.map(|value| value as usize));
        (Some(summary), truncated)
    }
}

fn classify_output_write_error(error: &std::io::Error) -> CommandTaskOutputFailure {
    let low_disk = error.raw_os_error() == Some(libc::ENOSPC);
    CommandTaskOutputFailure {
        code: if low_disk {
            CommandTaskOutputFailureCode::LowDiskSpace
        } else {
            CommandTaskOutputFailureCode::OutputPersistenceFailed
        },
        message: if low_disk {
            format!("command output persistence failed because the filesystem is full: {error}")
        } else {
            format!("command output persistence failed: {error}")
        },
    }
}

fn classify_output_open_error(error: &anyhow::Error) -> CommandTaskOutputFailure {
    if let Some(io_error) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
    {
        return classify_output_write_error(io_error);
    }
    CommandTaskOutputFailure {
        code: CommandTaskOutputFailureCode::OutputPersistenceFailed,
        message: format!("command output persistence failed: {error:#}"),
    }
}

fn output_quota_failure(
    policy: CommandTaskOutputPolicy,
    emitted_bytes: u64,
) -> Option<CommandTaskOutputFailure> {
    (emitted_bytes > policy.execution_quota_bytes).then(|| CommandTaskOutputFailure {
        code: CommandTaskOutputFailureCode::OutputLimitExceeded,
        message: format!(
            "command emitted {emitted_bytes} bytes, exceeding the configured execution output quota of {} bytes",
            policy.execution_quota_bytes
        ),
    })
}

impl RuntimeHandle {
    async fn ensure_process_execution_exposed(&self, surface: &str) -> Result<()> {
        let state = self.agent_state().await?;
        crate::system::ensure_process_execution_allowed(
            &crate::system::HostLocalBoundary::from_parts(
                &state.execution_profile,
                state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.projection_kind),
                state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.access_mode),
                state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.execution_root_id.clone()),
            ),
            surface,
        )
    }

    pub async fn schedule_command_task(
        &self,
        summary: String,
        spec: CommandTaskSpec,
        authority_class: AuthorityClass,
    ) -> Result<TaskRecord> {
        let _admission = self.execution_admission_lease()?;
        self.ensure_background_tasks_allowed("command_task").await?;
        self.ensure_process_execution_exposed("command_task")
            .await?;

        let resolved = self.resolve_command_task(&spec).await?;
        let running = self
            .start_command_process(&resolved, None, crate::tool::names::EXEC_COMMAND)
            .await?;
        let captured = CapturedOutput::new(resolved.output_policy);
        self.register_command_task(summary, resolved, running, authority_class, false, captured)
            .await
    }

    pub(crate) async fn execute_exec_command(
        &self,
        spec: CommandTaskSpec,
        duplicate_policy: ExecCommandDuplicatePolicy,
        authority_class: &AuthorityClass,
        trace_context: Option<&crate::observability::TraceContext>,
        turn_tool_call: Option<(&str, &str)>,
        attempt: Option<(
            &crate::tool::spec::ExternalCommandAttempt,
            &serde_json::Value,
        )>,
    ) -> Result<ExecCommandResult> {
        self.execute_exec_command_with_capture(
            spec,
            duplicate_policy,
            authority_class,
            trace_context,
            turn_tool_call,
            attempt,
        )
        .await
        .map(|execution| execution.result)
    }

    pub(crate) async fn execute_exec_command_with_capture(
        &self,
        mut spec: CommandTaskSpec,
        duplicate_policy: ExecCommandDuplicatePolicy,
        authority_class: &AuthorityClass,
        trace_context: Option<&crate::observability::TraceContext>,
        turn_tool_call: Option<(&str, &str)>,
        attempt: Option<(
            &crate::tool::spec::ExternalCommandAttempt,
            &serde_json::Value,
        )>,
    ) -> Result<ExecCommandExecution> {
        let _admission = self.execution_admission_lease()?;
        self.ensure_process_execution_exposed(crate::tool::names::EXEC_COMMAND)
            .await?;
        let requested_max_output_tokens = spec.max_output_tokens.filter(|&value| value > 0);
        self.apply_command_output_policy(&mut spec);
        let diagnostics = self.command_cost_diagnostics_for(&spec);
        let resolved = self.resolve_command_task(&spec).await?;
        if matches!(duplicate_policy, ExecCommandDuplicatePolicy::ReuseRunning) {
            if let Some(existing) = self
                .find_reusable_active_command_task(&resolved.spec, &resolved.workdir)
                .await?
            {
                return Ok(ExecCommandExecution {
                    result: ExecCommandResult {
                        outcome: ExecCommandOutcome::AlreadyRunning {
                            task_handle: TaskHandle::new(
                                existing.id.clone(),
                                existing.kind.clone(),
                                existing.status.clone(),
                                None,
                            ),
                            command: existing.command,
                            summary: existing.summary,
                            instructions: Some(
                                "Set duplicate_policy=\"start_new\" to start another instance."
                                    .into(),
                            ),
                        },
                        summary_text: Some(format!(
                            "command already running as {} (status {:?})",
                            existing.id, existing.status
                        )),
                        command_diagnostics: Some(diagnostics),
                    },
                    capture: None,
                });
            }
        }
        self.register_external_command_attempt(
            crate::tool::names::EXEC_COMMAND,
            authority_class,
            turn_tool_call,
            attempt,
        )
        .await?;
        // Drop the sole foreground result writer before reporting its exit.
        // Handoff to a managed task and result settlement are outside this scope.
        use futures_util::FutureExt;
        let foreground = self.run_foreground_command(
            &resolved,
            trace_context,
            &diagnostics,
            requested_max_output_tokens,
        );
        let outcome = match std::panic::AssertUnwindSafe(foreground)
            .catch_unwind()
            .await
        {
            Ok(result) => result?,
            Err(_) if attempt.is_some() => return Err(ForegroundCommandPanic.into()),
            Err(payload) => std::panic::resume_unwind(payload),
        };
        match outcome {
            ForegroundOutcome::Finished(execution) => Ok(execution),
            ForegroundOutcome::Promote(running, captured) => {
                let result = self
                    .promote_exec_command_to_task(
                        spec,
                        resolved,
                        running,
                        authority_class.clone(),
                        captured,
                        diagnostics,
                    )
                    .await?;
                Ok(ExecCommandExecution {
                    result,
                    capture: None,
                })
            }
        }
    }

    async fn run_foreground_command(
        &self,
        resolved: &ResolvedCommandTask,
        trace_context: Option<&crate::observability::TraceContext>,
        diagnostics: &CommandCostDiagnostics,
        requested_max_output_tokens: Option<u64>,
    ) -> Result<ForegroundOutcome> {
        let spec = &resolved.spec;
        #[cfg(test)]
        inject_command_exit(false).await;
        let mut running = self
            .start_command_process(resolved, trace_context, crate::tool::names::EXEC_COMMAND)
            .await?;
        let mut captured = CapturedOutput::new(resolved.output_policy);
        if spec.yield_time_ms == 0 {
            return Ok(ForegroundOutcome::Promote(running, captured));
        }
        let sleep = tokio::time::sleep(Duration::from_millis(spec.yield_time_ms));
        let mut status_tick = tokio::time::interval(PROCESS_STATUS_POLL_INTERVAL);
        status_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tokio::pin!(sleep);

        loop {
            tokio::select! {
                chunk = running.output_rx.recv() => {
                    if let Some(chunk) = chunk {
                        captured.push(&chunk);
                    }
                }
                _ = status_tick.tick() => {
                    if let Some(status) = running
                        .process
                        .try_status()
                        .await
                        .context("failed to query command status")?
                    {
                        running.record_process_exit();
                        let process_completed_at = chrono::Utc::now();
                        collect_remaining_output(&mut running, &mut captured).await;
                        record_command_trace(
                            &mut running,
                            process_completed_at,
                            chrono::Utc::now(),
                            if status.success() {
                                crate::observability::TraceSpanStatus::Ok
                            } else {
                                crate::observability::TraceSpanStatus::Error
                            },
                            if status.success() { "completed" } else { "failed" },
                        );
                        return self
                            .complete_exec_command_result(
                                &captured,
                                &status,
                                requested_max_output_tokens,
                                Some(diagnostics.clone()),
                            )
                            .await.map(ForegroundOutcome::Finished);
                    }
                }
                _ = &mut sleep => {
                    if spec.yield_time_ms > 0 {
                        if let Some(status) = running
                            .process
                            .try_status()
                            .await
                            .context("failed to query command status")?
                        {
                            running.record_process_exit();
                            let process_completed_at = chrono::Utc::now();
                            collect_remaining_output(&mut running, &mut captured).await;
                            record_command_trace(
                                &mut running,
                                process_completed_at,
                                chrono::Utc::now(),
                                if status.success() {
                                    crate::observability::TraceSpanStatus::Ok
                                } else {
                                    crate::observability::TraceSpanStatus::Error
                                },
                                if status.success() { "completed" } else { "failed" },
                            );
                            return self
                                .complete_exec_command_result(
                                    &captured,
                                    &status,
                                    requested_max_output_tokens,
                                    Some(diagnostics.clone()),
                                )
                                .await.map(ForegroundOutcome::Finished);
                        }
                    }
                    return Ok(ForegroundOutcome::Promote(running, captured));
                }
            }
        }
    }

    async fn promote_exec_command_to_task(
        &self,
        spec: CommandTaskSpec,
        resolved: ResolvedCommandTask,
        running: RunningCommand,
        authority_class: AuthorityClass,
        captured: CapturedOutput,
        diagnostics: CommandCostDiagnostics,
    ) -> Result<ExecCommandResult> {
        let (initial_output_preview, initial_output_truncated) =
            captured.initial_output_with_flag(spec.max_output_tokens);
        let task = self
            .register_command_task(
                format!("Run command: {}", truncate_text(&spec.cmd, 80)),
                resolved,
                running,
                authority_class,
                true,
                captured,
            )
            .await?;
        Ok(ExecCommandResult {
            outcome: ExecCommandOutcome::PromotedToTask {
                task_handle: TaskHandle::from_task_record(&task, None),
                initial_output_preview,
                initial_output_truncated,
            },
            summary_text: Some("command promoted to a managed task".to_string()),
            command_diagnostics: Some(diagnostics),
        })
    }

    async fn register_external_command_attempt(
        &self,
        tool_name: &str,
        authority_class: &AuthorityClass,
        turn_tool_call: Option<(&str, &str)>,
        attempt: Option<(
            &crate::tool::spec::ExternalCommandAttempt,
            &serde_json::Value,
        )>,
    ) -> Result<()> {
        let Some((attempt, input)) = attempt else {
            if tool_name == crate::tool::names::EXEC_COMMAND {
                return self
                    .mark_current_turn_external_side_effect_possible(tool_name, turn_tool_call)
                    .await;
            }
            anyhow::ensure!(
                self.capture_committed_state()
                    .await?
                    .current_turn_id
                    .is_none(),
                "{tool_name} in an active Turn requires a bound tool call"
            );
            return Ok(());
        };
        if attempt.submitted.get().is_some() {
            // The sequential batch stops on registration failure. Later items
            // reuse the registration completed before the first spawn.
            anyhow::ensure!(
                tool_name == crate::tool::names::EXEC_COMMAND_BATCH,
                "external command attempt already submitted"
            );
            return Ok(());
        }
        use crate::types::{ToolExecutionCallBinding, ToolExecutionRecord, ToolExecutionStatus};
        let (turn_id, tool_call_id) =
            turn_tool_call.context("External command attempt has no Turn or tool call")?;
        let state = self.agent_state().await?;
        anyhow::ensure!(
            state.current_turn_id.as_deref() == Some(turn_id),
            "External command attempt no longer owns the current Turn"
        );
        let pending = ToolExecutionRecord {
            id: crate::ids::tool_execution_id(),
            agent_id: state.id,
            work_item_id: state
                .current_turn_work_item_id
                .or(state.current_work_item_id),
            turn_index: state.turn_index,
            turn_id: Some(turn_id.to_string()),
            tool_name: tool_name.to_owned(),
            created_at: chrono::Utc::now(),
            completed_at: None,
            duration_ms: 0,
            authority_class: authority_class.clone(),
            status: ToolExecutionStatus::Pending,
            input: input.clone(),
            output: serde_json::Value::Null,
            summary: "Command execution pending".into(),
            call_binding: Some(ToolExecutionCallBinding {
                incarnation: self.instance_incarnation(),
                assistant_round_id: attempt.assistant_round_id.clone(),
                model_output_budget: attempt.model_output_budget,
                tool_call_id: tool_call_id.to_string(),
            }),
            invocation_surface: None,
        };
        attempt
            .submitted
            .set(pending)
            .map_err(|_| anyhow!("External command attempt already submitted"))?;
        self.persist_tool_execution_evidence(
            attempt
                .submitted
                .get()
                .expect("submitted External command attempt"),
        )
        .await
    }

    pub(crate) async fn execute_exec_command_once_with_capture(
        &self,
        mut spec: CommandTaskSpec,
        authority_class: &AuthorityClass,
        context: &crate::tool::spec::ToolExecutionContext,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> Result<ExecCommandExecution> {
        let _admission = self.execution_admission_lease()?;
        self.ensure_process_execution_exposed(tool_name).await?;
        let requested_max_output_tokens = spec.max_output_tokens.filter(|&value| value > 0);
        self.apply_command_output_policy(&mut spec);
        let diagnostics = self.command_cost_diagnostics_for(&spec);
        let resolved = self.resolve_command_task(&spec).await?;
        let attempt = context.external_command_attempt.as_deref();
        self.register_external_command_attempt(
            tool_name,
            authority_class,
            attempt.and_then(|_| {
                context
                    .turn_id
                    .as_deref()
                    .zip(context.tool_call_id.as_deref())
            }),
            attempt.map(|attempt| (attempt, input)),
        )
        .await
        .context(crate::tool::spec::ExternalCommandRegistrationFailed)?;
        let mut captured = CapturedOutput::new(resolved.output_policy);
        let mut running = self
            .start_command_process(&resolved, context.trace_context.as_ref(), tool_name)
            .await?;
        let sleep = tokio::time::sleep(Duration::from_millis(resolved.spec.yield_time_ms));
        let mut status_tick = tokio::time::interval(PROCESS_STATUS_POLL_INTERVAL);
        status_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tokio::pin!(sleep);

        loop {
            tokio::select! {
                chunk = running.output_rx.recv() => {
                    if let Some(chunk) = chunk {
                        captured.push(&chunk);
                    }
                }
                _ = status_tick.tick() => {
                    if let Some(status) = running
                        .process
                        .try_status()
                        .await
                        .context("failed to query command status")?
                    {
                        running.record_process_exit();
                        let process_completed_at = chrono::Utc::now();
                        collect_remaining_output(&mut running, &mut captured).await;
                        record_command_trace(
                            &mut running,
                            process_completed_at,
                            chrono::Utc::now(),
                            if status.success() {
                                crate::observability::TraceSpanStatus::Ok
                            } else {
                                crate::observability::TraceSpanStatus::Error
                            },
                            if status.success() { "completed" } else { "failed" },
                        );
                        return self
                            .complete_exec_command_result(
                                &captured,
                                &status,
                                requested_max_output_tokens,
                                Some(diagnostics.clone()),
                            )
                            .await;
                    }
                }
                _ = &mut sleep => {
                    let _ = running.process.stop(StopSignal::Graceful).await;
                    let process_completed_at = chrono::Utc::now();
                    collect_remaining_output(&mut running, &mut captured).await;
                    record_command_trace(
                        &mut running,
                        process_completed_at,
                        chrono::Utc::now(),
                        crate::observability::TraceSpanStatus::Error,
                        "timed_out",
                    );
                    return Err(ToolError::new(
                        "command_timed_out",
                        format!(
                            "command exceeded timeout of {} ms",
                            resolved.spec.yield_time_ms
                        ),
                    )
                    .with_details(json!({
                        "cmd_preview": command_preview(&resolved.spec.cmd),
                        "command_cost": self.command_cost_diagnostics_for(&resolved.spec),
                        "workdir": resolved.workdir.clone(),
                        "yield_time_ms": resolved.spec.yield_time_ms,
                    }))
                    .with_recovery_hint("increase the item or top-level `yield_time_ms`, narrow the command, or call ExecCommand directly when background task promotion is needed; ExecCommandBatch does not promote timed-out items")
                    .with_retryable(false)
                    .into());
                }
            }
        }
    }

    fn command_entry_matches_identity(
        &self,
        command: &CommandTaskStatusSnapshot,
        spec: &CommandTaskSpec,
        workdir: &PathBuf,
    ) -> bool {
        command.cmd.as_deref() == Some(spec.cmd.as_str())
            && command.workdir.as_deref() == Some(workdir.to_string_lossy().as_ref())
            && command.shell.as_deref() == spec.shell.as_deref()
            && command.login == Some(spec.login)
            && command.tty == Some(spec.tty)
    }

    async fn find_reusable_active_command_task(
        &self,
        spec: &CommandTaskSpec,
        workdir: &PathBuf,
    ) -> Result<Option<CommandTaskMatch>> {
        let mut read = self.managed_tasks().latest_task_list_entries().await?;
        let found = read
            .entries
            .drain(..)
            .find(|entry| {
                entry.kind == TaskKind::CommandTask.as_str()
                    && entry.command.as_ref().is_some_and(|command| {
                        self.command_entry_matches_identity(command, spec, workdir)
                    })
            })
            .map(|entry| CommandTaskMatch {
                id: entry.id,
                kind: entry.kind,
                status: entry.status,
                summary: entry.summary,
                command: entry.command,
            });
        Ok(found)
    }

    fn apply_command_output_policy(&self, spec: &mut CommandTaskSpec) {
        let snap = self.inner.config_snapshot.load();
        let effective = effective_tool_output_tokens(
            spec.max_output_tokens,
            snap.default_tool_output_tokens,
            snap.max_tool_output_tokens,
        );
        spec.max_output_tokens = Some(effective);
    }

    fn command_cost_diagnostics_for(&self, spec: &CommandTaskSpec) -> CommandCostDiagnostics {
        command_cost_diagnostics(
            &spec.cmd,
            spec.max_output_tokens.unwrap_or_else(|| {
                let snap = self.inner.config_snapshot.load();
                effective_tool_output_tokens(
                    None,
                    snap.default_tool_output_tokens,
                    snap.max_tool_output_tokens,
                )
            }),
        )
    }

    pub(super) async fn resolve_command_task(
        &self,
        spec: &CommandTaskSpec,
    ) -> Result<ResolvedCommandTask> {
        let execution = self
            .effective_execution(ExecutionScopeKind::CommandTask)
            .await?;
        let execution_snapshot = execution.snapshot();
        let view = &execution.workspace;
        let workdir = spec
            .workdir
            .as_deref()
            .map(|value| view.resolve_read_path(value))
            .transpose()?
            .unwrap_or_else(|| view.cwd().to_path_buf());

        // Fail early with a clear error if the workdir does not exist.
        // Without this check, the error surfaces later as a generic
        // "command_spawn_failed" with a misleading shell-related recovery hint.
        if !workdir.exists() {
            return Err(ToolError::new(
                "workdir_not_found",
                format!("workdir does not exist: {}", workdir.display()),
            )
            .with_details(json!({ "workdir": workdir.display().to_string() }))
            .with_recovery_hint(
                "use an existing directory for `workdir`, or omit it to use the workspace cwd",
            )
            .with_retryable(false)
            .into());
        }

        let agent_id = self.agent_id().await?;
        let mut env = vec![
            ("HOLON_RUNTIME".to_string(), "1".to_string()),
            ("HOLON_AGENT_ID".to_string(), agent_id.clone()),
            (
                "HOLON_AGENT_HOME".to_string(),
                self.agent_home().to_string_lossy().into_owned(),
            ),
        ];
        let (state, trigger) = self.acquire_command_trigger_read(&agent_id).await?;
        if let Some(binding) = state.current_execution_binding.as_ref() {
            env.push((HOLON_CALLER_AGENT_ID_ENV.to_string(), agent_id.clone()));
            env.push((
                HOLON_CALLER_SOURCE_TURN_ID_ENV.to_string(),
                binding.turn_id.clone(),
            ));
            if let Some(work_item_id) = binding.work_item_id.as_ref() {
                env.push((
                    HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV.to_string(),
                    work_item_id.clone(),
                ));
            }
            if let Some(activation_id) = binding.activation_id.as_ref() {
                env.push((
                    HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV.to_string(),
                    activation_id.clone(),
                ));
            }
            if let Some(message) = self
                .storage()
                .read_message_by_id(&binding.source_message_id)?
            {
                if let Some(task_id) = message.task_id {
                    env.push((HOLON_CALLER_SOURCE_TASK_ID_ENV.to_string(), task_id));
                }
                env.push((
                    HOLON_CALLER_AUTHORITY_CLASS_ENV.to_string(),
                    serde_json::to_string(&message.authority_class)?
                        .trim_matches('"')
                        .to_string(),
                ));
            }
        }
        if let Some(trigger_url) = trigger.url {
            env.push(("HOLON_EXTERNAL_TRIGGER_URL".to_string(), trigger_url));
        }
        // Runtime-effective deployment keys: a nested `holon` CLI spawned by
        // a command task must target this runtime even when it runs with a
        // non-default home or socket (#4937).
        env.extend(
            self.inner
                .config_snapshot
                .load()
                .deployment_env
                .iter()
                .cloned(),
        );
        // Safely prepare `<agent_home>/tmp` and inject it as the child
        // process's default temp directory before spawning (#5515).
        if let Err(error) =
            crate::private_temp_dir::inject_agent_temp_env(&self.agent_home(), &mut env)
        {
            let tmp_dir = crate::private_temp_dir::agent_temp_dir_path(&self.agent_home())
                .unwrap_or_else(|_| self.agent_home().join("tmp"));
            return Err(ToolError::new(
                "agent_temp_dir_unavailable",
                format!("failed to prepare agent temp directory: {error:#}"),
            )
            .with_details(json!({
                "tmp_dir": tmp_dir.display().to_string(),
                "error": format!("{error:#}"),
            }))
            .with_recovery_hint(
                "ensure `<agent_home>/tmp` is a writable private directory (not a file, symlink, or reparse point)",
            )
            .with_retryable(false)
            .into());
        }

        Ok(ResolvedCommandTask {
            spec: spec.clone(),
            workdir,
            output_path: PathBuf::new(),
            execution: execution_snapshot,
            env,
            output_policy: self.inner.config_snapshot.load().command_task_output_policy,
            #[cfg(test)]
            output_open_errno: None,
        })
    }

    /// Host-inherited keys stripped before a command task spawns.
    ///
    /// The runtime injects the current agent/turn's `HOLON_*` values and the
    /// agent's default temporary directory into `resolved.env` explicitly. Any
    /// other `HOLON_*` key lingering in the host process (stale turn context
    /// from an older restart, control-plane tokens, external trigger URLs)
    /// must not pass through to command subprocesses.
    ///
    /// Windows environment names are case-insensitive, so case-variant
    /// spellings of `HOLON_*` and `TMPDIR`/`TMP`/`TEMP` are stripped there
    /// before the runtime injects the canonical keys; Unix keeps exact-case
    /// matching. Keys that are not valid UTF-8 are skipped instead of
    /// panicking: the runtime only sets UTF-8 key names.
    fn inherited_holon_env_keys() -> Vec<String> {
        std::env::vars_os()
            .filter_map(|(key, _)| key.into_string().ok())
            .filter(|key| {
                if cfg!(windows) {
                    key.as_bytes()
                        .get(..6)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"HOLON_"))
                        || crate::private_temp_dir::is_temp_env_key(key)
                } else {
                    key.starts_with("HOLON_")
                }
            })
            .collect()
    }

    // RunningCommand already owns a spawned OS process. Transfer it to a tracked
    // worker synchronously, before the API caller can drop its first await.
    fn register_command_task(
        &self,
        summary: String,
        resolved: ResolvedCommandTask,
        running: RunningCommand,
        authority_class: AuthorityClass,
        promoted_from_exec_command: bool,
        initial_capture: CapturedOutput,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<TaskRecord>> + Send>> {
        let (send, receive) = oneshot::channel();
        let runtime = self.clone();
        let worker = tokio::spawn(async move {
            let mut original_process = Some(running);
            let result = runtime
                .register_command_task_inner(
                    summary,
                    resolved,
                    &mut original_process,
                    authority_class,
                    promoted_from_exec_command,
                    initial_capture,
                )
                .await;
            if let Some(running) = original_process {
                runtime.retain_rejected_running_command(running);
            }
            let _ = send.send(result);
            Ok(())
        });
        self.inner.control_cancellations.track_completion(worker);
        Box::pin(async move {
            receive
                .await
                .map_err(|_| anyhow!("command registration worker ended without an outcome"))?
        })
    }

    async fn register_command_task_inner(
        &self,
        summary: String,
        mut resolved: ResolvedCommandTask,
        original_process: &mut Option<RunningCommand>,
        authority_class: AuthorityClass,
        promoted_from_exec_command: bool,
        mut initial_capture: CapturedOutput,
    ) -> Result<TaskRecord> {
        let agent_id = self.agent_id().await?;
        let task_id = crate::ids::task_id();
        resolved.output_path = self.command_task_output_path(&task_id)?;
        if initial_capture.retention_limit_bytes == 0 {
            initial_capture.retention_limit_bytes = resolved.output_policy.retention_bytes;
            initial_capture.execution_quota_bytes = resolved.output_policy.execution_quota_bytes;
        }
        let (input_tx, input_rx) = mpsc::channel(INPUT_CHANNEL_CAPACITY);
        let detail = command_task_detail(
            &resolved,
            promoted_from_exec_command,
            &initial_capture,
            None,
            None,
            false,
        );
        let detail = self.task_creation_detail(&task_id, detail).await?;
        let diagnostics = self.command_cost_diagnostics_for(&resolved.spec);
        let work_item_id = self.task_work_item_binding().await;
        let task = TaskRecord {
            id: task_id.clone(),
            agent_id: agent_id.clone(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Queued,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id,
            summary: Some(summary.clone()),
            detail: Some(detail),
            recovery: Some(TaskRecoverySpec::CommandTask {
                summary,
                spec: resolved.spec.clone(),
                authority_class: authority_class.clone(),
                promoted_from_exec_command,
            }),
        };
        let original_creation = if super::tasks::unbound_task_rejoin_generation(&task).is_some() {
            Some(std::sync::Arc::new(
                crate::runtime_db::command_task_creation::OriginalCommandTaskCreation::new(
                    super::resident_input_evidence::InputEvidenceScope {
                        agent_id: agent_id.clone(),
                        identity_incarnation: self.inner.identity_incarnation,
                    },
                    task.clone(),
                )?,
            ))
        } else {
            None
        };
        let task = original_creation
            .as_ref()
            .map(|creation| creation.task().clone())
            .unwrap_or(task);
        self.append_audit_event(
            "process_execution_requested",
            serde_json::json!({
                "surface": "command_task",
                "task_id": task_id,
                "authority_class": authority_class,
                "cmd_preview": diagnostics.cmd_preview.clone(),
                "cmd_display": command_display(&resolved.spec.cmd),
                "command_cost": diagnostics,
                "execution": resolved.execution.clone(),
                "boundary": crate::system::HostLocalBoundary::from_snapshot(&resolved.execution).audit_metadata(),
                "workdir": resolved.workdir.clone(),
                "promoted_from_exec_command": promoted_from_exec_command,
            }),
        ).await?;
        let transition = task_state_reducer::TaskTransition::new(&task, "task_created");
        let transition = match original_creation.as_ref() {
            Some(creation) => transition.with_original_command_creation(creation),
            None => transition,
        };
        self.apply_task_transition(transition).await?;

        let mut registration = self.admit_control_task_handle_registration(&task).await?;
        let mut selected_request = super::resident_task::TaskCaptureRequest::current();
        selected_request
            .required_keys
            .insert(super::resident_task::TaskKey::new(
                super::resident_task::TaskFamily::Task,
                &task.id,
            ));
        registration
            .prepare_owner_task_request(&selected_request)
            .await?;
        let selected = registration.capture_tasks(&selected_request)?;
        let qualified = selected
            .lookup(&super::resident_task::TaskKey::new(
                super::resident_task::TaskFamily::Task,
                &task.id,
            ))?
            .context("Command registration lacks its qualified original Task")?;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (force_stop_tx, force_stop_rx) = oneshot::channel();
        let cancel_tx = super::control_cancellation::SharedControlSignal::new(cancel_tx);
        let force_stop_tx = super::control_cancellation::SharedControlSignal::new(force_stop_tx);
        let control_lease = self.inner.control_cancellations.command(
            &task,
            cancel_tx.clone(),
            force_stop_tx.clone(),
        );
        let producer = match OriginalCommandTaskProducer::admitted(
            &registration,
            qualified,
            &task,
            &control_lease,
            self.inner.mutation_owner.owner_epoch(),
            &self.inner.input_evidence_budget,
        ) {
            Ok(source) => source,
            Err(error) => {
                self.inner
                    .control_cancellations
                    .abandon_unattached_command(&control_lease)?;
                return Err(error);
            }
        };
        control_lease.install_original_command(producer.clone())?;
        // Hold map lock until the monitor JoinHandle is attached.
        let mut registered_handles = self.inner.task_handles.lock().await;
        registered_handles.insert(
            task.id.clone(),
            ManagedTaskHandle::Command(CommandTaskHandle {
                cancel_tx: Some(cancel_tx),
                force_stop_tx: Some(force_stop_tx),
                input_tx,
                control_lease: Some(control_lease.clone()),
            }),
        );
        let runtime = self.clone();
        let task_record = task.clone();
        let task_record_for_error = task.clone();
        let resolved_for_error = resolved.clone();
        let control_lease_for_monitor = control_lease.clone();
        let running = original_process
            .take()
            .expect("original command process transferred twice");
        let monitor = tokio::spawn(async move {
            if let Err(err) = runtime
                .run_command_task(
                    task_record,
                    resolved,
                    running,
                    cancel_rx,
                    force_stop_rx,
                    input_rx,
                    promoted_from_exec_command,
                    initial_capture,
                    &control_lease_for_monitor,
                    &producer,
                )
                .await
            {
                let _ = runtime
                    .append_original_audit_event(crate::types::AuditEvent::legacy(
                        "command_task_runner_failed",
                        serde_json::json!({
                            "task_id": task_id,
                            "error": err.to_string(),
                        }),
                    ))
                    .await;
                if let Err(terminal_error) = runtime
                    .persist_command_task_terminal_state(
                        &producer,
                        &task_record_for_error,
                        TaskStatus::Failed,
                        command_task_detail(
                            &resolved_for_error,
                            promoted_from_exec_command,
                            &CapturedOutput::default(),
                            None,
                            Some(&err.to_string()),
                            true,
                        ),
                        None,
                        None,
                    )
                    .await
                {
                    tracing::error!(task_id=%task_record_for_error.id,error=%terminal_error,
                        "original Command terminal responsibility retained for reconciliation");
                }
            }
        });
        control_lease.attach(monitor);
        drop(registered_handles);

        Ok(task)
    }

    fn retain_rejected_running_command(&self, mut running: RunningCommand) {
        let runtime = self.clone();
        let handle = tokio::spawn(async move {
            let _responsible_runtime = runtime;
            let stopped = running.process.stop(StopSignal::Force).await;
            let waited = running.process.wait().await;
            if waited.is_ok() {
                running.record_process_exit();
            }
            for reader in &running.reader_handles {
                reader.abort();
            }
            for reader in running.reader_handles {
                let _ = reader.await;
            }
            stopped?;
            waited?;
            Ok(())
        });
        self.inner.control_cancellations.track_completion(handle);
    }

    async fn run_command_task(
        &self,
        task_record: TaskRecord,
        resolved: ResolvedCommandTask,
        mut running: RunningCommand,
        mut cancel_rx: oneshot::Receiver<()>,
        mut force_stop_rx: oneshot::Receiver<()>,
        mut input_rx: mpsc::Receiver<CommandTaskInputRequest>,
        promoted_from_exec_command: bool,
        initial_capture: CapturedOutput,
        control_lease: &std::sync::Arc<super::control_cancellation::ControlJoinLease>,
        producer: &std::sync::Arc<OriginalCommandTaskProducer>,
    ) -> Result<()> {
        let mut captured = initial_capture;
        let terminal = match self
            .run_command_task_inner(
                &task_record,
                &resolved,
                &mut running,
                &mut cancel_rx,
                &mut force_stop_rx,
                &mut input_rx,
                promoted_from_exec_command,
                &mut captured,
                control_lease,
                producer,
            )
            .await
        {
            Ok(outcome) => {
                let status = if outcome.cancelled {
                    TaskStatus::Cancelled
                } else if outcome.output_failure.is_some() {
                    TaskStatus::Failed
                } else if outcome.exit_status.success() {
                    TaskStatus::Completed
                } else {
                    TaskStatus::Failed
                };
                record_command_trace(
                    &mut running,
                    outcome.process_completed_at,
                    outcome.output_completed_at,
                    if status == TaskStatus::Completed {
                        crate::observability::TraceSpanStatus::Ok
                    } else {
                        crate::observability::TraceSpanStatus::Error
                    },
                    task_status_label(&status),
                );
                CommandTaskTerminal {
                    status,
                    exit_status: outcome.exit_status.code(),
                    error: outcome
                        .output_failure
                        .as_ref()
                        .map(|failure| failure.message.clone()),
                    cancel_requested: outcome.cancel_requested,
                    force_stop_requested: outcome.force_stop_requested,
                }
            }
            Err(err) => {
                let _ = running.process.stop(StopSignal::Graceful).await;
                if let Ok(status) = running.process.wait().await {
                    running.record_process_exit();
                    self.observe_original_command_process_exit(
                        &task_record,
                        control_lease,
                        &status,
                        running.process.as_ref(),
                    );
                }
                let process_completed_at = chrono::Utc::now();
                collect_remaining_output(&mut running, &mut captured).await;
                record_command_trace(
                    &mut running,
                    process_completed_at,
                    chrono::Utc::now(),
                    crate::observability::TraceSpanStatus::Error,
                    "failed",
                );
                CommandTaskTerminal {
                    status: TaskStatus::Failed,
                    exit_status: None,
                    error: Some(err.to_string()),
                    cancel_requested: false,
                    force_stop_requested: false,
                }
            }
        };
        let status_label = task_status_label(&terminal.status);
        let mut detail = command_task_detail(
            &resolved,
            promoted_from_exec_command,
            &captured,
            terminal.exit_status,
            terminal.error.as_deref(),
            true,
        );
        apply_command_task_cancel_provenance(
            &mut detail,
            &terminal.status,
            terminal.cancel_requested,
            terminal.force_stop_requested,
        );
        let mut detail = self.task_detail_preserving_rejoin_contract(&task_record, detail);
        // The result has its own turn; its rejoin fence stays with task creation.
        let result_turn_id = crate::ids::turn_id();
        if let Some(detail) = detail.as_object_mut() {
            detail.insert(
                "result_execution_turn_id".into(),
                serde_json::json!(result_turn_id),
            );
        }
        let result_text = build_command_task_result_text(
            task_record.summary.as_deref().unwrap_or(&resolved.spec.cmd),
            captured.output_file_opened.then_some(&resolved.output_path),
            status_label,
            terminal.exit_status,
            captured.summary(resolved.spec.max_output_tokens),
            terminal.error.as_deref(),
        );
        let result_message = MessageEnvelope {
            turn_id: Some(result_turn_id),
            task_id: Some(task_record.id.clone()),
            work_item_id: task_record.work_item_id.clone(),
            metadata: Some({
                serde_json::json!({
                    "task_id": task_record.id,
                    "task_kind": task_record.kind,
                    "task_status": status_label,
                    "task_summary": task_record.summary,
                    "task_detail": detail.clone(),
                    "task_recovery": task_record.recovery,
                    "work_item_id": task_record.work_item_id.clone(),
                })
            }),
            ..MessageEnvelope::new(
                task_record.agent_id.clone(),
                MessageKind::TaskResult,
                MessageOrigin::Task {
                    task_id: task_record.id.clone(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Next,
                MessageBody::Text { text: result_text },
            )
            .with_admission(
                crate::types::MessageDeliverySurface::TaskRejoin,
                crate::types::AdmissionContext::RuntimeOwned,
            )
        };
        self.persist_command_task_terminal_state(
            producer,
            &task_record,
            terminal.status.clone(),
            detail.clone(),
            Some(&result_message.id),
            Some(&result_message),
        )
        .await?;

        Ok(())
    }

    fn observe_original_command_process_exit(
        &self,
        task: &TaskRecord,
        lease: &super::control_cancellation::ControlJoinLease,
        status: &RunningProcessExitStatus,
        process: &dyn RunningProcess,
    ) {
        let scope = super::resident_input_evidence::InputEvidenceScope {
            agent_id: task.agent_id.clone(),
            identity_incarnation: self.inner.identity_incarnation,
        };
        let observed = OriginalCommandProcessExit::from_successful_process_exit(
            &scope, task, lease, status, process,
        )
        .and_then(|fact| lease.record_original_command_process_exit(fact));
        if let Err(error) = observed {
            // Missing proof retains the worktree; it must not change the already
            // observed Command's canonical terminal/result business outcome.
            tracing::warn!(task_id=%task.id,error=%error,"original Command exit proof unavailable");
        }
    }

    async fn run_command_task_inner(
        &self,
        task_record: &TaskRecord,
        resolved: &ResolvedCommandTask,
        running: &mut RunningCommand,
        cancel_rx: &mut oneshot::Receiver<()>,
        force_stop_rx: &mut oneshot::Receiver<()>,
        input_rx: &mut mpsc::Receiver<CommandTaskInputRequest>,
        promoted_from_exec_command: bool,
        captured: &mut CapturedOutput,
        control_lease: &std::sync::Arc<super::control_cancellation::ControlJoinLease>,
        producer: &std::sync::Arc<OriginalCommandTaskProducer>,
    ) -> Result<CommandTaskRunOutcome> {
        let mut output_failure = None;
        let mut output = match resolved.open_output_file(self.system().as_ref()).await {
            Ok(file) => {
                captured.output_file_opened = true;
                Some(BoundedOutputFile::new(
                    file,
                    resolved.output_policy.retention_bytes,
                ))
            }
            Err(err) => {
                output_failure = Some(classify_output_open_error(&err));
                None
            }
        };
        // The file takes over raw retention. Even on open failure we only need text and counts.
        let pending = captured.pending_output.take();
        if let (Some(output), Some(pending)) = (output.as_mut(), pending) {
            output_failure = output
                .seed_capture(pending)
                .await
                .err()
                .map(|err| classify_output_write_error(&err));
        }
        if output_failure.is_none() {
            output_failure = output_quota_failure(resolved.output_policy, captured.emitted_bytes);
        }
        if let Some(failure) = output_failure.clone() {
            captured.fail(failure);
            let _ = running.process.stop(StopSignal::Graceful).await;
        }
        let running_task = TaskRecord {
            id: task_record.id.clone(),
            agent_id: task_record.agent_id.clone(),
            kind: task_record.kind.clone(),
            status: TaskStatus::Running,
            created_at: task_record.created_at,
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: task_record.work_item_id.clone(),
            summary: task_record.summary.clone(),
            detail: Some(self.task_detail_preserving_rejoin_contract(
                task_record,
                command_task_detail(
                    resolved,
                    promoted_from_exec_command,
                    captured,
                    None,
                    None,
                    false,
                ),
            )),
            recovery: task_record.recovery.clone(),
        };
        self.prepare_original_command_running(producer, &running_task)
            .await?;

        let mut cancelled = false;
        let mut cancellation_requested = false;
        let mut force_stop_requested = false;
        let mut output_stop_requested = output_failure.is_some();
        let mut output_closed = false;
        let mut status_tick = tokio::time::interval(PROCESS_STATUS_POLL_INTERVAL);
        status_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let exit_status;
        let process_completed_at;
        loop {
            tokio::select! {
                chunk = running.output_rx.recv(), if !output_closed => {
                    match chunk {
                        Some(chunk) => {
                            captured.push(&chunk);
                            if output_failure.is_none() {
                                if let Some(output) = output.as_mut() {
                                    output_failure = output
                                        .write_chunk(&chunk.bytes)
                                        .await
                                        .err()
                                        .map(|err| classify_output_write_error(&err));
                                }
                            }
                            if output_failure.is_none() {
                                output_failure = output_quota_failure(
                                    resolved.output_policy,
                                    captured.emitted_bytes,
                                );
                            }
                            if let Some(failure) = output_failure.clone() {
                                captured.fail(failure);
                                if !output_stop_requested {
                                    output_stop_requested = true;
                                    let _ = running.process.stop(StopSignal::Graceful).await;
                                }
                            }
                        }
                        None => {
                            output_closed = true;
                        }
                    }
                }
                Some(request) = input_rx.recv() => {
                    let result = match running.process.write_stdin(request.text.as_bytes()).await {
                        Ok(()) => Ok(request.text.as_bytes().len() as u64),
                        Err(err) => Err(format!("{err:#}")),
                    };
                    let _ = request.response_tx.send(result);
                }
                _ = status_tick.tick() => {
                    if let Some(status) = running
                        .process
                        .try_status()
                        .await
                        .context("failed to query command status")?
                    {
                        running.record_process_exit();
                        self.observe_original_command_process_exit(task_record,control_lease,&status,running.process.as_ref());
                        exit_status = status;
                        process_completed_at = chrono::Utc::now();
                        break;
                    }
                }
                _ = &mut *cancel_rx, if !cancellation_requested => {
                    cancelled = true;
                    cancellation_requested = true;
                    let _ = running.process.stop(StopSignal::Graceful).await;
                }
                _ = &mut *force_stop_rx, if !force_stop_requested => {
                    cancelled = true;
                    cancellation_requested = true;
                    force_stop_requested = true;
                    let _ = running.process.stop(StopSignal::Force).await;
                }
            }
        }

        collect_remaining_output_into_file(
            resolved.output_policy,
            running,
            captured,
            &mut output,
            &mut output_failure,
        )
        .await;
        let output_completed_at = chrono::Utc::now();
        let can_finalize = output_failure.as_ref().is_none_or(|failure| {
            failure.code == CommandTaskOutputFailureCode::OutputLimitExceeded
        });
        let (retained_bytes, truncated) = match output.as_mut() {
            Some(output) if can_finalize => match output.finalize(captured.emitted_bytes).await {
                Ok(result) => result,
                Err(err) => {
                    if output_failure.is_none() {
                        output_failure = Some(classify_output_write_error(&err));
                    }
                    output.partial_retention()
                }
            },
            Some(output) => output.partial_retention(),
            None => (0, captured.emitted_bytes > 0),
        };
        captured.apply_persistence(retained_bytes, truncated);
        if let Some(failure) = output_failure.clone() {
            captured.fail(failure);
        }
        Ok(CommandTaskRunOutcome {
            cancelled,
            cancel_requested: cancellation_requested,
            force_stop_requested,
            exit_status,
            process_completed_at,
            output_completed_at,
            output_failure,
        })
    }

    async fn persist_command_task_terminal_state(
        &self,
        producer: &std::sync::Arc<OriginalCommandTaskProducer>,
        task_record: &TaskRecord,
        status: TaskStatus,
        detail: serde_json::Value,
        parent_message_id: Option<&str>,
        message_evidence: Option<&MessageEnvelope>,
    ) -> Result<()> {
        let (cancel_requested, force_stop_requested) = if status == TaskStatus::Cancelled {
            (
                command_task_detail_flag(Some(&detail), "cancel_requested"),
                command_task_detail_flag(Some(&detail), "force_stop_requested"),
            )
        } else {
            (false, false)
        };
        let mut detail = detail;
        apply_command_task_cancel_provenance(
            &mut detail,
            &status,
            cancel_requested,
            force_stop_requested,
        );
        let fallback = TaskRecord {
            id: task_record.id.clone(),
            agent_id: task_record.agent_id.clone(),
            kind: task_record.kind.clone(),
            status,
            created_at: task_record.created_at,
            updated_at: chrono::Utc::now(),
            parent_message_id: parent_message_id.map(ToString::to_string),
            work_item_id: task_record.work_item_id.clone(),
            summary: task_record.summary.clone(),
            detail: Some(self.task_detail_preserving_rejoin_contract(task_record, detail)),
            recovery: task_record.recovery.clone(),
        };
        self.commit_original_command_terminal(producer, &fallback, message_evidence)
            .await?;
        Ok(())
    }

    fn command_task_output_dir(&self) -> Result<PathBuf> {
        Ok(self.inner.storage.data_dir().join("task-output"))
    }

    fn command_task_output_path(&self, task_id: &str) -> Result<PathBuf> {
        Ok(self
            .command_task_output_dir()?
            .join(format!("{task_id}.log")))
    }

    fn tool_artifact_dir(&self) -> PathBuf {
        self.inner.storage.data_dir().join("tool-artifacts")
    }

    pub(crate) async fn persist_tool_text_artifact(
        &self,
        label: &str,
        content: &str,
    ) -> Result<String> {
        let dir = self.tool_artifact_dir();
        let path = dir.join(format!("{label}-{}.log", Uuid::new_v4().simple()));
        let display = path.display().to_string();
        let content = content.to_owned();
        let write_path = path.clone();
        tokio::task::spawn_blocking(move || {
            holon_domain::private_fs::write_private_file(&write_path, content.as_bytes())
        })
        .await
        .with_context(|| format!("failed to persist {display}"))?
        .with_context(|| format!("failed to persist {display}"))?;
        Ok(path.display().to_string())
    }

    async fn persist_exec_command_artifact(&self, stream: &str, content: &str) -> Result<String> {
        self.persist_tool_text_artifact(&format!("exec-command-{stream}"), content)
            .await
    }

    async fn complete_exec_command_result(
        &self,
        captured: &CapturedOutput,
        status: &RunningProcessExitStatus,
        requested_max_output_tokens: Option<u64>,
        command_diagnostics: Option<CommandCostDiagnostics>,
    ) -> Result<ExecCommandExecution> {
        #[cfg(test)]
        inject_command_exit(true).await;
        let stdout_total_chars = captured.stdout.total_chars;
        let stderr_total_chars = captured.stderr.total_chars;
        let stdout_total_lines = captured.stdout.total_lines();
        let stderr_total_lines = captured.stderr.total_lines();

        let non_empty_streams =
            usize::from(!captured.stdout.is_empty()) + usize::from(!captured.stderr.is_empty());
        let stream_count = non_empty_streams.max(1);
        let requested_max_output_tokens = requested_max_output_tokens.filter(|&value| value > 0);
        let requested_per_stream_chars = requested_max_output_tokens
            .map(|tokens| output_char_budget(Some(tokens as usize)) / stream_count);
        let spill_threshold_chars = requested_per_stream_chars.map_or(
            holon_domain::EXEC_COMMAND_ARTIFACT_SPILL_THRESHOLD_CHARS,
            |limit| holon_domain::EXEC_COMMAND_ARTIFACT_SPILL_THRESHOLD_CHARS.min(limit),
        );
        let preview_cap_chars = requested_per_stream_chars.map_or(
            holon_domain::EXEC_COMMAND_PERSISTED_PREVIEW_MAX_CHARS,
            |limit| holon_domain::EXEC_COMMAND_PERSISTED_PREVIEW_MAX_CHARS.min(limit),
        );

        let mut artifacts = Vec::new();
        let mut stdout_artifact = None;
        let mut stderr_artifact = None;

        let (stdout_preview, stdout_truncated) = if captured.stdout.is_empty() {
            (None, false)
        } else if captured.stdout.capture_truncated || stdout_total_chars > spill_threshold_chars {
            stdout_artifact = Some(artifacts.len());
            artifacts.push(ToolArtifactRef {
                path: self
                    .persist_exec_command_artifact("stdout", &captured.stdout.retained)
                    .await?,
            });
            let preview = captured.stdout.head_prefix(preview_cap_chars);
            (Some(preview), true)
        } else {
            (Some(captured.stdout.retained.clone()), false)
        };

        let (stderr_preview, stderr_truncated) = if captured.stderr.is_empty() {
            (None, false)
        } else if captured.stderr.capture_truncated || stderr_total_chars > spill_threshold_chars {
            stderr_artifact = Some(artifacts.len());
            artifacts.push(ToolArtifactRef {
                path: self
                    .persist_exec_command_artifact("stderr", &captured.stderr.retained)
                    .await?,
            });
            let preview = captured.stderr.head_prefix(preview_cap_chars);
            (Some(preview), true)
        } else {
            (Some(captured.stderr.retained.clone()), false)
        };

        // Pass the full in-memory stream to model rendering only when capture
        // retained the entire stream from byte 0. If output exceeded
        // `retention_bytes`, fall back to rendering the true head preview with
        // exact totals and the spilled artifact pointer.
        let capture = crate::tool::spec::ExecCommandStreamCapture {
            stdout: (!captured.stdout.is_empty() && !captured.stdout.capture_truncated)
                .then(|| captured.stdout.retained.clone()),
            stderr: (!captured.stderr.is_empty() && !captured.stderr.capture_truncated)
                .then(|| captured.stderr.retained.clone()),
            requested_max_output_tokens,
        };

        let exit_status = status.code();
        let result = ExecCommandResult {
            outcome: ExecCommandOutcome::Completed {
                exit_status,
                stdout_preview,
                stderr_preview,
                truncated: stdout_truncated || stderr_truncated,
                stdout_total_lines: (!captured.stdout.is_empty()).then_some(stdout_total_lines),
                stdout_total_chars: (!captured.stdout.is_empty()).then_some(stdout_total_chars),
                stderr_total_lines: (!captured.stderr.is_empty()).then_some(stderr_total_lines),
                stderr_total_chars: (!captured.stderr.is_empty()).then_some(stderr_total_chars),
                artifacts,
                stdout_artifact,
                stderr_artifact,
            },
            command_diagnostics,
            summary_text: Some(match exit_status {
                Some(code) => format!("command exited with status {code}"),
                None => format!("command exited with status {status}"),
            }),
        };
        Ok(ExecCommandExecution {
            result,
            capture: Some(capture),
        })
    }

    pub(super) async fn start_command_process(
        &self,
        resolved: &ResolvedCommandTask,
        trace_context: Option<&crate::observability::TraceContext>,
        tool_name: &str,
    ) -> Result<RunningCommand> {
        let started_at = chrono::Utc::now();
        let system = self.system();
        let execution = self
            .effective_execution(ExecutionScopeKind::CommandTask)
            .await
            .context(ProcessNotStarted)?;
        // Register before spawn can suspend. Cancellation never becomes an
        // absence proof for a process whose handle was not returned.
        let process_scope = super::resident_input_evidence::InputEvidenceScope {
            agent_id: self.inner.mutation_owner.agent_id().to_owned(),
            identity_incarnation: self.inner.identity_incarnation,
        };
        let process_responsibility =
            OriginalManagedProcess::before_spawn(&process_scope).context(ProcessNotStarted)?;
        process_responsibility
            .record_resource_start(
                self.inner.resources.gate.clone(),
                vec![
                    self.agent_home(),
                    execution.workspace.execution_root().to_path_buf(),
                    resolved.workdir.clone(),
                ],
            )
            .context(ProcessNotStarted)?;
        self.inner
            .control_cancellations
            .retain_managed_process(process_responsibility.clone())
            .context(ProcessNotStarted)?;
        let spawned = system
            .spawn(
                &execution,
                ProcessRequest {
                    program: ProgramInvocation::Shell {
                        command: resolved.spec.cmd.clone(),
                        shell: resolved.spec.shell.clone(),
                        login: resolved.spec.login,
                    },
                    cwd: Some(resolved.workdir.clone()),
                    env: resolved.env.clone(),
                    env_policy: ProcessEnvPolicy::InheritStripped {
                        remove: Self::inherited_holon_env_keys(),
                    },
                    stdin: if resolved.spec.accepts_input {
                        StdioSpec::Piped
                    } else {
                        StdioSpec::Null
                    },
                    tty: resolved.spec.tty,
                    capture: CaptureSpec::BOTH,
                    timeout: None,
                    purpose: ProcessPurpose::CommandTask,
                },
            )
            .await;
        let mut process = spawned.map_err(|error| {
            let not_started = error.is::<ProcessNotStarted>();
            let error = anyhow!(
                ToolError::new("command_spawn_failed", "failed to start command process")
                    .with_details(json!({
                        "cmd": resolved.spec.cmd.clone(),
                        "shell": resolved.spec.shell.clone(),
                        "workdir": resolved.workdir.clone(),
                        "error": format!("{error:#}"),
                    }))
                    .with_recovery_hint(
                        "ensure the `shell` binary exists and the `workdir` directory is valid, or omit `shell`/`workdir` to use defaults",
                    )
                    .with_retryable(false)
            );
            if not_started {
                process_responsibility.record_not_started();
                error.context(ProcessNotStarted)
            } else {
                error
            }
        })?;
        process_responsibility.attach_original_handle(process.as_ref())?;
        let stdout = process
            .take_stdout()
            .ok_or_else(|| anyhow!("failed to capture command stdout"))?;
        let (tx, rx) = mpsc::channel(OUTPUT_CHANNEL_CAPACITY);
        let stdout_handle = tokio::spawn(read_output(stdout, OutputStream::Stdout, tx.clone()));
        let mut reader_handles = vec![super::join_once::JoinOnce::new(stdout_handle)];
        if let Some(stderr) = process.take_stderr() {
            reader_handles.push(super::join_once::JoinOnce::new(tokio::spawn(read_output(
                stderr,
                OutputStream::Stderr,
                tx,
            ))));
        }

        Ok(RunningCommand {
            process,
            process_responsibility: Some(process_responsibility),
            output_rx: rx,
            reader_handles,
            trace: trace_context.map(|parent| RunningCommandTrace {
                child_process_context: parent.child(),
                output_collect_context: parent.child(),
                parent_span_id: parent.span_id.clone(),
                started_at,
                tool_name: tool_name.to_string(),
            }),
        })
    }
}

async fn collect_remaining_output(running: &mut RunningCommand, captured: &mut CapturedOutput) {
    let drain = async {
        while let Some(chunk) = running.output_rx.recv().await {
            captured.push(&chunk);
        }
    };
    // After the main process exits, background children may hold pipe write-ends
    // open indefinitely.  Cap the drain so the agent cannot block forever.
    if tokio::time::timeout(COLLECT_OUTPUT_DRAIN_TIMEOUT, drain)
        .await
        .is_ok()
    {
        for handle in running.reader_handles.drain(..) {
            let _ = handle.await;
        }
    } else {
        for handle in running.reader_handles.drain(..) {
            handle.abort();
        }
    }
}

fn record_command_trace(
    running: &mut RunningCommand,
    process_completed_at: chrono::DateTime<chrono::Utc>,
    output_completed_at: chrono::DateTime<chrono::Utc>,
    status: crate::observability::TraceSpanStatus,
    outcome: &str,
) {
    let Some(trace) = running.trace.take() else {
        return;
    };
    let attributes = crate::observability::TraceAttributes {
        tool_name: Some(trace.tool_name),
        outcome: Some(outcome.to_string()),
        ..Default::default()
    };
    crate::observability::record_span(
        &trace.child_process_context,
        crate::observability::completed_span_at(
            "holon.tool.child_process",
            &trace.child_process_context,
            Some(trace.parent_span_id.clone()),
            trace.started_at,
            process_completed_at,
            status,
            attributes.clone(),
        ),
    );
    crate::observability::record_span(
        &trace.output_collect_context,
        crate::observability::completed_span_at(
            "holon.tool.output_collect",
            &trace.output_collect_context,
            Some(trace.parent_span_id),
            trace.started_at,
            output_completed_at,
            status,
            attributes,
        ),
    );
}

async fn collect_remaining_output_into_file(
    policy: CommandTaskOutputPolicy,
    running: &mut RunningCommand,
    captured: &mut CapturedOutput,
    output: &mut Option<BoundedOutputFile>,
    output_failure: &mut Option<CommandTaskOutputFailure>,
) {
    let drain = async {
        while let Some(chunk) = running.output_rx.recv().await {
            captured.push(&chunk);
            if output_failure.is_none() {
                if let Some(output) = output.as_mut() {
                    *output_failure = output
                        .write_chunk(&chunk.bytes)
                        .await
                        .err()
                        .map(|err| classify_output_write_error(&err));
                }
            }
            if output_failure.is_none() {
                *output_failure = output_quota_failure(policy, captured.emitted_bytes);
            }
            if let Some(failure) = output_failure.clone() {
                captured.fail(failure);
            }
        }
    };
    // After the main process exits, background children may hold pipe write-ends
    // open indefinitely.  Cap the drain so the agent cannot block forever.
    if tokio::time::timeout(COLLECT_OUTPUT_DRAIN_TIMEOUT, drain)
        .await
        .is_ok()
    {
        for handle in running.reader_handles.drain(..) {
            let _ = handle.await;
        }
    } else {
        for handle in running.reader_handles.drain(..) {
            handle.abort();
        }
    }
}

fn build_command_task_result_text(
    summary: &str,
    output_path: Option<&PathBuf>,
    status_label: &str,
    exit_status: Option<i32>,
    output_summary: Option<String>,
    error: Option<&str>,
) -> String {
    let mut lines = vec![format!("command task {status_label}: {summary}")];
    if let Some(output_path) = output_path {
        lines.push(format!("output_path: {}", output_path.display()));
    } else {
        lines.push("output_path: unavailable (output capture file was not opened)".into());
    }
    if let Some(code) = exit_status {
        lines.push(format!("exit_status: {code}"));
    }
    if let Some(summary) = output_summary {
        lines.push(format!("output_summary:\n{summary}"));
    }
    if let Some(error) = error {
        lines.push(format!("error: {error}"));
    }
    lines.join("\n")
}

fn command_task_detail(
    resolved: &ResolvedCommandTask,
    promoted_from_exec_command: bool,
    captured: &CapturedOutput,
    exit_status: Option<i32>,
    error: Option<&str>,
    terminal_snapshot_ready: bool,
) -> serde_json::Value {
    serde_json::json!({
        "cmd": resolved.spec.cmd,
        "cmd_digest": command_digest(&resolved.spec.cmd),
        "wait_policy": "background",
        "workdir": resolved.workdir,
        "execution": resolved.execution,
        "shell": resolved.spec.shell,
        "login": resolved.spec.login,
        "tty": resolved.spec.tty,
        "yield_time_ms": resolved.spec.yield_time_ms,
        "max_output_tokens": resolved.spec.max_output_tokens,
        "output_policy": resolved.output_policy,
        "output_capture": captured.output_capture_snapshot(),
        "terminal_reentry": resolved.spec.terminal_reentry,
        "promoted_from_exec_command": promoted_from_exec_command,
        "accepts_input": resolved.spec.accepts_input && !terminal_snapshot_ready,
        "input_target": if resolved.spec.accepts_input && !terminal_snapshot_ready {
            Some(if resolved.spec.tty { "tty" } else { "stdin" })
        } else {
            None::<&str>
        },
        "output_path": captured.output_file_opened.then_some(&resolved.output_path),
        "initial_output": captured.initial_output(resolved.spec.max_output_tokens),
        "output_summary": captured.summary(resolved.spec.max_output_tokens),
        "terminal_snapshot_ready": terminal_snapshot_ready,
        "exit_status": exit_status,
        "error": error,
    })
}

#[derive(Debug)]
struct CommandTaskTerminal {
    status: TaskStatus,
    exit_status: Option<i32>,
    error: Option<String>,
    cancel_requested: bool,
    force_stop_requested: bool,
}

fn apply_command_task_cancel_provenance(
    detail: &mut serde_json::Value,
    status: &TaskStatus,
    cancel_requested: bool,
    force_stop_requested: bool,
) {
    if *status != TaskStatus::Cancelled {
        return;
    }
    let Some(detail_map) = detail.as_object_mut() else {
        return;
    };
    if cancel_requested {
        detail_map.insert("cancel_requested".into(), serde_json::json!(true));
    }
    if force_stop_requested {
        detail_map.insert("force_stop_requested".into(), serde_json::json!(true));
        detail_map.insert(
            "cancelled_reason".into(),
            serde_json::json!("force_stop_requested"),
        );
    } else if cancel_requested {
        detail_map.insert(
            "cancelled_reason".into(),
            serde_json::json!("cancel_requested"),
        );
    }
}

fn command_task_detail_flag(detail: Option<&serde_json::Value>, key: &str) -> bool {
    detail
        .and_then(|detail| detail.get(key))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn task_status_label(status: &TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "queued",
        TaskStatus::Running => "running",
        TaskStatus::Cancelling => "cancelling",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
        TaskStatus::Interrupted => "interrupted",
    }
}

fn push_tail(buffer: &mut String, chunk: &str, max_chars: usize) {
    buffer.push_str(chunk);
    trim_to_tail(buffer, max_chars);
}

fn push_tail_bytes(buffer: &mut String, chunk: &str, max_bytes: usize) {
    if max_bytes == 0 {
        buffer.clear();
        return;
    }
    if chunk.len() >= max_bytes {
        let mut start = chunk.len() - max_bytes;
        while start < chunk.len() && !chunk.is_char_boundary(start) {
            start += 1;
        }
        buffer.clear();
        buffer.push_str(&chunk[start..]);
        return;
    }
    buffer.push_str(chunk);
    if buffer.len() > max_bytes {
        let mut start = buffer.len() - max_bytes;
        while start < buffer.len() && !buffer.is_char_boundary(start) {
            start += 1;
        }
        buffer.drain(..start);
    }
}

fn trim_to_tail(buffer: &mut String, max_chars: usize) {
    let char_count = buffer.chars().count();
    if char_count <= max_chars {
        return;
    }
    let trim_chars = char_count - max_chars;
    let trim_at = buffer
        .char_indices()
        .nth(trim_chars)
        .map(|(index, _)| index)
        .unwrap_or(buffer.len());
    buffer.drain(..trim_at);
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests {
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
    include!("command_task/producer_tests.rs");
    include!("command_task/producer_source_tests.rs");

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

    async fn resolved_command(
        runtime: &RuntimeHandle,
        spec: &CommandTaskSpec,
    ) -> ResolvedCommandTask {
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
        assert!(task
            .detail
            .as_ref()
            .unwrap()
            .get("parent_turn_id")
            .is_none());
        let generation = task.detail.as_ref().unwrap()["rejoin_generation"]
            .as_u64()
            .unwrap();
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
        assert_eq!(metadata["task_detail"]["rejoin_generation"], generation);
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
            assert_eq!(
                metadata["task_detail"]["rejoin_obligation_id"],
                creation_fence.obligation_id
            );
            assert_eq!(
                metadata["task_detail"]["rejoin_generation"],
                creation_fence.generation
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
                AgentProvider, ConversationMessage, ModelBlock, ModelToolCallKind,
                ProviderTurnRequest, ProviderTurnResponse,
            },
            runtime::scheduler_executor::{
                RunLoopPoll, ScheduledMessage, SchedulerDecisionExecutor,
            },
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

        let trace =
            crate::observability::recent_trace(&tool_context.trace_id).expect("command trace");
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
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod temp_dir_tests;
