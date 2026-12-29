//! Restricted runtime business-transition unit of work.

pub(super) const STARTUP_RUNTIME_RECOVERY_OPERATION: &str = "startup_runtime_recovery";

mod audit_event_ack;
pub(crate) use audit_event_ack::AuditEventAck;

// Phase 2 keeps this additive persistence seam dormant until production shadow
// wiring begins; repository tests exercise it without granting scheduler authority.
#[cfg(holon_lib_test_shard = "e")]
#[cfg(test)]
mod execution_protocol_fixture_repository;
pub(crate) mod execution_protocol_repository;
mod live_input_attachment;
#[cfg(any(holon_lib_test_shard = "e", holon_lib_test_shard = "core-a"))]
#[cfg(test)]
mod provider_queue_tests;
mod provider_result_handoff;
mod supervised_invocation;
mod wait_task_result;
pub(crate) use execution_protocol_repository::{authority_fences_tx, persist_state_tx};
pub(crate) use live_input_attachment::{LiveInputAttachmentCommand, LiveInputRecoveryCommand};
pub(crate) use provider_result_handoff::ProviderResultHandoffCommand;
mod prepared_input;
#[cfg(test)]
pub(crate) use live_input_attachment::with_live_input_oracle;
#[cfg(test)]
pub(crate) use prepared_input::with_full_task_oracle;
#[path = "transitions/prepared_task_result.rs"]
mod prepared_task_result;
pub(crate) use crate::runtime_db::provider_admission::StoppedProviderPauseAck;
pub(super) use prepared_input::predicted_trigger_wait_tx;
pub(crate) use prepared_input::worktree_receipt_exists_tx as task_stop_worktree_receipt_exists_tx;
pub(in crate::runtime_db) use prepared_input::ExistingOriginalChildBindingWriteProof;
pub(in crate::runtime_db) use prepared_input::ExistingOriginalChildRunningWriteProof;
pub(super) enum OriginalChildTaskWriteProof<'proof, 'body, 'tx, 'conn> {
    Binding(&'proof ExistingOriginalChildBindingWriteProof<'body, 'tx, 'conn>),
    Running(&'proof ExistingOriginalChildRunningWriteProof<'body, 'tx, 'conn>),
}
impl OriginalChildTaskWriteProof<'_, '_, '_, '_> {
    fn validate_transaction(&self, tx: &Transaction<'_>) -> Result<()> {
        match self {
            Self::Binding(proof) => proof.validate_transaction(tx),
            Self::Running(proof) => proof.validate_transaction(tx),
        }
    }
}
pub use prepared_input::WorkCommandLane;
pub(crate) use prepared_input::{
    ExternalTriggerMutationOutcome, InactiveQueueExecutionBinding, InputMutationExecution,
    OriginalChildStatusSelection, OriginalTaskCleanupView, PreparedExternalTriggerTransition,
    PreparedInputTransition, PreparedQueueTransition, PreparedSupervisedInvocationAdmission,
    PreparedTaskBaselines, PreparedTaskTransition, PreparedTimerTransition,
    TerminalSettlementFence, TimerMutationOutcome,
    BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE,
};
pub(crate) use prepared_task_result::{PreparedTaskResultTransition, TaskResultOperation};

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use holon_storage::write_callback_phases::{WriteCallbackPhase, WriteCallbackPhases};
use rusqlite::{params, OptionalExtension, Transaction};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
use crate::runtime_db::repositories::upsert_wait_condition_tx;

use crate::{
    runtime::resident_input_evidence::{CommittedInputEvidenceDelta, InputEvidenceScope},
    runtime_db::{
        agent_message_delivery::{
            advance_delivery_state_for_message_tx, bind_delivery_execution_for_message_tx,
            delivery_by_message_id_tx, persist_completed_admission_tx, persist_queued_admission_tx,
            prepare_delivery_admission_tx, AgentMessageDeliveryAdmissionDecision,
        },
        evidence::{
            append_audit_event_tx, append_message_tx, append_transcript_entry_tx,
            insert_brief_evidence_tx, insert_runtime_index_changes_tx, insert_tool_evidence_tx,
            link_transition_brief_created_events_tx, upsert_agent_state_tx,
        },
        repositories::{
            compare_and_set_queue_entry_tx, ensure_agent_deletion_tx, insert_new_work_item_tx,
            queue_entry_transition, task_transition, try_claim_queued_message_tx,
            try_interject_queued_message_tx, update_expected_work_item_tx, upsert_queue_entry_tx,
            upsert_task_tx, upsert_turn_record_tx, upsert_wait_condition_with_writes_tx,
            upsert_work_item_continuation_tx, wait_condition_transition, AgentDeletionRequest,
            WaitConditionWrites,
        },
        RuntimeDb, RuntimeIndexChange, RuntimeStateTransitionConflict,
    },
    runtime_error::RuntimeError,
    types::{
        AgentMessageDeliveryReceipt, AgentMessageDeliveryRecord, AgentMessageDeliveryState,
        AgentState, AuditEvent, BriefRecord, MessageEnvelope, QueueEntryRecord, QueueEntryStatus,
        TaskRecord, ToolExecutionRecord, TranscriptEntry, TurnNoBriefReason, TurnRecord,
        TurnTerminalKind, TurnTerminalSummary, WaitConditionRecord, WaitConditionStatus,
        WorkItemContinuationFrame, WorkItemContinuationState, WorkItemRecord,
        WorkItemSchedulingState, WorkItemState,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransitionFaultPoint {
    AfterValidation,
    AfterTerminalAgentStateWrite,
    AfterTerminalTurnRecordWrite,
    AfterCanonicalWrites,
    AfterAuditWrites,
    BeforeCommit,
    BeforeCacheUpdate,
    BeforeEventPublication,
    BeforeSchedulerNotification,
    #[cfg(test)]
    ToolResultCommitAckLost,
    #[cfg(any(test, feature = "http-test-support"))]
    BeforeCommitBusy,
    #[cfg(test)]
    TerminalBeginBusy,
    #[cfg(test)]
    TerminalInputEvidenceNotPrepared,
    #[cfg(test)]
    TerminalWitnessBusy,
    #[cfg(any(test, feature = "http-test-support"))]
    BeforeCommitIndeterminate,
    #[cfg(test)]
    BeforeCommitStateConflict,
    #[cfg(test)]
    TerminalCommitAckLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliverySynchronization {
    Required,
    IfAvailable { timer_wakes_available: bool },
}

impl TransitionFaultPoint {
    fn is_post_commit(self) -> bool {
        matches!(
            self,
            Self::BeforeCacheUpdate
                | Self::BeforeEventPublication
                | Self::BeforeSchedulerNotification
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PostCommitWarning {
    pub effect: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) enum WorkItemMutation {
    Insert {
        record: WorkItemRecord,
    },
    InsertForOperator {
        record: WorkItemRecord,
        principal_id: String,
    },
    Update {
        record: WorkItemRecord,
        expected_revision: u64,
    },
}

impl WorkItemMutation {
    fn record(&self) -> &WorkItemRecord {
        match self {
            Self::Insert { record, .. }
            | Self::InsertForOperator { record, .. }
            | Self::Update { record, .. } => record,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) enum QueueMutation {
    Consume(QueueEntryRecord),
    Upsert(QueueEntryRecord),
    SettleWithProviderRecovery {
        record: QueueEntryRecord,
        recovery: Box<MessageEnvelope>,
    },
    CompareAndSet {
        expected: QueueEntryRecord,
        record: QueueEntryRecord,
    },
    ConsumeSettledTaskResultRecovery {
        expected: QueueEntryRecord,
        record: QueueEntryRecord,
        source: Box<MessageEnvelope>,
    },
    ParkProviderDispatch {
        expected: QueueEntryRecord,
        record: QueueEntryRecord,
        pause: Box<crate::runtime_db::provider_admission::ProviderDispatchPause>,
        source: Box<MessageEnvelope>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum QueueOperation {
    Admit,
    Discard,
    Claim,
    Interject,
    Requeue,
    Settle,
    RepairDrop,
}

#[derive(Debug, Clone, Default)]
pub struct PostCommitEffects {
    pub(crate) current_read_writes: Option<super::current_read_writes::CommittedCurrentWrites>,
    pub(crate) scheduler_events: Option<super::current_query::CommittedSchedulerEventFacts>,
    pub(crate) scheduling_delta:
        Option<Box<crate::runtime::resident_scheduling::CommittedSchedulingDelta>>,
    pub(crate) scheduling_delta_requires_prepared_domain: bool,
    pub(crate) scheduling_write_keys: BTreeSet<crate::runtime::resident_scheduling::SchedulingKey>,
    pub(crate) task_delta: Option<crate::runtime::resident_task::CommittedTaskDelta>,
    /// Original cross-agent business writes, published under their reserved owners.
    pub(crate) related_task_deltas: Vec<crate::runtime::resident_task::CommittedTaskDelta>,
    /// Already observed related Status heads from one original child terminal ACK.
    /// They carry no State, Task body or missing-domain bootstrap permission.
    pub(crate) related_task_metadata_deltas: Vec<crate::runtime::resident_task::CommittedTaskDelta>,
    /// A Task delta never supplies complete missing-domain authority.
    pub(crate) task_delta_requires_prepared_domain: bool,
    /// Actual original SQL writes, independent of full domain install records.
    pub(crate) task_write_keys: BTreeSet<crate::runtime::resident_task::TaskKey>,
    /// Frozen original command/result observations, including noop dependencies.
    pub(crate) task_observation_keys: BTreeSet<crate::runtime::resident_task::TaskKey>,
    /// Final complete Work coverage from this original committing transaction.
    pub(crate) work_delta: Option<crate::runtime::resident_work::CommittedWorkDelta>,
    /// Sparse metadata/maintenance ACKs cannot bootstrap missing Work bodies.
    pub(crate) work_delta_requires_prepared_domain: bool,
    /// Finite new dependencies. Existing unrelated Input coverage remains valid;
    /// a combined request must prepare any uncovered owning/head dependency.
    pub(crate) work_input_preparation: Option<WorkInputPreparation>,
    pub(crate) input_evidence_delta: CommittedInputEvidenceDelta,
    // Actual Wait rows and Turn revision bookkeeping touched by the whole transaction.
    pub(crate) wait_condition_writes: WaitConditionWrites,
    pub(crate) agent_state: Option<AgentStateMutation>,
    pub(crate) agent_identities: Vec<crate::types::AgentIdentityRecord>,
    pub(crate) context_episodes: Vec<crate::types::ContextEpisodeRecord>,
    pub(crate) removed_context_episode_ids: Vec<String>,
    // Touched canonical facts read back inside the committing transaction,
    // including allocated sequences and event links. Empty is no delta, not
    // a claim that the corresponding resident domain is complete.
    pub(crate) messages: Vec<MessageEnvelope>,
    pub(crate) turns: Vec<TurnRecord>,
    pub(crate) tool_executions: Vec<ToolExecutionRecord>,
    pub(crate) briefs: Vec<BriefRecord>,
    pub(crate) transcript_entries: Vec<TranscriptEntry>,
    pub(crate) execution_protocol:
        Option<crate::domain::execution_protocol::ExecutionProtocolState>,
    pub(crate) queued_messages: Vec<MessageEnvelope>,
    pub(crate) removed_queue_message_ids: Vec<String>,
    /// Actual canonical Queue writes, independent of wake/removal notifications.
    pub(crate) current_queue_write_ids: Vec<String>,
    pub(crate) timers: Vec<crate::types::TimerRecord>,
    pub(crate) external_triggers: Vec<crate::types::ExternalTriggerRecord>,
    pub(crate) work_items: Vec<WorkItemRecord>,
    pub(crate) tasks: Vec<TaskRecord>,
    /// A pending result committed by a retiring runtime still needs host re-entry.
    pub(crate) task_result_wake: Option<crate::runtime_db::TaskResultSettlementRecord>,
    pub(crate) audit_events: Vec<AuditEventAck>,
    pub(crate) notify_memory_index: bool,
    pub(crate) notify_scheduler: bool,
    pub(crate) fault: Option<TransitionFaultPoint>,
}

impl PostCommitEffects {
    pub(crate) fn changes_queue(&self) -> bool {
        !self.queued_messages.is_empty()
            || !self.removed_queue_message_ids.is_empty()
            || !self.current_queue_write_ids.is_empty()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct WorkInputPreparation {
    pub scope: InputEvidenceScope,
    pub work_revision: u64,
    /// Strong owning dependencies, including original completion intent refs.
    pub owning_roots: BTreeSet<crate::runtime::resident_input_evidence::InputEvidenceKey>,
    /// Head selection is separate from owning roots. Optional edge availability
    /// must be proved for the selected head; it is never global absence.
    pub completion_heads: BTreeMap<String, crate::runtime::resident_work::WorkCompletionRef>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct AgentStateMutation {
    pub expected: Option<Box<AgentState>>,
    pub record: Box<AgentState>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct AgentPostureTransitionCommand {
    pub agent_id: String,
    pub expected_incarnation: Option<u64>,
    pub agent_state: AgentStateMutation,
    pub audit_events: Vec<AuditEvent>,
    #[serde(skip)]
    pub fault: Option<TransitionFaultPoint>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TransitionCommit {
    pub applied: bool,
    pub effects: Box<PostCommitEffects>,
    pub delivery_receipt: Option<AgentMessageDeliveryReceipt>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TransitionApplyResult {
    pub applied: bool,
    pub warnings: Vec<PostCommitWarning>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct WorkItemTransitionCommand {
    pub agent_id: String,
    pub mutation: WorkItemMutation,
    pub agent_state: Option<AgentStateMutation>,
    pub brief_evidence: Vec<BriefRecord>,
    pub audit_events: Vec<AuditEvent>,
    pub index_changes: Vec<RuntimeIndexChange>,
    pub notify_scheduler: bool,
    #[serde(skip)]
    pub fault: Option<TransitionFaultPoint>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct WaitTransitionCommand {
    pub agent_id: String,
    pub work_items: Vec<WorkItemMutation>,
    pub expected_wait_conditions: Vec<WaitConditionExpectation>,
    pub wait_conditions: Vec<WaitConditionRecord>,
    pub timer_wake: Option<TimerWakeClaim>,
    pub task_result_admission: Option<WaitTaskResultAdmission>,
    pub agent_state: Option<AgentStateMutation>,
    pub audit_events: Vec<AuditEvent>,
    pub index_changes: Vec<RuntimeIndexChange>,
    pub notify_scheduler: bool,
    #[serde(skip)]
    pub fault: Option<TransitionFaultPoint>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct WaitTaskResultAdmission {
    pub message: MessageEnvelope,
    pub expected: Option<QueueEntryRecord>,
    pub record: QueueEntryRecord,
    pub obligation: wait_task_result::WaitTaskResultObligation,
}

pub(crate) use wait_task_result::{WaitTaskResultObligation, WaitTaskResultWitness};

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct WaitConditionExpectation {
    pub id: String,
    pub agent_id: String,
    pub status: crate::types::WaitConditionStatus,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct TaskExpectation {
    pub id: String,
    pub agent_id: String,
    pub work_item_id: Option<String>,
    pub status: crate::types::TaskStatus,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub result_message_id: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct QueueWaitTransition {
    pub expected: WaitConditionExpectation,
    pub record: WaitConditionRecord,
    /// Additional agent-lifecycle waits matched by the same one-shot wake.
    /// They are resolved in the same transaction as the admission, so a
    /// resolved WorkItem wait never leaves the merged lifecycle row active
    /// (#3914).
    pub merged_wait_conditions: Vec<WaitConditionRecord>,
    pub work_item: Option<WorkItemMutation>,
    pub index_changes: Vec<RuntimeIndexChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TriggerWaitAndEnqueueOutcome {
    Triggered { wait_id: String },
    Duplicate { wait_id: String },
    DuplicateMessage,
    Stale { wait_id: String },
    NoMatch,
}

#[derive(Debug)]
pub(super) struct TriggerWaitAndEnqueueResult {
    pub message: MessageEnvelope,
    pub message_inserted: bool,
    pub queue_applied: bool,
    pub wait_applied: bool,
    pub wait_writes: WaitConditionWrites,
    /// Actual newly appended notifications from this same transaction.
    pub audit_events: Vec<AuditEvent>,
    /// Canonical no-op ACKs, kept separate from newly appended notifications.
    pub existing_audit_events: Vec<AuditEvent>,
    pub outcome: TriggerWaitAndEnqueueOutcome,
}

impl TriggerWaitAndEnqueueResult {
    fn applied(&self) -> bool {
        self.message_inserted || self.queue_applied || self.wait_applied
    }

    fn take_wait_writes(&mut self) -> WaitConditionWrites {
        std::mem::take(&mut self.wait_writes)
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct WorkItemFocusTransitionCommand {
    pub agent_id: String,
    pub work_items: Vec<WorkItemMutation>,
    pub wait_conditions: Vec<WaitConditionRecord>,
    pub active_continuation_expectations: Option<Vec<WorkItemContinuationFrame>>,
    pub continuation_expectations: Vec<WorkItemContinuationFrame>,
    pub continuations: Vec<WorkItemContinuationFrame>,
    pub agent_state: AgentStateMutation,
    pub brief_evidence: Vec<BriefRecord>,
    pub audit_events: Vec<AuditEvent>,
    pub index_changes: Vec<RuntimeIndexChange>,
    pub notify_scheduler: bool,
    #[serde(skip)]
    pub fault: Option<TransitionFaultPoint>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct QueueTransitionCommand {
    pub agent_id: String,
    pub operation: QueueOperation,
    pub mutation: QueueMutation,
    pub scheduler_claim_work_item: Option<SchedulerClaimWorkItemExpectation>,
    pub agent_state: Option<AgentStateMutation>,
    pub message_evidence: Vec<MessageEnvelope>,
    pub transcript_entries: Vec<TranscriptEntry>,
    pub turn_record: Option<TurnRecord>,
    pub audit_events: Vec<AuditEvent>,
    pub notify_scheduler: bool,
    #[serde(skip)]
    pub fault: Option<TransitionFaultPoint>,
    pub brief_evidence: Vec<BriefRecord>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) enum SchedulerClaimWorkItemExpectation {
    Snapshot(WorkItemRecord),
    Runnable(WorkItemRecord),
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct TimerWakeClaim {
    pub timer_id: String,
    pub message_id: String,
    pub fire_count: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct CompletionTransition {
    pub requires_execution_continuation: bool,
    pub work_items: Vec<WorkItemMutation>,
    pub wait_conditions: Vec<WaitConditionRecord>,
    pub continuation_expectations: Vec<WorkItemContinuationFrame>,
    pub continuations: Vec<WorkItemContinuationFrame>,
    pub tool_execution: ToolExecutionRecord,
    pub index_changes: Vec<RuntimeIndexChange>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct QueueHeadNoProgressCommand {
    pub agent_id: String,
    pub expected: QueueEntryRecord,
    pub quarantined: QueueEntryRecord,
    pub agent_state: AgentStateMutation,
    pub reason: String,
    pub scenario_class: Option<String>,
    pub max_attempts: u32,
    #[serde(skip)]
    pub fault: Option<TransitionFaultPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QueueHeadNoProgressOutcome {
    BoundedDefer { attempt: u32, max_attempts: u32 },
    Quarantined { attempt: u32, max_attempts: u32 },
}

#[derive(Debug, Clone)]
pub(crate) struct QueueHeadNoProgressCommit {
    pub outcome: QueueHeadNoProgressOutcome,
    pub commit: TransitionCommit,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct TurnTerminalTransitionCommand {
    pub agent_id: String,
    pub agent_state: AgentStateMutation,
    pub turn_record: TurnRecord,
    pub terminal_tool_executions: Vec<ToolExecutionRecord>,
    pub audit_events: Vec<AuditEvent>,
    #[serde(skip)]
    pub fault: Option<TransitionFaultPoint>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub(crate) struct ExecutionProtocolTransition {
    pub bootstrap: Option<crate::domain::execution_protocol::ExecutionProtocolState>,
    pub commands: Vec<crate::domain::execution_protocol::ExecutionProtocolCommand>,
}

pub(crate) use holon_storage::execution::ExecutionAuthorityFences;

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct TaskTransitionCommand {
    pub agent_id: String,
    pub expected_owner_incarnation: u64,
    pub task: TaskRecord,
    pub agent_deletion: Option<AgentDeletionRequest>,
    pub task_result_settlement:
        Option<crate::runtime_db::task_result_settlement::TaskResultSettlementRecord>,
    pub queue_entry: Option<QueueEntryRecord>,
    pub work_items: Vec<WorkItemMutation>,
    pub expected_wait_conditions: Vec<WaitConditionExpectation>,
    pub wait_conditions: Vec<WaitConditionRecord>,
    pub agent_state: Option<AgentStateMutation>,
    pub message_evidence: Vec<MessageEnvelope>,
    pub audit_events: Vec<AuditEvent>,
    pub index_changes: Vec<RuntimeIndexChange>,
    pub notify_scheduler: bool,
    pub commit_on_idempotent: bool,
    #[serde(skip)]
    pub fault: Option<TransitionFaultPoint>,
}

pub(crate) struct RuntimeTransitionRepository<'a> {
    db: &'a RuntimeDb,
    input_scope: Option<InputEvidenceScope>,
    cleanup_input: Option<&'a super::input_evidence_snapshot::ExistingAdmissionInputProof>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum StartupRecoveryInvariantViolationKind {
    WorkItemSourceRevisionDrift,
    DanglingNonTerminalTurn,
    DanglingOpenExecutionAttempt,
    DanglingDequeuedQueueClaim,
    InterruptedAttemptTerminalTurnMismatch,
}

impl StartupRecoveryInvariantViolationKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::WorkItemSourceRevisionDrift => "work_item_source_revision_drift",
            Self::DanglingNonTerminalTurn => "dangling_non_terminal_turn",
            Self::DanglingOpenExecutionAttempt => "dangling_open_execution_attempt",
            Self::DanglingDequeuedQueueClaim => "dangling_dequeued_queue_claim",
            Self::InterruptedAttemptTerminalTurnMismatch => {
                "interrupted_attempt_terminal_turn_mismatch"
            }
        }
    }

    pub(crate) const fn operator_action(self) -> &'static str {
        match self {
            Self::WorkItemSourceRevisionDrift => "inspect_scheduler_repair_and_run_offline_repair",
            Self::DanglingNonTerminalTurn
            | Self::DanglingOpenExecutionAttempt
            | Self::DanglingDequeuedQueueClaim
            | Self::InterruptedAttemptTerminalTurnMismatch => {
                "inspect_startup_recovery_diagnostics"
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct StartupRecoveryInvariantViolation {
    pub agent_id: String,
    pub kind: StartupRecoveryInvariantViolationKind,
    pub entity_id: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StartupRuntimeRecoveryReport {
    pub resolved_wait_recovery: Vec<serde_json::Value>,
    pub recovered_queue_agent_ids: Vec<String>,
    pub recovered_execution_agent_ids: Vec<String>,
    pub queue_entries_changed: usize,
    pub interrupted_turns: usize,
    pub operator_aborted_turns: usize,
    pub superseded_turns: usize,
    pub orphaned_claim_turns: usize,
    pub daemon_restart_turns: usize,
    pub interrupted_execution_attempts: usize,
    pub interrupted_attempts_finalized: usize,
    pub historical_admissions_settled: usize,
    pub work_item_source_revisions_reconciled: usize,
    pub invariant_violations: Vec<StartupRecoveryInvariantViolation>,
}

#[derive(Debug, Clone)]
pub(crate) enum StartupInputRecoveryScope {
    Current(InputEvidenceScope),
    Retired {
        agent_id: String,
        identity_incarnation: u64,
        status: crate::types::AgentRegistryStatus,
    },
}
impl StartupInputRecoveryScope {
    pub(crate) fn agent_id(&self) -> &str {
        match self {
            Self::Current(scope) => &scope.agent_id,
            Self::Retired { agent_id, .. } => agent_id,
        }
    }
}

#[derive(Debug)]
pub(crate) struct StartupInputRecoveryCommit {
    pub report: StartupRuntimeRecoveryReport,
    pub input_deltas: Vec<(InputEvidenceScope, CommittedInputEvidenceDelta)>,
    pub(super) _current_writes: Vec<super::current_read_writes::CommittedCurrentWrites>,
}

mod provider_recovery_budget;
mod queue;
mod startup_recovery;
mod task;
mod transition_commit;
mod turn_lifecycle;
mod wait;
mod work_item;

pub(super) use queue::queue_mutation_record;
use queue::validate_queue_operation;
pub(super) use transition_commit::{active_input_scope_tx, agent_state_tx, inject_fault};
use transition_commit::{
    committed_input_payload_tx, finish_transition_tx, finish_transition_with_writer_tx,
};
use wait::{
    agent_message_reply_trigger_tx, trigger_wait_conditions_tx, wait_generation_matches_tx,
};
pub(super) use wait::{
    trigger_wait_and_enqueue_at_tx, trigger_wait_and_enqueue_scoped_at_tx,
    trigger_wait_and_enqueue_scoped_tx, trigger_wait_and_enqueue_tx,
    validate_wait_condition_expectation_tx, validate_wait_condition_tx, wait_trigger_audit_id,
    WAIT_STALE_AUDIT_PREFIX, WAIT_TRIGGERED_AUDIT_PREFIX,
};
use work_item::{
    apply_agent_state_mutation_tx, validate_agent_state_mutation_tx,
    validate_completion_transition_tx, validate_work_item_continuation_tx,
};
pub(super) use work_item::{apply_work_item_mutation_tx, validate_work_item_mutation_tx};

#[cfg(any(holon_lib_test_shard = "e", holon_lib_test_shard = "core-a"))]
#[cfg(test)]
mod tests;

#[cfg(holon_lib_test_shard = "e")]
#[cfg(test)]
#[path = "transition_wait_footprint_tests.rs"]
mod wait_footprint_tests;
