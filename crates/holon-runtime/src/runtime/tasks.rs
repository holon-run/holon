#[path = "tasks/work_planning.rs"]
mod work_planning;
use work_planning::{WorkCommandRead, WorkCommandReadMode};

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "tasks/live_work_record_tests.rs"]
mod live_work_record_tests;

use super::message_dispatch::message_text;
use super::mutation_owner::OwnerDiagnosticPhase;
use super::waiting::WorkItemBlockerClearance;
use super::{task_state_reducer, *};
use crate::config::{ModelRef, ProviderId};
use crate::host::ChildInvocationReason;
use crate::model_discovery::{ModelDiscoveryCacheState, ModelDiscoveryCacheStatus};
use crate::runtime_db::transitions::WorkCommandLane;
use crate::runtime_error::{
    describe_runtime_error, sanitize_runtime_error_text, RuntimeError, RuntimeErrorContext,
    RuntimeErrorDomain,
};
use crate::tool::helpers::truncate_output_to_char_budget;
use crate::tool::ToolError;
use crate::types::{
    brief_created_event_for, AgentLifecycleDisposition, AgentModelRequest, AgentModelResolution,
    AgentModelResolutionStatus, BriefKind, BriefRecord, ChildAgentWorkspaceMode,
    CommandTaskStatusSnapshot, CompletionReportRequirement, CompletionReportState, FailureArtifact,
    FailureArtifactCategory, TaskInputResult, TaskKind, TaskListEntry, TaskOutputResult,
    TaskOutputRetrievalStatus, TaskOutputSnapshot, TaskStatusSnapshot, TodoItem, ToolArtifactRef,
    WaitConditionRecord, WaitConditionStatus, WorkItemCompletionIntent, WorkItemContinuationFrame,
    WorkItemContinuationState, WorkItemPlanStatus, WorkItemReadiness, WorkItemRecord,
    WorkItemState, AGENT_MESSAGE_WAIT_TASK_KIND, CHILD_AGENT_TASK_KIND,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

const MESSAGE_WAIT_RECOVERY_SUBSYSTEM: &str = "agent_message_wait_recovery";

pub(super) fn is_message_wait_recovery_summary(message: &MessageEnvelope) -> bool {
    message.kind == MessageKind::TaskStatus
        && message.delivery_surface == Some(MessageDeliverySurface::TaskRejoin)
        && message.admission_context == Some(AdmissionContext::RuntimeOwned)
        && message.authority_class == AuthorityClass::RuntimeInstruction
        && matches!(&message.origin, MessageOrigin::System { subsystem }
            if subsystem == MESSAGE_WAIT_RECOVERY_SUBSYSTEM)
}

pub(crate) fn queued_task_status_protocol_is_valid(message: &MessageEnvelope) -> bool {
    if is_message_wait_recovery_summary(message) {
        return true;
    }
    // A legacy status can establish its reducer input without a prior Task.
    // Require its own typed record and origin, not unrelated Task history.
    matches!(
        (&message.origin, task_from_message(message, &message.agent_id)),
        (MessageOrigin::Task { task_id }, Ok(task))
            if !task_id.is_empty() && *task_id == task.id
                && message.task_id.as_ref().is_none_or(|id| id == task_id)
    )
}

pub(super) enum ReplyReconciliation {
    Ready,
    Changed,
    WaitingForReceipt,
}

#[path = "task_output.rs"]
mod output;
pub(crate) use output::{RunOnceTaskOutputRetention, RunOnceTaskOutputs, TaskOutputResultRead};

#[path = "task_message_wait_monitor.rs"]
mod message_wait_monitor;
use message_wait_monitor::{MessageWaitMonitorFailure, MessageWaitMonitorRetry};

const TASK_OUTPUT_POLL_INTERVAL_MS: u64 = 100;
const TASK_OUTPUT_PREVIEW_CHAR_BUDGET: usize = 8_000;
const SPAWN_AGENT_TASK_LABEL_CHAR_BUDGET: usize = 120;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ChildInvocationRecoveryState {
    Pending,
    RecoveryBlocked,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ChildInvocationRecoveryStage {
    Resolve,
    Commit,
}

impl ChildInvocationRecoveryStage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Resolve => "resolve",
            Self::Commit => "commit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildInvocationPersistStep {
    TaskRecord,
    Observation,
    OriginalValidation,
    TaskTransition,
}

impl ChildInvocationPersistStep {
    fn as_str(self) -> &'static str {
        match self {
            Self::TaskRecord => "task_record",
            Self::Observation => "observation",
            Self::OriginalValidation => "original_validation",
            Self::TaskTransition => "task_transition",
        }
    }
}

#[derive(Debug)]
struct ChildInvocationPersistError {
    step: ChildInvocationPersistStep,
    error: anyhow::Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildInvocationDiagnosticPersistOutcome {
    Persisted,
    Unchanged,
    SkippedTerminalOrAbsent,
}

enum ChildInvocationDiagnosticFailure {
    Resolve,
    Persist {
        stage: ChildInvocationRecoveryStage,
        step: ChildInvocationPersistStep,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiagnosticPersistLogStatus {
    Failed,
    Retrying,
    Recovered,
    Abandoned,
}

impl DiagnosticPersistLogStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Retrying => "retrying",
            Self::Recovered => "recovered",
            Self::Abandoned => "abandoned",
        }
    }
}

const DIAGNOSTIC_PERSIST_MAX_ATTEMPTS: u32 = 4;
const DIAGNOSTIC_PERSIST_INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const DIAGNOSTIC_PERSIST_MAX_BACKOFF: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiagnosticPersistDecision {
    FirstFailureRetryScheduled { attempt: u32, max_attempts: u32 },
    RetryFailed { attempt: u32, max_attempts: u32 },
    PermanentFailureAbandoned { attempt: u32 },
    RetryBudgetExhausted { attempts: u32, max_attempts: u32 },
}

#[derive(Debug, Clone)]
struct DiagnosticTargetFailureState {
    failures: u32,
    next_retry_at: Option<tokio::time::Instant>,
    next_backoff: Duration,
    abandoned: bool,
}

#[derive(Debug)]
struct DiagnosticPersistTracker {
    persisted: Option<(ChildInvocationRecoveryState, ChildInvocationReason)>,
    // Retained across consecutive write failures so alternating between targets
    // cannot reset a previously seen target's backoff or retry budget. Cleared
    // once any diagnostic write succeeds.
    failed_targets: Vec<(
        (ChildInvocationRecoveryState, ChildInvocationReason),
        DiagnosticTargetFailureState,
    )>,
    max_attempts: u32,
    initial_backoff: Duration,
    max_backoff: Duration,
}

impl DiagnosticPersistTracker {
    fn new() -> Self {
        Self::with_limits(
            DIAGNOSTIC_PERSIST_MAX_ATTEMPTS,
            DIAGNOSTIC_PERSIST_INITIAL_BACKOFF,
            DIAGNOSTIC_PERSIST_MAX_BACKOFF,
        )
    }

    fn with_limits(max_attempts: u32, initial_backoff: Duration, max_backoff: Duration) -> Self {
        Self {
            persisted: None,
            failed_targets: Vec::new(),
            max_attempts: max_attempts.max(1),
            initial_backoff,
            max_backoff,
        }
    }

    fn target_failure(
        &self,
        target: (ChildInvocationRecoveryState, ChildInvocationReason),
    ) -> Option<&DiagnosticTargetFailureState> {
        self.failed_targets
            .iter()
            .find_map(|(seen, state)| (*seen == target).then_some(state))
    }

    fn target_failure_mut(
        &mut self,
        target: (ChildInvocationRecoveryState, ChildInvocationReason),
    ) -> &mut DiagnosticTargetFailureState {
        if let Some(index) = self
            .failed_targets
            .iter()
            .position(|(seen, _)| *seen == target)
        {
            return &mut self.failed_targets[index].1;
        }
        self.failed_targets.push((
            target,
            DiagnosticTargetFailureState {
                failures: 0,
                next_retry_at: None,
                next_backoff: self.initial_backoff,
                abandoned: false,
            },
        ));
        &mut self
            .failed_targets
            .last_mut()
            .expect("inserted target failure state")
            .1
    }

    fn should_attempt(
        &self,
        target: (ChildInvocationRecoveryState, ChildInvocationReason),
        now: tokio::time::Instant,
    ) -> bool {
        if self.persisted == Some(target) {
            return false;
        }
        let Some(state) = self.target_failure(target) else {
            return true;
        };
        if state.abandoned {
            return false;
        }
        state.next_retry_at.is_none_or(|deadline| now >= deadline)
    }

    fn record_success(
        &mut self,
        target: (ChildInvocationRecoveryState, ChildInvocationReason),
    ) -> u32 {
        let prior_failures = self
            .failed_targets
            .iter()
            .map(|(_, state)| state.failures)
            .fold(0_u32, u32::saturating_add);
        self.persisted = Some(target);
        self.failed_targets.clear();
        prior_failures
    }

    fn record_failure(
        &mut self,
        target: (ChildInvocationRecoveryState, ChildInvocationReason),
        now: tokio::time::Instant,
        permanent: bool,
    ) -> DiagnosticPersistDecision {
        let max_attempts = self.max_attempts;
        let max_backoff = self.max_backoff;
        let state = self.target_failure_mut(target);
        state.failures = state.failures.saturating_add(1);
        if permanent {
            state.abandoned = true;
            state.next_retry_at = None;
            return if state.failures == 1 {
                DiagnosticPersistDecision::PermanentFailureAbandoned { attempt: 1 }
            } else {
                DiagnosticPersistDecision::RetryBudgetExhausted {
                    attempts: state.failures,
                    max_attempts,
                }
            };
        }
        if state.failures >= max_attempts {
            state.abandoned = true;
            state.next_retry_at = None;
            return DiagnosticPersistDecision::RetryBudgetExhausted {
                attempts: state.failures,
                max_attempts,
            };
        }
        state.next_retry_at = Some(now + state.next_backoff);
        state.next_backoff = (state.next_backoff * 2).min(max_backoff);
        if state.failures == 1 {
            DiagnosticPersistDecision::FirstFailureRetryScheduled {
                attempt: 1,
                max_attempts,
            }
        } else {
            DiagnosticPersistDecision::RetryFailed {
                attempt: state.failures,
                max_attempts,
            }
        }
    }
}

fn is_permanent_diagnostic_persist_failure(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<crate::host::RuntimeHostUnavailable>()
            .is_some()
            || cause
                .downcast_ref::<RuntimeMutationIdentityRetired>()
                .is_some()
            || matches!(
                cause.downcast_ref::<mutation_owner::MutationOwnerError>(),
                Some(mutation_owner::MutationOwnerError::Replaced)
            )
            || matches!(
                cause.downcast_ref::<crate::runtime_db::task_snapshot::TaskSnapshotError>(),
                Some(
                    crate::runtime_db::task_snapshot::TaskSnapshotError::RetiredScope
                        | crate::runtime_db::task_snapshot::TaskSnapshotError::ForeignRecord(_)
                )
            )
    })
}

struct SanitizedSupervisedInvocationError {
    domain: RuntimeErrorDomain,
    code: String,
    retryable: bool,
    operator_message: String,
    db_operation: Option<String>,
    phase: Option<String>,
    table: Option<String>,
    sqlite_code: Option<i32>,
    sqlite_extended_code: Option<i32>,
}

fn classify_supervised_invocation_error(
    error: &anyhow::Error,
) -> SanitizedSupervisedInvocationError {
    let descriptor = describe_runtime_error(error);
    let context = &descriptor.safe_context;
    let write = holon_storage::persistence::persistence_failure(error);
    let extended = crate::runtime_db::persistence::sqlite_extended_code(error);
    let sqlite_code = context
        .get("sqlite_code")
        .and_then(|code| code.parse::<i32>().ok())
        .or_else(|| extended.map(|code| code & 0xff));
    let sqlite_extended_code = context
        .get("sqlite_extended_code")
        .and_then(|code| code.parse::<i32>().ok())
        .or(extended);
    let operator_message = if descriptor.domain == RuntimeErrorDomain::Unknown {
        // Even sanitized arbitrary text could contain task content.
        if sqlite_extended_code.is_some() {
            "SQLite operation failed".to_string()
        } else {
            "runtime operation failed".to_string()
        }
    } else {
        sanitize_runtime_error_text(&descriptor.operator_message)
    };
    SanitizedSupervisedInvocationError {
        domain: descriptor.domain,
        code: descriptor.code,
        retryable: descriptor.retryable,
        operator_message,
        db_operation: context.get("operation").cloned().or_else(|| {
            write
                .and_then(|failure| failure.operation())
                .map(str::to_owned)
        }),
        phase: context
            .get("phase")
            .cloned()
            .or_else(|| write.map(|failure| failure.phase().as_str().to_owned())),
        table: context
            .get("table")
            .cloned()
            .or_else(|| write.and_then(|failure| failure.table()).map(str::to_owned)),
        sqlite_code,
        sqlite_extended_code,
    }
}

fn degraded_supervised_invocation_observation(error: &anyhow::Error) -> serde_json::Value {
    let classified = classify_supervised_invocation_error(error);
    let mut value = serde_json::json!({
        "observation_unavailable": true,
        "error_domain": format!("{:?}", classified.domain).to_ascii_lowercase(),
        "error_code": classified.code,
        "retryable": classified.retryable,
    });
    if let Some(code) = classified.sqlite_code {
        value["sqlite_code"] = serde_json::json!(code);
    }
    if let Some(code) = classified.sqlite_extended_code {
        value["sqlite_extended_code"] = serde_json::json!(code);
    }
    value
}

fn log_supervised_invocation_failure(
    failure: ChildInvocationDiagnosticFailure,
    task_id: &str,
    child_agent_id: &str,
    reason: ChildInvocationReason,
    error: &anyhow::Error,
) {
    let classified = classify_supervised_invocation_error(error);
    match failure {
        ChildInvocationDiagnosticFailure::Resolve => {
            tracing::error!(
                task_id,
                child_agent_id,
                reason = ?reason,
                operation = "resolve",
                stage = "resolve",
                domain = ?classified.domain,
                code = classified.code.as_str(),
                retryable = classified.retryable,
                operator_message = classified.operator_message.as_str(),
                db_operation = classified.db_operation.as_deref(),
                phase = classified.phase.as_deref(),
                table = classified.table.as_deref(),
                sqlite_code = classified.sqlite_code,
                sqlite_extended_code = classified.sqlite_extended_code,
                "could not resolve supervised invocation"
            );
        }
        ChildInvocationDiagnosticFailure::Persist { stage, step } => {
            tracing::error!(
                task_id,
                child_agent_id,
                resolution_reason = ?reason,
                operation = "persist",
                stage = stage.as_str(),
                persist_step = step.as_str(),
                persist_status = DiagnosticPersistLogStatus::Failed.as_str(),
                domain = ?classified.domain,
                code = classified.code.as_str(),
                retryable = classified.retryable,
                operator_message = classified.operator_message.as_str(),
                db_operation = classified.db_operation.as_deref(),
                phase = classified.phase.as_deref(),
                table = classified.table.as_deref(),
                sqlite_code = classified.sqlite_code,
                sqlite_extended_code = classified.sqlite_extended_code,
                "could not persist supervised invocation diagnostic; original monitor retains recovery responsibility"
            );
        }
    }
}

fn log_supervised_invocation_persist_decision(
    stage: ChildInvocationRecoveryStage,
    step: ChildInvocationPersistStep,
    task_id: &str,
    child_agent_id: &str,
    reason: ChildInvocationReason,
    error: &anyhow::Error,
    decision: DiagnosticPersistDecision,
) {
    let classified = classify_supervised_invocation_error(error);
    match decision {
        DiagnosticPersistDecision::FirstFailureRetryScheduled {
            attempt,
            max_attempts,
        } => {
            tracing::error!(
                task_id,
                child_agent_id,
                resolution_reason = ?reason,
                operation = "persist",
                stage = stage.as_str(),
                persist_step = step.as_str(),
                persist_status = DiagnosticPersistLogStatus::Failed.as_str(),
                persist_attempt = attempt,
                persist_max_attempts = max_attempts,
                domain = ?classified.domain,
                code = classified.code.as_str(),
                retryable = classified.retryable,
                operator_message = classified.operator_message.as_str(),
                db_operation = classified.db_operation.as_deref(),
                phase = classified.phase.as_deref(),
                table = classified.table.as_deref(),
                sqlite_code = classified.sqlite_code,
                sqlite_extended_code = classified.sqlite_extended_code,
                "could not persist supervised invocation diagnostic; original monitor retains recovery responsibility"
            );
        }
        DiagnosticPersistDecision::PermanentFailureAbandoned { attempt } => {
            tracing::error!(
                task_id,
                child_agent_id,
                resolution_reason = ?reason,
                operation = "persist",
                stage = stage.as_str(),
                persist_step = step.as_str(),
                persist_status = DiagnosticPersistLogStatus::Abandoned.as_str(),
                persist_attempt = attempt,
                persist_max_attempts = 1_u32,
                domain = ?classified.domain,
                code = classified.code.as_str(),
                retryable = classified.retryable,
                operator_message = classified.operator_message.as_str(),
                db_operation = classified.db_operation.as_deref(),
                phase = classified.phase.as_deref(),
                table = classified.table.as_deref(),
                sqlite_code = classified.sqlite_code,
                sqlite_extended_code = classified.sqlite_extended_code,
                "could not persist supervised invocation diagnostic; original monitor retains recovery responsibility"
            );
        }
        DiagnosticPersistDecision::RetryFailed {
            attempt,
            max_attempts,
        } => {
            tracing::debug!(
                task_id,
                child_agent_id,
                resolution_reason = ?reason,
                operation = "persist",
                stage = stage.as_str(),
                persist_step = step.as_str(),
                persist_status = DiagnosticPersistLogStatus::Retrying.as_str(),
                persist_attempt = attempt,
                persist_max_attempts = max_attempts,
                domain = ?classified.domain,
                code = classified.code.as_str(),
                retryable = classified.retryable,
                "retrying supervised invocation diagnostic persistence"
            );
        }
        DiagnosticPersistDecision::RetryBudgetExhausted {
            attempts,
            max_attempts,
        } => {
            tracing::warn!(
                task_id,
                child_agent_id,
                resolution_reason = ?reason,
                operation = "persist",
                stage = stage.as_str(),
                persist_step = step.as_str(),
                persist_status = DiagnosticPersistLogStatus::Abandoned.as_str(),
                persist_attempts = attempts,
                persist_max_attempts = max_attempts,
                domain = ?classified.domain,
                code = classified.code.as_str(),
                retryable = classified.retryable,
                operator_message = classified.operator_message.as_str(),
                db_operation = classified.db_operation.as_deref(),
                phase = classified.phase.as_deref(),
                table = classified.table.as_deref(),
                sqlite_code = classified.sqlite_code,
                sqlite_extended_code = classified.sqlite_extended_code,
                "exhausted supervised invocation diagnostic persistence retries; original monitor retains recovery responsibility"
            );
        }
    }
}

fn log_supervised_invocation_persist_recovered(
    stage: ChildInvocationRecoveryStage,
    task_id: &str,
    child_agent_id: &str,
    reason: ChildInvocationReason,
    prior_failures: u32,
) {
    tracing::info!(
        task_id,
        child_agent_id,
        resolution_reason = ?reason,
        operation = "persist",
        stage = stage.as_str(),
        persist_status = DiagnosticPersistLogStatus::Recovered.as_str(),
        prior_failures,
        persist_attempts = prior_failures.saturating_add(1),
        "persisted supervised invocation diagnostic after retry"
    );
}

fn supervised_invocation_resolution_failure(
    task_id: &str,
    child_agent_id: &str,
    error: &anyhow::Error,
    reported: &mut bool,
) -> (ChildInvocationRecoveryState, ChildInvocationReason) {
    let reason = ChildInvocationReason::ResolutionFailed;
    if !*reported {
        log_supervised_invocation_failure(
            ChildInvocationDiagnosticFailure::Resolve,
            task_id,
            child_agent_id,
            reason,
            error,
        );
        *reported = true;
    }
    (ChildInvocationRecoveryState::RecoveryBlocked, reason)
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod supervised_invocation_failure_tests;

#[derive(Debug, Clone)]
struct TaskMessageSnapshot {
    state: TaskStatus,
    text: String,
}

pub use holon_domain::WorkItemFocusTransitionWarning;

pub use holon_domain::WorkItemFocusTransition;

pub use holon_domain::WorkItemContinuationSummary;

#[derive(Debug, Clone)]
pub struct PickedWorkItem {
    pub previous_work_item: Option<WorkItemRecord>,
    pub current_work_item: WorkItemRecord,
    pub transition: WorkItemFocusTransition,
    pub continuation_created: Option<WorkItemContinuationSummary>,
    pub continuation_resolved: Option<WorkItemContinuationSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ContinuationPathTermination {
    ReachesCurrent,
    NoCurrentFocus,
    MissingLink {
        missing_work_item_id: String,
        originating_continuation_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ContinuationPathAnalysis {
    frames: Vec<WorkItemContinuationFrame>,
    termination: ContinuationPathTermination,
}

fn active_continuations_by_suspended<'a>(
    active_continuations: &[WorkItemContinuationFrame],
) -> Result<BTreeMap<&str, &WorkItemContinuationFrame>> {
    let mut by_suspended = BTreeMap::new();
    let mut by_active = BTreeMap::new();
    for frame in active_continuations {
        if let Some(existing) = by_suspended.insert(frame.suspended_work_item_id.as_str(), frame) {
            return Err(RuntimeError::validation(
                "continuation_topology_ambiguous",
                format!(
                    "active continuation topology has competing suspended edges {} and {} for work item {}",
                    existing.id, frame.id, frame.suspended_work_item_id
                ),
            )
            .into());
        }
        if let Some(existing) = by_active.insert(frame.active_work_item_id.as_str(), frame) {
            return Err(RuntimeError::validation(
                "continuation_topology_ambiguous",
                format!(
                    "active continuation topology has competing active edges {} and {} for work item {}",
                    existing.id, frame.id, frame.active_work_item_id
                ),
            )
            .into());
        }
    }
    Ok(by_suspended)
}

pub(super) fn analyze_continuation_path(
    target_work_item_id: &str,
    current_work_item_id: Option<&str>,
    active_continuations: &[WorkItemContinuationFrame],
) -> Result<ContinuationPathAnalysis> {
    let by_suspended = active_continuations_by_suspended(active_continuations)?;
    let mut frames: Vec<WorkItemContinuationFrame> = Vec::new();
    let mut visited = BTreeSet::new();
    let mut work_item_id = target_work_item_id;
    loop {
        let Some(frame) = by_suspended.get(work_item_id).copied() else {
            let originating = frames
                .last()
                .expect("continuation path starts from a yielded target");
            let termination = if current_work_item_id.is_none() {
                ContinuationPathTermination::NoCurrentFocus
            } else {
                ContinuationPathTermination::MissingLink {
                    missing_work_item_id: work_item_id.to_string(),
                    originating_continuation_id: originating.id.clone(),
                }
            };
            return Ok(ContinuationPathAnalysis {
                frames,
                termination,
            });
        };
        if !visited.insert(frame.id.clone()) {
            return Err(RuntimeError::validation(
                "continuation_topology_cycle",
                format!(
                    "active continuation topology contains a cycle at continuation {}",
                    frame.id
                ),
            )
            .into());
        }
        frames.push(frame.clone());
        if current_work_item_id == Some(frame.active_work_item_id.as_str()) {
            return Ok(ContinuationPathAnalysis {
                frames,
                termination: ContinuationPathTermination::ReachesCurrent,
            });
        }
        work_item_id = frame.active_work_item_id.as_str();
    }
}

#[derive(Debug, Clone)]
pub struct CompletedWorkItem {
    pub work_item: WorkItemRecord,
    pub continuation_resumed: Option<WorkItemContinuationSummary>,
}

fn child_agent_task_detail(workspace_mode: ChildAgentWorkspaceMode) -> serde_json::Value {
    serde_json::json!({
        "wait_policy": crate::types::TaskWaitPolicy::Background,
        "workspace_mode": workspace_mode,
        "lifecycle_disposition": AgentLifecycleDisposition::DeleteOnTerminal,
    })
}

const REJOIN_OBLIGATION_ID_DETAIL: &str = "rejoin_obligation_id";
const REJOIN_GENERATION_DETAIL: &str = "rejoin_generation";
const PARENT_TURN_ID_DETAIL: &str = "parent_turn_id";
const COMMAND_CREATION_ID_DETAIL: &str = "command_creation_id";
const RESULT_EXECUTION_TURN_ID_DETAIL: &str = "result_execution_turn_id";

fn copy_task_rejoin_contract(task: &TaskRecord, detail: &mut serde_json::Value) {
    let Some(target) = detail.as_object_mut() else {
        return;
    };
    let source = task.detail.as_ref().and_then(serde_json::Value::as_object);
    for key in [
        "task_rejoin",
        REJOIN_OBLIGATION_ID_DETAIL,
        REJOIN_GENERATION_DETAIL,
        PARENT_TURN_ID_DETAIL,
        COMMAND_CREATION_ID_DETAIL,
    ] {
        target.remove(key);
        if let Some(value) = source.and_then(|source| source.get(key)) {
            target.insert(key.into(), value.clone());
        }
    }
}

pub(super) fn task_rejoin_fence(
    task: &TaskRecord,
) -> Result<crate::domain::execution_protocol::RejoinFence> {
    task.rejoin_fence().map_err(anyhow::Error::msg)
}

/// The real creator may allocate obligation/generation before any parent Turn.
/// This shape carries no rejoin permission and borrows without allocation.
pub(super) fn unbound_task_rejoin_generation(task: &TaskRecord) -> Option<u64> {
    let detail = task.detail.as_ref()?;
    if detail.get(PARENT_TURN_ID_DETAIL).is_some()
        || detail.get(COMMAND_CREATION_ID_DETAIL).is_some()
    {
        return None;
    }
    TaskRecord::creator_generation(&task.id, detail)
}

pub(super) fn spawn_agent_task_label(initial_message: &str) -> String {
    let collapsed = initial_message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let label = if collapsed.is_empty() {
        "delegated child agent task".to_string()
    } else {
        collapsed
    };
    crate::tool::helpers::truncate_text(&label, SPAWN_AGENT_TASK_LABEL_CHAR_BUDGET)
}

fn inherited_model_parameters(
    model: &crate::types::AgentModelState,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let mut parameters = serde_json::Map::new();
    if let Some(reasoning_effort) = model.override_reasoning_effort.clone() {
        parameters.insert("reasoning_effort".into(), reasoning_effort.into());
    }
    (!parameters.is_empty()).then_some(parameters)
}

fn inherited_spawn_model_resolution(model: &crate::types::AgentModelState) -> AgentModelResolution {
    AgentModelResolution {
        requested: None,
        resolved_provider: model.effective_model.provider.as_str().to_string(),
        resolved_model: model.effective_model.model.clone(),
        resolved_parameters: inherited_model_parameters(model),
        resolution_status: AgentModelResolutionStatus::Inherited,
        policy_notes: Vec::new(),
    }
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

fn task_with_status(
    task: &TaskRecord,
    status: TaskStatus,
    detail: Option<serde_json::Value>,
) -> TaskRecord {
    TaskRecord {
        id: task.id.clone(),
        agent_id: task.agent_id.clone(),
        kind: task.kind.clone(),
        status,
        created_at: task.created_at,
        updated_at: Utc::now(),
        parent_message_id: task.parent_message_id.clone(),
        work_item_id: task.work_item_id.clone(),
        summary: task.summary.clone(),
        detail,
        recovery: task.recovery.clone(),
    }
}

fn task_result_detail(
    task: &TaskRecord,
    detail: Option<serde_json::Value>,
    result_turn_id: Option<&str>,
) -> serde_json::Value {
    let mut detail = detail.unwrap_or_else(|| serde_json::json!({}));
    copy_task_rejoin_contract(task, &mut detail);
    if let Some(detail) = detail.as_object_mut() {
        detail.remove(RESULT_EXECUTION_TURN_ID_DETAIL);
        if let Some(result_turn_id) = result_turn_id {
            detail.insert(
                RESULT_EXECUTION_TURN_ID_DETAIL.into(),
                serde_json::json!(result_turn_id),
            );
        }
    }
    detail
}

pub(in crate::runtime) fn task_with_result_message(
    task: &TaskRecord,
    status: TaskStatus,
    detail: Option<serde_json::Value>,
    result_message: &MessageEnvelope,
) -> TaskRecord {
    let detail = task_result_detail(task, detail, result_message.turn_id.as_deref());
    let mut terminal_task = task_with_status(task, status, Some(detail));
    terminal_task.parent_message_id = Some(result_message.id.clone());
    terminal_task
}

pub(super) fn restart_task_result_message_id(task_id: &str) -> String {
    format!("message:task-restart:{task_id}")
}

// Interruption observes the original Task. A Result's own synthetic Turn must
// not promote a real creator's parent-less obligation into a rejoin fence.
fn task_with_original_interrupted_result(
    task: &TaskRecord,
    result_message: &MessageEnvelope,
) -> TaskRecord {
    task_with_result_message(
        task,
        TaskStatus::Interrupted,
        task.detail.clone(),
        result_message,
    )
}

fn interrupted_task_result_message(
    task: &TaskRecord,
    interrupted_reason: &'static str,
) -> MessageEnvelope {
    let status_before = task
        .detail
        .as_ref()
        .and_then(|detail| {
            detail
                .get("status_before_restart")
                .or_else(|| detail.get("status_before_stop"))
        })
        .and_then(|value| value.as_str())
        .unwrap_or("running");
    let result_turn_id = crate::ids::turn_id();
    let detail = task_result_detail(task, task.detail.clone(), Some(&result_turn_id));
    let mut message = MessageEnvelope {
        id: if interrupted_reason == "runtime_restarted" {
            restart_task_result_message_id(&task.id)
        } else {
            crate::ids::message_id()
        },
        turn_id: Some(result_turn_id),
        work_item_id: task.effective_work_item_id().map(ToString::to_string),
        metadata: Some(serde_json::json!({
            "task_id": task.id,
            "task_kind": task.kind,
            "task_status": "interrupted",
            "task_summary": task.summary,
            "task_detail": detail,
            "task_recovery": task.recovery,
            "work_item_id": task.effective_work_item_id(),
            "status_before_restart": status_before,
            "interrupted_reason": interrupted_reason,
        })),
        ..MessageEnvelope::new(
            task.agent_id.clone(),
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task.id.clone(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: format!(
                    "task {} was interrupted because the {}",
                    task.id,
                    if interrupted_reason == "runtime_restarted" {
                        "runtime restarted"
                    } else {
                        "agent stopped"
                    }
                ),
            },
        )
        .with_admission(
            MessageDeliverySurface::TaskRejoin,
            AdmissionContext::RuntimeOwned,
        )
    };
    message.task_id = Some(task.id.clone());
    message
}

/// Freeze all nondeterminism before the Control transaction; no cleanup/IO.
pub(super) fn prepare_lifecycle_stop_task_result(
    task: &TaskRecord,
    prepared_at: chrono::DateTime<chrono::Utc>,
) -> Result<crate::runtime_db::control_transition::ControlTaskResult> {
    let prior_status = task_status_name(&task.status);
    let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
    let detail_map = detail
        .as_object_mut()
        .ok_or_else(|| anyhow!("Task detail must be an object for lifecycle Stop"))?;
    detail_map.insert("status_before_stop".into(), serde_json::json!(prior_status));
    detail_map.insert("task_status".into(), serde_json::json!("interrupted"));
    detail_map.insert(
        "interrupted_reason".into(),
        serde_json::json!("agent_stopped"),
    );
    detail_map.insert("interrupted_at".into(), to_json_value(&prepared_at));
    let interrupted = TaskRecord {
        status: TaskStatus::Interrupted,
        updated_at: prepared_at,
        parent_message_id: None,
        detail: Some(detail),
        ..task.clone()
    };
    let mut message = interrupted_task_result_message(&interrupted, "agent_stopped");
    message.created_at = prepared_at;
    let mut terminal = task_with_result_message(
        &interrupted,
        TaskStatus::Interrupted,
        interrupted.detail.clone(),
        &message,
    );
    terminal.updated_at = prepared_at;
    Ok(crate::runtime_db::control_transition::ControlTaskResult {
        task: terminal,
        message,
    })
}

impl RuntimeHandle {
    pub(super) async fn task_creation_detail(
        &self,
        mut detail: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let parent_turn_id = self.agent_state().await?.current_turn_id;
        let detail = detail
            .as_object_mut()
            .ok_or_else(|| anyhow!("task detail must be a JSON object"))?;
        detail.remove(REJOIN_OBLIGATION_ID_DETAIL);
        detail.remove(REJOIN_GENERATION_DETAIL);
        detail.insert("task_rejoin".into(), serde_json::json!(true));
        if let Some(parent_turn_id) = parent_turn_id {
            detail.insert(
                PARENT_TURN_ID_DETAIL.into(),
                serde_json::json!(parent_turn_id),
            );
        }
        Ok(serde_json::Value::Object(detail.clone()))
    }

    pub(super) fn task_detail_preserving_rejoin_contract(
        &self,
        task: &TaskRecord,
        mut detail: serde_json::Value,
    ) -> serde_json::Value {
        copy_task_rejoin_contract(task, &mut detail);
        detail
    }

    pub(super) async fn task_work_item_binding(&self) -> Option<String> {
        let guard = self.inner.agent.lock().await;
        guard
            .state
            .current_turn_work_item_id
            .clone()
            .or_else(|| guard.state.current_work_item_id.clone())
    }

    pub(super) async fn create_agent_invocation_task(
        &self,
        summary: String,
        prompt: String,
        authority_class: AuthorityClass,
        target_agent_id: Option<String>,
        created_new_subagent: bool,
        workspace_mode: ChildAgentWorkspaceMode,
    ) -> Result<TaskRecord> {
        self.ensure_background_tasks_allowed(crate::types::ACTOR_INVOCATION_TASK_KIND)
            .await?;
        let agent_id = self.agent_id().await?;
        let work_item_id = self.task_work_item_binding().await;
        let recovery = TaskRecoverySpec::AgentInvocation {
            summary: summary.clone(),
            prompt,
            authority_class,
            target_agent_id,
            created_new_subagent,
            workspace_mode,
            lifecycle_disposition: AgentLifecycleDisposition::Retain,
        };
        let task_id = crate::ids::task_id();
        let detail = self
            .task_creation_detail(serde_json::json!({
                "wait_policy": crate::types::TaskWaitPolicy::Background,
                "workspace_mode": workspace_mode,
                "created_new_subagent": created_new_subagent,
            }))
            .await?;
        let task = TaskRecord {
            id: task_id,
            agent_id,
            kind: TaskKind::ActorInvocation,
            status: TaskStatus::Queued,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: None,
            work_item_id,
            summary: Some(summary),
            detail: Some(detail),
            recovery: Some(recovery),
        };
        self.apply_task_transition(task_state_reducer::TaskTransition::new(
            &task,
            "task_created",
        ))
        .await?;
        Ok(task)
    }

    pub(super) async fn create_agent_message_wait_task(
        &self,
        summary: String,
        message: String,
        target_agent_id: String,
        authority_class: AuthorityClass,
        reply_timeout_ms: Option<u64>,
    ) -> Result<TaskRecord> {
        self.ensure_background_tasks_allowed(AGENT_MESSAGE_WAIT_TASK_KIND)
            .await?;
        let agent_id = self.agent_id().await?;
        let work_item_id = self.task_work_item_binding().await;
        let timeout = reply_timeout_ms.unwrap_or(30 * 60 * 1000);
        let reply_deadline_at = if timeout == 0 {
            None
        } else {
            let duration = chrono::Duration::try_milliseconds(
                i64::try_from(timeout)
                    .map_err(|_| anyhow!("reply_timeout_ms exceeds the supported duration"))?,
            )
            .ok_or_else(|| anyhow!("reply_timeout_ms exceeds the supported duration"))?;
            Some(
                self.now()
                    .checked_add_signed(duration)
                    .ok_or_else(|| anyhow!("reply_timeout_ms exceeds the supported deadline"))?,
            )
        };
        let recovery = TaskRecoverySpec::AgentMessageWait {
            summary: summary.clone(),
            message,
            target_agent_id: target_agent_id.clone(),
            authority_class,
            delivery_id: None,
            after_delivery_rowid: None,
            reply_deadline_at,
            requester_incarnation: Some(self.instance_incarnation()),
        };
        let task_id = crate::ids::task_id();
        let detail = self
            .task_creation_detail(serde_json::json!({
                "wait_policy": crate::types::TaskWaitPolicy::Background,
                "target_agent_id": target_agent_id,
                "business_completion": false,
            }))
            .await?;
        let task = TaskRecord {
            id: task_id,
            agent_id,
            kind: TaskKind::AgentMessageWait,
            status: TaskStatus::Queued,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: None,
            work_item_id,
            summary: Some(summary),
            detail: Some(detail),
            recovery: Some(recovery),
        };
        self.apply_task_transition(task_state_reducer::TaskTransition::new(
            &task,
            "task_created",
        ))
        .await?;
        Ok(task)
    }

    pub(super) async fn start_agent_message_wait_monitor(
        &self,
        task: TaskRecord,
        authority_class: AuthorityClass,
        target_agent_id: String,
        delivery_id: String,
        after_delivery_rowid: i64,
        task_detail: serde_json::Value,
        recovered: bool,
    ) -> Result<TaskRecord> {
        let mut queued_task = TaskRecord {
            updated_at: Utc::now(),
            detail: Some(self.task_detail_preserving_rejoin_contract(&task, task_detail.clone())),
            ..task
        };
        if let Some(TaskRecoverySpec::AgentMessageWait {
            delivery_id: recovery_delivery_id,
            after_delivery_rowid: recovery_after_delivery_rowid,
            ..
        }) = queued_task.recovery.as_mut()
        {
            *recovery_delivery_id = Some(delivery_id);
            *recovery_after_delivery_rowid = Some(after_delivery_rowid);
        }
        let admitted_task = match self
            .apply_task_transition_record(task_state_reducer::TaskTransition::new(
                &queued_task,
                "task_agent_message_wait_admitted",
            ))
            .await
        {
            Ok(record) => record,
            Err(error) => {
                // A captured fast reply can complete the wait task between the
                // reducer's latest-record read and its commit transaction, so
                // admission may collide with an already-terminal record.  First
                // writer wins: accept the persisted terminal record instead of
                // failing the invocation with a completed -> queued conflict.
                let admission_conflict = error.chain().find_map(|cause| {
                    cause
                        .downcast_ref::<crate::runtime_db::RuntimeStateTransitionConflict>()
                        .filter(|conflict| {
                            conflict.domain() == "task" && conflict.record_id() == queued_task.id
                        })
                });
                if admission_conflict.is_some() {
                    if let Ok(Some(latest)) = self.task_record(&queued_task.id).await {
                        if is_terminal_task_status(&latest.status) {
                            return Ok(latest);
                        }
                    }
                }
                return Err(error);
            }
        };
        if is_terminal_task_status(&admitted_task.status) {
            return Ok(admitted_task);
        }
        queued_task = admitted_task;

        self.inner.notify.notify_one();
        let task_detail = queued_task.detail.clone().unwrap_or(task_detail);
        let runtime = self.clone();
        let task_record = queued_task.clone();
        let task_id = queued_task.id.clone();
        let _registration = self
            .admit_control_task_handle_registration(&task_record)
            .await?;
        let control_lease = self.inner.control_cancellations.task(&task_record);
        let control_lease_for_cleanup = control_lease.clone();
        let mut task_handles = self.inner.task_handles.lock().await;
        let monitor = async move {
            let _ = runtime
                .monitor_agent_message_wait(
                    task_record,
                    authority_class,
                    target_agent_id,
                    after_delivery_rowid,
                    task_detail,
                    recovered,
                )
                .await;
            runtime
                .release_completed_task_handle_exact(&task_id, control_lease_for_cleanup.lease_id())
                .await;
        };
        // The host (group d) message-wait retry tests capture the spawned monitor's logs.
        #[cfg(all(test, holon_lib_test_shard = "d"))]
        let monitor = tracing::instrument::WithSubscriber::with_current_subscriber(monitor);
        let handle = tokio::spawn(monitor);
        control_lease.attach(handle);
        task_handles.insert(
            queued_task.id.clone(),
            command_task::ManagedTaskHandle::Async(
                super::control_cancellation::SharedControlTaskHandle(control_lease),
            ),
        );
        Ok(queued_task)
    }

    #[cfg(test)]
    pub(crate) async fn abort_async_task_monitor_for_test(&self, task_id: &str) {
        // The durable task record can become visible before the monitor spawn
        // finishes its handle registration under load; poll for the handle with a
        // hang-protection budget instead of panicking on the first miss (#5811).
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let handle = loop {
            let handle = self.inner.task_handles.lock().await.remove(task_id);
            match handle {
                Some(handle) => break handle,
                None if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                None => {
                    let record = self.task_record(task_id).await;
                    let keys = {
                        let handles = self.inner.task_handles.lock().await;
                        handles.keys().take(12).cloned().collect::<Vec<_>>()
                    };
                    panic!(
                        "expected async task monitor for {task_id}; record={record:?} live_handles={keys:?}"
                    );
                }
            }
        };
        let command_task::ManagedTaskHandle::Async(handle) = handle else {
            panic!("expected async task monitor for {task_id}");
        };
        handle.abort();
        let _ = handle.await;
    }

    pub(super) async fn start_agent_invocation_monitor(
        &self,
        task: TaskRecord,
        authority_class: AuthorityClass,
        worktree: bool,
        child_agent_id: String,
        child_turn_baseline: u64,
        delivery_id: Option<String>,
        task_detail: serde_json::Value,
        recovered: bool,
    ) -> Result<TaskRecord> {
        let existing = {
            let task_handles = self.inner.task_handles.lock().await;
            task_handles
                .get(&task.id)
                .and_then(|handle| handle.control_lease())
        };
        let latest = self
            .task_record(&task.id)
            .await?
            .unwrap_or_else(|| task.clone());
        if task_state_reducer::is_terminal_task_status(&latest.status) {
            return Ok(latest);
        }
        if let Some(lease) = existing {
            if let Some(original) = lease
                .original_child()?
                .filter(|source| source.has_terminal_responsibility())
            {
                original.source_view()?.validate_generation(&latest)?;
                if original.observed_terminal().is_some() {
                    // The physical result is already retained. Resume that same
                    // capsule, never a new monitor, source, observation or lease.
                    self.continue_original_child_terminal(original).await?;
                } else {
                    anyhow::ensure!(
                        !lease.is_finished(),
                        "original monitor still owns an unfinished Running stage; recovery cannot replace its lease"
                    );
                }
                return Ok(self.task_record(&task.id).await?.unwrap_or(latest));
            }
            if !lease.is_finished() {
                return Ok(latest);
            }
        }
        let queued_task = TaskRecord {
            updated_at: Utc::now(),
            detail: Some(self.task_detail_preserving_rejoin_contract(&task, task_detail.clone())),
            ..task
        };
        self.apply_task_transition(task_state_reducer::TaskTransition::new(
            &queued_task,
            "task_agent_invocation_admitted",
        ))
        .await?;

        let (_registration, control_lease, producer) =
            self.admit_original_child_monitor(&queued_task).await?;
        let runtime = self.clone();
        let task_record = queued_task.clone();
        let task_id = queued_task.id.clone();
        let lifecycle_disposition = match queued_task.recovery.as_ref() {
            Some(TaskRecoverySpec::AgentInvocation {
                lifecycle_disposition,
                ..
            })
            | Some(TaskRecoverySpec::ChildAgentTask {
                lifecycle_disposition,
                ..
            }) => *lifecycle_disposition,
            _ => AgentLifecycleDisposition::Retain,
        };
        // Its invocation/delivery already exists in the canonical Task. Save
        // the actual monitor parameters before the Async lease can be aborted.
        producer.retain_monitor_stage(
            task_record.clone(),
            authority_class.clone(),
            worktree,
            recovered,
            lifecycle_disposition,
            child_agent_id.clone(),
            child_turn_baseline,
            delivery_id.clone(),
            task_detail.clone(),
        )?;
        let mut task_handles = self.inner.task_handles.lock().await;
        let monitor = async move {
            #[cfg(test)]
            let clock_monitor_observation = producer.clone();
            if let Err(error) = runtime
                .monitor_spawned_child_agent_task(
                    task_record,
                    producer,
                    authority_class,
                    worktree,
                    recovered,
                    lifecycle_disposition,
                    child_agent_id,
                    child_turn_baseline,
                    delivery_id,
                    task_detail,
                )
                .await
            {
                #[cfg(test)]
                clock_monitor_observation.record_clock_monitor_failure_for_test(&error);
                tracing::warn!(task_id=%task_id,error=%error,"original child monitor stage remains retained");
            }
        };
        // The host (group d) diagnostic retry test captures the spawned monitor's logs.
        #[cfg(all(test, holon_lib_test_shard = "d"))]
        let monitor = tracing::instrument::WithSubscriber::with_current_subscriber(monitor);
        let handle = tokio::spawn(monitor);
        control_lease.attach(handle);
        task_handles.insert(
            queued_task.id.clone(),
            command_task::ManagedTaskHandle::Async(
                super::control_cancellation::SharedControlTaskHandle(control_lease),
            ),
        );
        Ok(queued_task)
    }

    pub(super) async fn fail_agent_invocation_task(
        &self,
        task: &TaskRecord,
        error: &anyhow::Error,
    ) -> Result<()> {
        let failed = super::agent_services::failed_invocation_task(task, error);
        self.persist_task_status_direct(&failed, "task_agent_invocation_failed")
            .await
    }

    pub(super) async fn fail_new_subagent_invocation_task(
        &self,
        task: &TaskRecord,
        error: &anyhow::Error,
        known_child: Option<(String, u64)>,
        spawn_terminated_before_identity: bool,
    ) -> (TaskStatus, crate::types::InitialInputDeliveryJudgment) {
        use crate::runtime_db::initial_input_delivery::{
            evaluate_initial_input_delivery, InitialInputJudgmentContext,
        };
        let latest = self.runtime_db().tasks().latest(&task.id).ok().flatten();
        let base = latest.clone().unwrap_or_else(|| task.clone());
        let mut failed = super::agent_services::failed_invocation_task(&base, error);
        let detail = failed.detail.get_or_insert_with(|| serde_json::json!({}));
        if let Some(map) = detail.as_object_mut() {
            // Preserve any committed fields passed in `task` (for example after spawn succeeded
            // before monitor registration failed) without overwriting monotone committed bindings.
            if let Some(incoming) = task.detail.as_ref().and_then(serde_json::Value::as_object) {
                for key in [
                    "source_message_id",
                    "source_turn_id",
                    "child_agent_id",
                    "target",
                    "target_identity_incarnation",
                    "worktree",
                    "created_new_subagent",
                    "execution_driver",
                    "acp_model",
                ] {
                    if !map.contains_key(key) {
                        if let Some(value) = incoming.get(key) {
                            map.insert(key.into(), value.clone());
                        }
                    }
                }
            }
            if let Some((ref child_id, incarnation)) = known_child {
                map.entry("child_agent_id".to_string())
                    .or_insert_with(|| serde_json::json!(child_id));
                map.entry("target".to_string()).or_insert_with(|| {
                    serde_json::json!({
                        "kind": "child_agent",
                        "agent_id": child_id,
                        "incarnation": incarnation,
                    })
                });
                map.entry("target_identity_incarnation".to_string())
                    .or_insert_with(|| serde_json::json!(incarnation));
            }
        }
        let ctx = InitialInputJudgmentContext {
            known_child: known_child.clone(),
            spawn_terminated_before_identity,
            spawn_path_terminated: true,
            evaluating_spawn_failure: true,
        };
        let judgment = evaluate_initial_input_delivery(self.runtime_db(), &failed, &ctx);
        if let Some(map) = failed
            .detail
            .get_or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
        {
            if let (Some(ref cid), Some(inc)) =
                (&judgment.child_agent_id, judgment.child_incarnation)
            {
                map.entry("child_agent_id".to_string())
                    .or_insert_with(|| serde_json::json!(cid));
                map.entry("target".to_string()).or_insert_with(|| {
                    serde_json::json!({
                        "kind": "child_agent",
                        "agent_id": cid,
                        "incarnation": inc,
                    })
                });
                map.entry("target_identity_incarnation".to_string())
                    .or_insert_with(|| serde_json::json!(inc));
            }
            if judgment.identity_state == crate::types::InitialInputIdentityState::NotCreated {
                map.insert("spawn_identity_not_created".into(), serde_json::json!(true));
            }
            if judgment.state == crate::types::InitialInputCommitState::NotCommitted
                && judgment.identity_state == crate::types::InitialInputIdentityState::Created
            {
                map.insert(
                    "spawn_terminated_before_commit".into(),
                    serde_json::json!(true),
                );
            }
            if let Ok(value) = serde_json::to_value(&judgment) {
                map.insert("initial_input_delivery".into(), value);
            }
        }
        if is_terminal_task_status(&base.status) {
            // Task is already terminal (e.g. concurrent cancellation); do not overwrite it.
            let persisted_judgment = evaluate_initial_input_delivery(
                self.runtime_db(),
                &base,
                &InitialInputJudgmentContext::for_task_status(&base),
            );
            return (base.status, persisted_judgment);
        }
        match self
            .persist_task_status_direct_record(&failed, "task_agent_invocation_failed")
            .await
        {
            Ok(canonical) => {
                if canonical.status == failed.status && canonical.detail == failed.detail {
                    (canonical.status, judgment)
                } else {
                    let canonical_judgment = evaluate_initial_input_delivery(
                        self.runtime_db(),
                        &canonical,
                        &InitialInputJudgmentContext::for_task_status(&canonical),
                    );
                    (canonical.status, canonical_judgment)
                }
            }
            Err(persist_error) => {
                tracing::warn!(
                    task_id = %task.id,
                    error = %persist_error,
                    "failed to persist new_subagent failure task transition"
                );
                let current = self
                    .runtime_db()
                    .tasks()
                    .latest(&task.id)
                    .ok()
                    .flatten()
                    .unwrap_or(base);
                // If we could not persist Failed (e.g. DB busy), do not claim NotCommitted
                // while the task remains non-terminal; re-evaluate conservatively.
                let fallback_ctx = InitialInputJudgmentContext {
                    known_child,
                    spawn_terminated_before_identity: false,
                    spawn_path_terminated: false,
                    evaluating_spawn_failure: false,
                };
                let fallback =
                    evaluate_initial_input_delivery(self.runtime_db(), &current, &fallback_ctx);
                (current.status, fallback)
            }
        }
    }

    pub(super) async fn ensure_background_tasks_allowed(&self, surface: &str) -> Result<()> {
        let state = self.agent_state().await?;
        crate::system::ensure_background_task_allowed(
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

    pub async fn schedule_child_agent_task(
        &self,
        summary: String,
        prompt: String,
        authority_class: AuthorityClass,
        workspace_mode: ChildAgentWorkspaceMode,
    ) -> Result<TaskRecord> {
        let _admission = self.execution_admission_lease()?;
        match workspace_mode {
            ChildAgentWorkspaceMode::Inherit => {
                self.schedule_inherited_child_agent_task(summary, prompt, authority_class)
                    .await
            }
            ChildAgentWorkspaceMode::Worktree => {
                self.schedule_worktree_child_agent_task(summary, prompt, authority_class)
                    .await
            }
        }
    }

    async fn schedule_inherited_child_agent_task(
        &self,
        summary: String,
        prompt: String,
        authority_class: AuthorityClass,
    ) -> Result<TaskRecord> {
        self.ensure_background_tasks_allowed(CHILD_AGENT_TASK_KIND)
            .await?;
        let agent_id = self.agent_id().await?;
        let work_item_id = self.task_work_item_binding().await;
        let workspace_mode = ChildAgentWorkspaceMode::Inherit;
        let recovery = TaskRecoverySpec::ChildAgentTask {
            summary: summary.clone(),
            prompt: prompt.clone(),
            authority_class: authority_class.clone(),
            workspace_mode,
            lifecycle_disposition: AgentLifecycleDisposition::DeleteOnTerminal,
        };
        let task_id = crate::ids::task_id();
        let detail = self
            .task_creation_detail(child_agent_task_detail(workspace_mode))
            .await?;
        let task = TaskRecord {
            id: task_id,
            agent_id: agent_id.clone(),
            kind: TaskKind::ChildAgentTask,
            status: TaskStatus::Queued,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: None,
            work_item_id,
            summary: Some(summary.clone()),
            detail: Some(detail),
            recovery: Some(recovery),
        };
        self.apply_task_transition(task_state_reducer::TaskTransition::new(
            &task,
            "task_created",
        ))
        .await?;

        if self.inner.host_bridge.is_some() {
            self.spawn_child_agent_task(task.clone(), prompt, authority_class, false, false)
                .await?;
            return Ok(task);
        }

        let runtime = self.clone();
        let task_record = task.clone();
        let task_id = task.id.clone();
        let _registration = self
            .admit_control_task_handle_registration(&task_record)
            .await?;
        let control_lease = self.inner.control_cancellations.task(&task_record);
        let control_lease_for_cleanup = control_lease.clone();
        let mut task_handles = self.inner.task_handles.lock().await;
        let handle = tokio::spawn(async move {
            let running_message = MessageEnvelope {
                metadata: Some(serde_json::json!({
                    "task_id": task_record.id,
                    "task_kind": task_record.kind,
                    "task_status": "running",
                    "task_summary": task_record.summary,
                    "task_detail": task_record.detail,
                    "task_recovery": task_record.recovery,
                    "work_item_id": task_record.work_item_id.clone(),
                })),
                ..MessageEnvelope::new(
                    agent_id.clone(),
                    MessageKind::TaskStatus,
                    MessageOrigin::Task {
                        task_id: task_record.id.clone(),
                    },
                    authority_class.clone(),
                    Priority::Background,
                    MessageBody::Text {
                        text: format!(
                            "child agent task started: {}",
                            task_record.summary.clone().unwrap_or_default()
                        ),
                    },
                )
                .with_admission(
                    MessageDeliverySurface::TaskRejoin,
                    AdmissionContext::RuntimeOwned,
                )
            };
            let _ = runtime.enqueue(running_message).await;

            let subagent_result = runtime
                .run_subagent_prompt(&agent_id, &prompt, &authority_class)
                .await;
            let (text, status) = match subagent_result {
                Ok(text) => (text, TaskStatus::Completed),
                Err(err) => (format!("child agent failed: {err:#}"), TaskStatus::Failed),
            };
            let status_label = task_status_label(&status);
            let mut task_detail = task_record
                .detail
                .clone()
                .unwrap_or_else(|| serde_json::json!({}));
            task_detail["output_summary"] = serde_json::json!(text.clone());

            let result_message = MessageEnvelope {
                turn_id: Some(crate::ids::turn_id()),
                metadata: Some(serde_json::json!({
                    "task_id": task_record.id,
                    "task_kind": task_record.kind,
                    "task_status": status_label,
                    "task_summary": task_record.summary,
                    "task_detail": task_detail.clone(),
                    "task_recovery": task_record.recovery,
                    "work_item_id": task_record.work_item_id.clone(),
                })),
                ..MessageEnvelope::new(
                    agent_id,
                    MessageKind::TaskResult,
                    MessageOrigin::Task {
                        task_id: task_record.id.clone(),
                    },
                    AuthorityClass::RuntimeInstruction,
                    Priority::Next,
                    MessageBody::Text { text },
                )
                .with_admission(
                    MessageDeliverySurface::TaskRejoin,
                    AdmissionContext::RuntimeOwned,
                )
            };
            let terminal_task =
                task_with_result_message(&task_record, status, Some(task_detail), &result_message);
            if let Err(error) = runtime
                .commit_terminal_task_result(&terminal_task, "task_status_updated", &result_message)
                .await
            {
                tracing::warn!(
                    task_id = %terminal_task.id,
                    error = %error,
                    "failed to persist terminal task status before task result"
                );
            }

            runtime
                .release_completed_task_handle_exact(
                    &task_record.id,
                    control_lease_for_cleanup.lease_id(),
                )
                .await;
        });
        control_lease.attach(handle);
        task_handles.insert(
            task_id,
            command_task::ManagedTaskHandle::Async(
                super::control_cancellation::SharedControlTaskHandle(control_lease),
            ),
        );
        drop(task_handles);

        Ok(task)
    }

    /// Recovery hint for `model_request_rejected ... is not in the model catalog`.
    ///
    /// Discovery-capable providers explain why the catalog is empty (missing,
    /// stale, or unauthenticated cache) and point at the refresh command, so a
    /// self-hosted OpenAI-compatible gateway does not look like a dead end.
    async fn model_catalog_rejection_hint(&self, model_ref: &ModelRef) -> Option<String> {
        let status = self
            .provider_discovery_cache_status(&model_ref.provider)
            .await
            .ok()
            .flatten()?;
        model_catalog_rejection_hint_for(&model_ref.provider, &status)
    }

    pub async fn resolve_agent_model_request(
        &self,
        tool_name: &str,
        request: Option<AgentModelRequest>,
    ) -> Result<AgentModelResolution> {
        let Some(request) = request else {
            let inherited = self.model_state_for(&self.agent_state().await?);
            return Ok(inherited_spawn_model_resolution(&inherited));
        };

        let provider = ProviderId::parse(&request.provider).map_err(|error| {
            ToolError::new(
                "invalid_tool_input",
                format!("{tool_name} model.provider is invalid: {error}"),
            )
            .with_details(serde_json::json!({
                "field": "model.provider",
                "validation_error": error.to_string(),
            }))
            .with_recovery_hint("provide a valid lowercase provider id, or omit `model` to inherit")
        })?;
        let requested_model = request.model.trim();
        if requested_model.is_empty() {
            return Err(anyhow::Error::from(
                ToolError::new(
                    "invalid_tool_input",
                    format!("{tool_name} model.model must not be empty"),
                )
                .with_details(serde_json::json!({
                    "field": "model.model",
                    "validation_error": "must not be empty",
                }))
                .with_recovery_hint("provide a non-empty model id, or omit `model` to inherit"),
            ));
        }
        let model_ref = ModelRef::new(provider.clone(), requested_model.to_string());
        let model_ref_string = model_ref.as_string();
        let all_availability = self.model_availability().await?;
        let availability = all_availability
            .iter()
            .find(|entry| entry.policy.model_ref == model_ref || entry.model == model_ref_string)
            .cloned();
        let Some(availability) = availability else {
            let to_model_entry = |entry: &crate::types::ResolvedModelAvailability| {
                serde_json::json!({
                    "provider": entry.policy.model_ref.provider.as_str(),
                    "model": entry.policy.model_ref.model,
                })
            };
            let mut candidate_models = all_availability
                .iter()
                .filter(|entry| entry.available && entry.policy.model_ref.provider == provider)
                .take(10)
                .map(to_model_entry)
                .collect::<Vec<_>>();
            if candidate_models.is_empty() {
                candidate_models = all_availability
                    .iter()
                    .filter(|entry| entry.available)
                    .take(10)
                    .map(to_model_entry)
                    .collect();
            }
            let recovery_hint = self
                .model_catalog_rejection_hint(&model_ref)
                .await
                .unwrap_or_else(|| {
                    "choose a {provider, model} entry from details.available_models or omit `model` to inherit"
                        .to_string()
                });
            return Err(anyhow::Error::from(
                ToolError::new(
                    "model_request_rejected",
                    format!("requested model {model_ref_string} is not in the model catalog"),
                )
                .with_details(serde_json::json!({
                    "requested_model": model_ref_string,
                    "resolution_status": "rejected",
                    "available_models": candidate_models,
                }))
                .with_recovery_hint(recovery_hint),
            ));
        };

        if !availability.available {
            let allow_fallback = request.allow_fallback.unwrap_or(true);
            let reason = availability
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| "model_unavailable".to_string());
            let recovery_hint = if allow_fallback {
                "request an available/selectable model; fallback for explicit unavailable agent model requests is not used before agent creation"
            } else {
                "request an available/selectable model, or omit model to inherit the parent model"
            };
            return Err(anyhow::Error::from(
                ToolError::new(
                    "model_request_rejected",
                    format!("requested model {model_ref_string} is unavailable: {reason}"),
                )
                .with_details(serde_json::json!({
                    "requested_model": model_ref_string,
                    "unavailable_reason": reason,
                    "allow_fallback": allow_fallback,
                    "resolution_status": "rejected",
                }))
                .with_recovery_hint(recovery_hint),
            ));
        }

        let mut resolved_parameters = serde_json::Map::new();
        let mut policy_notes = Vec::new();
        if let Some(reasoning_effort) = request.reasoning_effort.clone() {
            resolved_parameters.insert("reasoning_effort".into(), reasoning_effort.into());
        }
        if let Some(temperature) = request.temperature {
            resolved_parameters.insert("temperature".into(), temperature.into());
            policy_notes.push(
                "temperature is accepted for audit output; provider support is transport-specific"
                    .to_string(),
            );
        }
        if let Some(max_output_tokens) = request.max_output_tokens {
            resolved_parameters.insert("max_output_tokens".into(), max_output_tokens.into());
            policy_notes.push(
                "max_output_tokens is accepted for audit output; runtime policy may cap effective output"
                    .to_string(),
            );
        }

        Ok(AgentModelResolution {
            requested: Some(request),
            resolved_provider: availability.policy.model_ref.provider.as_str().to_string(),
            resolved_model: availability.policy.model_ref.model,
            resolved_parameters: (!resolved_parameters.is_empty()).then_some(resolved_parameters),
            resolution_status: AgentModelResolutionStatus::Accepted,
            policy_notes,
        })
    }

    fn schedule_worktree_child_agent_task(
        &self,
        summary: String,
        prompt: String,
        authority_class: AuthorityClass,
    ) -> impl std::future::Future<Output = Result<TaskRecord>> + Send + '_ {
        // Keep the large scheduling future out of its callers' inline state
        // when adding the diagnostic scope.
        OwnerDiagnosticPhase::BeforeTaskCreated.scope(Box::pin(
            self.schedule_worktree_child_agent_task_inner(summary, prompt, authority_class),
        ))
    }

    async fn schedule_worktree_child_agent_task_inner(
        &self,
        summary: String,
        prompt: String,
        authority_class: AuthorityClass,
    ) -> Result<TaskRecord> {
        self.ensure_background_tasks_allowed(CHILD_AGENT_TASK_KIND)
            .await?;
        let workspace_mode = ChildAgentWorkspaceMode::Worktree;
        let state = self.agent_state().await?;
        crate::system::ensure_workspace_projection_allowed(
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
            WorkspaceProjectionKind::GitWorktreeRoot,
            CHILD_AGENT_TASK_KIND,
        )?;
        let agent_id = self.agent_id().await?;
        let work_item_id = self.task_work_item_binding().await;
        let recovery = TaskRecoverySpec::ChildAgentTask {
            summary: summary.clone(),
            prompt: prompt.clone(),
            authority_class: authority_class.clone(),
            workspace_mode,
            lifecycle_disposition: AgentLifecycleDisposition::DeleteOnTerminal,
        };
        let task_id = crate::ids::task_id();
        let detail = self
            .task_creation_detail(child_agent_task_detail(workspace_mode))
            .await?;
        let task = TaskRecord {
            id: task_id,
            agent_id: agent_id.clone(),
            kind: TaskKind::ChildAgentTask,
            status: TaskStatus::Queued,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: None,
            work_item_id,
            summary: Some(summary.clone()),
            detail: Some(detail),
            recovery: Some(recovery),
        };
        self.apply_task_transition(task_state_reducer::TaskTransition::new(
            &task,
            "task_created",
        ))
        .await?;

        // The task_created transition has returned successfully. In particular,
        // this error path must not be interpreted as permission to reschedule.
        if self.inner.host_bridge.is_some() {
            OwnerDiagnosticPhase::PostCommitMonitorRegistration
                .scope(self.spawn_child_agent_task(
                    task.clone(),
                    prompt,
                    authority_class,
                    true,
                    false,
                ))
                .await?;
            return Ok(task);
        }

        let (_registration, control_lease, producer) =
            OwnerDiagnosticPhase::PostCommitMonitorRegistration
                .scope(self.admit_original_child_monitor(&task))
                .await?;
        let runtime = self.clone();
        let task_record = task.clone();
        let task_id = task.id.clone();
        let mut task_handles = self.inner.task_handles.lock().await;
        let handle = tokio::spawn(async move {
            let subagent_result = runtime
                .run_subagent_prompt_in_dedicated_worktree(
                    &agent_id,
                    &prompt,
                    &authority_class,
                    &task_record.id,
                )
                .await;

            let (text, status, mut task_detail, worktree_path): (
                String,
                TaskStatus,
                serde_json::Value,
                Option<(PathBuf, String, Vec<String>)>,
            ) = match subagent_result {
                Ok(result) => {
                    let worktree_path = result.worktree_path.clone();
                    let worktree_branch = result.worktree_branch.clone();
                    let changed_files = result.changed_files.clone();

                    let worktree_metadata = serde_json::json!({
                        "worktree_path": result.worktree_path,
                        "worktree_branch": result.worktree_branch,
                        "changed_files": result.changed_files,
                        "registration": result.registration,
                    });
                    (
                        worktree::format_worktree_task_result(&result),
                        if result.failed {
                            TaskStatus::Failed
                        } else {
                            TaskStatus::Completed
                        },
                        {
                            let mut detail = task_record
                                .detail
                                .clone()
                                .unwrap_or_else(|| serde_json::json!({}));
                            detail["worktree"] = worktree_metadata;
                            detail
                        },
                        Some((worktree_path, worktree_branch, changed_files)),
                    )
                }
                Err(err) => (
                    format!("worktree child agent failed: {err:#}"),
                    TaskStatus::Failed,
                    task_record
                        .detail
                        .clone()
                        .unwrap_or_else(|| serde_json::json!({})),
                    None,
                ),
            };

            // Actual cleanup is performed by the retained owned completion.
            let _original_worktree_path = worktree_path;
            task_detail["output_summary"] = serde_json::json!(text.clone());
            let status_label = task_status_label(&status);
            let mut metadata = serde_json::json!({
                "task_id": task_record.id,
                "task_kind": task_record.kind,
                "task_status": status_label,
                "task_summary": task_record.summary,
                "task_detail": task_detail.clone(),
                "task_recovery": task_record.recovery,
                "work_item_id": task_record.work_item_id.clone(),
            });
            if let Some(worktree) = metadata["task_detail"].get("worktree").cloned() {
                metadata["worktree"] = worktree;
            }
            let result_message = MessageEnvelope {
                turn_id: Some(crate::ids::turn_id()),
                metadata: Some(metadata),
                ..MessageEnvelope::new(
                    agent_id,
                    MessageKind::TaskResult,
                    MessageOrigin::Task {
                        task_id: task_record.id.clone(),
                    },
                    AuthorityClass::RuntimeInstruction,
                    Priority::Next,
                    MessageBody::Text { text },
                )
                .with_admission(
                    MessageDeliverySurface::TaskRejoin,
                    AdmissionContext::RuntimeOwned,
                )
            };
            let terminal_task =
                task_with_result_message(&task_record, status, Some(task_detail), &result_message);
            if let Err(error) = runtime
                .complete_observed_child_monitor(
                    producer,
                    terminal_task,
                    result_message,
                    None,
                    None,
                    true,
                )
                .await
            {
                tracing::warn!(task_id=%task_record.id,error=%error,"original worktree child terminal remains retained");
            }
        });
        control_lease.attach(handle);
        task_handles.insert(
            task_id,
            command_task::ManagedTaskHandle::Async(
                super::control_cancellation::SharedControlTaskHandle(control_lease),
            ),
        );
        drop(task_handles);

        Ok(task)
    }

    pub(in crate::runtime) async fn spawn_child_agent_task(
        &self,
        task_record: TaskRecord,
        prompt: String,
        authority_class: AuthorityClass,
        worktree: bool,
        recovered: bool,
    ) -> Result<()> {
        let Some(bridge) = self.inner.host_bridge.clone() else {
            return Err(anyhow!("child agent runtime requires a host bridge"));
        };
        let _agent_id = self.agent_id().await?;
        let lifecycle_disposition = match task_record.recovery.as_ref() {
            Some(TaskRecoverySpec::ChildAgentTask {
                lifecycle_disposition,
                ..
            }) => *lifecycle_disposition,
            _ => AgentLifecycleDisposition::DeleteOnTerminal,
        };

        let (_registration, control_lease, producer) =
            self.admit_original_child_monitor(&task_record).await?;
        let inherited_model_resolution =
            inherited_spawn_model_resolution(&self.model_state_for(&_registration.state));
        producer.retain_original_child_spawn(
            task_record,
            prompt,
            authority_class,
            worktree,
            recovered,
            lifecycle_disposition,
            inherited_model_resolution,
            self.now(),
        )?;
        let runtime = self.clone();
        let task_id = producer.address().admitted.key.id.clone();
        // Attach before the cancellable map wait. The barrier still prevents
        // any Host registration until the exact handle is published.
        let original = producer.clone();
        let (published, publication) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let result = async {
                publication
                    .await
                    .context("original child handle publication stopped")?;
                runtime
                    .continue_original_child_spawn(original.clone())
                    .await?;
                runtime
                    .continue_original_child_terminal(original.clone())
                    .await
            }
            .await;
            if let Err(error) = result {
                tracing::warn!(task_id=%original.address().admitted.key.id,error=%error,"original owned child spawn/monitor remains retained");
            }
        });
        control_lease.attach(handle);
        // If the caller is cancelled at this await, dropping the publication
        // sender finishes the attached observer without starting any Host kernel.
        let mut task_handles = self.inner.task_handles.lock().await;
        task_handles.insert(
            task_id,
            command_task::ManagedTaskHandle::Async(
                super::control_cancellation::SharedControlTaskHandle(control_lease),
            ),
        );
        let _ = published.send(());
        drop(task_handles);
        // This registration waits only for the existing Host registry fence,
        // never for the finite kernel or a parent mutation owner.
        let registered = bridge
            .start_original_child_spawn(self.clone(), producer.clone())
            .await;
        if let Err(error) = registered {
            if error.downcast_ref::<super::child_task_terminal::OriginalChildMonitorCancellationPending>().is_none() {
                producer.record_original_child_spawn_completion(Err(error))?;
            }
        }
        Ok(())
    }

    async fn monitor_agent_message_wait(
        &self,
        task_record: TaskRecord,
        authority_class: AuthorityClass,
        target_agent_id: String,
        after_delivery_rowid: i64,
        task_detail: serde_json::Value,
        recovered: bool,
    ) -> Result<()> {
        let Some(bridge) = self.inner.host_bridge.clone() else {
            return Err(anyhow!("agent message wait requires a host bridge"));
        };
        let agent_id = self.agent_id().await?;
        if !recovered {
            let running_message = MessageEnvelope {
                work_item_id: task_record.work_item_id.clone(),
                metadata: Some(serde_json::json!({
                    "task_id": task_record.id,
                    "task_created_at": task_record.created_at,
                    "task_kind": task_record.kind,
                    "task_status": "running",
                    "task_summary": task_record.summary,
                    "task_recovery": task_record.recovery,
                    "work_item_id": task_record.work_item_id.clone(),
                    "task_detail": task_detail.clone(),
                })),
                ..MessageEnvelope::new(
                    agent_id.clone(),
                    MessageKind::TaskStatus,
                    MessageOrigin::Task {
                        task_id: task_record.id.clone(),
                    },
                    authority_class,
                    Priority::Background,
                    MessageBody::Text {
                        text: format!(
                            "agent message wait started: {}",
                            task_record.summary.as_deref().unwrap_or_default()
                        ),
                    },
                )
                .with_admission(
                    MessageDeliverySurface::TaskRejoin,
                    AdmissionContext::RuntimeOwned,
                )
            };
            let _ = self.enqueue(running_message).await;
        }

        let mut retry = MessageWaitMonitorRetry::new();
        let result = loop {
            match bridge
                .await_agent_message(
                    &agent_id,
                    &target_agent_id,
                    after_delivery_rowid,
                    task_record.target().and_then(|target| target.incarnation),
                    Some(&task_record.id),
                )
                .await
            {
                Err(error)
                    if error.downcast_ref::<crate::host::ChildInvocationReason>()
                        != Some(&crate::host::ChildInvocationReason::IdentityMismatch) =>
                {
                    if self.message_wait_task_withdrawn(&task_record.id).await {
                        tracing::warn!(task_id = %task_record.id,
                            "message wait reply read stopped; durable task record no longer exists");
                        return Ok(());
                    }
                    match MessageWaitMonitorFailure::classify(&error) {
                        // Neither failure can be read here. The
                        // durable task stays with the successor owner.
                        MessageWaitMonitorFailure::OwnerReplaced
                        | MessageWaitMonitorFailure::TaskWithdrawn => {
                            tracing::warn!(task_id = %task_record.id, error = %error,
                                "message wait reply read stopped; durable task retained for owner recovery");
                            return Ok(());
                        }
                        // The persisted task no longer describes this wait, so
                        // reading can never resolve it. Mirror the commit side:
                        // leave the record untouched instead of retrying for
                        // the whole budget and then failing the wait.
                        MessageWaitMonitorFailure::CanonicalChanged => {
                            tracing::warn!(task_id = %task_record.id, error = %error,
                                "message wait reply read stopped; persisted task no longer describes this wait");
                            return Ok(());
                        }
                        MessageWaitMonitorFailure::Retryable => {}
                    }
                    let Some(delay) = retry.next_delay(tokio::time::Instant::now()) else {
                        // A reply that can never be read converges the wait as
                        // failed instead of leaving an orphan monitor.
                        tracing::error!(task_id = %task_record.id, error = %error,
                            "message wait reply read retry budget exhausted; converging wait as failed");
                        break Err(error);
                    };
                    tracing::warn!(task_id = %task_record.id, error = %error,
                        retry_in_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                        "message wait reply read failed; retrying");
                    tokio::time::sleep(delay).await;
                }
                result => break result,
            }
        };
        let (text, status, terminal_detail) = match result {
            Ok(result) => {
                let mut detail = task_detail;
                if let Some(result_detail) = result.task_detail {
                    if let (Some(detail), Some(result_detail)) =
                        (detail.as_object_mut(), result_detail.as_object())
                    {
                        detail.extend(result_detail.clone());
                    } else {
                        detail = result_detail;
                    }
                }
                (result.text, result.status, detail)
            }
            Err(error) => (
                format!("agent message wait failed: {error:#}"),
                TaskStatus::Failed,
                task_detail,
            ),
        };
        self.commit_message_wait_result(&task_record, status, terminal_detail, text)
            .await
    }

    /// Commit one wait result under the monitor convergence policy.
    ///
    /// The commit is retried with bounded exponential backoff instead of an
    /// unconditional one-second spin. Failures that can never be committed by
    /// this instance stop the monitor and leave the durable Task record to the
    /// successor owner; an exhausted transient budget releases the monitor with
    /// the record intact so a later recovery can reattach it (#4601).
    pub(super) async fn commit_message_wait_result(
        &self,
        task_record: &TaskRecord,
        status: TaskStatus,
        terminal_detail: serde_json::Value,
        text: String,
    ) -> Result<()> {
        let mut retry = MessageWaitMonitorRetry::new();
        loop {
            // A withdrawn Task record has no target this monitor may commit.
            // The resident Task domain can report a missing key as merely
            // unprepared, so durability is checked explicitly (#4601).
            if self.message_wait_task_withdrawn(&task_record.id).await {
                tracing::warn!(task_id = %task_record.id,
                    "message wait result commit stopped; durable task record no longer exists");
                return Ok(());
            }
            let error = match self
                .finish_agent_message_wait(
                    task_record,
                    status.clone(),
                    terminal_detail.clone(),
                    text.clone(),
                )
                .await
            {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            match MessageWaitMonitorFailure::classify(&error) {
                MessageWaitMonitorFailure::OwnerReplaced => {
                    tracing::warn!(task_id = %task_record.id, error = %error,
                        "message wait result commit stopped; mutation owner was replaced and the durable task is retained for the successor owner");
                    return Ok(());
                }
                MessageWaitMonitorFailure::TaskWithdrawn => {
                    tracing::warn!(task_id = %task_record.id, error = %error,
                        "message wait result commit stopped; durable task record no longer exists");
                    return Ok(());
                }
                MessageWaitMonitorFailure::CanonicalChanged => {
                    tracing::warn!(task_id = %task_record.id, error = %error,
                        "message wait result commit stopped; persisted task no longer describes this wait");
                    return Ok(());
                }
                MessageWaitMonitorFailure::Retryable => {}
            }
            let Some(delay) = retry.next_delay(tokio::time::Instant::now()) else {
                tracing::error!(task_id = %task_record.id, error = %error,
                    "message wait result commit retry budget exhausted; monitor released with the durable task retained for later recovery");
                return Err(error);
            };
            tracing::warn!(task_id = %task_record.id, error = %error,
                retry_in_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                "message wait result commit failed; retrying");
            tokio::time::sleep(delay).await;
        }
    }

    pub(super) async fn finish_agent_message_wait(
        &self,
        task: &TaskRecord,
        mut status: TaskStatus,
        mut detail: serde_json::Value,
        mut failure_text: String,
    ) -> Result<()> {
        // A fenced projection can leave a Known recovery ticket that only the
        // standard owner reconciliation may resolve; finish never skips checks.
        let selected = match self.capture_current_task_record(&task.id) {
            Ok(selected) => selected,
            Err(error) => {
                let needs_reconcile = error
                    .downcast_ref::<super::mutation_owner::MutationOwnerError>()
                    .is_some_and(|error| {
                        matches!(
                            error,
                            super::mutation_owner::MutationOwnerError::NeedsReconcile(_)
                        )
                    });
                if !needs_reconcile {
                    return Err(error);
                }
                self.reconcile_posture_observation().await?;
                self.capture_current_task_record(&task.id)?
            }
        };
        let current = selected
            .record()
            .ok_or_else(|| task_not_found_error(&task.id))?;
        self.validate_agent_message_wait_task(task, current)?;
        if task_state_reducer::is_terminal_task_status(&current.status) {
            return Ok(());
        }
        // Covers the short-lived owned fences returned by the canonical API too.
        self.validate_agent_message_wait_generation(task, current)?;
        let task = current;
        for key in [
            "target",
            "request_delivery_id",
            "message_wait_after_delivery_rowid",
        ] {
            if let Some(value) = task.detail.as_ref().and_then(|detail| detail.get(key)) {
                detail[key] = value.clone();
            }
        }
        if let (Some(bridge), Some(target)) = (self.inner.host_bridge.as_ref(), task.target()) {
            if let Some(result) = bridge
                .deleted_task_target_result(&target.agent_id, target.incarnation)
                .await?
            {
                status = result.status;
                failure_text = result.text;
                if let Some(result_detail) = result.task_detail {
                    detail
                        .as_object_mut()
                        .ok_or_else(|| anyhow!("invalid message wait detail"))?
                        .extend(
                            result_detail
                                .as_object()
                                .ok_or_else(|| anyhow!("invalid cancellation detail"))?
                                .clone(),
                        );
                }
            }
        }
        let response = detail
            .get("message_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let derived =
            detail["reply_content_source"].as_str() == Some("runtime_derived_final_brief");
        let text = if status == TaskStatus::Completed && derived {
            failure_text
        } else if status == TaskStatus::Completed {
            format!(
                "Agent reply received; see message {} / delivery {}.",
                response
                    .as_deref()
                    .ok_or_else(|| anyhow!("agent reply reference is missing"))?,
                detail
                    .get("response_delivery_id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| anyhow!("agent reply delivery reference is missing"))?
            )
        } else {
            failure_text
        };
        detail["output_summary"] = serde_json::json!(text);
        detail["business_completion"] = serde_json::json!(false);
        if status == TaskStatus::Completed && !derived {
            detail["reply_content_source"] = serde_json::json!("original_message");
        }
        let mut message = MessageEnvelope::new(
            task.agent_id.clone(),
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task.id.clone(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text { text },
        )
        .with_admission(
            MessageDeliverySurface::TaskRejoin,
            AdmissionContext::RuntimeOwned,
        );
        message.task_id = Some(task.id.clone());
        message.id = format!("message:agent-message-wait:{}", task.id);
        message.turn_id = Some(format!("turn:agent-message-wait:{}", task.id));
        message.created_at = if status == TaskStatus::Completed {
            let storage = self.inner.storage.clone();
            let response = response.as_deref().expect("validated reply").to_owned();
            tokio::task::spawn_blocking(move || storage.read_message_by_id(&response))
                .await??
                .ok_or_else(|| anyhow!("agent reply evidence is missing"))?
                .created_at
        } else {
            Utc::now()
        };
        message.work_item_id = task.work_item_id.clone();
        message.metadata = Some(serde_json::json!({
            "task_id": task.id, "task_kind": task.kind, "task_status": status,
            "task_summary": task.summary, "task_recovery": task.recovery,
            "work_item_id": task.work_item_id, "task_detail": detail,
        }));
        let mut terminal = task_with_result_message(&task, status, Some(detail), &message);
        if unbound_task_rejoin_generation(task).is_some() {
            // The actual qualified Task had no parent. The Result's own Turn is
            // source provenance, not authority to bind this existing obligation.
            let original = task
                .detail
                .as_ref()
                .and_then(serde_json::Value::as_object)
                .expect("validated original unbound contract");
            let detail = terminal
                .detail
                .as_mut()
                .and_then(serde_json::Value::as_object_mut)
                .expect("message Wait terminal detail object");
            for key in [
                "task_rejoin",
                REJOIN_OBLIGATION_ID_DETAIL,
                REJOIN_GENERATION_DETAIL,
            ] {
                if let Some(value) = original.get(key) {
                    detail.insert(key.into(), value.clone());
                }
            }
            detail.remove(PARENT_TURN_ID_DETAIL);
        }
        message.metadata.as_mut().expect("task result metadata")["task_detail"] =
            serde_json::to_value(&terminal.detail)?;
        self.commit_terminal_task_result(&terminal, "task_agent_message_wait_completed", &message)
            .await
    }

    // Reconcile before admission, so a fast reply cannot outrun its monitor.
    pub(super) async fn reconcile_agent_message_reply(
        &self,
        message: &MessageEnvelope,
    ) -> Result<ReplyReconciliation> {
        if !crate::wake_contract::is_agent_message(message) {
            return Ok(ReplyReconciliation::Ready);
        }
        anyhow::ensure!(
            message.agent_id == self.inner.mutation_owner.agent_id(),
            "AgentMessageWait reply target differs from runtime scope"
        );
        let Some(delivery) = self
            .inner
            .runtime_db
            .agent_message_deliveries()
            .latest_for_message_async(&message.id)
            .await?
        else {
            return Ok(ReplyReconciliation::Ready);
        };
        let mut changed = false;
        // Select the complete current set once. Borrow Task bodies in their
        // original order and keep selected Arcs/reference slots across each ACK.
        let active = self
            .capture_task_read(&super::task_reads::active_task_request())
            .await?;
        for task in super::task_reads::active_task_records(&active.tasks)? {
            let Some(TaskRecoverySpec::AgentMessageWait {
                target_agent_id,
                after_delivery_rowid,
                ..
            }) = &task.recovery
            else {
                continue;
            };
            if delivery.caller.caller_agent_id.as_deref() != Some(target_agent_id.as_str()) {
                continue;
            }
            let Some(boundary) = after_delivery_rowid else {
                return Ok(ReplyReconciliation::WaitingForReceipt);
            };
            let Some(reply) = self
                .inner
                .runtime_db
                .agent_message_deliveries()
                .resolve_message_wait(&task.id)?
            else {
                continue;
            };
            let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
            let result = reply.terminal_result(&self.inner.storage, *boundary)?;
            detail
                .as_object_mut()
                .ok_or_else(|| anyhow!("invalid message wait detail"))?
                .extend(
                    result
                        .task_detail
                        .unwrap_or_default()
                        .as_object()
                        .ok_or_else(|| anyhow!("invalid message wait outcome detail"))?
                        .clone(),
                );
            self.finish_agent_message_wait(task, result.status, detail, result.text)
                .await?;
            changed = true;
        }
        Ok(if changed {
            ReplyReconciliation::Changed
        } else {
            ReplyReconciliation::Ready
        })
    }

    async fn task_is_terminal_or_absent(&self, task_id: &str) -> bool {
        match self.task_record(task_id).await {
            Ok(None) => true,
            Ok(Some(task)) => task_state_reducer::is_terminal_task_status(&task.status),
            Err(_) => false,
        }
    }

    async fn persist_child_invocation_diagnostic(
        &self,
        task_id: &str,
        state: ChildInvocationRecoveryState,
        reason: crate::host::ChildInvocationReason,
        stage: ChildInvocationRecoveryStage,
        retry_attempt: u32,
        original: Option<&Arc<super::OriginalChildTaskProducer>>,
    ) -> std::result::Result<ChildInvocationDiagnosticPersistOutcome, ChildInvocationPersistError>
    {
        let Some(mut task) =
            self.task_record(task_id)
                .await
                .map_err(|error| ChildInvocationPersistError {
                    step: ChildInvocationPersistStep::TaskRecord,
                    error,
                })?
        else {
            return Ok(ChildInvocationDiagnosticPersistOutcome::SkippedTerminalOrAbsent);
        };
        if task_state_reducer::is_terminal_task_status(&task.status) {
            return Ok(ChildInvocationDiagnosticPersistOutcome::SkippedTerminalOrAbsent);
        }
        let incarnation = task.target().and_then(|target| target.incarnation);
        let observation = match &self.inner.host_bridge {
            Some(bridge) => match bridge.supervised_invocation_observation(&task).await {
                Ok(observation) => observation,
                Err(error) => {
                    if self.task_is_terminal_or_absent(task_id).await {
                        return Ok(
                            ChildInvocationDiagnosticPersistOutcome::SkippedTerminalOrAbsent,
                        );
                    }
                    if stage == ChildInvocationRecoveryStage::Resolve
                        && reason == ChildInvocationReason::ResolutionFailed
                    {
                        // Resolution already failed on the child observation path; persist a
                        // sanitized failure placeholder rather than losing recovery evidence.
                        degraded_supervised_invocation_observation(&error)
                    } else {
                        return Err(ChildInvocationPersistError {
                            step: ChildInvocationPersistStep::Observation,
                            error,
                        });
                    }
                }
            },
            None => serde_json::Value::Null,
        };
        let mut diagnostic = serde_json::json!({
            "supervision_task_id": task.id,
            "parent_agent_id": task.agent_id,
            "parent_work_item_id": task.work_item_id,
            "child_agent_id": task.target().map(|target| target.agent_id),
            "state": state,
            "reason": reason,
            "stage": stage,
            "target_incarnation": incarnation,
            "retry_attempt": retry_attempt,
            "canonical_observation": observation,
        });
        if let Some(source) = original {
            let frozen = (|| -> Result<_> {
                source.source_view()?.validate_generation(&task)?;
                source
                    .frozen_terminal()?
                    .context("original terminal diagnostic lacks frozen result")
            })()
            .map_err(|error| ChildInvocationPersistError {
                step: ChildInvocationPersistStep::OriginalValidation,
                error,
            })?;
            diagnostic["original_mutation_nonce"] = serde_json::json!(frozen.nonce);
            diagnostic["original_lease_id"] = serde_json::json!(source.address().lease_id);
        }
        let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
        if detail.get("recovery_diagnostic") == Some(&diagnostic) {
            return Ok(ChildInvocationDiagnosticPersistOutcome::Unchanged);
        }
        detail["recovery_diagnostic"] = diagnostic;
        task.detail = Some(detail);
        task.updated_at = self.now();
        let mut transition = task_state_reducer::TaskTransition::new(
            &task,
            "supervised_child_task_recovery_diagnostic",
        );
        if let Some(source) = original {
            transition = transition.with_original_child_diagnostic(source);
        }
        match self.apply_task_transition_record(transition).await {
            Ok(persisted) if task_state_reducer::is_terminal_task_status(&persisted.status) => {
                Ok(ChildInvocationDiagnosticPersistOutcome::SkippedTerminalOrAbsent)
            }
            Ok(_) => Ok(ChildInvocationDiagnosticPersistOutcome::Persisted),
            Err(error) => {
                if self.task_is_terminal_or_absent(task_id).await {
                    Ok(ChildInvocationDiagnosticPersistOutcome::SkippedTerminalOrAbsent)
                } else {
                    Err(ChildInvocationPersistError {
                        step: ChildInvocationPersistStep::TaskTransition,
                        error,
                    })
                }
            }
        }
    }

    async fn await_supervised_child_monitor_result(
        &self,
        task: &TaskRecord,
        child_agent_id: &str,
        child_turn_baseline: u64,
        delivery_id: Option<&str>,
        worktree: bool,
    ) -> Result<Option<Result<crate::host::ChildTaskTerminalResult>>> {
        use crate::host::ChildInvocationResolution;
        let bridge = self
            .inner
            .host_bridge
            .as_ref()
            .context("child agent runtime requires a host bridge")?;
        if delivery_id.is_some() {
            return Ok(Some(
                bridge
                    .await_agent_invocation_terminal_result(
                        child_agent_id,
                        child_turn_baseline,
                        delivery_id,
                        &task.id,
                        worktree,
                    )
                    .await,
            ));
        }
        let request = super::resident_task::TaskCaptureRequest {
            include_active: false,
            include_unsettled: false,
            terminal_limit: 0,
            recovery_source_ids: Default::default(),
            required_keys: std::collections::BTreeSet::from([super::resident_task::TaskKey::new(
                super::resident_task::TaskFamily::Task,
                &task.id,
            )]),
        };
        let mut diagnostic_persist = DiagnosticPersistTracker::new();
        let mut resolution_failure_reported = false;
        let mut poll_interval = Duration::from_millis(100);
        let mut task_roles = Vec::new();
        loop {
            let read = match self.capture_task_read(&request).await {
                Ok(read) => read,
                Err(error)
                    if error
                        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                        .is_some() =>
                {
                    tokio::time::sleep(poll_interval).await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let current = match super::task_reads::task_record(&read.tasks, &task.id)? {
                Some(current) => current,
                None => {
                    if self.task_is_terminal_or_absent(&task.id).await {
                        return Ok(None);
                    }
                    task
                }
            };
            if task_state_reducer::is_terminal_task_status(&current.status) {
                return Ok(None);
            }
            let mut host_unavailable_error: Option<anyhow::Error> = None;
            let (state, reason) = match bridge
                .resolve_supervised_invocation_with_roles(
                    current,
                    child_agent_id,
                    worktree,
                    &mut task_roles,
                )
                .await
            {
                Ok(ChildInvocationResolution::Ready(result)) => return Ok(Some(Ok(result))),
                Ok(ChildInvocationResolution::Pending(reason)) => {
                    resolution_failure_reported = false;
                    (ChildInvocationRecoveryState::Pending, reason)
                }
                Ok(ChildInvocationResolution::RecoveryBlocked(reason)) => {
                    resolution_failure_reported = false;
                    (ChildInvocationRecoveryState::RecoveryBlocked, reason)
                }
                Err(error) => {
                    if self.task_is_terminal_or_absent(&task.id).await {
                        return Ok(None);
                    }
                    let blocked = supervised_invocation_resolution_failure(
                        &task.id,
                        child_agent_id,
                        &error,
                        &mut resolution_failure_reported,
                    );
                    if error.chain().any(|cause| {
                        cause
                            .downcast_ref::<crate::host::RuntimeHostUnavailable>()
                            .is_some()
                    }) {
                        host_unavailable_error = Some(error);
                    }
                    blocked
                }
            };
            let target = (state, reason);
            let now = tokio::time::Instant::now();
            if diagnostic_persist.should_attempt(target, now) {
                match self
                    .persist_child_invocation_diagnostic(
                        &task.id,
                        state,
                        reason,
                        ChildInvocationRecoveryStage::Resolve,
                        0,
                        None,
                    )
                    .await
                {
                    Ok(ChildInvocationDiagnosticPersistOutcome::SkippedTerminalOrAbsent) => {
                        return Ok(None);
                    }
                    Ok(
                        ChildInvocationDiagnosticPersistOutcome::Persisted
                        | ChildInvocationDiagnosticPersistOutcome::Unchanged,
                    ) => {
                        let prior_failures = diagnostic_persist.record_success(target);
                        if prior_failures > 0 {
                            log_supervised_invocation_persist_recovered(
                                ChildInvocationRecoveryStage::Resolve,
                                &task.id,
                                child_agent_id,
                                reason,
                                prior_failures,
                            );
                        }
                    }
                    Err(failure) => {
                        let permanent = is_permanent_diagnostic_persist_failure(&failure.error);
                        let decision = diagnostic_persist.record_failure(target, now, permanent);
                        log_supervised_invocation_persist_decision(
                            ChildInvocationRecoveryStage::Resolve,
                            failure.step,
                            &task.id,
                            child_agent_id,
                            reason,
                            &failure.error,
                            decision,
                        );
                    }
                }
            }
            if let Some(error) = host_unavailable_error {
                return Err(error);
            }
            poll_interval =
                Duration::from_millis(if state == ChildInvocationRecoveryState::Pending {
                    100
                } else {
                    1000
                });
            tokio::time::sleep(poll_interval).await;
        }
    }

    pub(super) async fn monitor_spawned_child_agent_task(
        &self,
        task_record: TaskRecord,
        producer: Arc<super::OriginalChildTaskProducer>,
        authority_class: AuthorityClass,
        worktree: bool,
        recovered: bool,
        lifecycle_disposition: AgentLifecycleDisposition,
        child_agent_id: String,
        child_turn_baseline: u64,
        delivery_id: Option<String>,
        task_detail: serde_json::Value,
    ) -> Result<()> {
        producer.retain_monitor_stage(
            task_record,
            authority_class,
            worktree,
            recovered,
            lifecycle_disposition,
            child_agent_id,
            child_turn_baseline,
            delivery_id,
            task_detail,
        )?;
        self.continue_original_child_monitor(producer).await
    }
    pub(in crate::runtime) fn continue_original_child_monitor(
        &self,
        producer: Arc<super::OriginalChildTaskProducer>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            let _worker = producer.monitor_worker.lock().await;
            if producer.is_durable_finished() {
                return Ok(());
            }
            if producer.observed_terminal().is_some() {
                return self
                    .continue_original_child_terminal(producer.clone())
                    .await;
            }
            let original_lease = producer.original_lease().context("monitor_phase=lease")?;
            if original_lease.cancellation_requested() {
                return self
                    .finish_original_child_monitor_cancellation(&producer)
                    .await;
            }
            let stage = producer
                .monitor_stage()
                .context("original child monitor stage absent")?;
            let task_record = stage.task.clone();
            let authority_class = stage.authority.clone();
            let worktree = stage.worktree;
            let recovered = stage.recovered;
            let lifecycle_disposition = stage.lifecycle;
            let child_agent_id = stage.child.clone();
            let child_turn_baseline = stage.baseline;
            let delivery_id = stage.delivery.clone();
            let task_detail = stage.detail.clone();

            if self.inner.host_bridge.is_none() {
                return Err(anyhow!("child agent runtime requires a host bridge"));
            }
            let agent_id = producer.address().scope.agent_id.clone();

            self.bind_original_child_monitor_target(
                &producer,
                &child_agent_id,
                delivery_id.as_deref(),
                child_turn_baseline,
            )
            .context("monitor_phase=bind_target")?;
            anyhow::ensure!(
                self.continue_original_child_monitor_binding(producer.clone())
                    .await
                    .context("monitor_phase=binding_whole_ack")?,
                "original child binding owner unavailable; monitor responsibility remains retained"
            );

            if producer.frozen_running()?.is_none() {
                let mut running_message = MessageEnvelope {
                    metadata: Some(serde_json::json!({
                        "task_id": task_record.id,
                        "task_created_at":task_record.created_at,
                        "task_kind": task_record.kind,
                        "task_status": "running",
                        "task_summary": task_record.summary,
                        "task_recovery": task_record.recovery,
                        "work_item_id": task_record.work_item_id.clone(),
                        "task_detail": self.task_detail_preserving_rejoin_contract(&task_record, task_detail.clone()),
                    })),
                    ..MessageEnvelope::new(
                        agent_id.clone(),
                        MessageKind::TaskStatus,
                        MessageOrigin::Task {
                            task_id: task_record.id.clone(),
                        },
                        authority_class.clone(),
                        Priority::Background,
                        MessageBody::Text {
                            text: if recovered {
                                format!(
                                    "{} restarted after recovery: {}",
                                    if worktree {
                                        "worktree child agent"
                                    } else {
                                        "child agent"
                                    },
                                    task_record.summary.clone().unwrap_or_default()
                                )
                            } else {
                                format!(
                                    "{} started: {}",
                                    if worktree {
                                        "worktree child agent"
                                    } else {
                                        "child agent"
                                    },
                                    task_record.summary.clone().unwrap_or_default()
                                )
                            },
                        },
                    )
                    .with_admission(
                        MessageDeliverySurface::TaskRejoin,
                        AdmissionContext::RuntimeOwned,
                    )
                };
                running_message.normalize_admission_fields();
                // Freeze the same original fields enqueue would otherwise allocate.
                // Only the canonical DB sequence is assigned after this producer seal.
                if running_message.turn_id.is_none() {
                    running_message.turn_id = Some(crate::ids::turn_id());
                }
                if running_message.trace_context.is_none() {
                    running_message.trace_context =
                        Some(crate::observability::TraceContext::new_root(true));
                }
                // Binding ACK already completed. Qualify the Running input from
                // the current Task so staged detail cannot overwrite a newer
                // binding or diagnostic. Birth clock stays on the message;
                // missing staged facets are copied, never replaced.
                let mut latest = self
                    .task_record(&task_record.id)
                    .await
                    .context("monitor_phase=running_read")?
                    .unwrap_or_else(|| task_record.clone());
                if task_state_reducer::is_terminal_task_status(&latest.status) {
                    return Ok(());
                }
                // Inherited operator authority cannot promote metadata binding.
                // The qualified Task supplies typed Work ownership directly.
                running_message.work_item_id = latest.work_item_id.clone();
                let staged = running_message
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("task_detail"))
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                let mut detail = self.task_detail_preserving_rejoin_contract(
                    &latest,
                    latest.detail.clone().unwrap_or_else(|| staged.clone()),
                );
                if let (Some(detail), Some(staged)) = (detail.as_object_mut(), staged.as_object()) {
                    for (key, value) in staged {
                        detail.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                    // Spawn preparation writes the worktree paths before the
                    // child registers its exact root. Bind the later proof to
                    // those same paths before sealing Running.
                    if let Some(generation) = staged
                        .get("worktree")
                        .and_then(|worktree| worktree.get("generation"))
                    {
                        let worktree = detail
                            .get_mut("worktree")
                            .and_then(serde_json::Value::as_object_mut)
                            .context("registered worktree metadata missing from Running task")?;
                        anyhow::ensure!(
                            ["worktree_path", "worktree_branch"]
                                .into_iter()
                                .all(|key| { worktree.get(key) == staged["worktree"].get(key) })
                                && worktree
                                    .get("generation")
                                    .is_none_or(|value| value == generation),
                            "registered worktree differs from the original Running task"
                        );
                        worktree.insert("generation".into(), generation.clone());
                    }
                }
                if latest.detail.as_ref() != Some(&detail) {
                    latest.detail = Some(detail.clone());
                    latest.updated_at = latest.updated_at.max(running_message.created_at);
                    self.apply_task_transition(task_state_reducer::TaskTransition::new(
                        &latest,
                        "task_agent_invocation_admitted",
                    ))
                    .await
                    .context("monitor_phase=detail_admission")?;
                }
                if let Some(metadata) = running_message.metadata.as_mut() {
                    metadata["task_detail"] = detail;
                    if let Some(work_item_id) = latest.work_item_id.clone() {
                        metadata["work_item_id"] = serde_json::json!(work_item_id);
                    }
                    if latest.recovery.is_some() {
                        metadata["task_recovery"] = serde_json::to_value(&latest.recovery)?;
                    }
                }
                producer
                    .freeze_original_running_status(&latest, &running_message)
                    .context("monitor_phase=running_seal")?;
            }
            if !producer.running_confirmed() {
                let mut pending = producer.running_prepared.lock().await;
                self.inner
                    .host_bridge
                    .as_ref()
                    .context("Running requires its Host")?
                    .commit_original_child_task_running(&producer, &mut pending)
                    .await
                    .context("monitor_phase=running_whole_ack")?;
                producer.confirm_running();
                pending.take();
            }

            let task_detail_for_result = task_detail.clone();
            let result = tokio::select! {
                biased;
                _=original_lease.cancellation_observation().cancelled()=>{
                    return self.finish_original_child_monitor_cancellation(&producer).await;
                },
                result=self.await_supervised_child_monitor_result(
                    &task_record, &child_agent_id, child_turn_baseline,
                    delivery_id.as_deref(), worktree)=>result.context("monitor_phase=await_result")?,
            };
            let Some(result) = result else {
                return Ok(());
            };
            let (mut text, status, mut task_detail, observed_worktree) = match result {
                Ok(result) => {
                    let mut detail = task_detail_for_result.clone();
                    let mut observed_worktree = None;
                    if let Some(result_detail) = result.task_detail {
                        if worktree {
                            observed_worktree = result_detail.get("worktree").cloned();
                        }
                        if let (Some(detail), Some(result_detail)) =
                            (detail.as_object_mut(), result_detail.as_object())
                        {
                            detail.extend(result_detail.clone());
                        } else {
                            detail = result_detail;
                        }
                    }
                    (result.text, result.status, detail, observed_worktree)
                }
                Err(error)
                    if error
                        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                        .is_some() =>
                {
                    return Err(error);
                }
                Err(err) => (
                    format!("child agent failed: {err:#}"),
                    TaskStatus::Failed,
                    task_detail_for_result.clone(),
                    None,
                ),
            };
            if let Some(detail) = task_detail.as_object_mut() {
                detail.remove("recovery_diagnostic");
            }
            if worktree {
                let running = producer
                    .frozen_running()?
                    .context("terminal child observation requires sealed Running")?;
                let owned_worktree = running.task.detail.as_ref().and_then(|d| d.get("worktree"));
                if let Some(original) = owned_worktree.filter(|worktree| {
                    ["registration", "generation"]
                        .into_iter()
                        .any(|key| worktree.get(key).is_some_and(serde_json::Value::is_object))
                }) {
                    // Result metadata describes the child's current session.
                    // Reusable children may switch sessions, but their original
                    // registration still belongs to the sealed checkout.
                    let mut worktree = original.clone();
                    let matching_observation = observed_worktree.filter(|observed| {
                        ["worktree_path", "worktree_branch"].into_iter().all(|key| {
                            let expected = original.get(key).and_then(serde_json::Value::as_str);
                            expected.is_some()
                                && expected == observed.get(key).and_then(serde_json::Value::as_str)
                        })
                    });
                    if let Some(changed_files) = matching_observation
                        .as_ref()
                        .and_then(|observed| observed.get("changed_files"))
                    {
                        worktree["changed_files"] = changed_files.clone();
                    }
                    task_detail["worktree"] = worktree;
                } else if let Some(observed) = task_detail
                    .get_mut("worktree")
                    .and_then(|v| v.as_object_mut())
                {
                    // Without a sealed registration, report observations only.
                    observed.remove("registration");
                    observed.remove("generation");
                }
            }
            if task_detail.get("workspace_mode").is_none() {
                if let Some(workspace_mode) = task_detail_for_result.get("workspace_mode").cloned()
                {
                    task_detail["workspace_mode"] = workspace_mode;
                }
            }
            if task_detail.get("wait_policy").is_none() {
                if let Some(wait_policy) = task_detail_for_result.get("wait_policy").cloned() {
                    task_detail["wait_policy"] = wait_policy;
                }
            }

            let storage = self.inner.storage.clone();
            let read_child_agent_id = child_agent_id.clone();
            let delegation = tokio::task::spawn_blocking(move || {
                storage.open_work_item_delegation_for_child(&read_child_agent_id)
            })
            .await??;

            if worktree {
                if let Some(worktree) = task_detail.get("worktree").cloned() {
                    let worktree_path = worktree
                        .get("worktree_path")
                        .and_then(|value| value.as_str())
                        .map(PathBuf::from);
                    let worktree_branch = worktree
                        .get("worktree_branch")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned);
                    let changed_files = worktree
                        .get("changed_files")
                        .and_then(|value| value.as_array())
                        .map(|entries| {
                            entries
                                .iter()
                                .filter_map(|entry| entry.as_str().map(str::to_owned))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();

                    if let (Some(path), Some(branch)) = (worktree_path, worktree_branch) {
                        text = worktree::format_worktree_task_result(&WorktreeSubagentResult {
                            text,
                            worktree_path: path.clone(),
                            worktree_branch: branch.clone(),
                            changed_files: changed_files.clone(),
                            failed: status == TaskStatus::Failed,
                            registration: None,
                        });
                    }
                }
            }

            if let Some(delegation) = delegation.as_ref() {
                let completed = crate::types::WorkItemDelegationRecord {
                    state: crate::types::WorkItemDelegationState::Completed,
                    result_summary: Some(text.clone()),
                    updated_at: self.now(),
                    ..delegation.clone()
                };
                self.inner.storage.append_work_item_delegation(&completed)?;
                self.inner.storage.append_event(&AuditEvent::legacy(
                    "work_item_delegation_completed",
                    serde_json::to_value(&completed)?,
                ))?;
            }
            let status_label = task_status_label(&status);
            let mut metadata = serde_json::json!({
                "task_id": task_record.id,
                "task_kind": task_record.kind,
                "task_status": status_label,
                "task_summary": task_record.summary,
                "task_recovery": task_record.recovery,
                "work_item_id": task_record.work_item_id.clone(),
                "task_detail": task_detail.clone(),
            });
            if let Some(delegation) = delegation.as_ref() {
                metadata["delegation_id"] = serde_json::json!(delegation.delegation_id);
                metadata["work_item_id"] = serde_json::json!(delegation.parent_work_item_id);
                metadata["child_work_item_id"] = serde_json::json!(delegation.child_work_item_id);
            }
            if let Some(worktree) = metadata["task_detail"].get("worktree").cloned() {
                metadata["worktree"] = worktree;
            }
            task_detail["output_summary"] = serde_json::json!(text.clone());
            let result_message = MessageEnvelope {
                id: format!("message:child-invocation-result:{}", task_record.id),
                turn_id: Some(format!("turn:child-invocation-result:{}", task_record.id)),
                created_at: task_record.created_at,
                metadata: Some(metadata),
                ..MessageEnvelope::new(
                    agent_id.clone(),
                    MessageKind::TaskResult,
                    MessageOrigin::Task {
                        task_id: task_record.id.clone(),
                    },
                    AuthorityClass::RuntimeInstruction,
                    Priority::Next,
                    MessageBody::Text { text },
                )
                .with_admission(
                    MessageDeliverySurface::TaskRejoin,
                    AdmissionContext::RuntimeOwned,
                )
            };
            let terminal_task =
                task_with_result_message(&task_record, status, Some(task_detail), &result_message);
            let agent_deletion = (lifecycle_disposition
            == AgentLifecycleDisposition::DeleteOnTerminal)
            .then(|| crate::runtime_db::repositories::AgentDeletionRequest {
                agent_id: child_agent_id.clone(),
                admission:
                    crate::runtime_db::repositories::AgentDeletionAdmission::TerminalEphemeralChild {
                        parent_agent_id: agent_id,
                        task_id: terminal_task.id.clone(),
                    },
                requested_by: "parent_task_terminal".into(),
                cascade_supervised_children: false,
            });
            let outcome = self
                .complete_observed_child_monitor(
                    producer.clone(),
                    terminal_task,
                    result_message,
                    Some(child_agent_id.clone()),
                    agent_deletion,
                    worktree,
                )
                .await;
            if outcome.is_err() {
                if let Err(failure) = self
                    .persist_child_invocation_diagnostic(
                        &task_record.id,
                        ChildInvocationRecoveryState::RecoveryBlocked,
                        ChildInvocationReason::MonitorCommitFailed,
                        ChildInvocationRecoveryStage::Commit,
                        if outcome.as_ref().err().is_some_and(|error| {
                            error
                                .downcast_ref::<task_state_reducer::TaskTransitionRetryExhausted>()
                                .is_some()
                        }) {
                            task_state_reducer::TASK_TRANSITION_MAX_ATTEMPTS as u32
                        } else {
                            1
                        },
                        Some(&producer),
                    )
                    .await
                {
                    log_supervised_invocation_failure(
                        ChildInvocationDiagnosticFailure::Persist {
                            stage: ChildInvocationRecoveryStage::Commit,
                            step: failure.step,
                        },
                        &task_record.id,
                        &child_agent_id,
                        ChildInvocationReason::MonitorCommitFailed,
                        &failure.error,
                    );
                }
            }
            outcome
        })
    }

    async fn finish_original_child_monitor_cancellation(
        &self,
        source: &Arc<super::OriginalChildTaskProducer>,
    ) -> Result<()> {
        let limits = self.inner.input_evidence_budget.limits();
        let request = crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
            recovery_at: None,
            query: Default::default(),
            capture: super::resident_task::TaskCaptureRequest::current(),
            record_limit: usize::try_from(limits.record_limit)?,
            byte_limit: usize::try_from(
                limits
                    .history_per_agent_bytes
                    .checked_add(limits.pending_per_agent_bytes)
                    .context("child Stop transfer limits overflow")?,
            )?,
        };
        let proof = self.inner.runtime_db.transaction(|tx| {
            crate::runtime_db::child_task_terminal::observe_original_child_monitor_stop_handoff_tx(
                tx, source,
            )
        })?;
        if let Some(proof) = proof {
            source.acknowledge_monitor_stop_handoff(&proof)?;
        } else {
            let Some(bridge) = self.inner.host_bridge.as_ref() else {
                return Err(
                    super::child_task_terminal::OriginalChildMonitorCancellationPending.into(),
                );
            };
            if !bridge
                .handoff_original_child_monitor_recovery(source, &request)
                .await?
            {
                return Err(
                    super::child_task_terminal::OriginalChildMonitorCancellationPending.into(),
                );
            }
        }
        self.release_completed_task_handle_exact(
            &source.address().admitted.key.id,
            &source.address().lease_id,
        )
        .await;
        Ok(())
    }

    pub(super) async fn settle_deleted_task_targets(
        &self,
        tasks: Vec<TaskRecord>,
    ) -> Result<Vec<TaskRecord>> {
        let Some(bridge) = self.inner.host_bridge.as_ref() else {
            return Ok(tasks);
        };
        let mut remaining = Vec::new();
        for task in tasks {
            if self
                .task_record(&task.id)
                .await?
                .is_some_and(|latest| task_state_reducer::is_terminal_task_status(&latest.status))
            {
                continue;
            }
            let Some(target) = task.target() else {
                remaining.push(task);
                continue;
            };
            let Some(result) = bridge
                .deleted_task_target_result(&target.agent_id, target.incarnation)
                .await?
            else {
                remaining.push(task);
                continue;
            };
            let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
            if let Some(result_detail) = result.task_detail {
                detail
                    .as_object_mut()
                    .ok_or_else(|| anyhow!("invalid invocation detail"))?
                    .extend(
                        result_detail
                            .as_object()
                            .ok_or_else(|| anyhow!("invalid cancellation detail"))?
                            .clone(),
                    );
            }
            {
                let mut mutation = self.begin_mutation().await?;
                mutation
                    .retain_task_owned_worktree_for_target_deletion_in_detail(&task.id, &mut detail)
                    .await?;
            }
            if task.kind == TaskKind::AgentMessageWait {
                self.finish_agent_message_wait(&task, result.status, detail, result.text)
                    .await?;
            } else {
                detail["output_summary"] = serde_json::json!(result.text);
                let mut message = MessageEnvelope::new(
                    task.agent_id.clone(),
                    MessageKind::TaskResult,
                    MessageOrigin::Task {
                        task_id: task.id.clone(),
                    },
                    AuthorityClass::RuntimeInstruction,
                    Priority::Next,
                    MessageBody::Text { text: result.text },
                )
                .with_admission(
                    MessageDeliverySurface::TaskRejoin,
                    AdmissionContext::RuntimeOwned,
                );
                message.id = format!("message:child-invocation-result:{}", task.id);
                message.turn_id = Some(format!("turn:child-invocation-result:{}", task.id));
                message.created_at = task.created_at;
                message.metadata = Some(serde_json::json!({
                    "task_id": task.id, "task_kind": task.kind, "task_status": result.status,
                    "task_summary": task.summary, "task_recovery": task.recovery,
                    "work_item_id": task.work_item_id, "task_detail": detail,
                }));
                let terminal =
                    task_with_result_message(&task, result.status, Some(detail), &message);
                self.commit_terminal_task_result(
                    &terminal,
                    "task_cancelled_by_agent_deletion",
                    &message,
                )
                .await?;
            }
        }
        Ok(remaining)
    }

    pub(crate) async fn interrupt_active_tasks(
        &self,
        tasks: Vec<TaskRecord>,
    ) -> Result<Vec<TaskRecord>> {
        let tasks = self.settle_deleted_task_targets(tasks).await?;
        self.persist_interrupted_tasks(tasks).await
    }

    pub(crate) async fn recover_supervised_child_tasks(
        &self,
        tasks: Vec<TaskRecord>,
    ) -> Result<(Vec<TaskRecord>, Vec<TaskRecord>)> {
        let Some(bridge) = self.inner.host_bridge.clone() else {
            return Ok((Vec::new(), tasks));
        };

        let mut reattached = Vec::new();
        let mut remaining = Vec::new();
        let mut restarted_message_waits = BTreeSet::new();

        for task in tasks {
            if let Some(TaskRecoverySpec::AgentMessageWait {
                message: _,
                target_agent_id,
                authority_class,
                delivery_id,
                after_delivery_rowid,
                ..
            }) = task.recovery.clone()
            {
                if let Some(result) = bridge
                    .deleted_task_target_result(
                        &target_agent_id,
                        task.target().and_then(|target| target.incarnation),
                    )
                    .await?
                {
                    let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
                    if let Some(result_detail) = result.task_detail {
                        detail
                            .as_object_mut()
                            .ok_or_else(|| anyhow!("invalid message wait detail"))?
                            .extend(
                                result_detail
                                    .as_object()
                                    .ok_or_else(|| anyhow!("invalid cancellation detail"))?
                                    .clone(),
                            );
                    }
                    self.finish_agent_message_wait(&task, result.status, detail, result.text)
                        .await?;
                    reattached.push(task);
                    continue;
                }
                // Without the accepted cursor/generation, a recovered wait
                // cannot prove whether resending would duplicate a request.
                if task
                    .target()
                    .and_then(|target| target.incarnation)
                    .is_none()
                    || delivery_id.is_none()
                    || after_delivery_rowid.is_none()
                {
                    remaining.push(task);
                    continue;
                }
                if !bridge.reusable_agent_exists(&target_agent_id).await? {
                    remaining.push(task);
                    continue;
                }
                let mut task_detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
                task_detail["request_delivery_id"] = serde_json::json!(&delivery_id);
                if let Some(detail) = task_detail.as_object_mut() {
                    detail.remove("delivery_id");
                }
                task_detail["message_wait_after_delivery_rowid"] =
                    serde_json::json!(after_delivery_rowid);
                task_detail["business_completion"] = serde_json::json!(false);
                let recovery = self
                    .start_agent_message_wait_monitor(
                        task.clone(),
                        authority_class,
                        target_agent_id.clone(),
                        delivery_id.expect("accepted delivery checked above"),
                        after_delivery_rowid.expect("accepted cursor checked above"),
                        task_detail,
                        true,
                    )
                    .await;
                match recovery {
                    Ok(record) => {
                        if !is_terminal_task_status(&record.status) {
                            restarted_message_waits.insert(record.id);
                        }
                        reattached.push(task);
                    }
                    Err(error) => {
                        self.append_original_audit_event(AuditEvent::legacy(
                            "agent_message_wait_recovery_failed",
                            serde_json::json!({
                                "task_id": task.id,
                                "target_agent_id": target_agent_id,
                                "error": error.to_string(),
                            }),
                        ))
                        .await?;
                        remaining.push(task);
                    }
                }
                continue;
            }

            let (_prompt, authority_class, worktree, invocation_target) =
                match task.recovery.as_ref() {
                    Some(TaskRecoverySpec::AgentInvocation {
                        prompt,
                        authority_class,
                        target_agent_id,
                        workspace_mode,
                        ..
                    }) => {
                        let target_agent_id = target_agent_id
                            .clone()
                            .or_else(|| detail_string(&task.detail, "target_agent_id"))
                            .or_else(|| detail_string(&task.detail, "child_agent_id"));
                        (
                            prompt.clone(),
                            authority_class.clone(),
                            workspace_mode.is_worktree(),
                            target_agent_id,
                        )
                    }
                    Some(TaskRecoverySpec::ChildAgentTask {
                        prompt,
                        authority_class,
                        workspace_mode,
                        ..
                    }) => (
                        prompt.clone(),
                        authority_class.clone(),
                        workspace_mode.is_worktree(),
                        None,
                    ),
                    Some(TaskRecoverySpec::SubagentTask {
                        prompt,
                        authority_class,
                        ..
                    }) => (prompt.clone(), authority_class.clone(), false, None),
                    Some(TaskRecoverySpec::WorktreeSubagentTask {
                        prompt,
                        authority_class,
                        ..
                    }) => (prompt.clone(), authority_class.clone(), true, None),
                    _ => {
                        remaining.push(task);
                        continue;
                    }
                };

            let target_agent_id = invocation_target
                .clone()
                .or_else(|| detail_string(&task.detail, "child_agent_id"));
            let Some(target_agent_id) = target_agent_id else {
                remaining.push(task);
                continue;
            };

            // Reattach supervision only. Missing legacy linkage is diagnosed by
            // the source resolver, never replaced by a new prompt or baseline.
            let child_turn_baseline = task
                .detail
                .as_ref()
                .and_then(|detail| detail["child_turn_baseline"].as_u64())
                .unwrap_or(0);
            let delivery_id = detail_string(&task.detail, "delivery_id");
            let task_detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
            let recovery_result = self
                .start_agent_invocation_monitor(
                    task.clone(),
                    authority_class,
                    worktree,
                    target_agent_id.clone(),
                    child_turn_baseline,
                    delivery_id,
                    task_detail,
                    true,
                )
                .await
                .map(|_| ());
            match recovery_result {
                Ok(()) => reattached.push(task),
                Err(error) => {
                    self.append_original_audit_event(AuditEvent::legacy(
                        "supervised_child_task_recovery_failed",
                        serde_json::json!({
                            "task_id": task.id,
                            "target_agent_id": target_agent_id,
                            "error": error.to_string(),
                        }),
                    ))
                    .await?;
                    remaining.push(task);
                }
            }
        }

        if !restarted_message_waits.is_empty() {
            let count = restarted_message_waits.len();
            let mut preview = restarted_message_waits
                .iter()
                .take(8)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            if count > 8 {
                preview.push_str(", …");
            }
            let mut notification = MessageEnvelope::new(
                self.agent_id().await?,
                MessageKind::TaskStatus,
                MessageOrigin::System {
                    subsystem: MESSAGE_WAIT_RECOVERY_SUBSYSTEM.into(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Background,
                MessageBody::Text {
                    text: format!("{count} agent message wait(s) restarted: {preview}"),
                },
            )
            .with_admission(
                MessageDeliverySurface::TaskRejoin,
                AdmissionContext::RuntimeOwned,
            );
            notification.metadata = Some(serde_json::json!({"task_ids": restarted_message_waits}));
            if let Err(error) = self.enqueue(notification).await {
                tracing::warn!(%error, count, "could not enqueue agent message wait recovery summary");
            }
        }

        Ok((reattached, remaining))
    }

    pub(super) async fn reduce_message_wait_recovery_summary(
        &self,
        message: &MessageEnvelope,
    ) -> Result<()> {
        let task_ids = message
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("task_ids"))
            .and_then(serde_json::Value::as_array)
            .filter(|ids| !ids.is_empty() && ids.iter().all(serde_json::Value::is_string))
            .ok_or_else(|| anyhow!("message wait recovery summary missing task IDs"))?;
        // Keep each wait's usual running-state transition without building a
        // turn per task. Use the durable record so replies that settled while
        // the summary was queued are not overwritten by a recovery snapshot.
        for task_id in task_ids.iter().filter_map(serde_json::Value::as_str) {
            let Some(mut task) = self.task_record(task_id).await? else {
                continue;
            };
            if task.agent_id == message.agent_id
                && task.kind == TaskKind::AgentMessageWait
                && matches!(task.status, TaskStatus::Queued | TaskStatus::Running)
            {
                task.status = TaskStatus::Running;
                task.updated_at = message.created_at;
                self.reduce_task_status_message(task).await?;
            }
        }
        Ok(())
    }

    pub async fn latest_task_records(&self) -> Result<Vec<TaskRecord>> {
        let db = self.inner.runtime_db.clone();
        let agent_id = self.inner.mutation_owner.agent_id().to_owned();
        tokio::task::spawn_blocking(move || db.tasks().latest_for_agent(&agent_id, usize::MAX))
            .await?
    }

    pub async fn latest_task_list_entries(&self) -> Result<Vec<TaskListEntry>> {
        Ok(self.active_task_list_snapshot(usize::MAX).await?.entries)
    }

    pub async fn latest_task_list_entries_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<TaskListEntry>> {
        anyhow::ensure!(
            agent_id == self.inner.mutation_owner.agent_id(),
            "Task list agent differs from resident scope"
        );
        let read = self.active_task_list_snapshot(limit).await?;
        Ok(read.entries)
    }

    pub(crate) async fn active_task_list_snapshot(
        &self,
        limit: usize,
    ) -> Result<super::task_reads::TaskListRead> {
        let read = self
            .capture_task_read(&super::task_reads::active_task_request())
            .await?;
        let active = super::task_reads::active_task_records(&read.tasks)?;
        let total_active = active.len();
        let selected = active.into_iter().take(limit).collect::<Vec<_>>();
        let entries = selected
            .into_iter()
            .map(|task| TaskListEntry {
                id: task.id.clone(),
                kind: task.kind.as_str().to_string(),
                status: task.status.clone(),
                summary: task.summary.clone(),
                updated_at: task.updated_at,
                wait_policy: task.wait_policy(),
                command: CommandTaskStatusSnapshot::identity_from_task_record(task),
                target: task.target(),
            })
            .collect();
        Ok(super::task_reads::TaskListRead {
            total_active,
            entries,
        })
    }

    async fn persist_task_status_direct(
        &self,
        task: &TaskRecord,
        event_kind: &'static str,
    ) -> Result<()> {
        self.persist_task_transition(task, event_kind).await
    }

    pub(super) async fn persist_task_status_direct_record(
        &self,
        task: &TaskRecord,
        event_kind: &'static str,
    ) -> Result<TaskRecord> {
        self.persist_task_transition_record(task, event_kind).await
    }

    async fn persist_interrupted_tasks(&self, tasks: Vec<TaskRecord>) -> Result<Vec<TaskRecord>> {
        let mut interrupted = Vec::new();
        for task in tasks {
            let prior_status = task_status_name(&task.status);
            let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
            if let Some(detail) = detail.as_object_mut() {
                detail.insert(
                    "status_before_restart".into(),
                    serde_json::json!(prior_status),
                );
                detail.insert("task_status".into(), serde_json::json!("interrupted"));
                detail.insert(
                    "interrupted_reason".into(),
                    serde_json::json!("runtime_restarted"),
                );
                detail.insert("interrupted_at".into(), to_json_value(&Utc::now()));
            }
            let mut interrupted_task = TaskRecord {
                id: task.id.clone(),
                agent_id: task.agent_id.clone(),
                kind: task.kind.clone(),
                status: TaskStatus::Interrupted,
                created_at: task.created_at,
                updated_at: Utc::now(),
                parent_message_id: None,
                work_item_id: task.work_item_id.clone(),
                summary: task.summary.clone(),
                detail: Some(detail),
                recovery: task.recovery.clone(),
            };
            self.preserve_new_subagent_binding_on_interruption(&mut interrupted_task);
            let result_message =
                interrupted_task_result_message(&interrupted_task, "runtime_restarted");
            let interrupted_task =
                task_with_original_interrupted_result(&interrupted_task, &result_message);
            self.commit_terminal_task_result(
                &interrupted_task,
                "task_interrupted_on_restart",
                &result_message,
            )
            .await?;
            interrupted.push(
                self.task_record(&interrupted_task.id)
                    .await?
                    .unwrap_or(interrupted_task),
            );
        }
        Ok(interrupted)
    }

    /// Preserve already-created child identity binding and initial-input
    /// delivery evidence when a new-subagent invocation is interrupted by
    /// restart or lifecycle stop before monitor registration (#5526).
    fn preserve_new_subagent_binding_on_interruption(&self, task: &mut TaskRecord) {
        use crate::runtime_db::initial_input_delivery::{
            evaluate_initial_input_delivery, is_new_subagent_invocation_task,
            InitialInputJudgmentContext,
        };
        if !is_new_subagent_invocation_task(task) {
            return;
        }
        let judgment = evaluate_initial_input_delivery(
            self.runtime_db(),
            task,
            &InitialInputJudgmentContext::for_task_status(task),
        );
        // Respect the storage source-binding immutability invariant: once a
        // ChildAgent target AND `source_message_id` are already persisted on
        // the task row, `child_agent_id` and `target` must not be modified.
        let source_binding_frozen = task
            .target()
            .is_some_and(|target| target.kind == crate::types::TaskTargetKind::ChildAgent)
            && task
                .detail
                .as_ref()
                .and_then(|detail| detail.get("source_message_id"))
                .is_some();
        if let Some(map) = task
            .detail
            .get_or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
        {
            if !source_binding_frozen {
                if let (Some(ref cid), Some(inc)) =
                    (&judgment.child_agent_id, judgment.child_incarnation)
                {
                    map.entry("child_agent_id".to_string())
                        .or_insert_with(|| serde_json::json!(cid));
                    map.entry("target".to_string()).or_insert_with(|| {
                        serde_json::json!({
                            "kind": "child_agent",
                            "agent_id": cid,
                            "incarnation": inc,
                        })
                    });
                    map.entry("target_identity_incarnation".to_string())
                        .or_insert_with(|| serde_json::json!(inc));
                }
            }
            if let Ok(value) = serde_json::to_value(&judgment) {
                map.entry("initial_input_delivery".to_string())
                    .or_insert(value);
            }
        }
    }

    pub(super) async fn interrupt_active_tasks_for_lifecycle_stop(
        &self,
        tasks: Vec<TaskRecord>,
    ) -> Result<Vec<TaskRecord>> {
        let tasks = self.settle_deleted_task_targets(tasks).await?;
        let mut interrupted = Vec::new();
        for task in tasks {
            {
                let mut handles = self.inner.task_handles.lock().await;
                match handles.remove(&task.id) {
                    Some(command_task::ManagedTaskHandle::Async(handle)) => {
                        handle.abort();
                    }
                    Some(command_task::ManagedTaskHandle::Command(mut handle)) => {
                        if let Some(cancel_tx) = handle.cancel_tx.take() {
                            let _ = cancel_tx.send(());
                        }
                        if let Some(force_stop_tx) = handle.force_stop_tx.take() {
                            let _ = force_stop_tx.send(());
                        }
                    }
                    None => {}
                }
            }

            let prior_status = task_status_name(&task.status);
            let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
            if let Some(detail_map) = detail.as_object_mut() {
                detail_map.insert("status_before_stop".into(), serde_json::json!(prior_status));
                detail_map.insert("task_status".into(), serde_json::json!("interrupted"));
                detail_map.insert(
                    "interrupted_reason".into(),
                    serde_json::json!("agent_stopped"),
                );
                detail_map.insert("interrupted_at".into(), to_json_value(&Utc::now()));
            }
            if task.is_worktree_child_agent_task() {
                // Parent monitor cancellation does not prove original child exit.
                if let Some(worktree) = detail
                    .get_mut("worktree")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    worktree.insert("cleanup_status".into(), serde_json::json!("retained"));
                    worktree.insert(
                        "cleanup_reason".into(),
                        serde_json::json!("original_child_exit_unproven"),
                    );
                    worktree.insert("retained_for_review".into(), serde_json::json!(true));
                }
            }

            let mut interrupted_task = TaskRecord {
                id: task.id.clone(),
                agent_id: task.agent_id.clone(),
                kind: task.kind,
                status: TaskStatus::Interrupted,
                created_at: task.created_at,
                updated_at: Utc::now(),
                parent_message_id: None,
                work_item_id: task.work_item_id.clone(),
                summary: task.summary.clone(),
                detail: Some(detail),
                recovery: task.recovery.clone(),
            };
            self.preserve_new_subagent_binding_on_interruption(&mut interrupted_task);
            let result_message =
                interrupted_task_result_message(&interrupted_task, "agent_stopped");
            let interrupted_task =
                task_with_original_interrupted_result(&interrupted_task, &result_message);
            self.commit_terminal_task_result(
                &interrupted_task,
                "task_interrupted_on_agent_stop",
                &result_message,
            )
            .await?;
            interrupted.push(
                self.task_record(&interrupted_task.id)
                    .await?
                    .unwrap_or(interrupted_task),
            );
        }
        Ok(interrupted)
    }

    pub async fn task_record(&self, task_id: &str) -> Result<Option<TaskRecord>> {
        let db = self.inner.runtime_db.clone();
        let task_id = task_id.to_owned();
        tokio::task::spawn_blocking(move || db.tasks().latest(&task_id)).await?
    }

    /// Durable absence, which no monitor retry can repair. A read failure is
    /// not proof of withdrawal, so only an explicit `None` reports it.
    async fn message_wait_task_withdrawn(&self, task_id: &str) -> bool {
        matches!(self.task_record(task_id).await, Ok(None))
    }

    pub async fn task_status_snapshot(&self, task_id: &str) -> Result<TaskStatusSnapshot> {
        let read = self.task_status_read(task_id).await?;
        let mut snapshot = read.snapshot.clone();
        if let Some(projection) = snapshot.child_supervision.take() {
            snapshot.child_supervision = Some(self.task_child_supervision(projection).await?);
        }
        Ok(snapshot)
    }

    pub(in crate::runtime) async fn task_child_supervision(
        &self,
        projection: crate::types::ChildSupervisionProjection,
    ) -> Result<crate::types::ChildSupervisionProjection> {
        let storage = self.inner.storage.clone();
        Ok(tokio::task::spawn_blocking(move || {
            if let Ok(Some(delegation)) =
                storage.latest_work_item_delegation_for_child(&projection.child_agent_id)
            {
                projection.with_work_item_delegation(&delegation)
            } else {
                projection
            }
        })
        .await?)
    }

    pub async fn stop_task(
        &self,
        task_id: &str,
        _authority_class: &AuthorityClass,
    ) -> Result<TaskRecord> {
        let original = self
            .start_original_task_stop_owned(task_id)?
            .await
            .context("owned TaskStop worker stopped before its initial reply")??;
        Ok(original.task)
    }

    pub async fn task_input(&self, task_id: &str, input: &str) -> Result<TaskInputResult> {
        let _admission = self.execution_admission_lease()?;
        let task = self
            .task_record(task_id)
            .await?
            .ok_or_else(|| task_not_found_error(task_id))?;
        let snapshot = TaskStatusSnapshot::from_task_record(&task);
        let command = snapshot.command.clone();
        if matches!(
            task.status,
            TaskStatus::Cancelling
                | TaskStatus::Completed
                | TaskStatus::Failed
                | TaskStatus::Cancelled
                | TaskStatus::Interrupted
        ) {
            return Ok(TaskInputResult {
                task: snapshot,
                accepted_input: false,
                input_target: command.and_then(|value| value.input_target),
                bytes_written: None,
                summary_text: Some("task is not currently accepting input".into()),
            });
        }
        if task.kind != TaskKind::CommandTask {
            return Ok(TaskInputResult {
                task: snapshot,
                accepted_input: false,
                input_target: None,
                bytes_written: None,
                summary_text: Some("task does not support input delivery".into()),
            });
        }
        self.deliver_command_task_input(&task, snapshot, command, input)
            .await
    }

    pub async fn task_input_with_trust(
        &self,
        task_id: &str,
        input: &str,
        authority_class: &AuthorityClass,
    ) -> Result<TaskInputResult> {
        let _admission = self.execution_admission_lease()?;
        let task = self
            .task_record(task_id)
            .await?
            .ok_or_else(|| task_not_found_error(task_id))?;
        let snapshot = TaskStatusSnapshot::from_task_record(&task);
        let command = snapshot.command.clone();
        if matches!(
            task.status,
            TaskStatus::Cancelling
                | TaskStatus::Completed
                | TaskStatus::Failed
                | TaskStatus::Cancelled
                | TaskStatus::Interrupted
        ) {
            return Ok(TaskInputResult {
                task: snapshot,
                accepted_input: false,
                input_target: command.clone().and_then(|value| value.input_target),
                bytes_written: None,
                summary_text: Some("task is not currently accepting input".into()),
            });
        }
        if task.kind == TaskKind::CommandTask {
            return self
                .deliver_command_task_input(&task, snapshot, command, input)
                .await;
        }
        if task.is_child_agent_task() {
            return self
                .deliver_child_task_input(&task, snapshot, input, authority_class)
                .await;
        }
        Ok(TaskInputResult {
            task: snapshot,
            accepted_input: false,
            input_target: None,
            bytes_written: None,
            summary_text: Some("task does not support input delivery".into()),
        })
    }

    async fn deliver_command_task_input(
        &self,
        task: &TaskRecord,
        snapshot: TaskStatusSnapshot,
        command: Option<CommandTaskStatusSnapshot>,
        input: &str,
    ) -> Result<TaskInputResult> {
        if command.as_ref().and_then(|value| value.accepts_input) != Some(true) {
            return Ok(TaskInputResult {
                task: snapshot,
                accepted_input: false,
                input_target: None,
                bytes_written: None,
                summary_text: Some("task is not currently accepting input".into()),
            });
        }

        let input_tx = {
            let handles = self.inner.task_handles.lock().await;
            match handles.get(&task.id) {
                Some(command_task::ManagedTaskHandle::Command(handle)) => handle.input_tx.clone(),
                Some(command_task::ManagedTaskHandle::Async(_)) => {
                    return Ok(TaskInputResult {
                        task: snapshot,
                        accepted_input: false,
                        input_target: None,
                        bytes_written: None,
                        summary_text: Some("task does not support input delivery".into()),
                    });
                }
                None => {
                    return Ok(TaskInputResult {
                        task: snapshot,
                        accepted_input: false,
                        input_target: command.and_then(|value| value.input_target),
                        bytes_written: None,
                        summary_text: Some("task is not currently accepting input".into()),
                    });
                }
            }
        };

        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        input_tx
            .send(command_task::CommandTaskInputRequest {
                text: input.to_string(),
                response_tx,
            })
            .await
            .map_err(|_| {
                RuntimeError::validation(
                    "task_not_running",
                    format!("task {} is not currently running", task.id),
                )
                .with_safe_context("task_id", &task.id)
            })?;
        let bytes_written = response_rx
            .await
            .map_err(|_| {
                RuntimeError::new(
                    RuntimeErrorDomain::Task,
                    "task_input_interrupted",
                    format!("task {} input delivery was interrupted", task.id),
                )
                .with_safe_context("task_id", &task.id)
                .with_retryable(true)
            })?
            .map_err(|_| {
                RuntimeError::new(
                    RuntimeErrorDomain::Task,
                    "task_input_failed",
                    format!("task {} input delivery failed", task.id),
                )
                .with_safe_context("task_id", &task.id)
            })?;

        let input_target = command
            .as_ref()
            .and_then(|value| value.input_target.clone())
            .unwrap_or_else(|| "stdin".into());
        self.append_original_audit_event(AuditEvent::legacy(
            "task_input_delivered",
            serde_json::json!({
                "task_id": task.id,
                "task_kind": task.kind,
                "bytes_written": bytes_written,
                "input_target": input_target,
            }),
        ))
        .await?;

        Ok(TaskInputResult {
            task: snapshot,
            accepted_input: true,
            input_target: Some(input_target),
            bytes_written: Some(bytes_written),
            summary_text: Some(format!("delivered input to task {}", task.id)),
        })
    }

    async fn deliver_child_task_input(
        &self,
        task: &TaskRecord,
        snapshot: TaskStatusSnapshot,
        input: &str,
        authority_class: &AuthorityClass,
    ) -> Result<TaskInputResult> {
        let Some(child_agent_id) = detail_string(&task.detail, "child_agent_id") else {
            return Ok(TaskInputResult {
                task: snapshot,
                accepted_input: false,
                input_target: None,
                bytes_written: None,
                summary_text: Some("task does not support input delivery".into()),
            });
        };
        let Some(bridge) = self.inner.host_bridge.as_ref() else {
            return Ok(TaskInputResult {
                task: snapshot,
                accepted_input: false,
                input_target: None,
                bytes_written: None,
                summary_text: Some("task is not currently accepting input".into()),
            });
        };

        let parent_agent_id = self.agent_id().await?;
        let delivered = bridge
            .deliver_child_followup(
                &parent_agent_id,
                &task.id,
                &child_agent_id,
                input,
                authority_class.clone(),
            )
            .await?;
        if !delivered {
            return Ok(TaskInputResult {
                task: snapshot,
                accepted_input: false,
                input_target: None,
                bytes_written: None,
                summary_text: Some("task is not currently accepting input".into()),
            });
        }

        let bytes_written = input.len() as u64;
        let input_target = "child_followup";
        self.append_original_audit_event(AuditEvent::legacy(
            "task_input_delivered",
            serde_json::json!({
                "task_id": task.id,
                "task_kind": task.kind,
                "child_agent_id": child_agent_id,
                "bytes_written": bytes_written,
                "input_target": input_target,
            }),
        ))
        .await?;

        Ok(TaskInputResult {
            task: snapshot,
            accepted_input: true,
            input_target: Some(input_target.into()),
            bytes_written: Some(bytes_written),
            summary_text: Some(format!(
                "delivered parent follow-up to child {} via supervision task {}",
                child_agent_id, task.id
            )),
        })
    }

    pub async fn create_work_item(
        &self,
        objective: String,
        plan_status: Option<WorkItemPlanStatus>,
        plan: Option<String>,
        todo_list: Vec<TodoItem>,
    ) -> Result<WorkItemRecord> {
        self.create_work_item_inner(objective, plan_status, plan, todo_list, None)
            .await
    }

    pub(crate) async fn create_operator_work_item(
        &self,
        objective: String,
        principal_id: String,
    ) -> Result<WorkItemRecord> {
        self.create_work_item_inner(objective, None, None, vec![], Some(principal_id))
            .await
    }

    async fn create_work_item_inner(
        &self,
        objective: String,
        plan_status: Option<WorkItemPlanStatus>,
        plan: Option<String>,
        todo_list: Vec<TodoItem>,
        operator_principal: Option<String>,
    ) -> Result<WorkItemRecord> {
        let _admission = self.execution_admission_lease()?;
        let agent_id = self.agent_id().await?;
        let mut record = WorkItemRecord::new(agent_id.clone(), objective, WorkItemState::Open);
        if let Some(plan_status) = plan_status {
            record.plan_status = plan_status;
            if plan_status == WorkItemPlanStatus::NeedsInput {
                record.parked_at = Some(record.created_at);
            }
        }
        let (_, plan_preparation) = self
            .prepare_work_plan_file(&mut record, plan.as_deref())
            .await?;
        record.todo_list = todo_list;
        record.workspace_id = self
            .agent_state()
            .await?
            .active_workspace_entry
            .map(|entry| entry.workspace_id)
            .unwrap_or_else(|| crate::types::AGENT_HOME_WORKSPACE_ID.to_string());
        let execution_protocol = self.plan_work_item_execution_create(&record)?;
        use crate::runtime_db::transitions::WorkItemMutation;
        let mutation_kind = match operator_principal {
            Some(principal_id) => WorkItemMutation::InsertForOperator {
                record: record.clone(),
                principal_id,
            },
            None => WorkItemMutation::Insert {
                record: record.clone(),
            },
        };
        let commit = {
            let mut mutation = self.begin_mutation().await?;
            mutation.attach_plan_preparation(plan_preparation)?;
            mutation
                .commit_work_transition(
                    crate::ids::audit_event_id(),
                    crate::runtime_db::transitions::WorkItemTransitionCommand {
                        agent_id,
                        mutation: mutation_kind,
                        agent_state: None,
                        brief_evidence: Vec::new(),
                        audit_events: vec![self.work_item_written_event(
                            "created",
                            &record,
                            Value::Null,
                        )],
                        index_changes: self.inner.storage.index_changes_for_work_item(&record)?,
                        notify_scheduler: true,
                        fault: self.take_transition_fault(),
                    },
                    execution_protocol,
                    true,
                )
                .await
        }?;
        self.apply_transition_commit(commit).await;
        Ok(record)
    }

    fn plan_work_item_execution_create(
        &self,
        record: &WorkItemRecord,
    ) -> Result<crate::runtime_db::transitions::ExecutionProtocolTransition> {
        use crate::domain::execution_protocol::{
            ExecutionProtocolCommand, ExecutionProtocolState, RegisterWorkItemExecution,
            WorkItemExecutionRecord, WorkItemExecutionState,
        };

        let existing = self
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized(&record.agent_id)?;
        Ok(
            crate::runtime_db::transitions::ExecutionProtocolTransition {
                bootstrap: existing
                    .is_none()
                    .then(|| ExecutionProtocolState::empty(&record.agent_id)),
                commands: vec![ExecutionProtocolCommand::RegisterWorkItem(Box::new(
                    RegisterWorkItemExecution {
                        work_item_id: record.id.clone(),
                        record: WorkItemExecutionRecord {
                            source_revision: record.revision,
                            state: WorkItemExecutionState::Runnable {
                                generation: record.revision,
                                recovery_ref: None,
                            },
                        },
                    },
                ))],
            },
        )
    }

    fn plan_work_item_execution_update(
        &self,
        record: &WorkItemRecord,
    ) -> Result<crate::runtime_db::transitions::ExecutionProtocolTransition> {
        use crate::domain::execution_protocol::{
            AdvanceWorkItemSourceRevision, ExecutionProtocolCommand, ExecutionProtocolState,
            RegisterWorkItemExecution, WorkItemExecutionRecord, WorkItemExecutionState,
        };

        let existing = self
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized(&record.agent_id)?;
        let authoritative = existing
            .as_ref()
            .and_then(|state| state.work_items.get(&record.id));
        let Some(authoritative) = authoritative else {
            let state = WorkItemExecutionState::Runnable {
                generation: record.revision,
                recovery_ref: None,
            };
            return Ok(
                crate::runtime_db::transitions::ExecutionProtocolTransition {
                    bootstrap: existing
                        .is_none()
                        .then(|| ExecutionProtocolState::empty(&record.agent_id)),
                    commands: vec![ExecutionProtocolCommand::RegisterWorkItem(Box::new(
                        RegisterWorkItemExecution {
                            work_item_id: record.id.clone(),
                            record: WorkItemExecutionRecord {
                                source_revision: record.revision,
                                state,
                            },
                        },
                    ))],
                },
            );
        };
        let command = ExecutionProtocolCommand::AdvanceWorkItemSourceRevision(
            AdvanceWorkItemSourceRevision {
                command_id: format!("work_item:update:{}:{}", record.id, record.revision),
                work_item_id: record.id.clone(),
                expected_source_revision: authoritative.source_revision,
                source_revision: record.revision,
            },
        );
        Ok(
            crate::runtime_db::transitions::ExecutionProtocolTransition {
                bootstrap: None,
                commands: vec![command],
            },
        )
    }

    fn plan_work_item_execution_clear_blocker(
        &self,
        record: &WorkItemRecord,
        read: &WorkCommandRead,
        readiness_owned_by_continuation_resume: bool,
    ) -> Result<crate::runtime_db::transitions::ExecutionProtocolTransition> {
        use crate::domain::execution_protocol::{
            AdvanceWorkItemSourceRevision, ExecutionProtocolCommand, ExecutionProtocolState,
            RegisterWorkItemExecution, SetWorkItemReadiness, WorkItemExecutionRecord,
            WorkItemExecutionState,
        };

        let existing = read.protocol.as_ref();
        let Some(authoritative) = existing
            .as_ref()
            .and_then(|state| state.work_items.get(&record.id))
        else {
            return Ok(
                crate::runtime_db::transitions::ExecutionProtocolTransition {
                    bootstrap: existing
                        .is_none()
                        .then(|| ExecutionProtocolState::empty(&record.agent_id)),
                    commands: vec![ExecutionProtocolCommand::RegisterWorkItem(Box::new(
                        RegisterWorkItemExecution {
                            work_item_id: record.id.clone(),
                            record: WorkItemExecutionRecord {
                                source_revision: record.revision,
                                state: WorkItemExecutionState::Runnable {
                                    generation: record.revision,
                                    recovery_ref: None,
                                },
                            },
                        },
                    ))],
                },
            );
        };
        let open_attempt_owns_work = existing
            .and_then(ExecutionProtocolState::open_attempt)
            .is_some_and(|attempt| attempt.binding.work_item_id() == Some(record.id.as_str()));
        let advance_source_revision = || {
            (authoritative.source_revision != record.revision).then(|| {
                ExecutionProtocolCommand::AdvanceWorkItemSourceRevision(
                    AdvanceWorkItemSourceRevision {
                        command_id: format!(
                            "work_item:clear_blocker:{}:{}",
                            record.id, record.revision
                        ),
                        work_item_id: record.id.clone(),
                        expected_source_revision: authoritative.source_revision,
                        source_revision: record.revision,
                    },
                )
            })
        };
        let command = match &authoritative.state {
            // An admitted wait continuation keeps its scheduling generation
            // until settlement, even when clearing a blocker changes the source revision.
            _ if open_attempt_owns_work => advance_source_revision(),
            WorkItemExecutionState::Waiting { generation, .. }
            | WorkItemExecutionState::Paused { generation, .. } => {
                if readiness_owned_by_continuation_resume {
                    // The same atomic batch resolves this WorkItem's own
                    // yield frame; its ResumeWorkItemContinuation command is
                    // the single canonical transition (state and source
                    // revision) for this WorkItem. A readiness command here
                    // would rewrite the record first and invalidate the
                    // resume's expected fence mid-transaction.
                    None
                } else {
                    Some(ExecutionProtocolCommand::SetWorkItemReadiness(Box::new(
                        SetWorkItemReadiness {
                            command_id: format!(
                                "work_item:clear_blocker:{}:{}",
                                record.id, record.revision
                            ),
                            work_item_id: record.id.clone(),
                            expected: authoritative.clone(),
                            record: WorkItemExecutionRecord {
                                source_revision: record.revision,
                                state: WorkItemExecutionState::Runnable {
                                    generation: generation.checked_add(1).ok_or_else(|| {
                                        anyhow!("WorkItem scheduling generation overflow")
                                    })?,
                                    recovery_ref: None,
                                },
                            },
                        },
                    )))
                }
            }
            WorkItemExecutionState::Runnable { .. } => advance_source_revision(),
            WorkItemExecutionState::Terminal { .. } => {
                return Err(anyhow!("cannot clear terminal WorkItem execution state"));
            }
        };
        // An unbound wait can block the queue projection without changing the
        // execution state. Its cancellation needs no synthetic readiness write.
        Ok(
            crate::runtime_db::transitions::ExecutionProtocolTransition {
                bootstrap: None,
                commands: command.into_iter().collect(),
            },
        )
    }

    fn plan_work_item_execution_continuation_suspend(
        &self,
        parent: &WorkItemRecord,
        continuation: &WorkItemContinuationFrame,
        read: &WorkCommandRead,
    ) -> Result<Option<crate::domain::execution_protocol::ExecutionProtocolCommand>> {
        use crate::domain::execution_protocol::{
            ExecutionProtocolCommand, SuspendWorkItemContinuation,
        };

        let state = read
            .protocol
            .as_ref()
            .ok_or_else(|| anyhow!("continuation suspension requires canonical execution state"))?;
        let authoritative = state
            .work_items
            .get(&parent.id)
            .ok_or_else(|| anyhow!("continuation suspension parent execution state is missing"))?;
        anyhow::ensure!(
            authoritative.source_revision == parent.revision,
            "continuation suspension parent WorkItem fence is stale"
        );
        Ok(Some(ExecutionProtocolCommand::SuspendWorkItemContinuation(
            Box::new(SuspendWorkItemContinuation {
                command_id: format!("continuation:suspend:{}", continuation.id),
                work_item_id: parent.id.clone(),
                active_work_item_id: continuation.active_work_item_id.clone(),
                continuation_id: continuation.id.clone(),
                expected: authoritative.clone(),
            }),
        )))
    }

    /// Deterministic multi-wait adjudication for a resumed WorkItem: the
    /// latest admitted wait owns the resume and every other active wait is
    /// cancelled in the same transition, with an audit event. Waits already
    /// mutated by this transition keep their own disposition.
    fn plan_superseded_wait_cancellations(
        &self,
        agent_id: &str,
        suspended_work_item_id: &str,
        projected_wait_conditions: &[WaitConditionRecord],
        read: &WorkCommandRead,
    ) -> Result<(Vec<WaitConditionRecord>, Option<AuditEvent>)> {
        let mut active: Vec<&WaitConditionRecord> = read
            .active_waits_for(suspended_work_item_id)?
            .into_iter()
            .filter(|condition| {
                !projected_wait_conditions
                    .iter()
                    .any(|projected| projected.id == condition.id)
            })
            .collect();
        if active.len() < 2 {
            return Ok((Vec::new(), None));
        }
        let latest = (**active
            .iter()
            .max_by(|left, right| {
                (&left.created_at, left.id.as_str()).cmp(&(&right.created_at, right.id.as_str()))
            })
            .expect("active waits checked non-empty"))
        .clone();
        let now = self.now();
        let mut cancellations = Vec::new();
        let mut cancelled_ids = Vec::new();
        for condition in active.drain(..) {
            if condition.id == latest.id {
                continue;
            }
            let mut cancelled = condition.clone();
            cancelled.status = WaitConditionStatus::Cancelled;
            cancelled.updated_at = now;
            cancelled.cancelled_at = Some(now);
            cancelled_ids.push(condition.id.clone());
            cancellations.push(cancelled);
        }
        if cancellations.is_empty() {
            return Ok((Vec::new(), None));
        }
        let audit = AuditEvent::legacy(
            "wait_conditions_cancelled",
            serde_json::json!({
                "agent_id": agent_id,
                "work_item_id": suspended_work_item_id,
                "reason": "work_item_wait_superseded",
                "superseded_by": latest.id,
                "wait_condition_ids": cancelled_ids,
            }),
        );
        Ok((cancellations, Some(audit)))
    }

    fn plan_work_item_execution_continuation_resume(
        &self,
        continuation: &WorkItemContinuationFrame,
        command_reason: &str,
        projected_parent: Option<&WorkItemRecord>,
        projected_wait_conditions: &[WaitConditionRecord],
        read: &WorkCommandRead,
    ) -> Result<Option<crate::domain::execution_protocol::ExecutionProtocolCommand>> {
        use crate::domain::execution_protocol::{
            ExecutionProtocolCommand, ResumeWorkItemContinuation,
        };

        let state = read
            .protocol
            .as_ref()
            .ok_or_else(|| anyhow!("continuation resume requires canonical execution state"))?;
        let authoritative = state
            .work_items
            .get(&continuation.suspended_work_item_id)
            .ok_or_else(|| anyhow!("continuation resume parent execution state is missing"))?;
        let (source, outcome) = read.continuation_resume_source(
            &continuation.suspended_work_item_id,
            projected_parent,
            projected_wait_conditions,
        )?;
        Ok(Some(ExecutionProtocolCommand::ResumeWorkItemContinuation(
            Box::new(ResumeWorkItemContinuation {
                command_id: format!("continuation:{command_reason}:{}", continuation.id),
                work_item_id: continuation.suspended_work_item_id.clone(),
                active_work_item_id: continuation.active_work_item_id.clone(),
                continuation_id: continuation.id.clone(),
                expected: authoritative.clone(),
                source,
                outcome,
            }),
        )))
    }

    pub async fn pick_work_item(
        &self,
        work_item_id: String,
    ) -> Result<(Option<WorkItemRecord>, WorkItemRecord)> {
        let picked = self.pick_work_item_with_reason(work_item_id, None).await?;
        Ok((picked.previous_work_item, picked.current_work_item))
    }

    pub async fn pick_work_item_with_reason(
        &self,
        work_item_id: String,
        reason: Option<String>,
    ) -> Result<PickedWorkItem> {
        self.pick_work_item_with_reason_and_clear_blocker(work_item_id, reason, false)
            .await
    }

    pub async fn pick_work_item_with_reason_and_clear_blocker(
        &self,
        work_item_id: String,
        reason: Option<String>,
        clear_blocker: bool,
    ) -> Result<PickedWorkItem> {
        self.pick_work_item_in_lane(work_item_id, reason, clear_blocker, None)
            .await
    }

    pub async fn pick_work_item_in_lane(
        &self,
        work_item_id: String,
        reason: Option<String>,
        clear_blocker: bool,
        lane: Option<WorkCommandLane>,
    ) -> Result<PickedWorkItem> {
        let _admission = self.execution_admission_lease()?;
        let agent_id = self.agent_id().await?;
        let mut record = self.validate_owned_work_item(&agent_id, &work_item_id)?;
        if record.state != WorkItemState::Open {
            return Err(RuntimeError::validation(
                "work_item_not_open",
                format!("cannot pick non-open work item {work_item_id}"),
            )
            .with_safe_context("work_item_id", work_item_id)
            .into());
        }
        let read = self
            .prepare_work_command_read(&record, WorkCommandReadMode::Focus { clear_blocker })
            .await?;
        let state = read.state.as_ref().clone();
        let current_id = state.current_work_item_id.clone();
        let previous = current_id
            .as_deref()
            .map(|id| read.work.work_item(id))
            .transpose()?
            .flatten()
            .cloned();
        let normalized_reason = reason.and_then(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
        if clear_blocker && normalized_reason.is_none() {
            return Err(anyhow!(
                "PickWorkItem clear_blocker requires a non-empty reason"
            ));
        }
        let blocker_clearance = if clear_blocker {
            self.clear_work_item_blocker_for_pick(
                &agent_id,
                record,
                &read.work,
                normalized_reason
                    .as_deref()
                    .expect("clear_blocker reason validated"),
            )
            .await?
        } else {
            WorkItemBlockerClearance::unchanged(record)
        };
        let WorkItemBlockerClearance {
            work_item,
            expected_revision,
            mut wait_conditions,
            mut audit_events,
            index_changes,
            blocker_cleared,
            cancelled_wait_condition_ids,
        } = blocker_clearance;
        record = work_item;
        let switching = current_id.as_deref().is_some_and(|id| id != record.id);
        let work_queue = read
            .queue
            .as_ref()
            .context("Focus command queue projection missing")?;
        let previous_readiness = previous.as_ref().map(|record| {
            work_queue
                .items
                .iter()
                .find(|item| item.work_item.id == record.id)
                .map(|item| item.readiness)
                .unwrap_or_else(|| record.readiness())
        });
        let current_readiness = if blocker_cleared {
            record.readiness()
        } else {
            work_queue
                .items
                .iter()
                .find(|item| item.work_item.id == record.id)
                .map(|item| item.readiness)
                .unwrap_or_else(|| record.readiness())
        };
        let mut warnings = Vec::new();
        let mut continuation_created = None;
        let mut continuation_resolved = None;
        let mut continuation_expectations = Vec::new();
        let mut continuation_records = Vec::new();
        let active_continuations = read
            .active_frames()?
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let by_suspended = active_continuations_by_suspended(&active_continuations)?;
        let target_was_yielded = by_suspended.contains_key(record.id.as_str());
        if target_was_yielded {
            let analysis = analyze_continuation_path(
                &record.id,
                current_id.as_deref(),
                &active_continuations,
            )?;
            if let ContinuationPathTermination::MissingLink {
                missing_work_item_id,
                originating_continuation_id,
            } = &analysis.termination
            {
                return Err(RuntimeError::new(
                    RuntimeErrorDomain::Conflict,
                    "continuation_unwind_incomplete",
                    format!(
                        "continuation unwind from work item {} is disconnected from current focus; chain breaks at work item {} after continuation {}",
                        record.id, missing_work_item_id, originating_continuation_id
                    ),
                )
                .with_safe_context("work_item_id", missing_work_item_id)
                .with_safe_context("record_id", originating_continuation_id)
                .with_recovery_hint(
                    "refresh continuation state or run scheduler recovery before retrying the pick",
                )
                .into());
            }
            for (index, frame) in analysis.frames.iter().enumerate() {
                let (resolved, reason, event_kind) = if index == 0 {
                    (
                        frame.clone().resume("explicit_pick"),
                        "explicit_pick",
                        "work_item_continuation_resumed",
                    )
                } else {
                    let reason = match &analysis.termination {
                        ContinuationPathTermination::NoCurrentFocus => {
                            "orphaned_descendant_without_current_focus"
                        }
                        ContinuationPathTermination::ReachesCurrent => "current_focus_reselected",
                        ContinuationPathTermination::MissingLink { .. } => unreachable!(),
                    };
                    (
                        frame.clone().cancel(reason),
                        reason,
                        "work_item_continuation_cancelled",
                    )
                };
                let summary = continuation_summary(&resolved, reason);
                if index == 0 {
                    continuation_resolved = Some(summary.clone());
                }
                audit_events.push(AuditEvent::legacy(
                    event_kind,
                    serde_json::json!({
                        "agent_id": agent_id,
                        "continuation": summary,
                    }),
                ));
                continuation_expectations.push(frame.clone());
                continuation_records.push(resolved);
            }
        } else if let Some(id) = current_id.as_deref() {
            let mut resolved_frame_ids = BTreeSet::new();
            let mut parent_id = id;
            while let Some(frame) = by_suspended.get(parent_id).copied() {
                anyhow::ensure!(
                    resolved_frame_ids.insert(frame.id.clone()),
                    "continuation cancellation path contains a cycle"
                );
                let cancelled = frame.clone().cancel("current_focus_reselected");
                audit_events.push(AuditEvent::legacy(
                    "work_item_continuation_cancelled",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "continuation": continuation_summary(
                            &cancelled,
                            "current_focus_reselected"
                        ),
                    }),
                ));
                continuation_expectations.push(frame.clone());
                continuation_records.push(cancelled);
                parent_id = frame.active_work_item_id.as_str();
            }
        }
        let yield_current = switching
            && !target_was_yielded
            && previous_readiness == Some(WorkItemReadiness::Runnable)
            && previous
                .as_ref()
                .is_some_and(|record| record.state == WorkItemState::Open)
            && record.state == WorkItemState::Open;
        // A yield records a continuation only when the pick also suspends the
        // current WorkItem. An execution-bound current WorkItem keeps its
        // activation, so a pick away from it is a terminal focus transition:
        // nothing suspends the current WorkItem and no return path exists.
        // Writing a continuation frame there would leave an active frame whose
        // suspended WorkItem is not paused-yielded, and resolving that frame
        // when the new focus later completes would fail the exact-yield fence.
        let terminal_transition = yield_current
            && state
                .current_execution_binding
                .as_ref()
                .is_some_and(|binding| {
                    binding.activation_id.is_some()
                        && binding.work_item_id.as_deref() == current_id.as_deref()
                });
        let records_continuation = yield_current && !terminal_transition;
        if yield_current {
            if let Some(existing) = active_continuations
                .iter()
                .find(|frame| frame.active_work_item_id == record.id)
            {
                return Err(anyhow!(
                    "cannot yield to work item {} because continuation {} already uses it as active work item",
                    record.id,
                    existing.id
                ));
            }
            if records_continuation {
                if let Some(previous) = previous.as_ref() {
                    let frame = WorkItemContinuationFrame::new_on_completed(
                        agent_id.clone(),
                        previous.id.clone(),
                        record.id.clone(),
                        state.current_turn_id.clone(),
                    );
                    continuation_created = Some(continuation_summary(&frame, "pick_work_item"));
                    audit_events.push(AuditEvent::legacy(
                        "work_item_continuation_created",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "continuation": continuation_summary(&frame, "pick_work_item"),
                        }),
                    ));
                    continuation_records.push(frame);
                }
            }
        } else if switching
            && previous_readiness == Some(WorkItemReadiness::Runnable)
            && normalized_reason.is_none()
            && !target_was_yielded
        {
            warnings.push(WorkItemFocusTransitionWarning {
                code: "missing_pick_reason_for_runnable_focus_switch".into(),
                message: "PickWorkItem switched away from a runnable current work item without a reason; include reason on future explicit focus overrides.".into(),
            });
        }
        let switch_kind = if !switching {
            "same_work_item"
        } else if yield_current {
            "yield_current"
        } else if continuation_resolved.is_some() {
            "explicit_yield_return"
        } else if previous_readiness == Some(WorkItemReadiness::Runnable) {
            "explicit_focus_override"
        } else {
            "explicit_focus_pick"
        }
        .to_string();
        let current_focus_mode = if current_readiness == WorkItemReadiness::Runnable {
            "runnable"
        } else {
            "inspection"
        }
        .to_string();
        let transition = WorkItemFocusTransition {
            previous_work_item_id: current_id.clone(),
            current_work_item_id: record.id.clone(),
            reason: normalized_reason,
            previous_readiness,
            current_readiness,
            switch_kind,
            terminal_transition,
            current_focus_mode,
            blocker_cleared,
            cancelled_wait_condition_ids,
            warnings,
        };
        audit_events.push(AuditEvent::legacy(
            "work_item_picked",
            serde_json::json!({
                "agent_id": agent_id,
                "previous_work_item_id": transition.previous_work_item_id.clone(),
                "current_work_item_id": transition.current_work_item_id.clone(),
                "reason": transition.reason.clone(),
                "previous_readiness": transition.previous_readiness,
                "current_readiness": transition.current_readiness,
                "switch_kind": transition.switch_kind.clone(),
                "terminal_transition": transition.terminal_transition,
                "current_focus_mode": transition.current_focus_mode.clone(),
                "blocker_cleared": transition.blocker_cleared,
                "cancelled_wait_condition_ids": transition.cancelled_wait_condition_ids.clone(),
                "warnings": transition.warnings.clone(),
                "continuation_created": continuation_created.clone(),
                "continuation_resolved": continuation_resolved.clone(),
            }),
        ));
        let mut next_state = state.clone();
        next_state.current_work_item_id = Some(record.id.clone());
        if !terminal_transition {
            next_state.current_turn_work_item_id = Some(record.id.clone());
        }
        let work_items = expected_revision
            .map(|expected_revision| {
                vec![crate::runtime_db::transitions::WorkItemMutation::Update {
                    record: record.clone(),
                    expected_revision,
                }]
            })
            .unwrap_or_default();
        // When this pick clears a blocker and also resolves the target's own
        // yield frame, the ResumeWorkItemContinuation command performs the
        // WorkItem's canonical transition (state and source revision) in one
        // step; a separate readiness command would invalidate the resume's
        // expected fence mid-transaction.
        let readiness_owned_by_continuation_resume = continuation_records.iter().any(|frame| {
            frame.state != WorkItemContinuationState::Active
                && frame.suspended_work_item_id == record.id
                && read
                    .protocol
                    .as_ref()
                    .and_then(|state| state.work_items.get(&record.id))
                    .is_some_and(|authoritative| {
                        matches!(
                            &authoritative.state,
                            crate::domain::execution_protocol::WorkItemExecutionState::Paused {
                                reason,
                                ..
                            } if reason
                                == &format!("yielded_to:{}", frame.active_work_item_id)
                        )
                    })
        });
        let mut execution_protocol = if clear_blocker {
            self.plan_work_item_execution_clear_blocker(
                &record,
                &read,
                readiness_owned_by_continuation_resume,
            )?
        } else {
            Default::default()
        };
        for continuation in &continuation_records {
            if continuation.state == WorkItemContinuationState::Active {
                continue;
            }
            let command_reason = match continuation.state {
                WorkItemContinuationState::Resumed => "resume",
                WorkItemContinuationState::Cancelled => "cancel",
                WorkItemContinuationState::Active => unreachable!(),
            };
            let (superseded_cancellations, superseded_audit) = self
                .plan_superseded_wait_cancellations(
                    &agent_id,
                    &continuation.suspended_work_item_id,
                    &wait_conditions,
                    &read,
                )?;
            wait_conditions.extend(superseded_cancellations);
            if let Some(superseded_audit) = superseded_audit {
                audit_events.push(superseded_audit);
            }
            if let Some(command) = self.plan_work_item_execution_continuation_resume(
                continuation,
                command_reason,
                (record.id == continuation.suspended_work_item_id).then_some(&record),
                &wait_conditions,
                &read,
            )? {
                execution_protocol.commands.push(command);
            }
        }
        if yield_current && !terminal_transition {
            let previous = previous
                .as_ref()
                .expect("yielding current focus requires the previous WorkItem");
            let continuation = continuation_records
                .iter()
                .find(|frame| {
                    frame.state == WorkItemContinuationState::Active
                        && frame.suspended_work_item_id == previous.id
                        && frame.active_work_item_id == record.id
                })
                .expect("yielding current focus creates an active continuation");
            if let Some(command) =
                self.plan_work_item_execution_continuation_suspend(previous, continuation, &read)?
            {
                execution_protocol.commands.push(command);
            }
        }
        let commit = {
            let mut mutation = self.begin_mutation().await?;
            mutation
                .commit_focus_transition(
                    crate::ids::audit_event_id(),
                    crate::runtime_db::transitions::WorkItemFocusTransitionCommand {
                        agent_id: agent_id.clone(),
                        work_items,
                        wait_conditions,
                        active_continuation_expectations: Some(active_continuations),
                        continuation_expectations,
                        continuations: continuation_records,
                        agent_state: crate::runtime_db::transitions::AgentStateMutation {
                            expected: Some(Box::new(state)),
                            record: Box::new(next_state),
                        },
                        brief_evidence: Vec::new(),
                        audit_events,
                        index_changes,
                        notify_scheduler: true,
                        fault: self.take_transition_fault(),
                    },
                    execution_protocol,
                    true,
                    None,
                    lane,
                )
                .await
        }?;
        self.apply_transition_commit(commit).await;
        if blocker_cleared {
            let wake_at = self.now();
            self.apply_task_result_operation((&record.id, wake_at), || {
                crate::runtime_db::transitions::TaskResultOperation::Wake {
                    work_item_id: record.id.clone(),
                    at: wake_at,
                }
            })
            .await?
            .count()?;
        }
        Ok(PickedWorkItem {
            previous_work_item: previous,
            current_work_item: record,
            transition,
            continuation_created,
            continuation_resolved,
        })
    }

    /// CAS a live record through its owning runtime's original Work transaction.
    /// Unlike the offline Storage writer, this also acknowledges Work and State.
    pub async fn update_work_item_record_expected(
        &self,
        record: &WorkItemRecord,
        expected_revision: u64,
    ) -> Result<()> {
        let _admission = self.execution_admission_lease()?;
        let commit = {
            let mut mutation = self.begin_mutation().await?;
            let scope = mutation.input_evidence_scope();
            anyhow::ensure!(
                record.agent_id == scope.agent_id,
                "live WorkItem record writer requires its owning runtime"
            );
            mutation
                .commit_work_transition(
                    crate::ids::audit_event_id(),
                    crate::runtime_db::transitions::WorkItemTransitionCommand {
                        agent_id: scope.agent_id,
                        mutation: crate::runtime_db::transitions::WorkItemMutation::Update {
                            record: record.clone(),
                            expected_revision,
                        },
                        agent_state: None,
                        brief_evidence: Vec::new(),
                        audit_events: Vec::new(),
                        index_changes: self.inner.storage.index_changes_for_work_item(record)?,
                        notify_scheduler: false,
                        fault: self.take_transition_fault(),
                    },
                    crate::runtime_db::transitions::ExecutionProtocolTransition::default(),
                    true,
                )
                .await?
        };
        self.apply_transition_commit(commit).await;
        Ok(())
    }

    pub async fn update_work_item_fields(
        &self,
        work_item_id: String,
        objective: Option<String>,
        plan_status: Option<WorkItemPlanStatus>,
        _plan: Option<Option<String>>,
        todo_list: Option<Vec<TodoItem>>,
        blocked_by: Option<Option<String>>,
    ) -> Result<WorkItemRecord> {
        self.update_work_item_fields_in_lane(
            work_item_id,
            objective,
            plan_status,
            todo_list,
            blocked_by,
            None,
        )
        .await
    }

    pub async fn update_work_item_fields_in_lane(
        &self,
        work_item_id: String,
        objective: Option<String>,
        plan_status: Option<WorkItemPlanStatus>,
        todo_list: Option<Vec<TodoItem>>,
        blocked_by: Option<Option<String>>,
        lane: Option<WorkCommandLane>,
    ) -> Result<WorkItemRecord> {
        let _admission = self.execution_admission_lease()?;
        let agent_id = self.agent_id().await?;
        let existing = self.validate_owned_work_item(&agent_id, &work_item_id)?;
        if existing.state != WorkItemState::Open {
            return Err(RuntimeError::validation(
                "work_item_not_open",
                format!("cannot update non-open work item {work_item_id}"),
            )
            .with_safe_context("work_item_id", work_item_id)
            .into());
        }
        let mut record = existing.clone();
        let mut wrote_item = false;
        let previous_objective = record.objective.clone();
        if let Some(objective) = objective {
            record.objective = objective;
            record.updated_at = Utc::now();
            wrote_item = true;
        }
        if let Some(plan_status) = plan_status {
            record.plan_status = plan_status;
            record.updated_at = Utc::now();
            wrote_item = true;
        }
        if let Some(todo_list) = todo_list {
            record.todo_list = todo_list;
            record.updated_at = Utc::now();
            wrote_item = true;
        }
        if let Some(blocked_by) = blocked_by {
            record.blocked_by = blocked_by;
            record.updated_at = self.now();
            wrote_item = true;
        }
        if wrote_item {
            // NeedsInput takes precedence: an older descriptive note must not
            // backdate operator attention, nor should editing it restart the wait.
            let was_waiting = existing.plan_status == WorkItemPlanStatus::NeedsInput;
            let waiting = record.plan_status == WorkItemPlanStatus::NeedsInput;
            if waiting != was_waiting
                || (!waiting && record.blocked_by.is_some() != existing.blocked_by.is_some())
            {
                record.parked_at =
                    (waiting || record.blocked_by.is_some()).then_some(record.updated_at);
            }
            let (plan_artifact_changed, plan_preparation) =
                self.prepare_work_plan_file(&mut record, None).await?;
            record.revision = existing.revision + 1;
            let mut audit_events = Vec::new();
            if plan_artifact_changed && record.plan_artifact != existing.plan_artifact {
                if let Some(event) = self.work_item_plan_artifact_refreshed_event(&record) {
                    audit_events.push(event);
                }
            }
            audit_events.push(self.work_item_written_event(
                "updated",
                &record,
                serde_json::json!({
                    "previous_objective_preview": crate::types::truncate_audit_preview(
                        &previous_objective,
                        600
                    ),
                    "objective_changed": previous_objective != record.objective,
                }),
            ));
            let execution_protocol = self.plan_work_item_execution_update(&record)?;
            let commit = {
                let mut mutation = self.begin_mutation().await?;
                mutation.attach_plan_preparation(plan_preparation)?;
                mutation
                    .commit_work_transition_in_lane(
                        crate::ids::audit_event_id(),
                        crate::runtime_db::transitions::WorkItemTransitionCommand {
                            agent_id,
                            mutation: crate::runtime_db::transitions::WorkItemMutation::Update {
                                record: record.clone(),
                                expected_revision: existing.revision,
                            },
                            agent_state: None,
                            brief_evidence: Vec::new(),
                            audit_events,
                            index_changes: self
                                .inner
                                .storage
                                .index_changes_for_work_item(&record)?,
                            notify_scheduler: true,
                            fault: self.take_transition_fault(),
                        },
                        execution_protocol,
                        true,
                        lane,
                    )
                    .await
            }?;
            self.apply_transition_commit(commit).await;
        }
        Ok(record)
    }

    pub async fn complete_work_item(
        &self,
        work_item_id: String,
        warnings: Vec<serde_json::Value>,
    ) -> Result<WorkItemRecord> {
        Ok(self
            .complete_work_item_with_continuation(work_item_id, warnings)
            .await?
            .work_item)
    }

    pub async fn complete_work_item_with_continuation(
        &self,
        work_item_id: String,
        warnings: Vec<serde_json::Value>,
    ) -> Result<CompletedWorkItem> {
        let agent_id = self.agent_id().await?;
        let existing = self.validate_owned_work_item(&agent_id, &work_item_id)?;
        if existing.state != WorkItemState::Open {
            return Ok(CompletedWorkItem {
                work_item: existing,
                continuation_resumed: None,
            });
        }
        let read = self
            .prepare_work_command_read(&existing, WorkCommandReadMode::CompletionIntent)
            .await?;
        let state = read.state.as_ref().clone();
        let mut next_state = state.clone();
        let now = Utc::now();
        let execution_binding = state.current_execution_binding.clone();
        let matching_execution_binding = execution_binding
            .as_ref()
            .filter(|binding| binding.work_item_id.as_deref() == Some(existing.id.as_str()));
        let completion_intent = WorkItemCompletionIntent {
            work_item_id: existing.id.clone(),
            source_activation_id: matching_execution_binding
                .and_then(|binding| binding.activation_id.clone()),
            source_message_id: matching_execution_binding
                .map(|binding| binding.source_message_id.clone()),
            source_turn_id: matching_execution_binding.map(|binding| binding.turn_id.clone()),
            expected_work_revision: existing.revision,
            report_requirement: CompletionReportRequirement::Required,
            report_state: if existing.result_brief_id.is_some() {
                CompletionReportState::Bound
            } else {
                CompletionReportState::Pending
            },
            result_brief_id: existing.result_brief_id.clone(),
            created_at: now,
            updated_at: now,
        };
        let mut record = WorkItemRecord {
            revision: existing.revision + 1,
            state: WorkItemState::Completing,
            blocked_by: None,
            parked_at: None,
            recheck_at: None,
            recheck_consumed_at: None,
            result_brief_id: existing.result_brief_id.clone(),
            result_summary: existing.result_summary.clone(),
            completion_intent: Some(completion_intent),
            updated_at: now,
            ..existing
        };
        let (plan_artifact_changed, plan_preparation) =
            self.prepare_work_plan_file(&mut record, None).await?;
        let mut audit_events = Vec::new();
        if plan_artifact_changed {
            if let Some(event) = self.work_item_plan_artifact_refreshed_event(&record) {
                audit_events.push(event);
            }
        }
        let active_waits = read
            .active_waits_for(&record.id)?
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let mut wait_conditions = Vec::with_capacity(active_waits.len());
        let mut cancelled_wait_condition_ids = Vec::with_capacity(active_waits.len());
        for condition in active_waits {
            let mut cancelled = condition.clone();
            cancelled.status = WaitConditionStatus::Cancelled;
            cancelled.updated_at = now;
            cancelled.cancelled_at = Some(now);
            cancelled_wait_condition_ids.push(condition.id);
            wait_conditions.push(cancelled);
        }
        let release_current =
            next_state.current_work_item_id.as_deref() == Some(record.id.as_str());
        let release_turn =
            next_state.current_turn_work_item_id.as_deref() == Some(record.id.as_str());
        if release_current {
            next_state.current_work_item_id = None;
        }
        if release_turn {
            next_state.current_turn_work_item_id = None;
        }
        if release_current || release_turn {
            audit_events.push(AuditEvent::legacy(
                "work_item_focus_released",
                serde_json::json!({
                    "agent_id": agent_id,
                    "work_item_id": record.id,
                    "reason": "completion_intent_recorded",
                    "readiness": record.readiness(),
                    "revision": record.revision,
                }),
            ));
        }
        if !cancelled_wait_condition_ids.is_empty() {
            audit_events.push(AuditEvent::legacy(
                "wait_conditions_cancelled",
                serde_json::json!({
                    "agent_id": agent_id,
                    "work_item_id": record.id,
                    "reason": "completion_intent_recorded",
                    "wait_condition_ids": cancelled_wait_condition_ids,
                }),
            ));
        }
        audit_events.push(self.work_item_written_event(
            "completing",
            &record,
            serde_json::json!({
                "warning_count": warnings.len(),
                "completion_intent": record.completion_intent,
            }),
        ));
        let commit = {
            let mut mutation = self.begin_mutation().await?;
            mutation.attach_plan_preparation(plan_preparation)?;
            mutation
                .commit_focus_transition(
                    crate::ids::audit_event_id(),
                    crate::runtime_db::transitions::WorkItemFocusTransitionCommand {
                        agent_id,
                        work_items: vec![
                            crate::runtime_db::transitions::WorkItemMutation::Update {
                                record: record.clone(),
                                expected_revision: existing.revision,
                            },
                        ],
                        wait_conditions,
                        active_continuation_expectations: None,
                        continuation_expectations: Vec::new(),
                        continuations: Vec::new(),
                        agent_state: crate::runtime_db::transitions::AgentStateMutation {
                            expected: Some(Box::new(state)),
                            record: Box::new(next_state),
                        },
                        brief_evidence: Vec::new(),
                        audit_events,
                        index_changes: self.inner.storage.index_changes_for_work_item(&record)?,
                        notify_scheduler: true,
                        fault: self.take_transition_fault(),
                    },
                    Default::default(),
                    true,
                    None,
                    None,
                )
                .await
        }?;
        self.apply_transition_commit(commit).await;
        Ok(CompletedWorkItem {
            work_item: record,
            continuation_resumed: None,
        })
    }

    pub async fn promote_work_item_completion_report(
        &self,
        work_item_id: String,
        report_text: String,
        source_turn_index: Option<u64>,
        source_round: Option<usize>,
        warnings: Vec<serde_json::Value>,
    ) -> Result<WorkItemRecord> {
        Ok(self
            .promote_work_item_completion_report_with_metadata(
                work_item_id,
                report_text,
                Vec::new(),
                source_turn_index,
                source_round,
                warnings,
            )
            .await?
            .into_record())
    }

    pub async fn complete_work_item_with_report(
        &self,
        work_item_id: String,
        authority: WorkItemCompletionAuthority,
        report_text: String,
        citations: Vec<crate::types::Citation>,
        source_turn_index: Option<u64>,
        source_round: Option<usize>,
        source_turn_id: Option<String>,
        source_message_id: Option<String>,
        source_assistant_round_id: Option<String>,
        source_tool_call_id: Option<String>,
        warnings: Vec<serde_json::Value>,
    ) -> Result<WorkItemCompletionReportPromotionOutcome> {
        let agent_id = self.agent_id().await?;
        let existing = self.validate_owned_work_item(&agent_id, &work_item_id)?;
        if existing.state == WorkItemState::Completed {
            return Ok(WorkItemCompletionReportPromotionOutcome::Unchanged(
                existing,
            ));
        }
        if existing.state != WorkItemState::Open {
            return Err(RuntimeError::new(
                RuntimeErrorDomain::Conflict,
                "work_item_completion_in_progress",
                format!(
                    "work item {work_item_id} already has a legacy completion intent in progress"
                ),
            )
            .with_safe_context("work_item_id", work_item_id)
            .with_recovery_hint(
                "complete the existing legacy completion intent through the control completion API",
            )
            .into());
        }
        let report_text = report_text.trim();
        if report_text.is_empty() {
            return Err(RuntimeError::validation(
                "missing_completion_report",
                "CompleteWorkItem requires nearby preceding same-round operator-facing report text",
            )
            .with_safe_context("work_item_id", work_item_id)
            .with_recovery_hint(
                "write the concise operator-facing completion report immediately before CompleteWorkItem in the same assistant response",
            )
            .into());
        }

        let mut brief =
            BriefRecord::new(agent_id.clone(), BriefKind::Result, report_text, None, None);
        if !citations.is_empty() {
            brief.citations = Some(citations);
        }
        brief.work_item_id = Some(existing.id.clone());
        brief.workspace_id = existing.workspace_id.clone();
        brief.turn_index = source_turn_index;
        brief.turn_id = source_turn_id;
        brief.related_message_id = source_message_id;
        super::operator_dispatch::bind_brief_to_assistant_round(
            &mut brief,
            source_assistant_round_id.as_deref(),
        );

        let Some(completed) = self
            .finalize_open_work_item_completion_with_brief(
                &work_item_id,
                &authority,
                &brief,
                AuditEvent::legacy(
                    "work_item_completion_report_promoted",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "work_item_id": work_item_id,
                        "source_turn_index": source_turn_index,
                        "source_round": source_round,
                        "source_assistant_round_id": source_assistant_round_id,
                        "source_tool_call_id": source_tool_call_id,
                        "source": "same_assistant_round_preceding_text",
                        "text_preview": crate::tool::helpers::truncate_text(report_text, 600),
                        "warnings": warnings.clone(),
                        "warning_count": warnings.len(),
                        "brief_id": brief.id.clone(),
                    }),
                ),
            )
            .await?
        else {
            let latest = self.validate_owned_work_item(&self.agent_id().await?, &work_item_id)?;
            return Ok(WorkItemCompletionReportPromotionOutcome::Unchanged(latest));
        };
        Ok(WorkItemCompletionReportPromotionOutcome::Promoted(
            WorkItemCompletionReportPromotion {
                record: completed.work_item,
                brief_id: brief.id,
                continuation_resumed: completed.continuation_resumed,
            },
        ))
    }

    #[inline(never)]
    pub(crate) fn prepare_work_item_completion_with_report<'a>(
        &'a self,
        work_item_id: String,
        authority: WorkItemCompletionAuthority,
        report_text: String,
        citations: Vec<crate::types::Citation>,
        source_turn_index: Option<u64>,
        source_round: Option<usize>,
        source_turn_id: Option<String>,
        source_message_id: Option<String>,
        source_assistant_round_id: Option<String>,
        source_tool_call_id: Option<String>,
        report_source: &'static str,
        warnings: Vec<serde_json::Value>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<WorkItemCompletionDispatch>> + Send + 'a>,
    > {
        Box::pin(self.prepare_work_item_completion_with_report_inner(
            work_item_id,
            authority,
            report_text,
            citations,
            source_turn_index,
            source_round,
            source_turn_id,
            source_message_id,
            source_assistant_round_id,
            source_tool_call_id,
            report_source,
            warnings,
        ))
    }

    async fn prepare_work_item_completion_with_report_inner(
        &self,
        work_item_id: String,
        authority: WorkItemCompletionAuthority,
        report_text: String,
        citations: Vec<crate::types::Citation>,
        source_turn_index: Option<u64>,
        source_round: Option<usize>,
        source_turn_id: Option<String>,
        source_message_id: Option<String>,
        source_assistant_round_id: Option<String>,
        source_tool_call_id: Option<String>,
        report_source: &'static str,
        warnings: Vec<serde_json::Value>,
    ) -> Result<WorkItemCompletionDispatch> {
        let agent_id = self.agent_id().await?;
        let existing = self.validate_owned_work_item(&agent_id, &work_item_id)?;
        if existing.state == WorkItemState::Completed {
            return Ok(WorkItemCompletionDispatch::Unchanged(existing));
        }
        if existing.state != WorkItemState::Open {
            return Err(RuntimeError::new(
                RuntimeErrorDomain::Conflict,
                "work_item_completion_in_progress",
                format!(
                    "work item {work_item_id} already has a legacy completion intent in progress"
                ),
            )
            .with_safe_context("work_item_id", work_item_id)
            .with_recovery_hint(
                "complete the existing legacy completion intent through the control completion API",
            )
            .into());
        }
        let report_text = report_text.trim();
        if report_text.is_empty() {
            return Err(RuntimeError::validation(
                "missing_completion_report",
                "CompleteWorkItem requires nearby preceding same-round operator-facing report text",
            )
            .with_safe_context("work_item_id", work_item_id)
            .with_recovery_hint(
                "write the concise operator-facing completion report immediately before CompleteWorkItem in the same assistant response",
            )
            .into());
        }

        let mut brief =
            BriefRecord::new(agent_id.clone(), BriefKind::Result, report_text, None, None);
        if !citations.is_empty() {
            brief.citations = Some(citations);
        }
        brief.work_item_id = Some(existing.id.clone());
        brief.workspace_id = existing.workspace_id.clone();
        brief.turn_index = source_turn_index;
        brief.turn_id = source_turn_id;
        brief.related_message_id = source_message_id;
        super::operator_dispatch::bind_brief_to_assistant_round(
            &mut brief,
            source_assistant_round_id.as_deref(),
        );

        let Some(prepared) = self
            .plan_work_item_completion_with_brief_mode(
                &work_item_id,
                Some(&authority),
                &brief,
                AuditEvent::legacy(
                    "work_item_completion_report_promoted",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "work_item_id": work_item_id,
                        "source_turn_index": source_turn_index,
                        "source_round": source_round,
                        "source_assistant_round_id": source_assistant_round_id,
                        "source_tool_call_id": source_tool_call_id,
                        "source": report_source,
                        "text_preview": crate::tool::helpers::truncate_text(report_text, 600),
                        "warnings": warnings.clone(),
                        "warning_count": warnings.len(),
                        "brief_id": brief.id.clone(),
                    }),
                ),
                true,
                true,
            )
            .await?
        else {
            return Ok(WorkItemCompletionDispatch::Unchanged(
                self.validate_owned_work_item(&agent_id, &work_item_id)?,
            ));
        };
        Ok(WorkItemCompletionDispatch::Prepared(prepared))
    }

    pub(crate) async fn validate_work_item_completion_request(
        &self,
        work_item_id: &str,
        authority: &WorkItemCompletionAuthority,
    ) -> Result<(u64, WorkItemCompletionSettlement)> {
        let agent_id = self.agent_id().await?;
        let existing = self.validate_owned_work_item(&agent_id, work_item_id)?;
        if existing.state != WorkItemState::Open {
            return Err(RuntimeError::new(
                RuntimeErrorDomain::Conflict,
                "work_item_completion_in_progress",
                format!("work item {work_item_id} is not open"),
            )
            .with_safe_context("work_item_id", work_item_id)
            .into());
        }
        let read = self
            .prepare_work_command_read(&existing, WorkCommandReadMode::Completion)
            .await?;
        let settlement = self.work_item_completion_settlement(&existing, authority, &read)?;
        let WorkItemCompletionAuthority::AgentExecution { binding, .. } = authority else {
            return Ok((existing.revision, settlement));
        };
        let mut brief = BriefRecord::new(
            agent_id,
            BriefKind::Result,
            "completion report request validation",
            None,
            None,
        );
        brief.work_item_id = Some(existing.id.clone());
        brief.workspace_id = existing.workspace_id.clone();
        brief.turn_id = Some(binding.turn_id.clone());
        brief.related_message_id = Some(binding.source_message_id.clone());
        self.plan_work_item_completion_with_brief_mode(
            work_item_id,
            Some(authority),
            &brief,
            AuditEvent::legacy(
                "work_item_completion_request_validated",
                serde_json::json!({
                    "agent_id": brief.agent_id,
                    "work_item_id": work_item_id,
                }),
            ),
            true,
            false,
        )
        .await?;
        Ok((existing.revision, settlement))
    }

    fn work_item_completion_settlement(
        &self,
        existing: &WorkItemRecord,
        authority: &WorkItemCompletionAuthority,
        read: &WorkCommandRead,
    ) -> Result<WorkItemCompletionSettlement> {
        let state = read.state.as_ref();
        let protocol_state = read.protocol.as_ref();
        let active_execution = state.status == AgentStatus::AwakeRunning
            && state.current_run_id.is_some()
            && state.current_execution_binding.is_some();
        let has_open_attempt = protocol_state
            .and_then(|protocol| protocol.open_attempt())
            .is_some();
        let target_work_item_in_flight =
            completion_target_owns_open_attempt(protocol_state, existing.id.as_str());

        let settlement = match authority {
            WorkItemCompletionAuthority::AgentExecution {
                binding: expected_binding,
                effective_work_item_id,
            } => {
                let Some(current_binding) = state.current_execution_binding.as_ref() else {
                    return Err(RuntimeError::policy(
                        "work_item_execution_binding_missing",
                        "the execution binding that authorized this completion is no longer active",
                    )
                    .with_safe_context("work_item_id", existing.id.clone())
                    .into());
                };
                if current_binding != expected_binding {
                    return Err(RuntimeError::policy(
                        "work_item_execution_binding_stale",
                        "the execution binding that authorized this completion changed before commit",
                    )
                    .with_safe_context("work_item_id", existing.id.clone())
                    .with_recovery_hint("retry completion from the current execution")
                    .into());
                }
                let authorized_work_item_id = expected_binding
                    .work_item_id
                    .as_deref()
                    .or(effective_work_item_id.as_deref());
                if authorized_work_item_id == Some(existing.id.as_str()) {
                    WorkItemCompletionSettlement::BoundExecution
                } else {
                    if target_work_item_in_flight {
                        return Err(work_item_execution_active_error(existing));
                    }
                    WorkItemCompletionSettlement::Detached
                }
            }
            WorkItemCompletionAuthority::Control => {
                if has_open_attempt {
                    return Err(work_item_execution_active_error(existing));
                }
                WorkItemCompletionSettlement::Detached
            }
        };

        let matching_continuations = read
            .active_frames()?
            .into_iter()
            .filter(|frame| frame.active_work_item_id == existing.id)
            .collect::<Vec<_>>();
        if matching_continuations.len() > 1 {
            return Err(RuntimeError::new(
                RuntimeErrorDomain::Conflict,
                "work_item_continuation_ambiguous",
                format!(
                    "work item {} has multiple active caller continuations",
                    existing.id
                ),
            )
            .with_safe_context("work_item_id", existing.id.clone())
            .with_recovery_hint("repair the continuation stack before retrying completion")
            .into());
        }
        if settlement == WorkItemCompletionSettlement::Detached
            && active_execution
            && !matching_continuations.is_empty()
        {
            return Err(RuntimeError::new(
                RuntimeErrorDomain::Conflict,
                "work_item_continuation_execution_active",
                format!(
                    "work item {} cannot resume its caller while another execution is active",
                    existing.id
                ),
            )
            .with_safe_context("work_item_id", existing.id.clone())
            .with_recovery_hint("complete the target after the current execution becomes quiescent")
            .into());
        }
        Ok(settlement)
    }

    pub(super) async fn promote_work_item_completion_report_with_metadata(
        &self,
        work_item_id: String,
        report_text: String,
        citations: Vec<crate::types::Citation>,
        source_turn_index: Option<u64>,
        source_round: Option<usize>,
        warnings: Vec<serde_json::Value>,
    ) -> Result<WorkItemCompletionReportPromotionOutcome> {
        let agent_id = self.agent_id().await?;
        let existing = self.validate_owned_work_item(&agent_id, &work_item_id)?;
        if existing.state == WorkItemState::Open {
            return Err(anyhow!(
                "cannot promote completion report for open work item {}",
                work_item_id
            ));
        }
        let report_text = report_text.trim();
        if report_text.is_empty() {
            return Ok(WorkItemCompletionReportPromotionOutcome::Unchanged(
                existing,
            ));
        }
        if existing.result_brief_id.is_some()
            || existing
                .completion_intent
                .as_ref()
                .is_some_and(|intent| intent.report_state == CompletionReportState::Bound)
        {
            return Ok(WorkItemCompletionReportPromotionOutcome::Unchanged(
                existing,
            ));
        }
        let mut brief =
            BriefRecord::new(agent_id.clone(), BriefKind::Result, report_text, None, None);
        if !citations.is_empty() {
            brief.citations = Some(citations);
        }
        brief.work_item_id = Some(existing.id.clone());
        brief.workspace_id = existing.workspace_id.clone();
        brief.turn_index = source_turn_index;
        brief.turn_id = existing
            .completion_intent
            .as_ref()
            .and_then(|intent| intent.source_turn_id.clone());
        brief.related_message_id = existing
            .completion_intent
            .as_ref()
            .and_then(|intent| intent.source_message_id.clone());
        let Some(completed) = self
            .finalize_work_item_completion_with_brief(
                &work_item_id,
                &brief,
                AuditEvent::legacy(
                    "work_item_completion_report_promoted",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "work_item_id": work_item_id,
                        "source_turn_index": source_turn_index,
                        "source_round": source_round,
                        "text_preview": crate::tool::helpers::truncate_text(report_text, 600),
                        "warnings": warnings.clone(),
                        "warning_count": warnings.len(),
                        "brief_id": brief.id.clone(),
                    }),
                ),
            )
            .await?
        else {
            let latest = self.validate_owned_work_item(&self.agent_id().await?, &work_item_id)?;
            return Ok(WorkItemCompletionReportPromotionOutcome::Unchanged(latest));
        };
        Ok(WorkItemCompletionReportPromotionOutcome::Promoted(
            WorkItemCompletionReportPromotion {
                record: completed.work_item,
                brief_id: brief.id,
                continuation_resumed: completed.continuation_resumed,
            },
        ))
    }

    pub(super) async fn finalize_work_item_completion_with_brief(
        &self,
        work_item_id: &str,
        brief: &BriefRecord,
        binding_event: AuditEvent,
    ) -> Result<Option<CompletedWorkItem>> {
        self.finalize_work_item_completion_with_brief_mode(
            work_item_id,
            None,
            brief,
            binding_event,
            false,
        )
        .await
    }

    async fn finalize_open_work_item_completion_with_brief(
        &self,
        work_item_id: &str,
        authority: &WorkItemCompletionAuthority,
        brief: &BriefRecord,
        binding_event: AuditEvent,
    ) -> Result<Option<CompletedWorkItem>> {
        self.finalize_work_item_completion_with_brief_mode(
            work_item_id,
            Some(authority),
            brief,
            binding_event,
            true,
        )
        .await
    }

    async fn finalize_work_item_completion_with_brief_mode(
        &self,
        work_item_id: &str,
        authority: Option<&WorkItemCompletionAuthority>,
        brief: &BriefRecord,
        binding_event: AuditEvent,
        require_open: bool,
    ) -> Result<Option<CompletedWorkItem>> {
        const MAX_ATTEMPTS: usize = 8;

        for attempt in 0..MAX_ATTEMPTS {
            let Some(prepared) = self
                .plan_work_item_completion_with_brief_mode(
                    work_item_id,
                    authority,
                    brief,
                    binding_event.clone(),
                    require_open,
                    false,
                )
                .await?
            else {
                return Ok(None);
            };
            let record = prepared.record.clone();
            let continuation_resumed = prepared.continuation_resumed.clone();
            #[cfg(test)]
            self.apply_completion_binding_replacement_before_commit()
                .await?;
            let execution_protocol =
                if prepared.settlement == WorkItemCompletionSettlement::Detached {
                    execution_protocol_detached_completion_transition_from_prepared(&prepared)?
                } else {
                    crate::runtime_db::transitions::ExecutionProtocolTransition::default()
                };
            let completion_command_lane =
                (prepared.settlement == WorkItemCompletionSettlement::Detached).then(|| {
                    let issuing =
                        completion_issuing_lane(authority, &prepared.expected_agent_state);
                    detached_completion_command_lane(&prepared, issuing.as_ref())
                });
            let commit = {
                let mut mutation = self.begin_mutation().await?;
                mutation
                    .commit_focus_transition(
                        crate::ids::audit_event_id(),
                        crate::runtime_db::transitions::WorkItemFocusTransitionCommand {
                            agent_id: record.agent_id.clone(),
                            work_items: vec![
                                crate::runtime_db::transitions::WorkItemMutation::Update {
                                    record: record.clone(),
                                    expected_revision: record.revision - 1,
                                },
                            ],
                            wait_conditions: prepared.wait_conditions,
                            active_continuation_expectations: None,
                            continuation_expectations: prepared.continuation_expectations,
                            continuations: prepared.continuations,
                            agent_state: crate::runtime_db::transitions::AgentStateMutation {
                                expected: Some(Box::new(prepared.expected_agent_state)),
                                record: Box::new(prepared.committed_agent_state),
                            },
                            brief_evidence: vec![prepared.brief],
                            audit_events: prepared.audit_events,
                            index_changes: prepared.index_changes,
                            notify_scheduler: true,
                            fault: self.take_transition_fault(),
                        },
                        execution_protocol,
                        true,
                        None,
                        completion_command_lane,
                    )
                    .await
            };
            match commit {
                Ok(commit) => {
                    self.apply_transition_commit(commit).await;
                    return Ok(Some(CompletedWorkItem {
                        work_item: record,
                        continuation_resumed,
                    }));
                }
                Err(error)
                    if attempt + 1 < MAX_ATTEMPTS
                        && super::versioned_domain::is_retryable_domain_conflict(
                            &error,
                            |drift| drift.work,
                        ) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("completion finalization attempts return or continue")
    }

    pub(crate) async fn commit_prepared_detached_work_item_completion(
        &self,
        prepared: PreparedWorkItemCompletion,
        issuing_lane: Option<WorkCommandLane>,
    ) -> Result<CompletedWorkItem> {
        anyhow::ensure!(
            prepared.settlement == WorkItemCompletionSettlement::Detached,
            "detached completion commit requires detached settlement"
        );
        let record = prepared.record.clone();
        let continuation_resumed = prepared.continuation_resumed.clone();
        let execution_protocol =
            execution_protocol_detached_completion_transition_from_prepared(&prepared)?;
        let tool_execution = prepared.tool_execution.clone();
        let command_lane = detached_completion_command_lane(&prepared, issuing_lane.as_ref());
        let command = crate::runtime_db::transitions::WorkItemFocusTransitionCommand {
            agent_id: record.agent_id.clone(),
            work_items: vec![crate::runtime_db::transitions::WorkItemMutation::Update {
                record: record.clone(),
                expected_revision: record.revision - 1,
            }],
            wait_conditions: prepared.wait_conditions,
            active_continuation_expectations: None,
            continuation_expectations: prepared.continuation_expectations,
            continuations: prepared.continuations,
            agent_state: crate::runtime_db::transitions::AgentStateMutation {
                expected: Some(Box::new(prepared.expected_agent_state)),
                record: Box::new(prepared.committed_agent_state),
            },
            brief_evidence: vec![prepared.brief],
            audit_events: prepared.audit_events,
            index_changes: prepared.index_changes,
            notify_scheduler: true,
            fault: self.take_transition_fault(),
        };
        let commit = if let Some(tool_execution) = tool_execution.as_ref() {
            {
                let mut mutation = self.begin_mutation().await?;
                if let Some(preparation) = &prepared.plan_preparation {
                    mutation.attach_plan_preparation(preparation.clone())?;
                }
                mutation
                    .commit_focus_transition(
                        crate::ids::audit_event_id(),
                        command,
                        execution_protocol,
                        true,
                        Some(tool_execution.clone()),
                        Some(command_lane.clone()),
                    )
                    .await
            }?
        } else {
            {
                let mut mutation = self.begin_mutation().await?;
                if let Some(preparation) = &prepared.plan_preparation {
                    mutation.attach_plan_preparation(preparation.clone())?;
                }
                mutation
                    .commit_focus_transition(
                        crate::ids::audit_event_id(),
                        command,
                        execution_protocol,
                        true,
                        None,
                        Some(command_lane.clone()),
                    )
                    .await
            }?
        };
        self.apply_transition_commit(commit).await;
        Ok(CompletedWorkItem {
            work_item: record,
            continuation_resumed,
        })
    }

    #[inline(never)]
    fn plan_work_item_completion_with_brief_mode<'a>(
        &'a self,
        work_item_id: &'a str,
        authority: Option<&'a WorkItemCompletionAuthority>,
        brief: &'a BriefRecord,
        binding_event: AuditEvent,
        require_open: bool,
        require_completion_commit_attempt: bool,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<Option<PreparedWorkItemCompletion>>> + Send + 'a,
        >,
    > {
        Box::pin(self.plan_work_item_completion_with_brief_mode_inner(
            work_item_id,
            authority,
            brief,
            binding_event,
            require_open,
            require_completion_commit_attempt,
        ))
    }

    async fn plan_work_item_completion_with_brief_mode_inner(
        &self,
        work_item_id: &str,
        authority: Option<&WorkItemCompletionAuthority>,
        brief: &BriefRecord,
        binding_event: AuditEvent,
        require_open: bool,
        require_completion_commit_attempt: bool,
    ) -> Result<Option<PreparedWorkItemCompletion>> {
        let agent_id = self.agent_id().await?;
        let existing = self.validate_owned_work_item(&agent_id, work_item_id)?;
        if existing.state == WorkItemState::Completed {
            return Ok(None);
        }
        let expected_state = if require_open {
            WorkItemState::Open
        } else {
            WorkItemState::Completing
        };
        if existing.state != expected_state {
            return Err(anyhow!(
                "cannot finalize completion report for work item {} in state {:?}; expected {:?}",
                work_item_id,
                existing.state,
                expected_state,
            ));
        }
        let read = self
            .prepare_work_command_read(&existing, WorkCommandReadMode::Completion)
            .await?;
        let now = Utc::now();
        let mut state = read.state.as_ref().clone();
        let settlement = match authority {
            Some(authority) => self.work_item_completion_settlement(&existing, authority, &read)?,
            None => {
                let intent = existing.completion_intent.as_ref().ok_or_else(|| {
                    anyhow!("completion brief binding requires a completion intent")
                })?;
                if intent.source_activation_id.is_some() {
                    WorkItemCompletionSettlement::BoundExecution
                } else {
                    WorkItemCompletionSettlement::Detached
                }
            }
        };
        let expected_execution_protocol_state = if require_completion_commit_attempt
            || settlement == WorkItemCompletionSettlement::Detached
        {
            read.protocol.clone()
        } else {
            None
        };
        let legacy_work_item_execution = expected_execution_protocol_state
            .as_ref()
            .filter(|state| !state.work_items.contains_key(&existing.id))
            .map(|_| {
                use crate::domain::execution_protocol::{
                    WaitReference, WorkItemExecutionRecord, WorkItemExecutionState,
                };

                let generation = existing.revision.max(1);
                let active_waits = read.active_waits_for(&existing.id)?;
                let state = match active_waits.as_slice() {
                    [] => WorkItemExecutionState::Runnable {
                        generation,
                        recovery_ref: None,
                    },
                    // Several active waits resolve deterministically to the
                    // latest admission; superseded waits are cancelled when
                    // the resume itself is planned.
                    _ => WorkItemExecutionState::Waiting {
                        generation,
                        wait: WaitReference {
                            wait_id: active_waits
                                .iter()
                                .max_by(|left, right| {
                                    (&left.created_at, left.id.as_str())
                                        .cmp(&(&right.created_at, right.id.as_str()))
                                })
                                .expect("active waits checked non-empty")
                                .id
                                .clone(),
                        },
                    },
                };
                Ok::<_, anyhow::Error>(WorkItemExecutionRecord {
                    source_revision: existing.revision,
                    state,
                })
            })
            .transpose()?;
        let expected_agent_state = state.clone();
        let matching_execution_binding = match authority {
            Some(WorkItemCompletionAuthority::AgentExecution {
                binding: expected_binding,
                ..
            }) => {
                let Some(current_binding) = state.current_execution_binding.as_ref() else {
                    return Err(RuntimeError::policy(
                        "work_item_execution_binding_missing",
                        "the execution binding that authorized this completion is no longer active",
                    )
                    .with_safe_context("work_item_id", work_item_id)
                    .into());
                };
                if current_binding != expected_binding {
                    return Err(RuntimeError::policy(
                            "work_item_execution_binding_stale",
                            "the execution binding that authorized this completion changed before commit",
                        )
                        .with_safe_context("work_item_id", work_item_id)
                        .with_recovery_hint(
                            "retry completion from the WorkItem's current execution",
                        )
                        .into());
                }
                if Some(expected_binding.turn_id.as_str()) != brief.turn_id.as_deref()
                    || Some(expected_binding.source_message_id.as_str())
                        != brief.related_message_id.as_deref()
                {
                    return Err(RuntimeError::policy(
                        "work_item_completion_report_binding_mismatch",
                        "the completion report does not belong to the authorizing execution",
                    )
                    .with_safe_context("work_item_id", work_item_id)
                    .into());
                }
                (settlement == WorkItemCompletionSettlement::BoundExecution)
                    .then_some(expected_binding)
            }
            Some(WorkItemCompletionAuthority::Control) | None => None,
        };
        let mut source_activation_id =
            matching_execution_binding.and_then(|binding| binding.activation_id.clone());
        if source_activation_id.is_none()
            && settlement == WorkItemCompletionSettlement::BoundExecution
            && require_completion_commit_attempt
        {
            if let Some(protocol_state) = expected_execution_protocol_state.as_ref() {
                let canonical_unbound_target = || {
                    protocol_state.work_items.get(&existing.id).map_or_else(
                        || legacy_work_item_execution.is_some(),
                        |work_item| {
                            work_item.source_revision == existing.revision
                                && !matches!(
                                    work_item.state,
                                    crate::domain::execution_protocol::WorkItemExecutionState::Terminal { .. }
                                )
                        },
                    )
                };
                let mut matching_attempts = protocol_state.attempts.values().filter(|attempt| {
                    attempt.state
                        == crate::domain::execution_protocol::ExecutionAttemptState::Open
                        && attempt.source_message_id.as_deref()
                            == brief.related_message_id.as_deref()
                        && attempt.binding.matches_agent_partition(&agent_id)
                        && match attempt.binding.work_item_id() {
                            Some(work_item_id) => {
                                work_item_id == existing.id
                                    && protocol_state
                                        .work_items
                                        .get(&existing.id)
                                        .is_some_and(|work_item| {
                                            work_item.source_revision == existing.revision
                                                && Some(work_item.generation())
                                                    == attempt.admitted_fences.work_item_generation
                                                && !matches!(
                                                    work_item.state,
                                                    crate::domain::execution_protocol::WorkItemExecutionState::Terminal { .. }
                                                )
                                        })
                            }
                            None if attempt.binding.interaction_id().is_some() => {
                                attempt.agent_id == agent_id && canonical_unbound_target()
                            }
                            None => {
                                attempt.has_agent_lifecycle_binding()
                                    && attempt.agent_id == agent_id
                                    && canonical_unbound_target()
                            }
                        }
                });
                let matching_attempt = matching_attempts
                    .next()
                    .ok_or_else(|| anyhow!("completion commit execution attempt is missing"))?;
                if matching_attempts.next().is_some() {
                    return Err(anyhow!("completion commit execution attempt is ambiguous"));
                }
                source_activation_id = Some(matching_attempt.attempt_id.clone());
            }
        }
        let mut completion_intent = if require_open {
            WorkItemCompletionIntent {
                work_item_id: existing.id.clone(),
                source_activation_id,
                source_message_id: brief.related_message_id.clone(),
                source_turn_id: brief.turn_id.clone(),
                expected_work_revision: existing.revision,
                report_requirement: CompletionReportRequirement::Required,
                report_state: CompletionReportState::Pending,
                result_brief_id: None,
                created_at: now,
                updated_at: now,
            }
        } else {
            let intent = existing
                .completion_intent
                .clone()
                .ok_or_else(|| anyhow!("completion brief binding requires a completion intent"))?;
            if intent.work_item_id != existing.id
                || intent.source_turn_id != brief.turn_id
                || intent.source_message_id != brief.related_message_id
            {
                return Err(anyhow!(
                    "completion brief identity does not match work item {} intent",
                    work_item_id
                ));
            }
            intent
        };
        completion_intent.report_state = CompletionReportState::Bound;
        completion_intent.result_brief_id = Some(brief.id.clone());
        completion_intent.updated_at = now;
        let mut record = WorkItemRecord {
            revision: existing.revision + 1,
            state: WorkItemState::Completed,
            blocked_by: None,
            parked_at: None,
            recheck_at: None,
            recheck_consumed_at: None,
            result_brief_id: Some(brief.id.clone()),
            completion_intent: Some(completion_intent),
            updated_at: now,
            ..existing
        };
        let (plan_artifact_changed, plan_preparation) =
            self.prepare_work_plan_file(&mut record, None).await?;

        let active_waits = read
            .active_waits_for(&record.id)?
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let mut wait_conditions = Vec::with_capacity(active_waits.len());
        let mut cancelled_wait_condition_ids = Vec::with_capacity(active_waits.len());
        for condition in active_waits {
            let mut cancelled = condition.clone();
            cancelled.status = WaitConditionStatus::Cancelled;
            cancelled.updated_at = now;
            cancelled.cancelled_at = Some(now);
            cancelled_wait_condition_ids.push(condition.id);
            wait_conditions.push(cancelled);
        }

        state.last_brief_at = Some(brief.created_at);
        let release_current = state.current_work_item_id.as_deref() == Some(record.id.as_str());
        let release_turn = state.current_turn_work_item_id.as_deref() == Some(record.id.as_str());
        if release_current {
            state.current_work_item_id = None;
        }
        if release_turn {
            state.current_turn_work_item_id = None;
        }
        if settlement == WorkItemCompletionSettlement::BoundExecution {
            state.current_execution_binding = None;
            state.current_run_id = None;
            if !matches!(state.status, AgentStatus::Asleep | AgentStatus::Stopped) {
                state.status = AgentStatus::AwakeIdle;
            }
        } else if (release_current || release_turn)
            && state.current_execution_binding.is_none()
            && !matches!(state.status, AgentStatus::Asleep | AgentStatus::Stopped)
        {
            state.status = AgentStatus::AwakeIdle;
        }

        let mut audit_events = vec![
            // Deterministic identity so a replayed completion transition
            // reuses the committed brief_created event and links the Brief
            // to its event sequence in the same transaction.
            brief_created_event_for(brief)?,
            binding_event.clone(),
        ];
        if plan_artifact_changed {
            if let Some(event) = self.work_item_plan_artifact_refreshed_event(&record) {
                audit_events.push(event);
            }
        }
        if release_current || release_turn {
            audit_events.push(AuditEvent::legacy(
                "work_item_focus_released",
                serde_json::json!({
                    "agent_id": agent_id,
                    "work_item_id": record.id,
                    "reason": "work_item_completed",
                    "readiness": record.readiness(),
                    "revision": record.revision,
                }),
            ));
        }

        let mut continuation_expectations = Vec::new();
        let mut continuation_records = Vec::new();
        let mut continuation_resumed = None;
        let mut continuation_resumes = BTreeMap::new();
        if let Some(frame) = read
            .active_frames()?
            .into_iter()
            .find(|frame| frame.active_work_item_id == record.id)
            .cloned()
        {
            continuation_expectations.push(frame.clone());
            let suspended = read.work.work_item(&frame.suspended_work_item_id)?.cloned();
            match suspended {
                Some(suspended)
                    if suspended.agent_id == agent_id && suspended.state == WorkItemState::Open =>
                {
                    let (superseded_cancellations, superseded_audit) = self
                        .plan_superseded_wait_cancellations(
                            &agent_id,
                            &frame.suspended_work_item_id,
                            &wait_conditions,
                            &read,
                        )?;
                    wait_conditions.extend(superseded_cancellations);
                    if let Some(superseded_audit) = superseded_audit {
                        audit_events.push(superseded_audit);
                    }
                    continuation_resumes.insert(
                        frame.id.clone(),
                        read.continuation_resume_source(
                            &frame.suspended_work_item_id,
                            None,
                            &wait_conditions,
                        )?,
                    );
                    let resumed = frame.resume("active_work_item_completed");
                    let summary = continuation_summary(&resumed, "active_work_item_completed");
                    state.current_work_item_id = Some(suspended.id.clone());
                    state.current_turn_work_item_id = Some(suspended.id.clone());
                    audit_events.push(AuditEvent::legacy(
                        "work_item_continuation_resumed",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "continuation": summary,
                            "completed_work_item_id": record.id,
                            "resumed_work_item_id": suspended.id,
                        }),
                    ));
                    audit_events.push(AuditEvent::legacy(
                        "work_item_continuation_scheduler_evidence",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "reason": "continuation_resumed",
                            "work_item_id": suspended.id,
                            "completed_work_item_id": record.id,
                            "continuation_frame_id": summary.frame_id,
                        }),
                    ));
                    continuation_resumed = Some(summary);
                    continuation_records.push(resumed);
                }
                suspended => {
                    let reason = if suspended.is_some() {
                        "suspended_work_item_not_open"
                    } else {
                        "suspended_work_item_missing"
                    };
                    let cancelled = frame.cancel(reason);
                    audit_events.push(AuditEvent::legacy(
                        "work_item_continuation_cancelled",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "continuation": continuation_summary(&cancelled, reason),
                            "suspended_work_item_state": suspended.map(|record| record.state),
                        }),
                    ));
                    continuation_records.push(cancelled);
                }
            }
        }
        if !cancelled_wait_condition_ids.is_empty() {
            audit_events.push(AuditEvent::legacy(
                "wait_conditions_cancelled",
                serde_json::json!({
                    "agent_id": agent_id,
                    "work_item_id": record.id,
                    "reason": "work_item_completed",
                    "wait_condition_ids": cancelled_wait_condition_ids,
                }),
            ));
        }
        audit_events.push(self.work_item_written_event(
            "completed",
            &record,
            serde_json::json!({
                "continuation_resumed": continuation_resumed,
                "completion_intent": record.completion_intent,
                "brief_id": brief.id,
            }),
        ));

        let index_changes = self.inner.storage.index_changes_for_work_item(&record)?;
        Ok(Some(PreparedWorkItemCompletion {
            settlement,
            record,
            brief: brief.clone(),
            expected_execution_protocol_state,
            legacy_work_item_execution,
            expected_agent_state,
            committed_agent_state: state,
            wait_conditions,
            continuation_expectations,
            continuations: continuation_records,
            continuation_resumed,
            continuation_resumes,
            audit_events,
            index_changes,
            tool_execution: None,
            transcript_entries: Vec::new(),
            plan_preparation: Some(plan_preparation),
        }))
    }

    pub async fn record_work_item_completion_warning(
        &self,
        work_item_id: String,
        kind: &str,
        message: &str,
        source_turn_index: Option<u64>,
        source_round: Option<usize>,
    ) -> Result<()> {
        let agent_id = self.agent_id().await?;
        self.append_original_audit_event(AuditEvent::legacy(
            "work_item_completion_warning",
            serde_json::json!({
                "agent_id": agent_id,
                "work_item_id": work_item_id,
                "kind": kind,
                "message": message,
                "source_turn_index": source_turn_index,
                "source_round": source_round,
            }),
        ))
        .await?;
        Ok(())
    }

    pub(super) fn validate_owned_work_item(
        &self,
        agent_id: &str,
        work_item_id: &str,
    ) -> Result<WorkItemRecord> {
        let record = self
            .inner
            .runtime_db
            .work_items()
            .latest(work_item_id)?
            .ok_or_else(|| {
                RuntimeError::not_found(
                    "work_item_not_found",
                    format!("unknown work item {work_item_id}"),
                )
                .with_safe_context("work_item_id", work_item_id)
            })?;
        if record.agent_id != agent_id {
            return Err(RuntimeError::policy(
                "work_item_access_denied",
                format!("work item {work_item_id} belongs to another agent"),
            )
            .with_safe_context("work_item_id", work_item_id)
            .with_safe_context("agent_id", agent_id)
            .into());
        }
        Ok(record)
    }
}

fn task_not_found_error(task_id: &str) -> RuntimeError {
    RuntimeError::not_found("task_not_found", format!("task {task_id} not found"))
        .with_safe_context("task_id", task_id)
}

/// Completion ownership follows the target WorkItem, not the agent lane.
///
/// Only an open attempt that the target WorkItem itself owns makes the target
/// in flight. An attempt owned by another WorkItem (including the finishing
/// turn of a restart after `WaitFor(operator_input)`) leaves the target
/// detached, so the active execution can still complete it.
pub(super) fn completion_target_owns_open_attempt(
    protocol_state: Option<&crate::domain::execution_protocol::ExecutionProtocolState>,
    work_item_id: &str,
) -> bool {
    let Some(protocol) = protocol_state else {
        return false;
    };
    let mut open_attempts = protocol.attempts.values().filter(|attempt| {
        attempt.state == crate::domain::execution_protocol::ExecutionAttemptState::Open
    });
    let Some(open_attempt) = open_attempts.next() else {
        return false;
    };
    debug_assert!(
        open_attempts.next().is_none(),
        "execution protocol should hold at most one open attempt"
    );
    open_attempt.turn_owner().work_item_id() == Some(work_item_id)
}

/// A detached completion issued from a live turn belongs to that turn, so its
/// write must satisfy the turn lane instead of requiring an idle agent lane.
/// The same command from an idle agent (control plane) still requires an idle
/// lane, so a busy lane continues to reject cross-WorkItem writes.
fn detached_completion_command_lane(
    prepared: &PreparedWorkItemCompletion,
    issuing: Option<&WorkCommandLane>,
) -> WorkCommandLane {
    if let Some(lane) = issuing {
        return lane.clone();
    }
    // Fallback for callers that cannot name their issuing turn: derive it from
    // the prepared State snapshot. The attempt payload hints are not
    // authoritative, so only a live turn that still owns the binding counts.
    live_turn_command_lane(&prepared.expected_agent_state).unwrap_or(WorkCommandLane::Idle)
}

/// The lane of the live turn that owns `state`, if that turn is still running.
///
/// A live turn exists while the State still points `current_turn_id` at its own
/// execution binding and still holds that turn's run. Terminal settlement
/// clears the run while the ended turn's identity stays named for the next
/// dispatch's prior closure, so a State that merely names a turn does not make
/// that turn live: commands issued after its settlement fall back to the
/// `Idle` lane instead of borrowing the ended turn.
fn live_turn_command_lane(state: &crate::types::AgentState) -> Option<WorkCommandLane> {
    let binding = state.current_execution_binding.as_ref()?;
    (state.current_turn_id.as_deref() == Some(binding.turn_id.as_str())
        && state.current_run_id.is_some())
    .then(|| WorkCommandLane::for_binding(binding))
}

/// Lane of the completion issuer: its live turn for agent execution, and a
/// fixed `Idle` lane for authenticated control-plane completions so they never
/// borrow a running turn.
fn completion_issuing_lane(
    authority: Option<&crate::runtime::WorkItemCompletionAuthority>,
    state: &crate::types::AgentState,
) -> Option<WorkCommandLane> {
    match authority {
        Some(crate::runtime::WorkItemCompletionAuthority::Control) => Some(WorkCommandLane::Idle),
        _ => live_turn_command_lane(state),
    }
}

fn work_item_execution_active_error(record: &WorkItemRecord) -> anyhow::Error {
    RuntimeError::new(
        RuntimeErrorDomain::Conflict,
        "work_item_execution_active",
        format!(
            "work item {} cannot be completed outside the active execution while the agent lane is busy",
            record.id
        ),
    )
    .with_safe_context("work_item_id", record.id.clone())
    .with_recovery_hint(
        "let the active execution complete the WorkItem, or stop that execution before retrying",
    )
    .into()
}

fn continuation_summary(
    frame: &WorkItemContinuationFrame,
    reason: impl Into<String>,
) -> WorkItemContinuationSummary {
    WorkItemContinuationSummary {
        frame_id: frame.id.clone(),
        suspended_work_item_id: frame.suspended_work_item_id.clone(),
        active_work_item_id: frame.active_work_item_id.clone(),
        return_policy: frame.return_policy,
        reason: reason.into(),
    }
}

fn task_status_name(state: &TaskStatus) -> &'static str {
    match state {
        TaskStatus::Queued => "queued",
        TaskStatus::Running => "running",
        TaskStatus::Cancelling => "cancelling",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
        TaskStatus::Interrupted => "interrupted",
    }
}

pub(super) fn append_task_owned_worktree_cleanup_note(
    text: &mut String,
    cleanup: &worktree::TaskOwnedWorktreeCleanup,
    worktree_path: &PathBuf,
) {
    match cleanup.status {
        worktree::TaskOwnedWorktreeCleanupStatus::Cleaned => {
            text.push_str("\nWorktree cleanup: auto-removed clean task-owned artifact.");
        }
        worktree::TaskOwnedWorktreeCleanupStatus::AlreadyRemoved => {
            text.push_str("\nWorktree cleanup: already removed.");
        }
        worktree::TaskOwnedWorktreeCleanupStatus::Retained => {
            if cleanup.changed_files.is_empty() {
                text.push_str(
                    "\nWorktree retained for review: cleanup skipped after artifact metadata mismatch.",
                );
            } else {
                text.push_str(&format!(
                    "\nWorktree retained for review: {} changes detected. Use 'git worktree remove {}' when done.",
                    cleanup.changed_files.len(),
                    worktree_path.display()
                ));
            }
        }
        worktree::TaskOwnedWorktreeCleanupStatus::Failed => {
            text.push_str("\nWorktree cleanup: failed; artifact retained for manual inspection.");
        }
    }
}

pub(super) fn task_from_message(message: &MessageEnvelope, agent_id: &str) -> Result<TaskRecord> {
    let metadata = message.metadata.as_ref();
    let task_id = metadata
        .and_then(|value| value.get("task_id"))
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("task message missing metadata.task_id"))?
        .to_string();
    let task_kind = metadata
        .and_then(|value| value.get("task_kind"))
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("task message missing metadata.task_kind"))
        .and_then(|kind| {
            serde_json::from_value::<TaskKind>(serde_json::Value::String(kind.to_string()))
                .with_context(|| format!("unknown task kind {kind:?}"))
        })?;
    let task_status = metadata
        .and_then(|value| value.get("task_status"))
        .and_then(|value| value.as_str());
    let status = match task_status.unwrap_or(match message.kind {
        MessageKind::TaskStatus => "running",
        MessageKind::TaskResult => "completed",
        _ => "queued",
    }) {
        "running" => TaskStatus::Running,
        "cancelling" => TaskStatus::Cancelling,
        "completed" => TaskStatus::Completed,
        "failed" => TaskStatus::Failed,
        "cancelled" => TaskStatus::Cancelled,
        "interrupted" => TaskStatus::Interrupted,
        _ => TaskStatus::Queued,
    };
    let summary = metadata
        .and_then(|value| value.get("task_summary"))
        .and_then(|value| value.as_str())
        .map(ToString::to_string)
        .or_else(|| Some(message_text(&message.body)));

    let mut detail = metadata.and_then(|value| value.get("task_detail")).cloned();
    if let Some(result_turn_id) = message.turn_id.as_ref() {
        let detail = detail.get_or_insert_with(|| serde_json::json!({}));
        if let Some(detail) = detail.as_object_mut() {
            detail.insert(
                RESULT_EXECUTION_TURN_ID_DETAIL.into(),
                serde_json::json!(result_turn_id),
            );
        }
    }
    if message.correlation_id.is_some() || message.causation_id.is_some() {
        let detail = detail.get_or_insert_with(|| serde_json::json!({}));
        if let Some(detail) = detail.as_object_mut() {
            if let Some(correlation_id) = message.correlation_id.as_ref() {
                detail
                    .entry("correlation_id")
                    .or_insert_with(|| serde_json::json!(correlation_id));
            }
            if let Some(causation_id) = message.causation_id.as_ref() {
                detail
                    .entry("causation_id")
                    .or_insert_with(|| serde_json::json!(causation_id));
            }
        }
    }

    Ok(TaskRecord {
        id: task_id,
        agent_id: agent_id.to_string(),
        kind: task_kind,
        status,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: Some(message.id.clone()),
        work_item_id: metadata
            .and_then(|value| value.get("work_item_id"))
            .and_then(|value| value.as_str())
            .map(ToString::to_string)
            .or_else(|| message.work_item_id.clone()),
        summary,
        detail,
        recovery: metadata
            .and_then(|value| value.get("task_recovery"))
            .filter(|value| !value.is_null())
            .cloned()
            .map(serde_json::from_value)
            .transpose()?,
    })
}

fn detail_string(detail: &Option<serde_json::Value>, key: &str) -> Option<String> {
    detail
        .as_ref()
        .and_then(|value| value.get(key))
        .and_then(|value| value.as_str())
        .map(ToString::to_string)
}

fn effective_task_output_status(
    task_status: &TaskStatus,
    latest_message: Option<&TaskMessageSnapshot>,
) -> TaskStatus {
    if is_terminal_task_status(task_status) || matches!(task_status, TaskStatus::Cancelling) {
        return task_status.clone();
    }

    match latest_message {
        Some(message) => message.state.clone(),
        None => task_status.clone(),
    }
}

fn task_output_ready(task: &TaskRecord, state: &TaskStatus) -> bool {
    if matches!(
        state,
        TaskStatus::Queued | TaskStatus::Running | TaskStatus::Cancelling
    ) {
        return false;
    }

    if task.kind != TaskKind::CommandTask {
        return true;
    }

    if task
        .detail
        .as_ref()
        .and_then(|detail| detail.get("terminal_snapshot_ready"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        return true;
    }

    if is_terminal_task_status(&task.status)
        && task
            .detail
            .as_ref()
            .and_then(|detail| detail.get("output_path"))
            .and_then(|value| value.as_str())
            .is_some()
    {
        return true;
    }

    task.detail.as_ref().is_some_and(|detail| {
        detail
            .get("exit_status")
            .is_some_and(|value| !value.is_null())
            || detail
                .get("error")
                .and_then(|value| value.as_str())
                .is_some()
            || detail_string(&task.detail, "output_summary").is_some()
            || detail_string(&task.detail, "initial_output").is_some()
    })
}

fn task_failure_artifact(
    task: &TaskRecord,
    state: &TaskStatus,
    output: &str,
    output_path: Option<&str>,
    exit_status: Option<i32>,
) -> Option<FailureArtifact> {
    if !matches!(
        state,
        TaskStatus::Failed | TaskStatus::Cancelled | TaskStatus::Interrupted
    ) {
        return None;
    }

    let mut metadata = BTreeMap::new();
    if let Some(cmd) = detail_string(&task.detail, "cmd") {
        metadata.insert("command".into(), cmd);
    }
    if let Some(path) = output_path {
        metadata.insert("output_path".into(), path.to_string());
    } else if task.kind != TaskKind::CommandTask {
        if let Some(path) = detail_string(&task.detail, "output_path") {
            metadata.insert("output_path".into(), path);
        }
    }
    let has_error = detail_string(&task.detail, "error").is_some();
    let source_chain = detail_string(&task.detail, "error")
        .map(|error| sanitize_runtime_error_text(&error))
        .filter(|error| !error.is_empty())
        .into_iter()
        .collect();
    if has_error {
        metadata.insert("error_present".into(), "true".into());
    }
    if let Some(task_status) = detail_string(&task.detail, "task_status") {
        metadata.insert("task_status".into(), task_status);
    }

    let (kind, summary, exit_status) = if task.kind == TaskKind::CommandTask {
        let kind = if let Some(code) = exit_status {
            if code != 0 {
                "command_task_exit_nonzero"
            } else if matches!(state, TaskStatus::Interrupted) {
                "command_task_interrupted"
            } else {
                "command_task_failed"
            }
        } else if matches!(state, TaskStatus::Interrupted) {
            "command_task_interrupted"
        } else if has_error {
            "command_task_error"
        } else if output.is_empty() {
            "command_task_failed"
        } else {
            "command_task_output"
        };

        let summary = if matches!(state, TaskStatus::Interrupted) {
            "command task interrupted by runtime restart".to_string()
        } else if let Some(code) = exit_status {
            format!("command task exited with status {code}")
        } else if has_error && metadata.contains_key("output_path") {
            "command task failed; inspect output_path for details".to_string()
        } else if has_error {
            "command task failed before producing output".to_string()
        } else if !output.is_empty() && metadata.contains_key("output_path") {
            "command task failed; inspect output_path for details".to_string()
        } else if !output.is_empty() {
            "command task failed and produced output".to_string()
        } else {
            task.summary
                .as_deref()
                .map(ToString::to_string)
                .unwrap_or_else(|| task.kind.as_str().to_string())
        };

        (kind, summary, exit_status)
    } else {
        let kind = match state {
            TaskStatus::Cancelled => "task_cancelled",
            TaskStatus::Interrupted => "task_interrupted",
            _ => "task_failed",
        };
        let summary = task
            .summary
            .as_deref()
            .map(ToString::to_string)
            .unwrap_or_else(|| task.kind.as_str().to_string());
        (kind, summary, None)
    };

    Some(FailureArtifact {
        category: FailureArtifactCategory::Task,
        kind: kind.to_string(),
        summary,
        domain: Some(RuntimeErrorDomain::Task),
        retryable: Some(false),
        recovery_hint: None,
        provider: None,
        model_ref: None,
        status: None,
        task_id: Some(task.id.clone()),
        exit_status,
        source_chain,
        context: Box::new(RuntimeErrorContext {
            message_id: task.parent_message_id.clone(),
            turn_id: detail_string(&task.detail, RESULT_EXECUTION_TURN_ID_DETAIL)
                .or_else(|| detail_string(&task.detail, PARENT_TURN_ID_DETAIL)),
            work_item_id: task.work_item_id.clone(),
            task_id: Some(task.id.clone()),
            correlation_id: detail_string(&task.detail, "correlation_id"),
            causation_id: detail_string(&task.detail, "causation_id"),
            ..RuntimeErrorContext::default()
        }),
        metadata,
    })
}

fn task_output_artifacts(output_path: Option<&str>) -> (Vec<ToolArtifactRef>, Option<usize>) {
    let Some(path) = output_path else {
        return (Vec::new(), None);
    };
    (
        vec![ToolArtifactRef {
            path: path.to_string(),
        }],
        Some(0),
    )
}

fn is_terminal_task_status(state: &TaskStatus) -> bool {
    matches!(
        state,
        TaskStatus::Completed
            | TaskStatus::Failed
            | TaskStatus::Cancelled
            | TaskStatus::Interrupted
    )
}

fn render_task_message_body(body: &MessageBody) -> String {
    match body {
        MessageBody::Text { text } => text.clone(),
        MessageBody::Json { value } => {
            serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
        }
        MessageBody::Brief { text, .. } => text.clone(),
    }
}

fn task_status_from_message(message: &MessageEnvelope, metadata: &serde_json::Value) -> TaskStatus {
    super::resident_task::task_output_status_from_message(message, metadata)
}

/// Builds the `not in the model catalog` recovery hint from a discovery status.
///
/// Only discovery-capable providers with an unusable cache get an actionable
/// hint; a fresh catalog or an unsupported provider keeps the generic advice.
fn model_catalog_rejection_hint_for(
    provider: &ProviderId,
    status: &ModelDiscoveryCacheStatus,
) -> Option<String> {
    if !status.supports_auto_refresh {
        return None;
    }
    let reason = match status.state {
        ModelDiscoveryCacheState::Missing => "has no model discovery cache yet",
        ModelDiscoveryCacheState::Stale => "has a stale model discovery cache",
        ModelDiscoveryCacheState::Unauthenticated => "is not authenticated for model discovery",
        ModelDiscoveryCacheState::Fresh | ModelDiscoveryCacheState::Unsupported => return None,
    };
    let provider = provider.as_str();
    Some(format!(
        "provider {provider} {reason}; run `holon config models refresh --provider {provider}` to discover the gateway's models, or register this model under models.catalog"
    ))
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod control_task_result_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod model_catalog_rejection_hint_tests;
