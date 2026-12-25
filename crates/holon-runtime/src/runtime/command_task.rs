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
    _checkout_execution: Option<crate::host_registry::CheckoutExecutionGuard>,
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

        let _checkout_execution = self
            .admit_project_execution_root(
                spec.workdir.as_deref(),
                Some(&workdir),
                false,
                "command_task",
                crate::system::WorkspaceUsageIntent::Write,
            )
            .await?;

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
            _checkout_execution,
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
        let detail = self.task_creation_detail(detail).await?;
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
        if let Some(probe) = original_process
            .as_ref()
            .and_then(|running| running.process.registered_group_probe())
        {
            let _ = control_lease.process_group.set(probe);
        }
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
mod tests;

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod temp_dir_tests;
