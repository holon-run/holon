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
#[cfg(holon_lib_test_shard = "e")]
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
#[cfg(holon_lib_test_shard = "e")]
#[cfg(test)]
mod wait_body_budget_tests;
#[cfg(holon_lib_test_shard = "e")]
#[cfg(test)]
mod wait_pool_budget_tests;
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
    ExternalTriggerMutationOutcome, InputMutationExecution, OriginalChildStatusSelection,
    OriginalTaskCleanupView, PreparedExternalTriggerTransition, PreparedInputTransition,
    PreparedQueueTransition, PreparedSupervisedInvocationAdmission, PreparedTaskBaselines,
    PreparedTaskTransition, PreparedTimerTransition, TimerMutationOutcome,
};
pub(in crate::runtime_db) use prepared_task_result::receipt_budget_with_material_tx as task_status_receipt_budget_with_material_tx;
pub(crate) use prepared_task_result::{
    receipt_budget_tx as task_result_receipt_budget_tx, PreparedTaskResultTransition,
    TaskResultOperation,
};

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
    #[cfg(test)]
    BeforeCommitBusy,
    #[cfg(test)]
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
    pub(crate) scheduling_material_budget_views:
        Vec<std::sync::Arc<crate::runtime::input_evidence_budget::BudgetViewGuard>>,
    pub(crate) task_material_budget_views:
        Vec<std::sync::Arc<crate::runtime::input_evidence_budget::BudgetViewGuard>>,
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

fn admit_wait_task_result_tx(
    tx: &Transaction<'_>,
    admission: Option<&WaitTaskResultAdmission>,
) -> Result<bool> {
    let Some(admission) = admission else {
        return Ok(false);
    };
    wait_task_result::validate_obligation_tx(tx, admission)?;
    let existing = tx
        .query_row(
            "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
            [&admission.record.message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
        .transpose()?;
    if existing != admission.expected {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "task_result_admission",
            &admission.record.message_id,
        )
        .into());
    }
    validate_queue_mutation_tx(tx, &QueueMutation::Upsert(admission.record.clone()))?;
    if admission.obligation.canonical_recovery {
        append_message_tx(tx, &admission.message)?;
    }
    upsert_queue_entry_tx(tx, &admission.record)
}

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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StartupRuntimeRecoveryReport {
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
    pub work_item_source_revisions_reconciled: usize,
}

#[derive(Debug, Clone)]
pub(crate) enum StartupInputRecoveryScope {
    Current(InputEvidenceScope),
    Unbound(super::input_evidence_snapshot::legacy_recovery::LegacySeedRecoveryScope),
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
            Self::Unbound(scope) => &scope.agent_id,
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

#[derive(Debug, Default)]
struct OrphanedQueueRecovery {
    recovered_agents: Vec<String>,
    changed: usize,
    interrupted_messages: BTreeSet<(String, String)>,
    writes: Vec<QueueEntryRecord>,
}

impl RuntimeDb {
    pub(crate) fn transitions(&self) -> RuntimeTransitionRepository<'_> {
        RuntimeTransitionRepository {
            db: self,
            input_scope: None,
            cleanup_input: None,
        }
    }

    pub(crate) fn transitions_in_scope(
        &self,
        scope: &InputEvidenceScope,
    ) -> RuntimeTransitionRepository<'_> {
        RuntimeTransitionRepository {
            db: self,
            input_scope: Some(scope.clone()),
            cleanup_input: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn recover_interrupted_runtime_state_at_startup(
        &self,
    ) -> Result<StartupRuntimeRecoveryReport> {
        self.recover_interrupted_runtime_state_at_startup_with_fault(None)
    }

    /// Read-only reservation inventory; the original recovery transaction
    /// validates every exact identity/seed again under the startup capability.
    pub(crate) fn startup_input_recovery_scopes(
        &self,
        agents: &[String],
    ) -> Result<Vec<StartupInputRecoveryScope>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        let mut scopes = Vec::new();
        for agent in agents.iter().collect::<BTreeSet<_>>() {
            let payload: Option<String> = tx
                .query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id=?1",
                    [agent],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(payload) = payload {
                let identity: crate::types::AgentIdentityRecord = serde_json::from_str(&payload)?;
                anyhow::ensure!(
                    identity.agent_id == *agent && identity.incarnation > 0,
                    "startup identity projection mismatch"
                );
                if identity.status == crate::types::AgentRegistryStatus::Active {
                    scopes.push(StartupInputRecoveryScope::Current(InputEvidenceScope {
                        agent_id: agent.clone(),
                        identity_incarnation: identity.incarnation,
                    }));
                } else {
                    scopes.push(StartupInputRecoveryScope::Retired {
                        agent_id: agent.clone(),
                        identity_incarnation: identity.incarnation,
                        status: identity.status,
                    });
                }
            } else {
                scopes.push(StartupInputRecoveryScope::Unbound(
                    super::input_evidence_snapshot::legacy_recovery::legacy_seed_recovery_scope_tx(
                        &tx, agent,
                    )?,
                ));
            }
        }
        tx.commit()?;
        Ok(scopes)
    }

    /// Append a historical observation without granting live Current authority.
    pub(crate) fn append_offline_observation_event(
        &self,
        agent_id: &str,
        event: &AuditEvent,
    ) -> Result<()> {
        self.transaction(|tx| {
            super::evidence::append_audit_event_tx(tx, Some(agent_id), event)?;
            Ok(())
        })
    }

    #[cfg(test)]
    pub(crate) fn recover_interrupted_runtime_state_at_startup_in_scopes(
        &self,
        scopes: &[StartupInputRecoveryScope],
        admission: &super::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<
            '_,
        >,
    ) -> Result<StartupInputRecoveryCommit> {
        admission.validate_database(self)?;
        self.recover_interrupted_runtime_state_at_startup_inner(None, Some(scopes), None, None)
    }

    pub(crate) fn recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes(
        &self,
        scopes: &[StartupInputRecoveryScope],
        admission: &super::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<
            '_,
        >,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        accounting: Option<&[InputEvidenceScope]>,
    ) -> Result<StartupInputRecoveryCommit> {
        admission.validate_database(self)?;
        self.recover_interrupted_runtime_state_at_startup_inner(
            None,
            Some(scopes),
            Some((admission, ledger, accounting)),
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes_at(
        &self,
        scopes: &[StartupInputRecoveryScope],
        admission: &super::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<
            '_,
        >,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        accounting: Option<&[InputEvidenceScope]>,
        recovered_at: chrono::DateTime<Utc>,
    ) -> Result<StartupInputRecoveryCommit> {
        admission.validate_database(self)?;
        self.recover_interrupted_runtime_state_at_startup_inner(
            None,
            Some(scopes),
            Some((admission, ledger, accounting)),
            Some(recovered_at),
        )
    }

    #[cfg(test)]
    fn recover_interrupted_runtime_state_at_startup_with_fault(
        &self,
        fault: Option<TransitionFaultPoint>,
    ) -> Result<StartupRuntimeRecoveryReport> {
        Ok(self
            .recover_interrupted_runtime_state_at_startup_inner(fault, None, None, None)?
            .report)
    }

    fn recover_interrupted_runtime_state_at_startup_inner(
        &self,
        fault: Option<TransitionFaultPoint>,
        input_scopes: Option<&[StartupInputRecoveryScope]>,
        task_metadata: Option<(
            &super::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<'_>,
            &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
            Option<&[InputEvidenceScope]>,
        )>,
        recovered_at: Option<chrono::DateTime<Utc>>,
    ) -> Result<StartupInputRecoveryCommit> {
        self.transaction_with_context(
            super::RuntimeDbWriteContext::sync(STARTUP_RUNTIME_RECOVERY_OPERATION, "runtime_state"),
            |tx| {
            let started = std::time::Instant::now();
            let mut input_facts=BTreeMap::<String,Vec<super::input_evidence_snapshot::CanonicalInputEvidence>>::new();
            let mut input_deltas = Vec::new();
            let mut input_commands=BTreeMap::<String,Vec<crate::domain::execution_protocol::ExecutionProtocolCommand>>::new();
            let mut current_members=BTreeMap::<String,BTreeSet<crate::runtime::resident_input_evidence::InputEvidenceKey>>::new();
            let mut deleting_proofs=BTreeMap::<String,super::input_evidence_snapshot::ExistingAdmissionInputProof>::new();
            // Every sweep uses the validated inventory before decoding or
            // mutating candidates. NULL is test-only; [] matches no agents.
            let mut recovery_agent_ids_json = None;
            if let Some(scopes)=input_scopes {
                let mut agents=BTreeSet::new();
                for authority in scopes {
                    let agent=authority.agent_id();
                    anyhow::ensure!(agents.insert(agent.to_owned()),"duplicate startup input scope");
                    match authority {
                        StartupInputRecoveryScope::Current(scope)=>{
                            super::input_evidence_writes::validate_input_evidence_scope_tx(tx,scope,agent)?;
                            let mut members=BTreeSet::new();
                            for key in startup_input_recovery_targets_tx(tx,agent,Some(scope),false)? {
                                if super::input_evidence_snapshot::existing_input_evidence_member_tx(tx,scope,&key)? {members.insert(key);}
                            }
                            current_members.insert(agent.into(),members);
                        }
                        StartupInputRecoveryScope::Unbound(scope)=>{
                            // Task and Scheduling may retain their own fixed seed authority.
                            // The business sweep does not qualify any unbound InputEvidence.
                            let actual=super::input_evidence_snapshot::legacy_recovery::legacy_seed_recovery_scope_tx(tx,agent)?;
                            anyhow::ensure!(&actual==scope,"startup recovery seed changed or became bound");
                        }
                        StartupInputRecoveryScope::Retired{identity_incarnation,status,..}=>{
                            anyhow::ensure!(*identity_incarnation>0 && *status!=crate::types::AgentRegistryStatus::Active,"invalid retired startup scope");
                            let payload:String=tx.query_row("SELECT payload_json FROM agent_identities WHERE agent_id=?1",[agent],|r|r.get(0))?;
                            let actual:crate::types::AgentIdentityRecord=serde_json::from_str(&payload)?;
                            anyhow::ensure!(actual.agent_id==agent && actual.incarnation==*identity_incarnation && actual.status==*status,"retired startup identity changed");
                            if *status == crate::types::AgentRegistryStatus::Deleting {
                                let scope=InputEvidenceScope{agent_id:agent.into(),identity_incarnation:*identity_incarnation};
                                let members=startup_input_recovery_targets_tx(tx,agent,Some(&scope),true)?.into_iter().collect::<BTreeSet<_>>();
                                let proof=super::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(tx,&scope,members.clone(),BTreeSet::new())?;
                                current_members.insert(agent.into(),members);
                                deleting_proofs.insert(agent.into(),proof);
                            }
                        }
                    }
                }
                recovery_agent_ids_json = Some(serde_json::to_string(&agents)?);
            }
            let recovery_agent_ids_json = recovery_agent_ids_json.as_deref();
            let current_ledger = task_metadata.map(|(_, ledger, _)| ledger);
            let mut task_metadata = task_metadata.map(|(capability, ledger, accounting)|
                super::task_snapshot::prepare_exclusive_startup_task_metadata_tx(tx, capability,
                    input_scopes.context("startup Task metadata requires original scopes")?, ledger, accounting)
            ).transpose()?;
            // Retain original Queue address authority before any startup CAS.
            // The post-write readback alone must never qualify a raw body.
            let mut current_preparations = Vec::new();
            if let Some(ledger) = current_ledger {
                let limits = ledger.limits();
                let bytes = usize::try_from(
                    limits.history_per_agent_bytes
                        .checked_add(limits.pending_per_agent_bytes)
                        .context("startup Current byte limit overflow")?
                        .min(64 * 1024 * 1024),
                )?;
                let records = usize::try_from(limits.record_limit.min(65_536))?;
                for authority in input_scopes.context("startup Current scopes missing")? {
                    let StartupInputRecoveryScope::Current(scope) = authority else { continue };
                    let mut material = super::input_evidence_snapshot::read_material::InputReadMaterial::new(
                        scope, ledger, (bytes, records), None,
                    )?;
                    let original = super::current_read_writes::OriginalCurrentWrites::prepare(
                        tx, scope, &mut material, |visit| {
                            let mut statement = tx.prepare(
                                "SELECT message_id FROM queue_entries WHERE agent_id=?1 AND status IN ('queued','dequeued','interrupted') ORDER BY message_id",
                            )?;
                            let mut rows = statement.query([&scope.agent_id])?;
                            while let Some(row) = rows.next()? {
                                visit(super::current_read_writes::CurrentFamily::Queue, row.get_ref(0)?.as_str()?)?;
                            }
                            Ok(())
                        },
                    )?;
                    current_preparations.push((scope, material, original));
                }
            }
            let recovered_at = recovered_at.unwrap_or_else(Utc::now);
            inject_fault(fault, TransitionFaultPoint::AfterValidation)?;
            let preflight = started.elapsed();
            let mut terminal_sources = StartupTerminalLookups::default();
            let phase = std::time::Instant::now();
            let mut queue_recovery =
                reconcile_orphaned_dequeued_claims_tx(tx, recovery_agent_ids_json, recovered_at)?;
            let aborted_recovery =
                converge_operator_aborted_inputs_tx(tx, recovery_agent_ids_json, recovered_at)?;
            queue_recovery.changed += aborted_recovery.changed;
            for agent in aborted_recovery.recovered_agents {
                if !queue_recovery.recovered_agents.contains(&agent) {
                    queue_recovery.recovered_agents.push(agent);
                }
            }
            queue_recovery.writes.extend(aborted_recovery.writes);
            let queue_recovery_time = phase.elapsed();
            let phase = std::time::Instant::now();
            let mut active_turns = {
                let mut statement = tx.prepare(
                    "SELECT payload_json
                     FROM turn_records
                     WHERE terminal_kind IS NULL
                       AND (?1 IS NULL OR agent_id IN (SELECT value FROM json_each(?1)))
                     ORDER BY agent_id, turn_index, turn_id",
                )?;
                let records = statement
                    .query_map([recovery_agent_ids_json], |row| row.get::<_, String>(0))?
                    .map(|row| Ok(serde_json::from_str::<TurnRecord>(&row?)?))
                    .collect::<Result<Vec<_>>>()?;
                records
            };
            let mut replacement_sources = BTreeSet::new();
            {
                let mut replay_statement = tx.prepare(
                    "SELECT EXISTS(
                         SELECT 1
                         FROM turn_records
                         WHERE agent_id = ?1
                           AND replay_source_turn_id = ?2
                     )",
                )?;
                let mut brief_statement = tx.prepare(
                    "SELECT evidence_id
                     FROM briefs
                     WHERE agent_id = ?1
                       AND turn_id = ?2
                     ORDER BY created_at, evidence_id",
                )?;
                for turn in &mut active_turns {
                    let is_replaced = replay_statement
                        .query_row(params![&turn.agent_id, &turn.turn_id], |row| {
                            row.get::<_, bool>(0)
                        })?;
                    if is_replaced {
                        replacement_sources.insert((turn.agent_id.clone(), turn.turn_id.clone()));
                    }
                    turn.produced_brief_ids = brief_statement
                        .query_map(params![&turn.agent_id, &turn.turn_id], |row| {
                            row.get::<_, String>(0)
                        })?
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                }
            }

            let mut current_queue_writes = queue_recovery.writes.into_iter()
                .map(|record| (record.message_id.clone(), record))
                .collect::<BTreeMap<_, _>>();
            let mut report = StartupRuntimeRecoveryReport {
                recovered_queue_agent_ids: queue_recovery.recovered_agents,
                queue_entries_changed: queue_recovery.changed,
                ..StartupRuntimeRecoveryReport::default()
            };
            for mut turn in active_turns {
                let trigger_message_id = turn
                    .trigger
                    .as_ref()
                    .and_then(|trigger| trigger.message_id.clone());
                let superseded = replacement_sources
                    .contains(&(turn.agent_id.clone(), turn.turn_id.clone()));
                let attempt_scope = match input_scopes {
                    Some(scopes) => scopes.iter().find(|scope| scope.agent_id() == turn.agent_id).and_then(|authority| {
                        match authority {
                            StartupInputRecoveryScope::Current(scope) => Some(scope.clone()),
                            StartupInputRecoveryScope::Retired { identity_incarnation, status: crate::types::AgentRegistryStatus::Deleting, .. } => Some(InputEvidenceScope {
                                agent_id: turn.agent_id.clone(),
                                identity_incarnation: *identity_incarnation,
                            }),
                            _ => None,
                        }
                    }),
                    None => active_input_scope_tx(tx, &turn.agent_id)?,
                };
                let mut pending_call_id = None;
                if let Some(scope) = &attempt_scope {
                    if let Some(id) = super::external_command_attempts::pending_id_tx(tx, scope, &turn.turn_id)? {
                        use crate::runtime::resident_input_evidence::{InputEvidenceFamily as Family, InputEvidenceKey as Key};
                        anyhow::ensure!(input_scopes.is_none() || current_members.get(&turn.agent_id)
                            .is_some_and(|members| members.contains(&Key::new(Family::ToolExecution, &id))),
                            "startup external command attempt lacks its original writer qualification");
                        let mut record = super::evidence::committed_tool_tx(tx, &turn.agent_id, &id)?;
                        pending_call_id = record.call_binding.as_ref().map(|binding| binding.tool_call_id.clone());
                        super::external_command_attempts::interrupt(&mut record, recovered_at);
                        insert_tool_evidence_tx(tx, &record)?;
                        if input_scopes.is_some() {
                            let actual = super::evidence::committed_tool_tx(tx, &turn.agent_id, &id)?;
                            input_facts.entry(turn.agent_id.clone()).or_default()
                                .push(super::input_evidence_snapshot::CanonicalInputEvidence::ToolExecution(actual));
                        }
                    }
                }
                if let (Some(scope), Some(ledger)) = (
                    startup_current_recovery_scope(input_scopes, &turn.agent_id), current_ledger,
                ) {
                    let deltas = super::external_command_attempts::recover_missing_results_tx(tx, scope, &mut turn, ledger)?;
                    input_deltas.extend(deltas.into_iter().map(|delta| (scope.clone(), delta)));
                }
                let unknown_external_outcome = turn.external_side_effect_possible || pending_call_id.is_some();
                let operator_dispatch_uncertain = !superseded
                    && !unknown_external_outcome
                    && startup_operator_dispatch_uncertain_tx(tx, &turn, &mut terminal_sources)?;
                let operator_aborted = !superseded
                    && super::current_run_abort::turn_abort_intent_tx(
                        tx,
                        &turn.agent_id,
                        &turn.turn_id,
                        trigger_message_id.as_deref(),
                    )?;
                let (reason, reason_class) = if operator_aborted {
                    report.operator_aborted_turns += 1;
                    ("operator_aborted", "operator_aborted")
                } else if superseded {
                    report.superseded_turns += 1;
                    (
                        "startup_recovery/superseded_by_replay",
                        "superseded_by_replay",
                    )
                } else if unknown_external_outcome || operator_dispatch_uncertain {
                    if let Some(message_id) = trigger_message_id.as_deref() {
                        let queue = tx
                            .query_row(
                                "SELECT payload_json
                                 FROM queue_entries
                                 WHERE agent_id = ?1
                                   AND message_id = ?2
                                   AND status IN ('queued', 'dequeued', 'interrupted')",
                                rusqlite::params![turn.agent_id, message_id],
                                |row| row.get::<_, String>(0),
                            )
                            .optional()?
                            .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
                            .transpose()?;
                        if let Some(mut queue) = queue {
                            let expected = queue.clone();
                            queue.status = if operator_dispatch_uncertain {
                                QueueEntryStatus::Quarantined
                            } else {
                                QueueEntryStatus::Aborted
                            };
                            queue.updated_at = recovered_at;
                            if compare_and_set_queue_entry_tx(tx, &expected, &queue)? {
                                let previous = current_queue_writes.insert(queue.message_id.clone(), queue);
                                if operator_dispatch_uncertain && previous.is_none() {
                                    report.queue_entries_changed += 1;
                                }
                            }
                        }
                    }
                    report.daemon_restart_turns += 1;
                    (
                        "startup_recovery/external_side_effect_indeterminate",
                        "external_side_effect_indeterminate",
                    )
                } else if trigger_message_id.as_deref().is_some_and(|message_id| {
                    queue_recovery
                        .interrupted_messages
                        .contains(&(turn.agent_id.clone(), message_id.to_string()))
                }) {
                    report.orphaned_claim_turns += 1;
                    (
                        "startup_recovery/orphaned_queue_claim",
                        "orphaned_queue_claim",
                    )
                } else {
                    report.daemon_restart_turns += 1;
                    ("startup_recovery/daemon_restart", "daemon_restart")
                };
                let duration_ms = recovered_at
                    .signed_duration_since(turn.created_at)
                    .num_milliseconds()
                    .max(0) as u64;
                turn.terminal = Some(TurnTerminalSummary {
                    kind: if operator_aborted {
                        TurnTerminalKind::Aborted
                    } else {
                        TurnTerminalKind::Interrupted
                    },
                    reason: Some(reason.to_string()),
                    no_brief_reason: turn
                        .produced_brief_ids
                        .is_empty()
                        .then_some(if operator_aborted {
                            TurnNoBriefReason::Aborted
                        } else {
                            TurnNoBriefReason::Interrupted
                        }),
                    completed_at: recovered_at,
                    duration_ms,
                });
                upsert_turn_record_tx(tx, &turn)?;
                if input_scopes.is_some() {
                    let actual=super::repositories::committed_turn_record_tx(tx,&turn.agent_id,&turn.turn_id)?.record;
                    input_facts.entry(turn.agent_id.clone()).or_default().push(super::input_evidence_snapshot::CanonicalInputEvidence::Turn(actual));
                }
                let event = AuditEvent {
                    id: format!("audit:startup-interrupted-turn:{}", turn.turn_id),
                    event_seq: 0,
                    event_log_epoch: String::new(),
                    created_at: recovered_at,
                    kind: "startup_interrupted_turn_recovered".into(),
                    contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                    payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                    payload_schema_version: 1,
                    data: serde_json::json!({
                        "agent_id": &turn.agent_id,
                        "turn_id": &turn.turn_id,
                        "turn_index": turn.turn_index,
                        "reason": reason,
                        "reason_class": reason_class,
                        "trigger_message_id": &trigger_message_id,
                    }),
                };
                append_audit_event_tx(tx, Some(&turn.agent_id), &event)?;
                if unknown_external_outcome || operator_dispatch_uncertain {
                    append_audit_event_tx(
                        tx,
                        Some(&turn.agent_id),
                        &AuditEvent {
                            id: format!(
                                "audit:startup-external-side-effect-indeterminate:{}",
                                turn.turn_id
                            ),
                            event_seq: 0,
                            event_log_epoch: String::new(),
                            created_at: recovered_at,
                            kind: "startup_external_side_effect_indeterminate".into(),
                            contract_version:
                                crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                            payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                            payload_schema_version: 1,
                            data: serde_json::json!({
                                "agent_id": &turn.agent_id,
                                "turn_id": &turn.turn_id,
                                "tool_call_id": turn.external_side_effect_tool_call_id.as_ref().or(pending_call_id.as_ref()),
                                "recovery_policy": "never_replay_unknown_external_side_effect",
                                "operator_action": "inspect_external_state_before_retry",
                            }),
                        },
                    )?;
                }
                report.interrupted_turns += 1;
            }
            let active_turn_recovery = phase.elapsed().saturating_sub(terminal_sources.elapsed);
            let operator_terminal_lookup = terminal_sources.elapsed;
            let phase = std::time::Instant::now();
            // Startup owns open attempts within the reserved scopes, including
            // retained dequeued claims.
            let open_attempts: Vec<(String, String)> = {
                let mut statement = tx.prepare(
                    "SELECT a.agent_id, a.attempt_id
                     FROM execution_protocol_attempts a
                     WHERE a.lifecycle_state = 'open'
                       AND (?1 IS NULL OR a.agent_id IN (SELECT value FROM json_each(?1)))
                     ORDER BY a.agent_id, a.attempt_id",
                )?;
                let rows = statement
                    .query_map([recovery_agent_ids_json], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            for (agent_id, attempt_id) in open_attempts {
                let (recovery_command, queue_change) =
                    startup_claim_recovery_tx(tx, &agent_id, &attempt_id, recovered_at, &mut terminal_sources)
                        .with_context(|| format!("startup recovery could not classify open execution attempt {attempt_id} for agent {agent_id}"))?;
                let command = recovery_command.unwrap_or_else(|| {
                    crate::domain::execution_protocol::ExecutionProtocolCommand::Interrupt(
                        crate::domain::execution_protocol::InterruptExecution {
                            attempt_id: attempt_id.clone(),
                            outcome_id: format!("outcome:startup_interrupted:{attempt_id}"),
                            reason: "startup_recovery/daemon_restart".into(),
                            interrupted_at: recovered_at.to_rfc3339(),
                        },
                    )
                });
                let prepared = execution_protocol_repository::validate_execution_commands_tx(
                    tx,
                    &agent_id,
                    None,
                    std::slice::from_ref(&command),
                    &[],
                    &[],
                    &[],
                );
                match prepared {
                    Ok(Some(prepared)) => {
                        if let Some(proof)=deleting_proofs.get_mut(&agent_id) {
                            use crate::runtime::resident_input_evidence::{InputEvidenceFamily as Family,InputEvidenceKey as Key};
                            if current_members.get(&agent_id).is_some_and(|members|members.contains(&Key::new(Family::Attempt,&attempt_id))) {
                                proof.allow_execution_recovery_tx(tx,&command)?;
                            }
                        }
                        if input_scopes.is_some() {
                            let (_,facts)=execution_protocol_repository::persist_execution_commands_with_touched_facts_tx(tx,Some(prepared))?;
                            input_facts.entry(agent_id.clone()).or_default().extend(facts);
                            input_commands.entry(agent_id.clone()).or_default().push(command.clone());
                        } else {
                            execution_protocol_repository::persist_execution_commands_tx(tx,Some(prepared))?;
                        }
                        if matches!(&command,
                            crate::domain::execution_protocol::ExecutionProtocolCommand::Settle(
                                crate::domain::execution_protocol::SettleExecution {
                                    outcome: crate::domain::execution_protocol::ExecutionOutcomeRecord {
                                        outcome,
                                        ..
                                    }
                                }
                            )
                            if matches!(
                                outcome.model_turn().map(|turn| turn.outcome),
                                Some(crate::domain::execution_protocol::TurnOutcome::Interrupted {
                                    interruption: crate::domain::execution_protocol::TurnInterruption::Aborted { .. },
                                })
                            )
                        ) {
                            let disposition = super::TaskResultSettlementDisposition::InvalidOrStale;
                            if let Some(metadata) = task_metadata.as_mut() {
                                metadata.settle_finalized_activation(
                                    tx, &agent_id, &attempt_id, disposition, recovered_at,
                                )?;
                            } else {
                                super::task_result_settlement::settle_activation_tx(
                                    tx, &agent_id, &attempt_id, disposition, recovered_at,
                                )?;
                            }
                        }
                        if let Some((expected, recovered)) = queue_change {
                            if !compare_and_set_queue_entry_tx(tx, &expected, &recovered)? {
                                bail!("startup execution claim changed inside transaction");
                            }
                            let delivery_state = match recovered.status {
                                QueueEntryStatus::Processed => Some(AgentMessageDeliveryState::Consumed),
                                QueueEntryStatus::Aborted | QueueEntryStatus::Quarantined => Some(AgentMessageDeliveryState::Failed),
                                _ => None,
                            };
                            if let Some(next) = delivery_state {
                                advance_delivery_state_for_message_tx(
                                    tx, &recovered.message_id, next,
                                    (next == AgentMessageDeliveryState::Failed)
                                        .then_some("startup recovery quarantined execution claim"),
                                )?;
                            }
                            report.queue_entries_changed += 1;
                            if !report.recovered_queue_agent_ids.contains(&agent_id) {
                                report.recovered_queue_agent_ids.push(agent_id.clone());
                            }
                            current_queue_writes.insert(recovered.message_id.clone(), recovered);
                        }
                        append_audit_event_tx(
                            tx,
                            Some(&agent_id),
                            &AuditEvent {
                                id: format!(
                                    "audit:startup-interrupted-attempt:{agent_id}:{attempt_id}"
                                ),
                                event_seq: 0,
                                event_log_epoch: String::new(),
                                created_at: recovered_at,
                                kind: "startup_interrupted_execution_attempt_recovered".into(),
                                contract_version:
                                    crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                                payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA
                                    .to_string(),
                                payload_schema_version: 1,
                                data: serde_json::json!({
                                    "agent_id": &agent_id,
                                    "attempt_id": &attempt_id,
                                    "reason": "startup_recovery/daemon_restart",
                                }),
                            },
                        )?;
                        report.interrupted_execution_attempts += 1;
                        if !report.recovered_execution_agent_ids.contains(&agent_id) {
                            report.recovered_execution_agent_ids.push(agent_id.clone());
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        // Fail closed: continuing startup with an attempt we
                        // could not settle would leave later admissions
                        // blocked by a non-retryable protocol error.
                        return Err(anyhow!(
                            "startup recovery could not settle open execution attempt \
                             {attempt_id} for agent {agent_id}: {error:#}"
                        ));
                    }
                }
            }
            let open_attempt_recovery = phase.elapsed().saturating_sub(terminal_sources.elapsed - operator_terminal_lookup);
            let phase = std::time::Instant::now();
            // Repair pairs left inconsistent by a crash between the runtime
            // abort write and its attempt settlement (#3607).
            let finalized = finalize_interrupted_replay_sources_at_startup_tx(
                tx, recovery_agent_ids_json, recovered_at, &mut report, task_metadata.as_mut(),
            )?;
            let interrupted_finalization = phase.elapsed();
            let phase = std::time::Instant::now();
            if input_scopes.is_some() {
                for (agent, facts) in finalized.input_facts {
                    input_facts.entry(agent).or_default().extend(facts);
                }
                for (agent, commands) in finalized.input_commands {
                    input_commands.entry(agent).or_default().extend(commands);
                }
            }
            for record in finalized.queue_writes {
                current_queue_writes.insert(record.message_id.clone(), record);
            }
            // #4698 (operator ruling A): the same startup transaction must
            // converge agent-side WorkItem source revisions that ended up
            // behind their durable revisions, by re-issuing the existing
            // evidence-fenced ReconcileWorkItemSourceRevision command (#3816).
            // Anything without complete per-revision attribution stays
            // fail-closed for the offline repair tool.
            let reconciled = reconcile_work_item_source_revisions_at_startup_tx(
                tx,
                recovery_agent_ids_json,
                recovered_at,
                &mut report,
            )?;
            if input_scopes.is_some() {
                for (agent, facts) in reconciled.input_facts {
                    input_facts.entry(agent).or_default().extend(facts);
                }
            }
            if let Some(metadata) = task_metadata { metadata.finish(tx, &input_commands)?; }
            if let Some(scopes)=input_scopes {
                for (agent,facts) in input_facts {
                    // One startup may interrupt and then finalize the same
                    // Attempt. Only the final canonical readback is a fact.
                    let facts = facts.into_iter().map(|fact| (fact.key(), fact))
                        .collect::<BTreeMap<_, _>>().into_values().collect::<Vec<_>>();
                    let authority=scopes.iter().find(|scope|scope.agent_id()==agent).ok_or_else(||super::input_evidence_snapshot::legacy_recovery::NeedsLegacyRecoveryPreparation(agent.clone()))?;
                    match authority {
                        StartupInputRecoveryScope::Current(scope)=>{
                            let members=current_members.get(&agent).context("missing startup current qualification footprint")?;
                            let facts=facts.into_iter().filter(|fact| {
                                use super::input_evidence_snapshot::CanonicalInputEvidence as Fact;
                                use crate::runtime::resident_input_evidence::{InputEvidenceKey as Key,InputEvidenceFamily as Family};
                                match fact {
                                    Fact::Turn(x)=>members.contains(&Key::new(Family::Turn,&x.turn_id)),
                                    Fact::ToolExecution(x)=>members.contains(&Key::new(Family::ToolExecution,&x.id)),
                                    Fact::Attempt(x)=>members.contains(&Key::new(Family::Attempt,&x.attempt_id)),
                                    Fact::Outcome(x)=>members.contains(&Key::new(Family::Attempt,&x.attempt_id)),
                                    Fact::WorkExecution{work_item_id,..}=>members.contains(&Key::new(Family::WorkExecution,work_item_id)),
                                    _=>false,
                                }
                            }).collect::<Vec<_>>();
                            let delta=super::input_evidence_snapshot::register_committed_input_evidence_tx(tx,scope,&facts)?;
                            input_deltas.push((scope.clone(),delta));
                        }
                        StartupInputRecoveryScope::Unbound(_)=>{}
                        // This is the original exclusive historical cleanup
                        // authority, not evidence qualification for a successor.
                        StartupInputRecoveryScope::Retired{identity_incarnation,status:crate::types::AgentRegistryStatus::Deleting,..}=>{
                            let scope=InputEvidenceScope{agent_id:agent.clone(),identity_incarnation:*identity_incarnation};
                            let members=current_members.get(&agent).context("missing startup deleting qualification footprint")?;
                            let facts=facts.into_iter().filter(|fact| {
                                use super::input_evidence_snapshot::CanonicalInputEvidence as Fact;
                                use crate::runtime::resident_input_evidence::{InputEvidenceKey as Key,InputEvidenceFamily as Family};
                                match fact {
                                    Fact::Turn(x)=>members.contains(&Key::new(Family::Turn,&x.turn_id)),
                                    Fact::ToolExecution(x)=>members.contains(&Key::new(Family::ToolExecution,&x.id)),
                                    Fact::Attempt(x)=>members.contains(&Key::new(Family::Attempt,&x.attempt_id)),
                                    Fact::Outcome(x)=>members.contains(&Key::new(Family::Attempt,&x.attempt_id)),
                                    Fact::WorkExecution{work_item_id,..}=>members.contains(&Key::new(Family::WorkExecution,work_item_id)),
                                    _=>false,
                                }
                            }).collect::<Vec<_>>();
                            let proof=deleting_proofs.get(&agent).context("missing original startup deleting proof")?;
                            // Retain aliases for the original cleanup only. No
                            // active root or successor is installed here.
                            let delta=super::input_evidence_snapshot::register_committed_cleanup_input_evidence_tx(tx,&scope,&facts,proof)?;
                            input_deltas.push((scope,delta));
                        }
                        StartupInputRecoveryScope::Retired{..}=>{}
                    }
                }
            }
            let current_queue_writes = current_queue_writes.into_values().collect::<Vec<_>>();
            let mut current_writes = Vec::new();
            for (scope, mut material, original) in current_preparations {
                if let Some(original) = original {
                    current_writes.push(original.finish_with_shared_records(
                        &mut material, &[], &current_queue_writes, |visit| {
                            for record in &current_queue_writes {
                                if record.agent_id == scope.agent_id {
                                    visit(super::current_read_writes::CurrentFamily::Queue, &record.message_id)?;
                                }
                            }
                            Ok(())
                        },
                    )?);
                }
            }
            inject_fault(fault, TransitionFaultPoint::AfterCanonicalWrites)?;
            inject_fault(fault, TransitionFaultPoint::AfterAuditWrites)?;
            inject_fault(fault, TransitionFaultPoint::BeforeCommit)?;
            tracing::info!(
                preflight_us = preflight.as_micros(),
                terminal_lookup_us = terminal_sources.elapsed.as_micros(),
                queue_recovery_us = queue_recovery_time.as_micros(),
                active_turn_recovery_us = active_turn_recovery.as_micros(),
                open_attempt_recovery_us = open_attempt_recovery.as_micros(),
                interrupted_finalization_us = interrupted_finalization.as_micros(),
                publication_us = phase.elapsed().as_micros(),
                terminal_lookup_count = terminal_sources.count,
                active_turns_recovered = report.interrupted_turns,
                open_attempts_recovered = report.interrupted_execution_attempts,
                interrupted_attempts_finalized = report.interrupted_attempts_finalized,
                "startup runtime recovery transaction phases"
            );
            Ok(StartupInputRecoveryCommit {report,input_deltas,_current_writes:current_writes})
        })
    }
}

/// Normalize interrupted execution attempts whose attached turn already
/// reached a different terminal state. A persisted (interrupted attempt,
/// terminal turn) pair permanently fails the interrupted-replay invariant on
/// every later claim, which before this pass killed the runtime loop as a
/// non-retryable failure (#3607). Finalization keeps outcome history intact
/// and settles queue, settlement, and delivery records in the same
/// transaction so the recovery scanner cannot re-enqueue the poisoned claim.
#[derive(Default)]
struct FinalizedInterruptedWrites {
    input_facts: BTreeMap<String, Vec<super::input_evidence_snapshot::CanonicalInputEvidence>>,
    input_commands:
        BTreeMap<String, Vec<crate::domain::execution_protocol::ExecutionProtocolCommand>>,
    queue_writes: Vec<QueueEntryRecord>,
}

fn finalize_interrupted_replay_sources_at_startup_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    recovered_at: chrono::DateTime<Utc>,
    report: &mut StartupRuntimeRecoveryReport,
    mut task_metadata: Option<&mut super::task_snapshot::StartupTaskMetadataProof<'_, '_, '_>>,
) -> Result<FinalizedInterruptedWrites> {
    use crate::domain::execution_protocol::{
        ExecutionAttemptState, ExecutionProtocolCommand, FinalizeInterruptedExecution,
    };
    use crate::runtime_db::task_result_settlement::live_turn::{
        attached_turn_by_id_tx, unique_interrupted_turn_attachments_tx,
    };
    use crate::runtime_db::task_result_settlement::{
        settle_activation_tx, TaskResultSettlementDisposition,
    };

    let mut writes = FinalizedInterruptedWrites::default();
    let interrupted_agents: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT DISTINCT agent_id FROM execution_protocol_attempts
             WHERE lifecycle_state = 'interrupted'
               AND (?1 IS NULL OR agent_id IN (SELECT value FROM json_each(?1)))
             ORDER BY agent_id",
        )?;
        let agents = statement
            .query_map([recovery_agent_ids_json], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        agents
    };
    for agent_id in interrupted_agents {
        let state = execution_protocol_repository::load_state_tx(tx, &agent_id)?;
        for (attempt_id, turn_id) in unique_interrupted_turn_attachments_tx(tx, &agent_id)? {
            let Some(attempt) = state
                .attempts
                .get(&attempt_id)
                .filter(|attempt| attempt.state == ExecutionAttemptState::Interrupted)
            else {
                continue;
            };
            let Some(turn) = attached_turn_by_id_tx(tx, attempt, &turn_id)? else {
                continue;
            };
            let Some(terminal) = turn.terminal.as_ref() else {
                continue;
            };
            if terminal.kind == TurnTerminalKind::Interrupted {
                continue;
            }
            let completed = terminal.kind == TurnTerminalKind::Completed;
            let terminal_kind = serde_json::to_value(terminal.kind)?
                .as_str()
                .unwrap_or("unknown")
                .to_string();
            let reason = format!("startup_recovery/interrupted_replay_source_{terminal_kind}");
            let command =
                ExecutionProtocolCommand::FinalizeInterrupted(FinalizeInterruptedExecution {
                    command_id: format!("startup_finalize_interrupted:{}", attempt.attempt_id),
                    attempt_id: attempt.attempt_id.clone(),
                    reason: reason.clone(),
                    finalized_at: recovered_at.to_rfc3339(),
                });
            let prepared = execution_protocol_repository::validate_execution_commands_tx(
                tx,
                &agent_id,
                None,
                std::slice::from_ref(&command),
                &[],
                &[],
                &[],
            )
            .with_context(|| {
                format!(
                    "startup finalization rejected for interrupted attempt {} of agent {agent_id}",
                    attempt.attempt_id
                )
            })?;
            let (_, facts) =
                execution_protocol_repository::persist_execution_commands_with_touched_facts_tx(
                    tx, prepared,
                )?;
            writes
                .input_facts
                .entry(agent_id.clone())
                .or_default()
                .extend(facts);
            writes
                .input_commands
                .entry(agent_id.clone())
                .or_default()
                .push(command);

            let disposition = if completed {
                TaskResultSettlementDisposition::ModelDelivered
            } else {
                TaskResultSettlementDisposition::InterruptedReplaySourceFinal
            };
            let settled = if let Some(metadata) = task_metadata.as_mut() {
                metadata.settle_finalized_activation(
                    tx,
                    &agent_id,
                    &attempt.attempt_id,
                    disposition,
                    recovered_at,
                )?
            } else {
                settle_activation_tx(
                    tx,
                    &agent_id,
                    &attempt.attempt_id,
                    disposition,
                    recovered_at,
                )?
            };

            let mut queue_status: Option<String> = None;
            if let Some(message_id) = attempt.source_message_id.as_deref() {
                let queue = tx
                    .query_row(
                        "SELECT payload_json FROM queue_entries
                         WHERE agent_id = ?1 AND message_id = ?2",
                        [&agent_id, message_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
                    .transpose()?;
                if let Some(expected) = queue.filter(|entry| {
                    matches!(
                        entry.status,
                        QueueEntryStatus::Queued
                            | QueueEntryStatus::Dequeued
                            | QueueEntryStatus::Interrupted
                    )
                }) {
                    let mut recovered = expected.clone();
                    recovered.status = if completed {
                        QueueEntryStatus::Processed
                    } else {
                        QueueEntryStatus::Aborted
                    };
                    recovered.updated_at = recovered_at;
                    if !compare_and_set_queue_entry_tx(tx, &expected, &recovered)? {
                        bail!("startup finalization queue claim changed inside transaction");
                    }
                    let delivery_state = if completed {
                        AgentMessageDeliveryState::Consumed
                    } else {
                        AgentMessageDeliveryState::Failed
                    };
                    advance_delivery_state_for_message_tx(
                        tx,
                        message_id,
                        delivery_state,
                        (delivery_state == AgentMessageDeliveryState::Failed)
                            .then_some("startup recovery finalized interrupted replay source"),
                    )?;
                    queue_status = Some(
                        serde_json::to_value(&recovered.status)?
                            .as_str()
                            .unwrap_or("unknown")
                            .to_string(),
                    );
                    report.queue_entries_changed += 1;
                    if !report.recovered_queue_agent_ids.contains(&agent_id) {
                        report.recovered_queue_agent_ids.push(agent_id.clone());
                    }
                    writes.queue_writes.push(recovered);
                }
            }

            append_audit_event_tx(
                tx,
                Some(&agent_id),
                &AuditEvent {
                    id: format!(
                        "audit:startup-finalized-interrupted-attempt:{agent_id}:{}",
                        attempt.attempt_id
                    ),
                    event_seq: 0,
                    event_log_epoch: String::new(),
                    created_at: recovered_at,
                    kind: "startup_interrupted_attempt_finalized".into(),
                    contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                    payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                    payload_schema_version: 1,
                    data: serde_json::json!({
                        "agent_id": &agent_id,
                        "attempt_id": &attempt.attempt_id,
                        "turn_id": &turn.turn_id,
                        "turn_terminal_kind": &terminal_kind,
                        "queue_status": queue_status.as_deref(),
                        "settlement_disposition": disposition.as_str(),
                        "settled_settlements": settled,
                        "reason": &reason,
                    }),
                },
            )?;
            report.interrupted_attempts_finalized += 1;
        }
    }
    Ok(writes)
}

/// #4698 (operator ruling A): converge WorkItem registrations stranded behind
/// their durable revision inside the startup recovery transaction. Re-issues
/// the existing evidence-fenced `ReconcileWorkItemSourceRevision` command
/// (#3816) for every open WorkItem whose registration `source_revision` is
/// behind `work_items.revision` and whose per-revision attribution evidence
/// (`work_item_written`) is complete for the whole gap. Anything else stays
/// fail-closed: startup never invents attribution evidence, and the offline
/// repair tool remains the only path for those rows.
fn reconcile_work_item_source_revisions_at_startup_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    recovered_at: chrono::DateTime<Utc>,
    report: &mut StartupRuntimeRecoveryReport,
) -> Result<FinalizedInterruptedWrites> {
    let drifted: Vec<(String, String, u64, u64)> = {
        let mut statement = tx.prepare(
            "SELECT w.agent_id, w.work_item_id, w.payload_json, e.payload_json
             FROM work_items w JOIN execution_protocol_work_items e
               ON e.agent_id = w.agent_id AND e.work_item_id = w.work_item_id
             WHERE (?1 IS NULL OR w.agent_id IN (SELECT value FROM json_each(?1)))
             ORDER BY w.agent_id, w.work_item_id",
        )?;
        let rows = statement
            .query_map([recovery_agent_ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .map(|row| {
                let (agent_id, work_item_id, work, execution) = row?;
                let work: crate::types::WorkItemRecord = serde_json::from_str(&work)?;
                let execution: crate::domain::execution_protocol::WorkItemExecutionRecord =
                    serde_json::from_str(&execution)?;
                Ok::<_, anyhow::Error>((agent_id, work_item_id, work, execution))
            })
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .filter(|(_, _, work, execution)| {
                work.state == crate::types::WorkItemState::Open
                    && execution.source_revision < work.revision
            })
            .map(|(agent_id, work_item_id, work, execution)| {
                (
                    agent_id,
                    work_item_id,
                    execution.source_revision,
                    work.revision,
                )
            })
            .collect()
    };
    let mut writes = FinalizedInterruptedWrites::default();
    if drifted.is_empty() {
        return Ok(writes);
    }
    // All open attempts were interrupted or settled earlier in this
    // transaction, but a per-agent registration state is still loaded once
    // here so the pre-checks see the exact rows the JOIN observed.
    let mut last_agent: Option<String> = None;
    let mut state: Option<crate::domain::execution_protocol::ExecutionProtocolState> = None;
    for (agent_id, work_item_id, source_revision, durable_revision) in drifted {
        if last_agent.as_deref() != Some(agent_id.as_str()) {
            state = Some(execution_protocol_repository::load_state_tx(tx, &agent_id)?);
            last_agent = Some(agent_id.clone());
        }
        let Some(current) = state.as_ref() else {
            bail!("startup reconcile lost the state for {agent_id}");
        };
        let Some(registration) = current.work_items.get(&work_item_id) else {
            bail!("startup reconcile lost the registration for {agent_id}/{work_item_id}");
        };
        if current.open_attempt().is_some()
            || matches!(
                registration.state,
                crate::domain::execution_protocol::WorkItemExecutionState::Terminal { .. }
            )
        {
            tracing::warn!(
                agent_id = %agent_id,
                work_item_id = %work_item_id,
                source_revision,
                durable_revision,
                "startup WorkItem source revision reconcile skipped: \
                 non-reconcilable registration state"
            );
            continue;
        }
        let missing = execution_protocol_repository::missing_revision_attribution_tx(
            tx,
            &agent_id,
            &work_item_id,
            source_revision + 1,
            durable_revision,
        )?;
        if !missing.is_empty() {
            // Fail closed: the reconcile command is evidence-fenced, so a
            // gap without attribution evidence stays for the offline
            // repair tool instead of being adopted by startup.
            tracing::warn!(
                agent_id = %agent_id,
                work_item_id = %work_item_id,
                missing = missing
                    .iter()
                    .map(|revision| revision.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
                "startup WorkItem source revision reconcile skipped: \
                 missing attribution evidence"
            );
            continue;
        }
        let fingerprint = super::work_item_source_revision_repair::evidence_fingerprint(
            tx,
            &agent_id,
            &work_item_id,
            source_revision,
            durable_revision,
        )?;
        let command =
            crate::domain::execution_protocol::ExecutionProtocolCommand::ReconcileWorkItemSourceRevision(
                crate::domain::execution_protocol::ReconcileWorkItemSourceRevision {
                    command_id: format!(
                        "work_item:reconcile_source_revision:{}:{}",
                        work_item_id, durable_revision
                    ),
                    work_item_id: work_item_id.clone(),
                    expected_source_revision: source_revision,
                    source_revision: durable_revision,
                    evidence_fingerprint: fingerprint.clone(),
                },
            );
        let prepared = match execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &agent_id,
            None,
            std::slice::from_ref(&command),
            &[],
            &[],
            &[],
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                // Fail closed: recovery never widens reconcile authority.
                tracing::warn!(
                    agent_id = %agent_id,
                    work_item_id = %work_item_id,
                    error = %error,
                    "startup WorkItem source revision reconcile rejected"
                );
                continue;
            }
        };
        let (_, facts) =
            execution_protocol_repository::persist_execution_commands_with_touched_facts_tx(
                tx, prepared,
            )?;
        append_audit_event_tx(
            tx,
            Some(&agent_id),
            &AuditEvent {
                id: format!(
                    "audit:startup-work-item-source-revision-reconciled:{agent_id}:{}:{durable_revision}",
                    work_item_id
                ),
                event_seq: 0,
                event_log_epoch: String::new(),
                created_at: recovered_at,
                kind: "work_item_source_revision_reconciled".into(),
                contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                payload_schema_version: 1,
                data: serde_json::json!({
                    "agent_id": &agent_id,
                    "work_item_id": &work_item_id,
                    "source_revision": source_revision,
                    "durable_revision": durable_revision,
                    "evidence_fingerprint": fingerprint,
                    "repair": "startup_recovery",
                }),
            },
        )?;
        report.work_item_source_revisions_reconciled += 1;
        writes
            .input_facts
            .entry(agent_id)
            .or_default()
            .extend(facts);
    }
    Ok(writes)
}

#[derive(Default)]
struct StartupTerminalLookups {
    elapsed: std::time::Duration,
    count: usize,
}

impl StartupTerminalLookups {
    // Descending rowid retains the old table-scan order for equal times.
    const SQL: &str = "SELECT terminal_kind FROM turn_records
                 WHERE agent_id = ?1 AND trigger_message_id = ?2
                   AND terminal_kind IS NOT NULL AND terminal_kind <> 'interrupted'
                 ORDER BY completed_at DESC, rowid DESC LIMIT 1";

    fn lookup(
        &mut self,
        tx: &Transaction<'_>,
        agent_id: &str,
        message_id: &str,
    ) -> Result<Option<QueueEntryStatus>> {
        let started = std::time::Instant::now();
        // Startup writes Interrupted Turns before both consumers finish. Those
        // writes are recovery lineage and cannot add terminal source evidence.
        let kind = tx
            .prepare_cached(Self::SQL)?
            .query_row([agent_id, message_id], |row| row.get::<_, String>(0))
            .optional()?;
        self.elapsed += started.elapsed();
        self.count += 1;
        Ok(kind.map(|kind| {
            if kind == "completed" {
                QueueEntryStatus::Processed
            } else {
                QueueEntryStatus::Aborted
            }
        }))
    }
}

/// A cold boot also owns the original dispatch. Check before the open-attempt
/// recovery can make its Dequeued source runnable.
fn startup_operator_dispatch_uncertain_tx(
    tx: &Transaction<'_>,
    turn: &TurnRecord,
    terminal_sources: &mut StartupTerminalLookups,
) -> Result<bool> {
    let Some(source) = turn
        .trigger
        .as_ref()
        .filter(|trigger| trigger.kind == crate::types::MessageKind::OperatorPrompt)
        .and_then(|trigger| trigger.message_id.as_deref())
    else {
        return Ok(false);
    };
    let actual_dispatch = turn.operator_dispatch_fenced
        || holon_storage::dispatch_memory::has_checkpoint_for_source_on(
            tx,
            &turn.agent_id,
            &turn.turn_id,
            source,
        )?;
    if !actual_dispatch
        || super::dispatch_memory::operator_dispatch_can_replay_tx(tx, turn)?
        || terminal_sources
            .lookup(tx, &turn.agent_id, source)?
            .is_some()
    {
        return Ok(false);
    }
    // A persisted result or failure already owns settlement for this source.
    Ok(tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM briefs
          WHERE agent_id=?1 AND message_id=?2 AND kind IN ('result', 'failure'))",
        params![turn.agent_id, source],
        |row| row.get(0),
    )?)
}

fn startup_claim_recovery_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    attempt_id: &str,
    recovered_at: chrono::DateTime<Utc>,
    terminal_sources: &mut StartupTerminalLookups,
) -> Result<(
    Option<crate::domain::execution_protocol::ExecutionProtocolCommand>,
    Option<(QueueEntryRecord, QueueEntryRecord)>,
)> {
    use crate::runtime::{TaskResultClaimRecovery, TaskResultClaimRecoveryAuthority};
    let state = execution_protocol_repository::load_state_tx(tx, agent_id)?;
    let attempt = &state.attempts[attempt_id];
    let source_message_id = attempt.source_message_id.as_deref().or_else(|| {
        use crate::domain::execution_protocol::ExecutionSourceIdentity;
        match &attempt.source.identity {
            ExecutionSourceIdentity::QueueMessage { message_id }
            | ExecutionSourceIdentity::InternalFollowup { message_id } => Some(message_id.as_str()),
            ExecutionSourceIdentity::TaskResult {
                result_message_id, ..
            }
            | ExecutionSourceIdentity::ChildResult {
                result_message_id, ..
            } => Some(result_message_id.as_str()),
            ExecutionSourceIdentity::TriggeredWait {
                trigger_message_id, ..
            } => Some(trigger_message_id.as_str()),
            _ => None,
        }
    });
    let Some(message_id) = source_message_id else {
        return Ok((None, None));
    };
    let queue = tx
        .query_row(
            "SELECT payload_json FROM queue_entries WHERE agent_id = ?1 AND message_id = ?2",
            [agent_id, message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
        .transpose()?;
    if queue
        .as_ref()
        .is_some_and(|entry| entry.status != QueueEntryStatus::Processed)
        && super::current_run_abort::input_aborted_tx(tx, agent_id, message_id)?
    {
        return Ok((
            Some(super::current_run_abort::settle_attempt(
                attempt,
                recovered_at,
            )),
            None,
        ));
    }
    let Some(expected) = queue.filter(|q| q.status == QueueEntryStatus::Dequeued) else {
        return Ok((None, None));
    };
    let message = tx
        .query_row(
            "SELECT payload_json FROM messages WHERE agent_id = ?1 AND message_id = ?2",
            [agent_id, message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<MessageEnvelope>(&payload))
        .transpose()?;
    let delivery = delivery_by_message_id_tx(tx, message_id)?;
    let terminal_status = terminal_sources.lookup(tx, agent_id, message_id)?;
    let terminal = terminal_status.is_some()
        || state.outcomes.values().any(|outcome| outcome.attempt_id == attempt_id)
        || delivery.as_ref().is_some_and(|delivery| delivery.state == AgentMessageDeliveryState::Consumed)
        || tx.query_row("SELECT EXISTS(SELECT 1 FROM briefs WHERE agent_id = ?1 AND message_id = ?2 AND kind IN ('result', 'failure'))", [agent_id, message_id], |row| row.get::<_, bool>(0))?;
    let mut command = None;
    let status = if terminal {
        terminal_status.unwrap_or(QueueEntryStatus::Processed)
    } else if attempt.source_message_id.as_deref() != Some(message_id) {
        QueueEntryStatus::Quarantined
    } else if attempt.recovery_of_attempt_id.is_some() && !attempt.binding.is_agent_lifecycle() {
        QueueEntryStatus::Quarantined
    } else if let Some(message) = message.as_ref() {
        match attempt.binding.work_item_id() {
            Some(work_item_id) if message.kind == crate::types::MessageKind::TaskResult => {
                let task = message
                    .task_id
                    .as_deref()
                    .map(|id| {
                        tx.query_row(
                            "SELECT payload_json FROM tasks WHERE task_id = ?1",
                            [id],
                            |row| row.get::<_, String>(0),
                        )
                        .optional()?
                        .map(|p| serde_json::from_str::<TaskRecord>(&p))
                        .transpose()
                        .map_err(anyhow::Error::from)
                    })
                    .transpose()?
                    .flatten();
                let work_item = tx.query_row(
                    "SELECT payload_json FROM work_items WHERE agent_id = ?1 AND work_item_id = ?2",
                    [agent_id, work_item_id], |row| row.get::<_, String>(0),
                ).optional()?.map(|p| serde_json::from_str::<WorkItemRecord>(&p)).transpose()?;
                let mut statement =
                    tx.prepare("SELECT payload_json FROM wait_conditions WHERE agent_id = ?1")?;
                let waits = statement
                    .query_map([agent_id], |row| row.get::<_, String>(0))?
                    .map(|row| Ok(serde_json::from_str::<WaitConditionRecord>(&row?)?))
                    .collect::<Result<Vec<_>>>()?;
                if startup_idle_task_result_is_admitted_tx(
                    tx,
                    message,
                    attempt,
                    work_item_id,
                    task.as_ref(),
                    work_item.as_ref(),
                    &waits,
                )? {
                    QueueEntryStatus::Interrupted
                } else {
                    match crate::runtime::exact_task_result_claim_recovery_from_facts(
                        message,
                        attempt,
                        work_item_id,
                        recovered_at,
                        TaskResultClaimRecoveryAuthority::RuntimeTerminatedBootstrap,
                        task.as_ref(),
                        &waits,
                        work_item.as_ref(),
                    )? {
                        TaskResultClaimRecovery::Replayable { transition, .. } => {
                            command = transition.commands.into_iter().next();
                            QueueEntryStatus::Queued
                        }
                        _ => QueueEntryStatus::Quarantined,
                    }
                }
            }
            _ if attempt.recovery_of_attempt_id.is_none()
                && attempt.attempt_id == format!("activation:message:{}", message.id) =>
            {
                if startup_triggered_wait_is_exact_tx(tx, message, attempt)? {
                    QueueEntryStatus::Interrupted
                } else {
                    QueueEntryStatus::Quarantined
                }
            }
            None if attempt.binding.is_agent_lifecycle() => {
                let valid = crate::runtime::scheduler_executor::canonical_lifecycle_scenario_for_attempt(message, attempt)
                    .is_some_and(|scenario| crate::runtime::scheduler_executor::canonical_lifecycle_attempt_lineage_is_valid(
                        &state, message, &scenario, attempt_id,
                    ));
                // Runtime-owned exact recovery has no agent-message delivery.
                let exact_recovery = match &attempt.source.identity {
                    crate::domain::execution_protocol::ExecutionSourceIdentity::TriggeredWait {
                        wait_id,
                        ..
                    } => super::task_result_settlement::exact_waiter_recovery_wait_tx(
                        tx,
                        message,
                        Some(attempt_id),
                    )?
                    .is_some_and(|wait| wait.id == *wait_id),
                    _ => false,
                };
                let valid = valid
                    && (attempt.attempt_id == format!("activation:message:{}", message.id)
                        || exact_recovery
                        || delivery.as_ref().is_some_and(|delivery| {
                            delivery.target_agent_id == agent_id
                                && delivery.activation_id.as_deref() == Some(attempt_id)
                        }));
                if valid && startup_triggered_wait_is_exact_tx(tx, message, attempt)? {
                    QueueEntryStatus::Interrupted
                } else {
                    QueueEntryStatus::Quarantined
                }
            }
            Some(work_item_id)
                if matches!((&message.kind, &message.origin), (crate::types::MessageKind::SystemTick, crate::types::MessageOrigin::System { subsystem }) if subsystem == "work_queue")
                    && message.work_item_id.as_deref() == Some(work_item_id) =>
            {
                QueueEntryStatus::Interrupted
            }
            Some(_) if matches!(&attempt.source.identity, crate::domain::execution_protocol::ExecutionSourceIdentity::TriggeredWait { trigger_message_id, .. } if trigger_message_id == &message.id) => {
                if startup_triggered_wait_is_exact_tx(tx, message, attempt)? {
                    QueueEntryStatus::Interrupted
                } else {
                    QueueEntryStatus::Quarantined
                }
            }
            _ if attempt.attempt_id == format!("activation:message:{}", message.id)
                && matches!(&attempt.source.identity, crate::domain::execution_protocol::ExecutionSourceIdentity::QueueMessage { message_id } | crate::domain::execution_protocol::ExecutionSourceIdentity::InternalFollowup { message_id } if message_id == &message.id) =>
            {
                QueueEntryStatus::Interrupted
            }
            _ => QueueEntryStatus::Quarantined,
        }
    } else {
        QueueEntryStatus::Quarantined
    };
    let mut recovered = expected.clone();
    recovered.status = status;
    recovered.updated_at = recovered_at;
    Ok((command, Some((expected, recovered))))
}

/// An idle admission is a distinct durable grant, not a missing exact waiter.
/// Exclusive startup may preserve only the first canonical source's own row.
fn startup_idle_task_result_is_admitted_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
    owner: &str,
    task: Option<&TaskRecord>,
    work: Option<&WorkItemRecord>,
    waits: &[WaitConditionRecord],
) -> Result<bool> {
    use crate::domain::execution_protocol::ExecutionSourceIdentity;
    let Some(task) = task else { return Ok(false) };
    let Ok(fence) = task.rejoin_fence() else {
        return Ok(false);
    };
    if attempt.attempt_id != format!("activation:message:{}", message.id)
        || attempt.recovery_of_attempt_id.is_some()
        || attempt.source_message_id.as_deref() != Some(message.id.as_str())
        || !matches!(&attempt.source.identity,
            ExecutionSourceIdentity::TaskResult { task_id, result_message_id }
            | ExecutionSourceIdentity::ChildResult { task_id, result_message_id, .. }
                if task_id == &task.id && result_message_id == &message.id)
        || attempt.admitted_fences.rejoin.as_ref() != Some(&fence)
        || task.agent_id != message.agent_id
        || task.effective_work_item_id() != Some(owner)
        || task.parent_message_id.as_deref() != Some(message.id.as_str())
        || message.task_id.as_deref() != Some(task.id.as_str())
        || message.work_item_id.as_deref() != Some(owner)
        || !matches!(&message.origin, crate::types::MessageOrigin::Task { task_id } if task_id == &task.id)
        || message.authority_class != crate::types::AuthorityClass::RuntimeInstruction
        || message.admission_context != Some(crate::types::AdmissionContext::RuntimeOwned)
        || message.delivery_surface != Some(crate::types::MessageDeliverySurface::TaskRejoin)
        || !matches!(
            task.status,
            crate::types::TaskStatus::Completed
                | crate::types::TaskStatus::Failed
                | crate::types::TaskStatus::Cancelled
                | crate::types::TaskStatus::Interrupted
        )
        || !work.is_some_and(|work| {
            work.agent_id == message.agent_id && work.id == owner && work.is_runnable()
        })
        || waits
            .iter()
            .any(|wait| wait.trigger_message_id() == Some(message.id.as_str()))
    {
        return Ok(false);
    }
    // Scalar proof avoids materializing the result body during global recovery.
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_result_settlements
         WHERE agent_id=?1 AND message_id=?2 AND task_id=?3 AND work_item_id=?4
           AND activation_id=?5 AND state='caller_admitted'
           AND rejoin_generation=?6 AND parent_turn_id=?7 AND command_creation_id IS ?8
           AND json_extract(payload_json,'$.agent_id') IS agent_id
           AND json_extract(payload_json,'$.message_id') IS message_id
           AND json_extract(payload_json,'$.task_id') IS task_id
           AND json_extract(payload_json,'$.work_item_id') IS work_item_id
           AND json_extract(payload_json,'$.activation_id') IS activation_id
           AND json_extract(payload_json,'$.state') IS state
           AND json_extract(payload_json,'$.rejoin_generation') IS rejoin_generation
           AND COALESCE(json_extract(payload_json,'$.parent_turn_id'),'') IS parent_turn_id
           AND json_extract(payload_json,'$.command_creation_id') IS command_creation_id
           AND json_extract(payload_json,'$.result_identity') IS result_identity)",
        params![
            message.agent_id,
            message.id,
            task.id,
            owner,
            attempt.attempt_id,
            fence.generation,
            fence.source.parent_turn_id().unwrap_or(""),
            fence.source.command_creation_id()
        ],
        |row| row.get(0),
    )?)
}

fn startup_triggered_wait_is_exact_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
) -> Result<bool> {
    use crate::domain::execution_protocol::ExecutionSourceIdentity;
    let ExecutionSourceIdentity::TriggeredWait {
        wait_id,
        trigger_message_id,
        ..
    } = &attempt.source.identity
    else {
        return Ok(true);
    };
    let wait = tx.query_row(
        "SELECT payload_json FROM wait_conditions WHERE wait_condition_id = ?1 AND agent_id = ?2",
        [wait_id, &attempt.agent_id], |row| row.get::<_, String>(0),
    ).optional()?.map(|payload| serde_json::from_str::<WaitConditionRecord>(&payload)).transpose()?;
    let owner = match attempt.binding.work_item_id() {
        Some(work_item_id) => Some(work_item_id),
        None if attempt.binding.is_agent_lifecycle() => None,
        _ => return Ok(false),
    };
    let exact_ref = match message.source_refs.get("wait_id") {
        Some(source_wait_id) => source_wait_id == wait_id,
        // Immutable scanner sources may predate registration. Only validated
        // task-result recovery sources may use their durable trigger join.
        None => super::task_result_settlement::exact_waiter_recovery_wait_tx(
            tx,
            message,
            Some(&attempt.attempt_id),
        )?
        .is_some_and(|wait| wait.id == *wait_id),
    };
    Ok(wait.is_some_and(|wait| {
        wait.status == WaitConditionStatus::Resolved
            && wait.work_item_id.as_deref() == owner
            && wait.trigger_message_id() == Some(message.id.as_str())
            && trigger_message_id == &message.id
            && exact_ref
    }))
}

fn converge_operator_aborted_inputs_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    recovered_at: chrono::DateTime<Utc>,
) -> Result<OrphanedQueueRecovery> {
    let mut recovery = OrphanedQueueRecovery::default();
    let mut statement = tx.prepare(
        "SELECT payload_json FROM queue_entries
         WHERE status IN ('queued', 'dequeued', 'interrupted')
           AND (?1 IS NULL OR agent_id IN (SELECT value FROM json_each(?1)))
           AND (EXISTS(
             SELECT 1 FROM turn_records t
             WHERE t.agent_id = queue_entries.agent_id
               AND t.trigger_message_id = queue_entries.message_id
               AND t.terminal_kind IN ('interrupted', 'aborted')
               AND json_extract(t.payload_json, '$.terminal.reason') = 'operator_aborted')
           OR EXISTS(
             SELECT 1 FROM current_run_abort_intents i
             WHERE i.agent_id = queue_entries.agent_id
               AND i.source_message_id = queue_entries.message_id))",
    )?;
    let entries = statement
        .query_map([recovery_agent_ids_json], |row| row.get::<_, String>(0))?
        .map(|row| Ok(serde_json::from_str::<QueueEntryRecord>(&row?)?))
        .collect::<Result<Vec<_>>>()?;
    drop(statement);
    for expected in entries {
        let mut recovered = expected.clone();
        recovered.status = QueueEntryStatus::Aborted;
        recovered.updated_at = recovered_at;
        if !compare_and_set_queue_entry_tx(tx, &expected, &recovered)? {
            continue;
        }
        advance_delivery_state_for_message_tx(
            tx,
            &expected.message_id,
            AgentMessageDeliveryState::Failed,
            Some("startup recovery settled operator-aborted input"),
        )?;
        append_audit_event_tx(
            tx,
            Some(&expected.agent_id),
            &AuditEvent {
                id: format!(
                    "audit:operator-aborted-input-settled:{}",
                    expected.message_id
                ),
                event_seq: 0,
                event_log_epoch: String::new(),
                created_at: recovered_at,
                kind: "operator_aborted_input_settled".into(),
                contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                payload_schema_version: 1,
                data: serde_json::json!({
                    "agent_id": &expected.agent_id,
                    "message_id": &expected.message_id,
                    "from_status": format!("{:?}", expected.status),
                }),
            },
        )?;
        recovery.changed += 1;
        if !recovery.recovered_agents.contains(&expected.agent_id) {
            recovery.recovered_agents.push(expected.agent_id.clone());
        }
        recovery.writes.push(recovered);
    }
    Ok(recovery)
}

fn reconcile_orphaned_dequeued_claims_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    recovered_at: chrono::DateTime<Utc>,
) -> Result<OrphanedQueueRecovery> {
    let mut statement = tx.prepare(
        "WITH dequeued_claims AS (
             SELECT q.payload_json,
                    q.agent_id,
                    q.updated_at,
                    q.message_id,
                    EXISTS (
                      SELECT 1
                      FROM execution_protocol_attempts a
                      WHERE a.agent_id = q.agent_id
                        AND (a.attempt_id = 'activation:message:' || q.message_id
                             OR (a.lifecycle_state = 'open'
                                 AND json_extract(a.payload_json, '$.source_message_id') = q.message_id))
                    ) AS has_attempt,
                    EXISTS (
                      SELECT 1
                      FROM agent_identities i
                      WHERE i.agent_id = q.agent_id
                        AND i.status = 'active'
                    ) AS identity_active
             FROM queue_entries q
             WHERE q.status = 'dequeued'
               AND (?1 IS NULL OR q.agent_id IN (SELECT value FROM json_each(?1)))
           )
           SELECT payload_json, has_attempt
           FROM dequeued_claims
           WHERE NOT identity_active OR NOT has_attempt
           ORDER BY agent_id, updated_at, message_id",
    )?;
    let candidates = statement
        .query_map([recovery_agent_ids_json], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?
        .map(|row| {
            let (payload, has_attempt) = row?;
            Ok((
                serde_json::from_str::<QueueEntryRecord>(&payload)?,
                has_attempt,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    drop(statement);

    let mut recovery = OrphanedQueueRecovery::default();
    for (expected, has_attempt) in candidates {
        let mut recovered = expected.clone();
        let terminal_kind = tx
            .query_row(
                "SELECT terminal_kind
                         FROM turn_records
                         WHERE agent_id = ?1
                           AND trigger_message_id = ?2
                           AND terminal_kind IS NOT NULL
                         ORDER BY completed_at DESC
                         LIMIT 1",
                rusqlite::params![expected.agent_id, expected.message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let terminal_brief_kind = tx
            .query_row(
                "SELECT kind
                         FROM briefs
                         WHERE agent_id = ?1
                           AND message_id = ?2
                           AND kind IN ('result', 'failure')
                         ORDER BY created_at DESC
                         LIMIT 1",
                rusqlite::params![expected.agent_id, expected.message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let delivered = tx.query_row(
            "SELECT EXISTS(
                         SELECT 1
                         FROM delivery_summaries d
                         JOIN turn_records t
                           ON t.agent_id = d.agent_id
                          AND t.turn_id = d.turn_id
                         WHERE d.agent_id = ?1
                           AND t.trigger_message_id = ?2
                     )",
            rusqlite::params![expected.agent_id, expected.message_id],
            |row| row.get::<_, bool>(0),
        )?;
        let (next_status, reason) = if terminal_kind.as_deref() == Some("completed")
            || terminal_brief_kind.as_deref() == Some("result")
            || delivered
        {
            (
                QueueEntryStatus::Processed,
                "terminal_or_result_completion_evidence",
            )
        } else if terminal_kind.is_some() || terminal_brief_kind.as_deref() == Some("failure") {
            (
                QueueEntryStatus::Aborted,
                "terminal_failure_completion_evidence",
            )
        } else if has_attempt {
            // Deletion window: no active identity owns a runtime that
            // would ever reconcile this claim, so the startup attempt
            // sweep later in the same transaction interrupts the attempt
            // and the claim follows it as interrupted.
            (
                QueueEntryStatus::Interrupted,
                "identity_inactive_attempt_interrupted_at_startup",
            )
        } else {
            (
                QueueEntryStatus::Interrupted,
                "no_execution_attempt_or_completion_evidence",
            )
        };
        recovered.status = next_status.clone();
        recovered.updated_at = recovered_at;
        if !compare_and_set_queue_entry_tx(tx, &expected, &recovered)? {
            continue;
        }
        recovery.changed += 1;
        let event = AuditEvent {
            id: format!("audit:orphaned-queue-claim:{}", expected.message_id),
            event_seq: 0,
            event_log_epoch: String::new(),
            created_at: recovered_at,
            kind: "orphaned_queue_claim_recovered".into(),
            contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
            payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
            payload_schema_version: 1,
            data: serde_json::json!({
                "message_id": expected.message_id,
                "agent_id": expected.agent_id,
                "reason": reason,
                "previous_status": "dequeued",
                "next_status": next_status,
                "terminal_kind": terminal_kind,
                "terminal_brief_kind": terminal_brief_kind,
                "delivery_evidence": delivered,
            }),
        };
        append_audit_event_tx(tx, Some(&recovered.agent_id), &event)?;
        if recovered.status == QueueEntryStatus::Interrupted {
            recovery
                .interrupted_messages
                .insert((recovered.agent_id.clone(), recovered.message_id.clone()));
            recovery.recovered_agents.push(recovered.agent_id.clone());
        }
        recovery.writes.push(recovered);
    }
    recovery.recovered_agents.sort();
    recovery.recovered_agents.dedup();
    Ok(recovery)
}

fn startup_input_recovery_targets_tx(
    tx: &Transaction<'_>,
    agent: &str,
    current_scope: Option<&InputEvidenceScope>,
    original_cleanup: bool,
) -> Result<Vec<crate::runtime::resident_input_evidence::InputEvidenceKey>> {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key,
    };
    let mut keys = BTreeSet::new();
    let mut key_bytes = 0usize;
    let mut add = |key: Key| -> Result<()> {
        if let Some(scope) = current_scope {
            let member = if original_cleanup {
                super::input_evidence_snapshot::existing_cleanup_input_evidence_member_tx(
                    tx, scope, &key,
                )?
            } else {
                super::input_evidence_snapshot::existing_input_evidence_member_tx(tx, scope, &key)?
            };
            if !member {
                return Ok(());
            }
        }
        if !keys.contains(&key) {
            key_bytes = key_bytes
                .checked_add(key.id.len() + 32)
                .context("startup metadata bytes overflow")?;

            keys.insert(key);
        }
        Ok(())
    };
    let mut statement = tx.prepare(
        "SELECT payload_json FROM turn_records WHERE agent_id=?1 AND terminal_kind IS NULL",
    )?;
    for row in statement.query_map([agent], |row| row.get::<_, String>(0))? {
        let turn: TurnRecord = serde_json::from_str(&row?)?;
        anyhow::ensure!(turn.agent_id == agent, "startup Turn scope mismatch");
        add(Key::new(Family::Turn, &turn.turn_id))?;
        if let Some(scope) = current_scope {
            if let Some(id) =
                super::external_command_attempts::pending_id_tx(tx, scope, &turn.turn_id)?
            {
                add(Key::new(Family::ToolExecution, id))?;
            }
        }
        for message in turn.input_message_ids {
            add(Key::new(Family::Message, &message))?;
            let assigned:Option<String>=tx.query_row("SELECT turn_id FROM conversation_input_assignments WHERE agent_id=?1 AND message_id=?2",params![agent,message],|row|row.get(0)).optional()?;
            if let Some(turn) = assigned {
                add(Key::new(Family::Turn, turn))?;
            }
        }
    }
    let mut statement=tx.prepare("SELECT payload_json FROM execution_protocol_attempts WHERE agent_id=?1 AND lifecycle_state IN ('open','interrupted')")?;
    for row in statement.query_map([agent], |row| row.get::<_, String>(0))? {
        let attempt: crate::domain::execution_protocol::ExecutionAttempt =
            serde_json::from_str(&row?)?;
        anyhow::ensure!(attempt.agent_id == agent, "startup Attempt scope mismatch");
        add(Key::new(Family::Attempt, &attempt.attempt_id))?;
        if let Some(message_id) = attempt.source_message_id.as_deref() {
            add(Key::new(Family::Message, message_id))?;
        }
        if let Some(work_item_id) = attempt.binding.work_item_id() {
            add(Key::new(Family::WorkExecution, work_item_id))?;
        }
    }

    Ok(keys.into_iter().collect())
}

impl RuntimeTransitionRepository<'_> {
    fn validate_input_scope_tx(&self, tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
        if let Some(scope) = self.input_scope.as_ref() {
            if let Some(proof) = self.cleanup_input {
                anyhow::ensure!(
                    scope.agent_id == agent_id,
                    "cleanup transition scope mismatch"
                );
                proof.validate_scope_tx(tx, scope)?;
            } else {
                super::input_evidence_writes::validate_input_evidence_scope_tx(
                    tx, scope, agent_id,
                )?;
            }
        }
        Ok(())
    }

    fn validate_input_key_tx(
        &self,
        tx: &Transaction<'_>,
        family: crate::runtime::resident_input_evidence::InputEvidenceFamily,
        id: &str,
    ) -> Result<()> {
        if let Some(scope) = self.input_scope.as_ref() {
            let key = crate::runtime::resident_input_evidence::InputEvidenceKey::new(family, id);
            if let Some(proof) = self.cleanup_input {
                proof.validate_key_tx(tx, &key)?;
            } else {
                super::input_evidence_snapshot::validate_existing_input_evidence_tx(
                    tx, scope, &key,
                )?;
            }
        }
        Ok(())
    }

    fn validate_terminal_input_keys_tx(
        &self,
        tx: &Transaction<'_>,
        turn: &TurnRecord,
    ) -> Result<()> {
        self.validate_input_key_tx(
            tx,
            crate::runtime::resident_input_evidence::InputEvidenceFamily::Turn,
            &turn.turn_id,
        )?;
        if self.input_scope.is_some() && turn.terminal.is_some() {
            let mut statement=tx.prepare("SELECT evidence_id FROM tool_executions WHERE agent_id=?1 AND turn_id=?2 AND json_extract(payload_json,'$.status') IN ('deferred','pending') ORDER BY evidence_id")?;
            let ids = statement
                .query_map(rusqlite::params![turn.agent_id, turn.turn_id], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            for id in ids {
                self.validate_input_key_tx(
                    tx,
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                    &id,
                )?;
            }
        }
        Ok(())
    }

    pub fn commit_agent_posture(
        &self,
        command: &AgentPostureTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.commit_agent_posture_with_started_turn(command, None)
    }

    pub(crate) fn commit_agent_posture_with_started_turn(
        &self,
        command: &AgentPostureTransitionCommand,
        started_turn: Option<&TurnRecord>,
    ) -> Result<TransitionCommit> {
        if let Some(turn) = started_turn {
            anyhow::ensure!(
                turn.agent_id == command.agent_id
                    && Some(&turn.turn_id) == command.agent_state.record.current_turn_id.as_ref()
                    && turn.turn_index == command.agent_state.record.turn_index
                    && turn.terminal.is_none(),
                "started Turn and posture differ"
            );
        }
        anyhow::ensure!(
            command.agent_id == command.agent_state.record.id,
            "agent posture transition identity mismatch"
        );
        self.db
            .transaction(|tx| self.commit_agent_posture_tx(tx, command, started_turn))
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_agent_posture_tx(
        &self,
        tx: &Transaction<'_>,
        command: &AgentPostureTransitionCommand,
        started_turn: Option<&TurnRecord>,
    ) -> Result<TransitionCommit> {
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        if let Some(expected) = command.expected_incarnation {
            let identity = tx
                .query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                    [&command.agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| serde_json::from_str::<crate::types::AgentIdentityRecord>(&payload))
                .transpose()?;
            anyhow::ensure!(
                identity
                    .as_ref()
                    .is_none_or(|identity| identity.incarnation == expected
                        && identity.status != crate::types::AgentRegistryStatus::Deleted),
                "agent mutation identity incarnation is no longer current"
            );
        }
        validate_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        if let Some(turn) = started_turn {
            let incarnation = self
                .input_scope
                .as_ref()
                .map(|scope| scope.identity_incarnation)
                .or(command.expected_incarnation)
                .context("started Turn requires an identity incarnation")?;
            super::turn_start::validate_start_admission_tx(
                tx,
                &command.agent_state.record,
                turn,
                incarnation,
            )?;
            super::turn_start::validate_prepared_turn_index_tx(tx, turn)?;
            self.validate_terminal_input_keys_tx(tx, turn)?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;

        let agent_state_applied = apply_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        if !agent_state_applied && started_turn.is_none() {
            return Ok(TransitionCommit::default());
        }
        if let Some(turn) = started_turn {
            upsert_turn_record_tx(tx, turn)?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        finish_transition_with_cleanup_tx(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
            true,
            &command.agent_id,
            &command.audit_events,
            &[],
            command.fault,
            PostCommitEffects {
                agent_state: Some(command.agent_state.clone()),
                turns: started_turn.into_iter().cloned().collect(),
                ..PostCommitEffects::default()
            },
        )
    }

    #[cfg(test)]
    pub fn commit_queue_head_no_progress(
        &self,
        command: &QueueHeadNoProgressCommand,
    ) -> Result<Option<QueueHeadNoProgressCommit>> {
        let now = Utc::now();
        let audit_event_id = crate::ids::audit_event_id();
        self.db.transaction(|tx| {
            self.commit_queue_head_no_progress_tx(tx, command, now, &audit_event_id)
        })
    }

    fn commit_queue_head_no_progress_tx(
        &self,
        tx: &Transaction<'_>,
        command: &QueueHeadNoProgressCommand,
        now: chrono::DateTime<Utc>,
        audit_event_id: &str,
    ) -> Result<Option<QueueHeadNoProgressCommit>> {
        if command.max_attempts == 0 {
            bail!("queue-head no-progress budget must be non-zero");
        }
        if command.expected.message_id != command.quarantined.message_id
            || command.expected.agent_id != command.quarantined.agent_id
            || command.expected.agent_id != command.agent_id
        {
            bail!("queue-head no-progress identity must remain unchanged");
        }
        if !matches!(
            command.expected.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) || command.quarantined.status != QueueEntryStatus::Quarantined
        {
            bail!("queue-head no-progress requires an active head and quarantined terminal record");
        }

        self.validate_input_scope_tx(tx, &command.agent_id)?;
        let current = tx
            .query_row(
                "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
                [&command.expected.message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
            .transpose()?;
        if current.as_ref() != Some(&command.expected) {
            return Ok(None);
        }

        let previous = tx
            .query_row(
                "SELECT attempts, max_attempts, status, first_reason, first_deferred_at
                 FROM queue_head_no_progress
                 WHERE message_id = ?1",
                [&command.expected.message_id],
                |row| {
                    Ok((
                        row.get::<_, u32>(0)?,
                        row.get::<_, u32>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        if previous
            .as_ref()
            .is_some_and(|(_, _, status, _, _)| status == "quarantined")
        {
            return Ok(None);
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;
        let attempt = previous
            .as_ref()
            .map_or(1, |(attempts, _, _, _, _)| attempts.saturating_add(1));
        let max_attempts = previous
            .as_ref()
            .map_or(command.max_attempts, |(_, max, _, _, _)| *max);
        let first_reason = previous
            .as_ref()
            .map_or(command.reason.as_str(), |(_, _, _, reason, _)| {
                reason.as_str()
            });
        let first_deferred_at = previous
            .as_ref()
            .map_or_else(|| now.to_rfc3339(), |(_, _, _, _, value)| value.clone());
        let quarantined = attempt >= max_attempts;
        let status = if quarantined {
            "quarantined"
        } else {
            "bounded_defer"
        };

        validate_agent_state_mutation_tx(tx, quarantined.then_some(&command.agent_state))?;
        let mut timer_retirement_audits = Vec::new();
        if quarantined
            && !super::repositories::compare_and_set_queue_entry_with_audits_tx(
                tx,
                &command.expected,
                &command.quarantined,
                &mut timer_retirement_audits,
            )?
        {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO queue_head_no_progress (
                message_id, agent_id, attempts, max_attempts, status,
                first_reason, last_reason, first_deferred_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(message_id) DO UPDATE SET
                attempts = excluded.attempts,
                max_attempts = excluded.max_attempts,
                status = excluded.status,
                last_reason = excluded.last_reason,
                updated_at = excluded.updated_at",
            rusqlite::params![
                command.expected.message_id,
                command.agent_id,
                attempt,
                max_attempts,
                status,
                first_reason,
                command.reason,
                first_deferred_at,
                now.to_rfc3339(),
            ],
        )?;
        if quarantined {
            apply_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;
        let event_kind = if quarantined {
            "scheduler_queue_head_quarantined"
        } else {
            "scheduler_queue_head_deferred"
        };
        let mut event = AuditEvent::legacy(
            event_kind,
            serde_json::json!({
                "message_id": command.expected.message_id,
                "agent_id": command.agent_id,
                "reason": command.reason,
                "scenario_class": command.scenario_class,
                "attempt": attempt,
                "max_attempts": max_attempts,
                "queue_disposition": status,
            }),
        );
        event.id = audit_event_id.to_owned();
        event.created_at = now;
        let mut commit = finish_transition_tx(
            tx,
            self.input_scope.as_ref(),
            true,
            &command.agent_id,
            &[event],
            &[],
            command.fault,
            PostCommitEffects {
                scheduling_write_keys: timer_retirement_audits
                    .iter()
                    .map(|event| {
                        Ok(crate::runtime::resident_scheduling::SchedulingKey::wake(
                            event.data["timer_id"]
                                .as_str()
                                .context("Timer retirement omitted Timer ID")?,
                            event.data["message_id"]
                                .as_str()
                                .context("Timer retirement omitted Message ID")?,
                        ))
                    })
                    .collect::<Result<_>>()?,
                agent_state: quarantined.then(|| command.agent_state.clone()),
                removed_queue_message_ids: quarantined
                    .then(|| command.expected.message_id.clone())
                    .into_iter()
                    .collect(),
                notify_scheduler: quarantined,
                ..PostCommitEffects::default()
            },
        )?;
        let mut retirement_events = AuditEventAck::from_events(timer_retirement_audits)?;
        retirement_events.append(&mut commit.effects.audit_events);
        commit.effects.audit_events = retirement_events;
        let outcome = if quarantined {
            QueueHeadNoProgressOutcome::Quarantined {
                attempt,
                max_attempts,
            }
        } else {
            QueueHeadNoProgressOutcome::BoundedDefer {
                attempt,
                max_attempts,
            }
        };
        Ok(Some(QueueHeadNoProgressCommit { outcome, commit }))
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_turn_terminal_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TurnTerminalTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        self.validate_terminal_input_keys_tx(tx, &command.turn_record)?;
        for record in &command.terminal_tool_executions {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                &record.id,
            )?;
        }

        validate_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        validate_terminal_tool_execution_mutations_tx(
            tx,
            &command.agent_id,
            &command.terminal_tool_executions,
        )?;
        super::current_run_abort::validate_terminal_tx(tx, &command.turn_record)?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;

        let agent_state_applied = apply_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        inject_fault(
            command.fault,
            TransitionFaultPoint::AfterTerminalAgentStateWrite,
        )?;
        let turn_record_applied = tx
            .query_row(
                "SELECT payload_json FROM turn_records WHERE turn_id = ?1",
                [&command.turn_record.turn_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| serde_json::from_str::<TurnRecord>(&payload))
            .transpose()?
            .as_ref()
            != Some(&command.turn_record);
        upsert_turn_record_tx(tx, &command.turn_record)?;
        let mut terminal_tool_execution_applied = false;
        for tool_execution in &command.terminal_tool_executions {
            insert_tool_evidence_tx(tx, tool_execution)?;
            terminal_tool_execution_applied = true;
        }
        let interrupted_tools = interrupt_open_tool_executions_for_terminal_turn_tx(
            tx,
            &command.agent_id,
            &command.turn_record,
        )?;
        terminal_tool_execution_applied |= !interrupted_tools.is_empty();
        inject_fault(
            command.fault,
            TransitionFaultPoint::AfterTerminalTurnRecordWrite,
        )?;
        let applied = agent_state_applied || turn_record_applied || terminal_tool_execution_applied;
        if !applied {
            return Ok(TransitionCommit::default());
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        finish_transition_with_cleanup_tx(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
            applied,
            &command.agent_id,
            &command.audit_events,
            &[],
            command.fault,
            PostCommitEffects {
                agent_state: Some(command.agent_state.clone()),
                turns: vec![command.turn_record.clone()],
                tool_executions: command
                    .terminal_tool_executions
                    .iter()
                    .cloned()
                    .chain(interrupted_tools)
                    .collect(),
                ..PostCommitEffects::default()
            },
        )
    }

    #[cfg(test)]
    pub fn commit_work_item_focus(
        &self,
        command: &WorkItemFocusTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.commit_work_item_focus_internal(
            command,
            &ExecutionProtocolTransition::default(),
            false,
            None,
            false,
        )
    }

    pub(crate) fn commit_agent_deletion_work_item(
        &self,
        command: &WorkItemFocusTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.commit_work_item_focus_internal(
            command,
            &ExecutionProtocolTransition::default(),
            false,
            None,
            true,
        )
    }

    fn commit_work_item_focus_internal(
        &self,
        command: &WorkItemFocusTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        completion_tool_execution: Option<&ToolExecutionRecord>,
        agent_deletion: bool,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_work_item_focus_with_retirement_tx(
                tx,
                command,
                execution_protocol,
                synchronize_execution_protocol,
                completion_tool_execution,
                agent_deletion,
            )
        })
    }

    pub(super) fn commit_work_item_focus_tx(
        &self,
        tx: &Transaction<'_>,
        command: &WorkItemFocusTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        completion_tool_execution: Option<&ToolExecutionRecord>,
    ) -> Result<TransitionCommit> {
        self.commit_work_item_focus_with_retirement_tx(
            tx,
            command,
            execution_protocol,
            synchronize_execution_protocol,
            completion_tool_execution,
            false,
        )
    }

    pub(super) fn commit_work_item_focus_with_retirement_tx(
        &self,
        tx: &Transaction<'_>,
        command: &WorkItemFocusTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        completion_tool_execution: Option<&ToolExecutionRecord>,
        agent_deletion: bool,
    ) -> Result<TransitionCommit> {
        if agent_deletion {
            execution_protocol_repository::validate_agent_deletion_retirement_tx(
                tx,
                &command.agent_id,
            )?;
            anyhow::ensure!(
                command.agent_state.record.id == command.agent_id
                    && command.agent_state.record.current_work_item_id.is_none()
                    && command
                        .agent_state
                        .record
                        .current_turn_work_item_id
                        .is_none()
                    && command
                        .agent_state
                        .record
                        .current_execution_binding
                        .is_none()
                    && command.work_items.iter().all(|mutation| {
                        matches!(mutation, WorkItemMutation::Update { .. })
                            && mutation.record().agent_id == command.agent_id
                            && mutation.record().state != WorkItemState::Open
                    })
                    && command.wait_conditions.is_empty()
                    && command.continuations.iter().all(|frame| {
                        frame.agent_id == command.agent_id
                            && frame.state == WorkItemContinuationState::Cancelled
                    }),
                "agent deletion must release focus and execution ownership without admitting work"
            );
        }
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        for record in &command.brief_evidence {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Brief,
                &record.id,
            )?;
        }
        if let Some(record) = completion_tool_execution {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                &record.id,
            )?;
        }

        for work_item in &command.work_items {
            validate_work_item_mutation_tx(tx, work_item)?;
        }
        for condition in &command.wait_conditions {
            validate_wait_condition_tx(tx, condition)?;
        }
        validate_active_work_item_continuations_tx(
            tx,
            &command.agent_id,
            command.active_continuation_expectations.as_deref(),
            &command.continuations,
        )?;
        for continuation in &command.continuations {
            validate_work_item_continuation_tx(
                tx,
                continuation,
                &command.continuation_expectations,
            )?;
        }
        validate_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        validate_focus_target_tx(tx, &command.agent_state.record)?;
        let execution_protocol = if synchronize_execution_protocol {
            execution_protocol_repository::synchronize_work_item_revisions_tx(
                tx,
                &command.agent_id,
                execution_protocol,
                &command.work_items,
            )?
        } else {
            execution_protocol.clone()
        };
        if let Some(tool_execution) = completion_tool_execution {
            let completion = CompletionTransition {
                requires_execution_continuation: false,
                work_items: command.work_items.clone(),
                wait_conditions: command.wait_conditions.clone(),
                continuation_expectations: command.continuation_expectations.clone(),
                continuations: command.continuations.clone(),
                tool_execution: tool_execution.clone(),
                index_changes: command.index_changes.clone(),
            };
            validate_completion_transition_tx(tx, &command.agent_id, &completion)?;
            validate_completion_execution_commands(&completion, &execution_protocol.commands)?;
        }
        let execution_protocol = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &command.agent_id,
            execution_protocol.bootstrap.as_ref(),
            &execution_protocol.commands,
            &command.work_items,
            &command.wait_conditions,
            &command.continuations,
        )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;

        let agent_state_applied = apply_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        let mut applied = agent_state_applied;
        let mut work_items = Vec::new();
        for work_item in &command.work_items {
            let work_item_applied = apply_work_item_mutation_tx(tx, work_item)?;
            applied |= work_item_applied;
            if work_item_applied {
                work_items.push(work_item.record().clone());
            }
        }
        let mut wait_condition_writes = WaitConditionWrites::default();
        for condition in &command.wait_conditions {
            let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
            applied |= !writes.wait_ids.is_empty();
            wait_condition_writes.extend(writes)?;
        }
        for continuation in &command.continuations {
            applied |= upsert_work_item_continuation_tx(tx, continuation)?;
        }
        if let Some(tool_execution) = completion_tool_execution {
            applied |= upsert_completion_tool_execution_tx(tx, tool_execution)?;
        }
        if agent_deletion {
            applied |=
                execution_protocol_repository::retire_agent_execution_tx(tx, &command.agent_id)?;
        }
        applied |= execution_protocol
            .as_ref()
            .is_some_and(|prepared| prepared.has_writes());
        if !applied {
            return Ok(TransitionCommit::default());
        }
        let (execution_protocol, input_evidence_delta) =
            execution_protocol_repository::persist_execution_commands_with_cleanup_input_facts_tx(
                tx,
                execution_protocol,
                self.input_scope.as_ref(),
                self.cleanup_input,
            )?;
        for brief in &command.brief_evidence {
            insert_brief_evidence_tx(tx, brief)?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        let commit = finish_transition_with_cleanup_tx(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
            applied,
            &command.agent_id,
            &command.audit_events,
            &command.index_changes,
            command.fault,
            PostCommitEffects {
                agent_state: Some(command.agent_state.clone()),
                work_items,
                wait_condition_writes,
                briefs: command.brief_evidence.clone(),
                tool_executions: completion_tool_execution.into_iter().cloned().collect(),
                execution_protocol,
                input_evidence_delta,
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )?;
        Ok(commit)
    }

    #[cfg(test)]
    pub fn commit_work_item(
        &self,
        command: &WorkItemTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.commit_work_item_internal(command, &ExecutionProtocolTransition::default(), false)
    }

    #[cfg(test)]
    fn commit_work_item_internal(
        &self,
        command: &WorkItemTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_work_item_tx(
                tx,
                command,
                execution_protocol,
                synchronize_execution_protocol,
            )
        })
    }

    pub(super) fn commit_work_item_tx(
        &self,
        tx: &Transaction<'_>,
        command: &WorkItemTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    ) -> Result<TransitionCommit> {
        let record = command.mutation.record().clone();
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        for record in &command.brief_evidence {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Brief,
                &record.id,
            )?;
        }

        validate_work_item_mutation_tx(tx, &command.mutation)?;
        validate_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        let work_items = std::slice::from_ref(&command.mutation);
        let execution_protocol = if synchronize_execution_protocol {
            execution_protocol_repository::synchronize_work_item_revisions_tx(
                tx,
                &command.agent_id,
                execution_protocol,
                work_items,
            )?
        } else {
            execution_protocol.clone()
        };
        let execution_protocol = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &command.agent_id,
            execution_protocol.bootstrap.as_ref(),
            &execution_protocol.commands,
            work_items,
            &[],
            &[],
        )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;
        let mut applied = apply_work_item_mutation_tx(tx, &command.mutation)?;
        let agent_state_applied = apply_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        applied |= agent_state_applied;
        applied |= execution_protocol
            .as_ref()
            .is_some_and(|prepared| prepared.has_writes());
        if !applied {
            return Ok(TransitionCommit::default());
        }
        let (execution_protocol, input_evidence_delta) =
            execution_protocol_repository::persist_execution_commands_with_cleanup_input_facts_tx(
                tx,
                execution_protocol,
                self.input_scope.as_ref(),
                self.cleanup_input,
            )?;
        for brief in &command.brief_evidence {
            insert_brief_evidence_tx(tx, brief)?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;
        let commit = finish_transition_with_cleanup_tx(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
            applied,
            &command.agent_id,
            &command.audit_events,
            &command.index_changes,
            command.fault,
            PostCommitEffects {
                agent_state: command.agent_state.clone(),
                work_items: applied.then_some(record.clone()).into_iter().collect(),
                briefs: command.brief_evidence.clone(),
                execution_protocol,
                input_evidence_delta,
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )?;
        Ok(commit)
    }

    #[cfg(test)]
    pub fn commit_wait(&self, command: &WaitTransitionCommand) -> Result<TransitionCommit> {
        self.commit_wait_with_execution_protocol(command, &ExecutionProtocolTransition::default())
    }

    #[cfg(test)]
    pub fn commit_wait_with_execution_protocol(
        &self,
        command: &WaitTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
    ) -> Result<TransitionCommit> {
        self.commit_wait_with_execution_protocol_and_task_expectation(
            command,
            execution_protocol,
            None,
        )
    }

    #[cfg(test)]
    pub fn commit_wait_with_execution_protocol_and_task_expectation(
        &self,
        command: &WaitTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        task_expectation: Option<&TaskExpectation>,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_wait_tx(tx, command, execution_protocol, task_expectation)
        })
    }

    pub(super) fn commit_wait_tx(
        &self,
        tx: &Transaction<'_>,
        command: &WaitTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        task_expectation: Option<&TaskExpectation>,
    ) -> Result<TransitionCommit> {
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        for work_item in &command.work_items {
            validate_work_item_mutation_tx(tx, work_item)?;
        }
        for condition in &command.wait_conditions {
            validate_wait_condition_tx(tx, condition)?;
        }
        for expected in &command.expected_wait_conditions {
            validate_wait_condition_expectation_tx(tx, expected)?;
        }
        if let Some(task_expectation) = task_expectation {
            validate_task_expectation_tx(tx, task_expectation)?;
        }
        if let Some(timer_wake) = command.timer_wake.as_ref() {
            let valid = tx.query_row(
                "SELECT EXISTS(
                       SELECT 1 FROM timer_wakes w JOIN timers t ON t.timer_id = w.timer_id
                       WHERE w.timer_id = ?1 AND w.message_id = ?2 AND w.fire_count = ?3
                         AND w.status = 'pending' AND t.status IN ('active', 'paused', 'completed'))",
                params![
                    timer_wake.timer_id,
                    timer_wake.message_id,
                    timer_wake.fire_count as i64
                ],
                |row| row.get::<_, bool>(0),
            )?;
            if !valid {
                return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                    "timer_wait",
                    &timer_wake.timer_id,
                )
                .into());
            }
        }
        validate_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        let execution_protocol = execution_protocol_repository::synchronize_work_item_revisions_tx(
            tx,
            &command.agent_id,
            execution_protocol,
            &command.work_items,
        )?;
        let execution_protocol = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &command.agent_id,
            execution_protocol.bootstrap.as_ref(),
            &execution_protocol.commands,
            &command.work_items,
            &command.wait_conditions,
            &[],
        )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;

        let mut applied = admit_wait_task_result_tx(tx, command.task_result_admission.as_ref())?;
        let mut work_items = Vec::new();
        for work_item in &command.work_items {
            let work_item_applied = apply_work_item_mutation_tx(tx, work_item)?;
            applied |= work_item_applied;
            if work_item_applied {
                work_items.push(work_item.record().clone());
            }
        }
        let mut wait_condition_writes = WaitConditionWrites::default();
        for condition in &command.wait_conditions {
            let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
            applied |= !writes.wait_ids.is_empty();
            wait_condition_writes.extend(writes)?;
        }
        let agent_state_applied = apply_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        applied |= agent_state_applied;
        applied |= execution_protocol
            .as_ref()
            .is_some_and(|prepared| prepared.has_writes());
        if !applied {
            return Ok(TransitionCommit::default());
        }
        let (execution_protocol, input_evidence_delta) =
            execution_protocol_repository::persist_execution_commands_with_cleanup_input_facts_tx(
                tx,
                execution_protocol,
                self.input_scope.as_ref(),
                self.cleanup_input,
            )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        finish_transition_with_cleanup_tx(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
            applied,
            &command.agent_id,
            &command.audit_events,
            &command.index_changes,
            command.fault,
            PostCommitEffects {
                agent_state: command.agent_state.clone(),
                work_items,
                wait_condition_writes,
                execution_protocol,
                input_evidence_delta,
                queued_messages: command
                    .task_result_admission
                    .iter()
                    .map(|admission| admission.message.clone())
                    .collect(),
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )
    }

    #[cfg(test)]
    pub fn commit_queue(&self, command: &QueueTransitionCommand) -> Result<TransitionCommit> {
        self.commit_queue_transaction(
            command,
            &ExecutionProtocolTransition::default(),
            None,
            None,
            None,
            &[],
            &[],
            None,
            None,
        )
    }

    #[cfg(test)]
    pub fn commit_queue_with_execution_protocol(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction(
            command,
            execution_protocol,
            None,
            None,
            None,
            &[],
            &[],
            None,
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn commit_scheduler_recovery(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
    ) -> Result<TransitionCommit> {
        self.commit_scheduler_recovery_with_maintenance(command, execution_protocol, None)
    }

    pub(crate) fn commit_scheduler_recovery_with_maintenance(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        maintenance: Option<&crate::runtime_db::OfflineInputMaintenance<'_>>,
    ) -> Result<TransitionCommit> {
        anyhow::ensure!(
            self.input_scope.is_none(),
            "offline recovery cannot borrow a resident scoped facade"
        );
        self.db.transaction(|tx| {
            // Derive the original reducer footprint before any canonical writes.
            let prepared = execution_protocol_repository::validate_execution_commands_tx(
                tx,
                &command.agent_id,
                execution_protocol.bootstrap.as_ref(),
                &execution_protocol.commands,
                &[],
                &[],
                &[],
            )?;
            use crate::runtime::resident_input_evidence::{
                InputEvidenceFamily as Family, InputEvidenceKey as Key,
            };
            let mut keys = prepared
                .as_ref()
                .map(|x| x.input_keys())
                .unwrap_or_default();
            let message_id = match &command.mutation {
                QueueMutation::Consume(record)
                | QueueMutation::Upsert(record)
                | QueueMutation::SettleWithProviderRecovery { record, .. }
                | QueueMutation::CompareAndSet { record, .. }
                | QueueMutation::ParkProviderDispatch { record, .. }
                | QueueMutation::ConsumeSettledTaskResultRecovery { record, .. } => {
                    &record.message_id
                }
            };
            keys.push(Key::new(Family::Message, message_id));
            let input =
                super::input_evidence_snapshot::maintenance::prepare_offline_input_repair_tx(
                    tx,
                    self.db,
                    &command.agent_id,
                    &keys,
                    &execution_protocol.commands,
                    maintenance,
                )?;
            let commit = self.commit_queue_transaction_full_tx(
                tx,
                command,
                execution_protocol,
                None,
                None,
                None,
                None,
                &[],
                &[],
                None,
                DeliverySynchronization::IfAvailable {
                    timer_wakes_available: super::current_schema_version(tx)? >= 62,
                },
                None,
                None,
            )?;
            input.finish_tx(tx)?;
            Ok(commit)
        })
    }

    #[cfg(test)]
    pub fn commit_queue_terminal(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        completion: Option<&CompletionTransition>,
        terminal_tool_executions: &[ToolExecutionRecord],
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction(
            command,
            execution_protocol,
            None,
            None,
            completion,
            terminal_tool_executions,
            &[],
            None,
            task_result_settlement,
        )
    }

    #[cfg(test)]
    pub fn commit_queue_terminal_with_wait(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        wait_registration: &WaitTransitionCommand,
        task_expectation: Option<&TaskExpectation>,
        terminal_tool_executions: &[ToolExecutionRecord],
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction_full(
            command,
            execution_protocol,
            None,
            task_expectation,
            None,
            Some(wait_registration),
            terminal_tool_executions,
            &[],
            None,
            DeliverySynchronization::Required,
            wait_registration.timer_wake.as_ref(),
            task_result_settlement,
        )
    }

    #[cfg(test)]
    pub fn commit_supervised_invocation_admission(
        &self,
        command: &QueueTransitionCommand,
        parent_task: &TaskRecord,
        child_incarnation: u64,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            let Some(task) = supervised_invocation::prepare_admission_tx(
                tx,
                command,
                parent_task,
                child_incarnation,
            )?
            else {
                return Ok(TransitionCommit::default());
            };
            upsert_task_tx(tx, &task)?;
            self.commit_queue_transaction_full_tx(
                tx,
                command,
                &ExecutionProtocolTransition::default(),
                None,
                None,
                None,
                None,
                &[],
                &[],
                None,
                DeliverySynchronization::Required,
                None,
                None,
            )
        })
    }

    #[cfg(test)]
    pub fn commit_queue_with_completion(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        completion: &CompletionTransition,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction(
            command,
            execution_protocol,
            None,
            None,
            Some(completion),
            &[],
            &[],
            None,
            None,
        )
    }

    #[cfg(test)]
    pub fn commit_delivery_admission(
        &self,
        command: &QueueTransitionCommand,
        delivery: &AgentMessageDeliveryRecord,
    ) -> Result<TransitionCommit> {
        let ledger = crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
            crate::config::StateMemoryLimits::default(),
        )?;
        let request = super::task_snapshot::TaskDomainLoadRequest {
            recovery_at: None,
            query: Default::default(),
            capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
            byte_limit: 64 * 1024 * 1024,
            record_limit: 65_536,
        };
        let owner_scope = delivery
            .caller
            .caller_agent_id
            .as_deref()
            .map(|owner| self.db.agent_identities().latest(owner))
            .transpose()?
            .flatten()
            .map(|identity| InputEvidenceScope {
                agent_id: identity.agent_id,
                identity_incarnation: identity.incarnation,
            });
        self.db.transaction(|tx| {
            self.commit_queue_transaction_full_with_task_results_tx(
                tx,
                command,
                &ExecutionProtocolTransition::default(),
                None,
                None,
                None,
                None,
                &[],
                &[],
                Some(delivery),
                DeliverySynchronization::Required,
                None,
                None,
                None,
                Some(super::agent_message_delivery::MessageWaitTaskWriteBudget {
                    owner_scope: owner_scope.clone(),
                    request: &request,
                    ledger: &ledger,
                    memory: None,
                }),
                None,
            )
        })
    }

    #[cfg(test)]
    fn commit_queue_transaction(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction_with_delivery(
            command,
            execution_protocol,
            wait_transition,
            task_expectation,
            completion,
            terminal_tool_executions,
            extra_wait_conditions,
            None,
            DeliverySynchronization::Required,
            timer_wake_claim,
            task_result_settlement,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn commit_queue_transaction_with_delivery(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol_transition: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        delivery: Option<&AgentMessageDeliveryRecord>,
        delivery_synchronization: DeliverySynchronization,
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction_full(
            command,
            execution_protocol_transition,
            wait_transition,
            task_expectation,
            completion,
            None,
            terminal_tool_executions,
            extra_wait_conditions,
            delivery,
            delivery_synchronization,
            timer_wake_claim,
            task_result_settlement,
        )
    }

    #[cfg(test)]
    fn commit_queue_transaction_full(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol_transition: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        wait_registration: Option<&WaitTransitionCommand>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        delivery: Option<&AgentMessageDeliveryRecord>,
        delivery_synchronization: DeliverySynchronization,
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_queue_transaction_full_tx(
                tx,
                command,
                execution_protocol_transition,
                wait_transition,
                task_expectation,
                completion,
                wait_registration,
                terminal_tool_executions,
                extra_wait_conditions,
                delivery,
                delivery_synchronization,
                timer_wake_claim,
                task_result_settlement,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_queue_transaction_full_tx(
        &self,
        tx: &Transaction<'_>,
        command: &QueueTransitionCommand,
        execution_protocol_transition: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        wait_registration: Option<&WaitTransitionCommand>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        delivery: Option<&AgentMessageDeliveryRecord>,
        delivery_synchronization: DeliverySynchronization,
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction_full_with_task_results_tx(
            tx,
            command,
            execution_protocol_transition,
            wait_transition,
            task_expectation,
            completion,
            wait_registration,
            terminal_tool_executions,
            extra_wait_conditions,
            delivery,
            delivery_synchronization,
            timer_wake_claim,
            task_result_settlement,
            None,
            None,
            None,
        )
    }

    fn commit_queue_transaction_full_with_task_results_tx(
        &self,
        tx: &Transaction<'_>,
        command: &QueueTransitionCommand,
        execution_protocol_transition: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        wait_registration: Option<&WaitTransitionCommand>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        delivery: Option<&AgentMessageDeliveryRecord>,
        delivery_synchronization: DeliverySynchronization,
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
        prepared_task_results: Option<
            super::task_result_settlement::PreparedTaskResultMutation<'_, '_>,
        >,
        mut message_wait_budget: Option<
            super::agent_message_delivery::MessageWaitTaskWriteBudget<'_>,
        >,
        phases: Option<&WriteCallbackPhases>,
    ) -> Result<TransitionCommit> {
        // Validate against the same snapshot used for writes. In a DEFERRED
        // attempt a stale read snapshot cannot upgrade to the write lock.
        let mut read_prefix = WriteCallbackPhase::QueuePreflight.start(phases);
        let mut begin_writes = || {
            drop(read_prefix.take());
            if let Some(phases) = phases {
                phases.mark_write_upgrade();
            }
            WriteCallbackPhase::QueueBusiness.start(phases)
        };
        let _evidence_validation_stage =
            crate::diagnostics::attribution::QUEUE_BUSINESS_EVIDENCE_VALIDATION.start();
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        if let Some(turn) = &command.turn_record {
            super::current_run_abort::validate_terminal_tx(tx, turn)?;
        }
        if command.operation == QueueOperation::Settle {
            let record = queue_mutation_record(&command.mutation);
            if super::current_run_abort::input_aborted_tx(
                tx,
                &command.agent_id,
                &record.message_id,
            )? {
                anyhow::ensure!(
                    matches!(
                        &command.mutation,
                        QueueMutation::Upsert(_) | QueueMutation::CompareAndSet { .. }
                    ) && record.status == QueueEntryStatus::Aborted
                        && completion.is_none()
                        && wait_registration.is_none()
                        && wait_transition.is_none()
                        && command.message_evidence.is_empty()
                        && command.brief_evidence.is_empty()
                        && command.transcript_entries.is_empty(),
                    "operator-aborted input cannot commit producer completion or recovery"
                );
            }
        }
        for record in &command.message_evidence {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                &record.id,
            )?;
        }
        for record in &command.transcript_entries {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Transcript,
                &record.id,
            )?;
        }
        for record in &command.brief_evidence {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Brief,
                &record.id,
            )?;
        }
        if let Some(record) = command.turn_record.as_ref() {
            self.validate_terminal_input_keys_tx(tx, record)?;
        }
        for record in terminal_tool_executions {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                &record.id,
            )?;
        }
        if let Some(completion) = completion {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                &completion.tool_execution.id,
            )?;
        }
        drop(_evidence_validation_stage);

        let _delivery_sync_stage =
            crate::diagnostics::attribution::QUEUE_BUSINESS_DELIVERY_SYNC.start();
        let synchronize_delivery = match delivery_synchronization {
            DeliverySynchronization::Required => true,
            DeliverySynchronization::IfAvailable { .. } => tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM sqlite_master
                    WHERE type = 'table' AND name = 'agent_message_deliveries'
                )",
                [],
                |row| row.get::<_, bool>(0),
            )?,
        };
        let synchronize_timer_wakes = match delivery_synchronization {
            DeliverySynchronization::Required => true,
            DeliverySynchronization::IfAvailable {
                timer_wakes_available,
            } => timer_wakes_available,
        };
        anyhow::ensure!(
            synchronize_timer_wakes || timer_wake_claim.is_none(),
            "timer wake claims require runtime db schema 62 or later"
        );
        let delivery = delivery
            .map(|delivery| prepare_delivery_admission_tx(tx, delivery))
            .transpose()?;
        if let Some(decision @ AgentMessageDeliveryAdmissionDecision::Complete { .. }) =
            delivery.as_ref()
        {
            let _business = begin_writes();
            persist_completed_admission_tx(tx, decision)?;
            return Ok(TransitionCommit {
                applied: true,
                effects: Box::new(PostCommitEffects::default()),
                delivery_receipt: Some(decision.receipt()),
            });
        }
        if let Some(AgentMessageDeliveryAdmissionDecision::Queue { record, .. }) = delivery.as_ref()
        {
            validate_delivery_queue_admission(command, record)?;
        }
        let message_wait_write = super::agent_message_delivery::prepare_message_wait_task_write_tx(
            tx,
            delivery.as_ref(),
            message_wait_budget.as_mut(),
        )?;
        validate_queue_operation(command)?;
        validate_queue_mutation_tx(tx, &command.mutation)?;
        if let QueueMutation::ConsumeSettledTaskResultRecovery { source, .. } = &command.mutation {
            // Planning is not authority: owner results, waits and the durable
            // Task generation must still agree in this queue CAS transaction.
            if !super::task_result_settlement::settled_recovery_source_tx(tx, source)? {
                return Ok(TransitionCommit::default());
            }
        }
        let mut scheduling_write_keys = BTreeSet::new();
        // Pausing fences future fires, not incorporation of a committed wake.
        if let Some(timer_wake_claim) = timer_wake_claim {
            let valid = tx.query_row(
                "SELECT EXISTS(
                   SELECT 1 FROM timer_wakes w JOIN timers t ON t.timer_id = w.timer_id
                   WHERE w.timer_id = ?1 AND w.message_id = ?2 AND w.fire_count = ?3
                     AND w.status = 'pending' AND t.status IN ('active', 'paused', 'completed'))",
                params![
                    timer_wake_claim.timer_id,
                    timer_wake_claim.message_id,
                    timer_wake_claim.fire_count as i64
                ],
                |row| row.get::<_, bool>(0),
            )?;
            if !valid {
                return Ok(TransitionCommit::default());
            }
        }
        if let Some(wait_transition) = wait_transition {
            validate_wait_condition_expectation_tx(tx, &wait_transition.expected)?;
            validate_wait_condition_tx(tx, &wait_transition.record)?;
            if let Some(work_item) = wait_transition.work_item.as_ref() {
                validate_work_item_mutation_tx(tx, work_item)?;
            }
        }
        for condition in extra_wait_conditions {
            validate_wait_condition_tx(tx, condition)?;
        }
        if let Some(task_expectation) = task_expectation {
            validate_task_expectation_tx(tx, task_expectation)?;
        }
        if let Some(wait_registration) = wait_registration {
            for work_item in &wait_registration.work_items {
                validate_work_item_mutation_tx(tx, work_item)?;
            }
            for condition in &wait_registration.wait_conditions {
                validate_wait_condition_tx(tx, condition)?;
            }
            for expected in &wait_registration.expected_wait_conditions {
                validate_wait_condition_expectation_tx(tx, expected)?;
            }
        }
        if let Some(completion) = completion {
            validate_completion_transition_tx(tx, &command.agent_id, completion)?;
            if completion.requires_execution_continuation {
                validate_completion_execution_commands(
                    completion,
                    &execution_protocol_transition.commands,
                )?;
            }
            for work_item in &completion.work_items {
                validate_work_item_mutation_tx(tx, work_item)?;
            }
            for condition in &completion.wait_conditions {
                validate_wait_condition_tx(tx, condition)?;
            }
            for continuation in &completion.continuations {
                validate_work_item_continuation_tx(
                    tx,
                    continuation,
                    &completion.continuation_expectations,
                )?;
            }
        }
        validate_terminal_tool_execution_mutations_tx(
            tx,
            &command.agent_id,
            terminal_tool_executions,
        )?;
        let queue_record = queue_mutation_record(&command.mutation);
        let pending_timer_wake: Option<String> = if synchronize_timer_wakes {
            tx.query_row(
                "SELECT w.timer_id FROM timer_wakes w
                 JOIN timers t ON t.timer_id = w.timer_id
                 WHERE w.message_id = ?1 AND t.agent_id = ?2 AND w.status = 'pending'",
                params![queue_record.message_id, command.agent_id],
                |row| row.get(0),
            )
            .optional()?
        } else {
            None
        };
        if synchronize_delivery
            && delivery_by_message_id_tx(tx, &queue_record.message_id)?.is_some_and(|delivery| {
                !matches!(
                    delivery.state,
                    AgentMessageDeliveryState::Queued | AgentMessageDeliveryState::Dispatched
                )
            })
        {
            return Ok(TransitionCommit::default());
        }
        if let QueueMutation::Consume(record) = &command.mutation {
            anyhow::ensure!(
                !super::current_run_abort::input_aborted_tx(
                    tx,
                    &record.agent_id,
                    &record.message_id,
                )?,
                "operator-aborted input cannot be claimed"
            );
            let include_interrupted = match command.operation {
                QueueOperation::Claim => true,
                QueueOperation::Interject => false,
                QueueOperation::Admit
                | QueueOperation::Discard
                | QueueOperation::Requeue
                | QueueOperation::Settle
                | QueueOperation::RepairDrop => {
                    unreachable!("queue operation validation rejects this combination")
                }
            };
            if !crate::runtime_db::repositories::queue_entry_is_claimable_tx(
                tx,
                record,
                include_interrupted,
            )? {
                return Ok(TransitionCommit::default());
            }
        }
        drop(_delivery_sync_stage);
        let _claimable_stage = crate::diagnostics::attribution::QUEUE_BUSINESS_CLAIMABLE.start();
        validate_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        validate_scheduler_claim_work_item_tx(
            tx,
            &command.agent_id,
            command.operation,
            command.scheduler_claim_work_item.as_ref(),
        )?;
        drop(_claimable_stage);
        let final_brief_reply = command
            .turn_record
            .as_ref()
            .map(|turn| {
                super::agent_message_delivery::prepare_final_brief_reply_tx(
                    tx,
                    turn,
                    &command.brief_evidence,
                    &command.transcript_entries,
                )
            })
            .transpose()?
            .flatten();
        let execution_work_items = if let Some(wait_registration) = wait_registration {
            wait_registration.work_items.as_slice()
        } else if let Some(work_item) =
            wait_transition.and_then(|transition| transition.work_item.as_ref())
        {
            std::slice::from_ref(work_item)
        } else {
            completion
                .map(|completion| completion.work_items.as_slice())
                .unwrap_or_default()
        };
        let execution_wait_conditions = if let Some(wait_registration) = wait_registration {
            wait_registration.wait_conditions.as_slice()
        } else if let Some(wait_transition) = wait_transition {
            std::slice::from_ref(&wait_transition.record)
        } else {
            completion
                .map(|completion| completion.wait_conditions.as_slice())
                .unwrap_or_default()
        };
        let mut merged_wait_conditions: Vec<crate::types::WaitConditionRecord>;
        let execution_wait_conditions: &[crate::types::WaitConditionRecord] =
            if extra_wait_conditions.is_empty() {
                execution_wait_conditions
            } else {
                merged_wait_conditions = Vec::with_capacity(
                    execution_wait_conditions.len() + extra_wait_conditions.len(),
                );
                merged_wait_conditions.extend_from_slice(execution_wait_conditions);
                merged_wait_conditions.extend_from_slice(extra_wait_conditions);
                &merged_wait_conditions
            };
        let execution_continuations = completion
            .map(|completion| completion.continuations.as_slice())
            .unwrap_or_default();
        // Every WorkItem mutation must advance its execution registration in this
        // transaction; only wait registration may derive a missing partition.
        let mut advance_only_mutations: Vec<WorkItemMutation> = Vec::new();
        if let Some(work_item) =
            wait_transition.and_then(|transition| transition.work_item.as_ref())
        {
            advance_only_mutations.push(work_item.clone());
        }
        if let Some(completion) = completion {
            advance_only_mutations.extend(completion.work_items.iter().cloned());
        }
        let _protocol_sync_stage =
            crate::diagnostics::attribution::QUEUE_BUSINESS_PROTOCOL_SYNC.start();
        let advance_synchronized = if advance_only_mutations.is_empty() {
            execution_protocol_transition.clone()
        } else {
            execution_protocol_repository::synchronize_work_item_revisions_opt(
                tx,
                &command.agent_id,
                execution_protocol_transition,
                &advance_only_mutations,
                false,
            )?
        };
        let synchronized_execution_protocol = if let Some(registration) = wait_registration {
            execution_protocol_repository::synchronize_work_item_revisions_tx(
                tx,
                &command.agent_id,
                &advance_synchronized,
                &registration.work_items,
            )?
        } else {
            advance_synchronized
        };
        let execution_protocol_transition = &synchronized_execution_protocol;
        drop(_protocol_sync_stage);
        let _validate_commands_stage =
            crate::diagnostics::attribution::QUEUE_BUSINESS_VALIDATE_COMMANDS.start();
        let execution_protocol = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &command.agent_id,
            execution_protocol_transition.bootstrap.as_ref(),
            &execution_protocol_transition.commands,
            execution_work_items,
            execution_wait_conditions,
            execution_continuations,
        )?;
        if command.operation == QueueOperation::Claim {
            execution_protocol_repository::validate_model_queue_claim_tx(
                tx,
                &command.agent_id,
                &queue_record.message_id,
                execution_protocol.as_ref(),
                execution_work_items,
            )?;
        }
        drop(_validate_commands_stage);
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;
        // Reject an exhausted chain before any target queue or wait writes.
        let mut message_chain = None;
        if let Some(AgentMessageDeliveryAdmissionDecision::Queue {
            record,
            replace_existing,
        }) = delivery.as_ref()
        {
            message_chain = record.message_chain_id.as_deref();
            let exhausted = message_chain
                .map(|chain_id| {
                    super::agent_message_delivery::exhausted_chain_limit_tx(tx, chain_id)
                })
                .transpose()?
                .flatten();
            if let (Some(chain_id), Some(max_deliveries)) = (message_chain, exhausted) {
                let _business = begin_writes();
                let receipt = super::agent_message_delivery::record_chain_budget_rejection_tx(
                    tx,
                    record,
                    *replace_existing,
                    chain_id,
                    max_deliveries,
                )?;
                let audit = AuditEvent::legacy(
                    "agent_message_chain_budget_exhausted",
                    serde_json::json!({
                        "agent_id": command.agent_id,
                        "delivery_id": receipt.delivery_id,
                        "chain_id": chain_id,
                        "max_deliveries": max_deliveries,
                        "reason": "message_chain_budget_exhausted",
                    }),
                );
                let (audit, inserted) = append_audit_event_tx(tx, Some(&command.agent_id), &audit)?;
                return Ok(TransitionCommit {
                    applied: true,
                    effects: Box::new(PostCommitEffects {
                        audit_events: if inserted {
                            vec![AuditEventAck::new(audit)?]
                        } else {
                            Vec::new()
                        },
                        ..Default::default()
                    }),
                    delivery_receipt: Some(receipt),
                });
            }
        }
        let _business = begin_writes();
        let mut trigger_wait_and_enqueue = if command.operation == QueueOperation::Admit
            && !command.message_evidence.is_empty()
        {
            let QueueMutation::Upsert(record) = &command.mutation else {
                unreachable!("queue operation validation requires Admit to use Upsert");
            };
            let [message] = command.message_evidence.as_slice() else {
                bail!(
                    "TriggerWaitAndEnqueue requires exactly one admitted message for queue entry {}",
                    record.message_id
                );
            };
            Some(trigger_wait_and_enqueue_tx(tx, message, record)?)
        } else {
            None
        };
        let mut timer_retirement_audits = Vec::new();
        let mutation_applied = if let Some(result) = trigger_wait_and_enqueue.as_ref() {
            result.applied()
        } else {
            match &command.mutation {
                QueueMutation::Consume(record) => match command.operation {
                    QueueOperation::Claim => try_claim_queued_message_tx(tx, record)?,
                    QueueOperation::Interject => try_interject_queued_message_tx(tx, record)?,
                    QueueOperation::Admit
                    | QueueOperation::Discard
                    | QueueOperation::Requeue
                    | QueueOperation::Settle
                    | QueueOperation::RepairDrop => {
                        unreachable!("queue operation validation rejects this combination")
                    }
                },
                QueueMutation::Upsert(record)
                | QueueMutation::SettleWithProviderRecovery { record, .. } => {
                    super::repositories::upsert_queue_entry_with_audits_tx(
                        tx,
                        record,
                        &mut timer_retirement_audits,
                    )?
                }
                QueueMutation::CompareAndSet { expected, record }
                | QueueMutation::ParkProviderDispatch {
                    expected, record, ..
                }
                | QueueMutation::ConsumeSettledTaskResultRecovery {
                    expected, record, ..
                } => super::repositories::compare_and_set_queue_entry_with_audits_tx(
                    tx,
                    expected,
                    record,
                    &mut timer_retirement_audits,
                )?,
            }
        };
        let suppressed_recovery;
        let command = if let QueueMutation::SettleWithProviderRecovery { record, recovery } =
            &command.mutation
        {
            let turn = command
                .turn_record
                .as_ref()
                .context("provider recovery requires source Turn settlement")?;
            if !mutation_applied
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM turn_records
                     WHERE turn_id = ?1 AND terminal_kind IS NOT NULL)",
                    [&turn.turn_id],
                    |row| row.get::<_, bool>(0),
                )?
            {
                // Queue status alone is not a settlement receipt: exact task
                // result continuations can start from an already processed row.
                // Only a committed terminal for this Turn fences the retry.
                return Ok(TransitionCommit::default());
            }
            if let Some(exhausted) =
                charge_provider_recovery_successor_tx(tx, recovery, turn, &record.message_id)?
            {
                let mut settled = command.clone();
                settled.mutation = QueueMutation::Upsert(record.clone());
                settled
                    .message_evidence
                    .retain(|message| message.id != recovery.id);
                settled
                    .audit_events
                    .retain(|event| event.kind != "recovery_enqueued");
                settled.audit_events.push(exhausted);
                if let Some(state) = settled.agent_state.as_mut() {
                    state.record.pending = state.record.pending.saturating_sub(1);
                }
                suppressed_recovery = settled;
                &suppressed_recovery
            } else {
                command
            }
        } else {
            command
        };
        if !matches!(
            &command.mutation,
            QueueMutation::Upsert(_) | QueueMutation::SettleWithProviderRecovery { .. }
        ) && !mutation_applied
        {
            return Ok(TransitionCommit {
                effects: Box::new(PostCommitEffects {
                    audit_events: trigger_wait_and_enqueue
                        .as_ref()
                        .map(|result| {
                            result
                                .audit_events
                                .iter()
                                .cloned()
                                .map(AuditEventAck::new)
                                .collect::<Result<Vec<_>>>()
                        })
                        .transpose()?
                        .unwrap_or_default(),
                    ..Default::default()
                }),
                ..Default::default()
            });
        }
        if let Some(chain_id) = message_chain {
            let queue_applied = trigger_wait_and_enqueue
                .as_ref()
                .map_or(mutation_applied, |result| result.queue_applied);
            anyhow::ensure!(
                queue_applied,
                "agent message delivery did not apply its queue write"
            );
            super::agent_message_delivery::charge_chain_budget_tx(tx, chain_id)?;
        }
        if let Some(timer_wake_claim) = timer_wake_claim {
            let changed = tx.execute(
                "UPDATE timer_wakes SET status = 'incorporated', updated_at = ?4,
                   incorporated_at = ?4
                 WHERE timer_id = ?1 AND message_id = ?2 AND fire_count = ?3
                   AND status = 'pending'",
                params![
                    timer_wake_claim.timer_id,
                    timer_wake_claim.message_id,
                    timer_wake_claim.fire_count as i64,
                    Utc::now().to_rfc3339(),
                ],
            )?;
            if changed != 1 {
                return Err(anyhow!("timer wake changed during queue claim"));
            }
            scheduling_write_keys.insert(crate::runtime::resident_scheduling::SchedulingKey::wake(
                &timer_wake_claim.timer_id,
                &timer_wake_claim.message_id,
            ));
        }
        if synchronize_delivery {
            advance_delivery_for_queue_transition_tx(tx, command, execution_protocol_transition)?;
        }
        let agent_state_applied = apply_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        if command.operation == QueueOperation::Settle && command.turn_record.is_some() {
            inject_fault(
                command.fault,
                TransitionFaultPoint::AfterTerminalAgentStateWrite,
            )?;
        }
        let execution_protocol_applied = execution_protocol
            .as_ref()
            .is_some_and(|prepared| prepared.has_writes());
        let mut wait_condition_writes = trigger_wait_and_enqueue
            .as_mut()
            .map(TriggerWaitAndEnqueueResult::take_wait_writes)
            .unwrap_or_default();
        let wait_transition_applied = if let Some(wait_transition) = wait_transition {
            let writes = upsert_wait_condition_with_writes_tx(tx, &wait_transition.record)?;
            let applied = !writes.wait_ids.is_empty();
            wait_condition_writes.extend(writes)?;
            applied
        } else {
            false
        };
        let mut wait_registration_work_items = Vec::new();
        let wait_registration_applied = if let Some(wait_registration) = wait_registration {
            let mut applied =
                admit_wait_task_result_tx(tx, wait_registration.task_result_admission.as_ref())?;
            for work_item in &wait_registration.work_items {
                if apply_work_item_mutation_tx(tx, work_item)? {
                    wait_registration_work_items.push(work_item.record().clone());
                    applied = true;
                }
            }
            for condition in &wait_registration.wait_conditions {
                let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
                applied |= !writes.wait_ids.is_empty();
                wait_condition_writes.extend(writes)?;
            }
            applied
        } else {
            false
        };
        let mut extra_wait_conditions_applied = false;
        for condition in extra_wait_conditions {
            let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
            extra_wait_conditions_applied |= !writes.wait_ids.is_empty();
            wait_condition_writes.extend(writes)?;
        }
        let mut wait_work_items = Vec::new();
        let wait_work_item_applied = if let Some(work_item) =
            wait_transition.and_then(|wait_transition| wait_transition.work_item.as_ref())
        {
            let applied = apply_work_item_mutation_tx(tx, work_item)?;
            if applied {
                wait_work_items.push(work_item.record().clone());
            }
            applied
        } else {
            false
        };
        let mut completion_work_items = Vec::new();
        let completion_applied = if let Some(completion) = completion {
            let mut applied = false;
            for work_item in &completion.work_items {
                if apply_work_item_mutation_tx(tx, work_item)? {
                    completion_work_items.push(work_item.record().clone());
                    applied = true;
                }
            }
            for condition in &completion.wait_conditions {
                let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
                applied |= !writes.wait_ids.is_empty();
                wait_condition_writes.extend(writes)?;
            }
            for continuation in &completion.continuations {
                applied |= upsert_work_item_continuation_tx(tx, continuation)?;
            }
            let existing_tool_execution = tx
                .query_row(
                    "SELECT payload_json FROM tool_executions WHERE evidence_id = ?1",
                    [&completion.tool_execution.id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| serde_json::from_str::<ToolExecutionRecord>(&payload))
                .transpose()?;
            if let Some(existing) = existing_tool_execution {
                if existing != completion.tool_execution {
                    anyhow::ensure!(
                        existing.status == crate::types::ToolExecutionStatus::Deferred
                            && completion.tool_execution.status
                                == crate::types::ToolExecutionStatus::Success
                            && existing.agent_id == completion.tool_execution.agent_id
                            && existing.work_item_id == completion.tool_execution.work_item_id
                            && existing.turn_index == completion.tool_execution.turn_index
                            && existing.turn_id == completion.tool_execution.turn_id
                            && existing.tool_name == completion.tool_execution.tool_name
                            && existing.created_at == completion.tool_execution.created_at
                            && existing.authority_class
                                == completion.tool_execution.authority_class
                            && existing.input == completion.tool_execution.input
                            && existing.invocation_surface
                                == completion.tool_execution.invocation_surface,
                        "conflicting CompleteWorkItem tool execution evidence for {}",
                        completion.tool_execution.id
                    );
                    insert_tool_evidence_tx(tx, &completion.tool_execution)?;
                    applied = true;
                }
            } else {
                insert_tool_evidence_tx(tx, &completion.tool_execution)?;
                applied = true;
            }
            applied
        } else {
            false
        };
        let mut terminal_tool_execution_applied = false;
        for tool_execution in terminal_tool_executions {
            insert_tool_evidence_tx(tx, tool_execution)?;
            terminal_tool_execution_applied = true;
        }
        let interrupted_tools = if let Some(turn_record) = command.turn_record.as_ref() {
            interrupt_open_tool_executions_for_terminal_turn_tx(tx, &command.agent_id, turn_record)?
        } else {
            Vec::new()
        };
        terminal_tool_execution_applied |= !interrupted_tools.is_empty();
        let mut applied = mutation_applied
            || agent_state_applied
            || execution_protocol_applied
            || wait_transition_applied
            || wait_registration_applied
            || extra_wait_conditions_applied
            || wait_work_item_applied
            || completion_applied
            || terminal_tool_execution_applied;
        let mut task_write_keys = BTreeSet::new();
        if let Some(prepared) = prepared_task_results {
            anyhow::ensure!(
                task_result_settlement.is_some(),
                "Queue omitted frozen Result settlement"
            );
            let ack = prepared.execute()?;
            use super::task_result_settlement::TaskResultWriteOutcome;
            let TaskResultWriteOutcome::Count(count) = ack.outcome else {
                bail!("Queue Result settlement returned a different operation")
            };
            applied |= count > 0;
            task_write_keys.extend(ack.actual_result_ids.into_iter().map(|id| {
                crate::runtime::resident_task::TaskKey::new(
                    crate::runtime::resident_task::TaskFamily::ResultSettlement,
                    id,
                )
            }));
        } else if let Some(settlement) = task_result_settlement {
            // Explicit legacy/test adapter. Online prepared callers pass the
            // original finite selection above and retain its actual footprint.
            applied |= crate::runtime_db::task_result_settlement::settle_activation_tx(
                tx,
                &command.agent_id,
                &settlement.activation_id,
                settlement.disposition,
                settlement.settled_at,
            )? > 0;
        }
        if let Some(decision) = delivery.as_ref() {
            persist_queued_admission_tx(tx, decision, message_wait_write.as_ref())?;
            applied = true;
        }
        let mut message_index_changes = Vec::new();
        if let Some(result) = trigger_wait_and_enqueue.as_ref() {
            if result.message_inserted {
                message_index_changes.push(RuntimeIndexChange::for_message(&result.message));
            }
            applied |= result.applied();
            let _ = &result.outcome;
        } else {
            for message in &command.message_evidence {
                let (message, inserted) = append_message_tx(tx, message)?;
                if inserted {
                    applied = true;
                    message_index_changes.push(RuntimeIndexChange::for_message(&message));
                }
            }
        }
        if !applied {
            return Ok(TransitionCommit::default());
        }
        if let Some(turn_record) = command.turn_record.as_ref() {
            upsert_turn_record_tx(tx, turn_record)?;
            if command.operation == QueueOperation::Settle {
                inject_fault(
                    command.fault,
                    TransitionFaultPoint::AfterTerminalTurnRecordWrite,
                )?;
            }
        }
        if let QueueMutation::SettleWithProviderRecovery { recovery, .. } = &command.mutation {
            upsert_queue_entry_tx(
                tx,
                &QueueEntryRecord {
                    message_id: recovery.id.clone(),
                    agent_id: recovery.agent_id.clone(),
                    priority: recovery.priority.clone(),
                    status: QueueEntryStatus::Queued,
                    created_at: recovery.created_at,
                    updated_at: recovery.created_at,
                },
            )?;
        }
        let (execution_protocol, input_evidence_delta) =
            execution_protocol_repository::persist_queue_execution_commands_tx(
                tx,
                execution_protocol,
                self.input_scope.as_ref(),
                self.cleanup_input,
            )?;
        if command.operation == QueueOperation::Settle {
            if let Some(turn_record) = command.turn_record.as_ref() {
                for execution_command in &execution_protocol_transition.commands {
                    if let crate::domain::execution_protocol::ExecutionProtocolCommand::Settle(
                        settlement,
                    ) = execution_command
                    {
                        let changed = crate::runtime_db::task_result_settlement::pause_local_dispatch_rejected_tx(
                            tx,
                            queue_record,
                            turn_record,
                            &settlement.outcome.attempt_id,
                            task_result_settlement,
                        )?;
                        task_write_keys.extend(changed.into_iter().map(|id| {
                            crate::runtime::resident_task::TaskKey::new(
                                crate::runtime::resident_task::TaskFamily::ResultSettlement,
                                id,
                            )
                        }));
                    }
                }
            }
        }
        for entry in &command.transcript_entries {
            append_transcript_entry_tx(tx, entry)?;
        }
        for brief in &command.brief_evidence {
            insert_brief_evidence_tx(tx, brief)?;
        }
        // Attempt/Turn settlements must be durable before retiring their wake.
        if synchronize_timer_wakes {
            super::repositories::retire_terminal_timer_wake_with_audits_tx(
                tx,
                queue_record,
                queue_record.updated_at,
                &mut timer_retirement_audits,
            )?;
        }
        if let Some(timer_id) = pending_timer_wake {
            let retired: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM timer_wakes
                 WHERE timer_id = ?1 AND message_id = ?2 AND status = 'cancelled')",
                params![timer_id, queue_record.message_id],
                |row| row.get(0),
            )?;
            if retired {
                scheduling_write_keys.insert(
                    crate::runtime::resident_scheduling::SchedulingKey::wake(
                        &timer_id,
                        &queue_record.message_id,
                    ),
                );
            }
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;
        let mut index_changes = wait_registration
            .map(|transition| transition.index_changes.clone())
            .or_else(|| wait_transition.map(|transition| transition.index_changes.clone()))
            .or_else(|| completion.map(|completion| completion.index_changes.clone()))
            .unwrap_or_default();
        index_changes.extend(super::agent_message_delivery::commit_final_brief_reply_tx(
            tx,
            final_brief_reply,
        )?);
        index_changes.extend(message_index_changes);
        let mut commit = finish_transition_with_cleanup_tx(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
            applied,
            &command.agent_id,
            &command.audit_events,
            &index_changes,
            command.fault,
            PostCommitEffects {
                scheduling_write_keys,
                task_write_keys,
                agent_state: command.agent_state.clone(),
                wait_condition_writes,
                messages: command.message_evidence.clone(),
                turns: command.turn_record.iter().cloned().collect(),
                tool_executions: terminal_tool_executions
                    .iter()
                    .cloned()
                    .chain(completion.map(|completion| completion.tool_execution.clone()))
                    .chain(interrupted_tools)
                    .collect(),
                briefs: command.brief_evidence.clone(),
                transcript_entries: command.transcript_entries.clone(),
                execution_protocol,
                input_evidence_delta,
                work_items: wait_registration_work_items
                    .into_iter()
                    .chain(wait_work_items)
                    .chain(completion_work_items)
                    .collect(),
                queued_messages: command
                    .message_evidence
                    .iter()
                    .filter(|message| {
                        message.id == queue_record.message_id
                            && queue_record.status == QueueEntryStatus::Queued
                    })
                    .cloned()
                    .chain(
                        wait_registration
                            .and_then(|wait| wait.task_result_admission.as_ref())
                            .map(|admission| admission.message.clone()),
                    )
                    .chain(match &command.mutation {
                        QueueMutation::ParkProviderDispatch { source, .. } => Some(*source.clone()),
                        QueueMutation::SettleWithProviderRecovery { recovery, .. } => {
                            Some(*recovery.clone())
                        }
                        _ => None,
                    })
                    .collect(),
                current_queue_write_ids: mutation_applied
                    .then(|| queue_record.message_id.clone())
                    .into_iter()
                    .chain(match &command.mutation {
                        QueueMutation::SettleWithProviderRecovery { recovery, .. } => {
                            Some(recovery.id.clone())
                        }
                        _ => None,
                    })
                    .collect(),
                removed_queue_message_ids: (!matches!(
                    queue_record.status,
                    QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
                ))
                .then(|| queue_record.message_id.clone())
                .into_iter()
                .collect(),
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )?;
        let mut retirement_events = AuditEventAck::from_events(timer_retirement_audits)?;
        retirement_events.append(&mut commit.effects.audit_events);
        commit.effects.audit_events = retirement_events;
        if let Some(result) = trigger_wait_and_enqueue {
            let mut events = AuditEventAck::from_events(result.audit_events)?;
            events.append(&mut commit.effects.audit_events);
            commit.effects.audit_events = events;
        }
        if let Some(write) = message_wait_write {
            let write_keys = write.task_write_keys().clone();
            let (delta, guards) = write.finish(
                tx,
                message_wait_budget
                    .as_mut()
                    .context("message wait binding omitted original writer budget")?,
            )?;
            if delta.scope.agent_id == command.agent_id {
                anyhow::ensure!(
                    commit.effects.task_delta.is_none(),
                    "message wait binding overlaps another original Task writer"
                );
                commit.effects.task_write_keys.extend(write_keys);
                commit.effects.task_delta = Some(delta);
                commit.effects.task_delta_requires_prepared_domain = true;
            } else {
                commit.effects.related_task_deltas.push(delta);
            }
            commit.effects.task_material_budget_views.extend(guards);
        }
        Ok(TransitionCommit {
            delivery_receipt: delivery.as_ref().map(|decision| decision.receipt()),
            ..commit
        })
    }

    #[cfg(test)]
    pub fn commit_task(&self, command: &TaskTransitionCommand) -> Result<TransitionCommit> {
        self.commit_task_internal(command, &ExecutionProtocolTransition::default(), false)
    }

    #[cfg(test)]
    pub fn commit_task_with_execution_protocol(
        &self,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
    ) -> Result<TransitionCommit> {
        self.commit_task_internal(command, execution_protocol, true)
    }

    #[cfg(test)]
    fn commit_task_internal(
        &self,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_task_tx(
                tx,
                command,
                execution_protocol,
                synchronize_execution_protocol,
            )
        })
    }

    #[cfg(test)]
    pub(super) fn commit_task_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    ) -> Result<TransitionCommit> {
        self.commit_task_metadata_tx(
            tx,
            command,
            execution_protocol,
            synchronize_execution_protocol,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .map(|(value, _)| value)
    }

    pub(super) fn commit_task_at_with_task_results_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        prepared_at: chrono::DateTime<Utc>,
        deletion_id: Option<&str>,
        prepared_task_results: Option<
            super::task_result_settlement::PreparedTaskResultMutation<'_, '_>,
        >,
        original_task_cleanup: Option<
            &super::task_snapshot::OriginalTaskResultCleanupProof<'_, '_, '_>,
        >,
        original_stop: Option<&super::task_stop::TaskStopWriteProof<'_, '_>>,
        original_child: Option<OriginalChildTaskWriteProof<'_, '_, '_, '_>>,
    ) -> Result<(
        TransitionCommit,
        Option<super::input_mutation_receipts::InputTaskDeletionResult>,
    )> {
        anyhow::ensure!(
            command.agent_deletion.is_some() == deletion_id.is_some(),
            "prepared Task deletion metadata is incomplete"
        );
        self.commit_task_metadata_tx(
            tx,
            command,
            execution_protocol,
            synchronize_execution_protocol,
            Some(prepared_at),
            deletion_id,
            prepared_task_results,
            original_task_cleanup,
            original_stop,
            original_child,
        )
    }

    fn commit_task_metadata_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        prepared_at: Option<chrono::DateTime<Utc>>,
        deletion_id: Option<&str>,
        prepared_task_results: Option<
            super::task_result_settlement::PreparedTaskResultMutation<'_, '_>,
        >,
        original_task_cleanup: Option<
            &super::task_snapshot::OriginalTaskResultCleanupProof<'_, '_, '_>,
        >,
        original_stop: Option<&super::task_stop::TaskStopWriteProof<'_, '_>>,
        original_child: Option<OriginalChildTaskWriteProof<'_, '_, '_, '_>>,
    ) -> Result<(
        TransitionCommit,
        Option<super::input_mutation_receipts::InputTaskDeletionResult>,
    )> {
        anyhow::ensure!(
            command.task.agent_id == command.agent_id,
            "task owner does not match transition partition"
        );
        let owner = tx
            .query_row(
                "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                [&command.agent_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| super::repositories::decode_agent_identity_payload(&payload))
            .transpose()?;
        // Runtime monitors can outlive unload and deletion. Fence every
        // task write, including replay, before any result/queue side effect.
        if let Some(proof) = &original_child {
            proof.validate_transaction(tx)?;
        }
        if let Some(proof) = original_task_cleanup {
            proof.validate_task_transition_tx(tx, command)?;
        }
        let original_terminal_cleanup = self.cleanup_input.is_some()
            && self.input_scope.as_ref().is_some_and(|scope| {
                scope.agent_id == command.agent_id
                    && scope.identity_incarnation == command.expected_owner_incarnation
            })
            && command.queue_entry.is_none()
            && command.task_result_settlement.is_none()
            && super::repositories::is_terminal_task_status(&command.task.status)
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?1 AND owner_agent_id=?2)",
                params![command.task.id, command.agent_id],
                |row| row.get::<_, bool>(0),
            )?;
        anyhow::ensure!(
            owner.is_some_and(|owner| {
                owner.incarnation == command.expected_owner_incarnation
                    && (owner.status == crate::types::AgentRegistryStatus::Active
                        || (owner.status == crate::types::AgentRegistryStatus::Deleting
                            && (original_task_cleanup.is_some()
                                || original_terminal_cleanup
                                || (self.cleanup_input.is_some() && original_child.is_some()))))
            }),
            "task owner incarnation fence rejected for agent {} (expected {})",
            command.agent_id,
            command.expected_owner_incarnation
        );
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        for record in &command.message_evidence {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                &record.id,
            )?;
        }

        let interrupted_stop = original_stop
            .map(|proof| proof.interrupted_child_cancellation(tx, &command.task))
            .transpose()?
            .unwrap_or(false);
        if !interrupted_stop {
            validate_task_tx(tx, &command.task)?;
        }
        // Linearize success/failure publication with the target's deletion
        // fence. The caller recomputes cancellation if deletion won.
        if command.queue_entry.is_some() {
            super::agent_message_delivery::validate_message_wait_terminal_tx(tx, &command.task)?;
        }
        if command.queue_entry.is_some()
            && command.task.status != crate::types::TaskStatus::Cancelled
        {
            if let Some(target) = command.task.target() {
                if super::repositories::task_target_is_deleted(tx, &target)? {
                    let terminal: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id = ?1
                             AND status IN ('completed','failed','cancelled','interrupted'))",
                        [&command.task.id],
                        |row| row.get(0),
                    )?;
                    if !terminal {
                        return Err(super::repositories::TaskTargetDeleted.into());
                    }
                }
            }
        }
        if let Some(queue_entry) = command.queue_entry.as_ref() {
            validate_queue_mutation_tx(tx, &QueueMutation::Upsert(queue_entry.clone()))?;
        }
        for work_item in &command.work_items {
            validate_work_item_mutation_tx(tx, work_item)?;
        }
        for expected in &command.expected_wait_conditions {
            validate_wait_condition_expectation_tx(tx, expected)?;
        }
        for condition in &command.wait_conditions {
            validate_wait_condition_tx(tx, condition)?;
        }
        validate_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        let execution_protocol = if synchronize_execution_protocol {
            execution_protocol_repository::synchronize_work_item_revisions_tx(
                tx,
                &command.agent_id,
                execution_protocol,
                &command.work_items,
            )?
        } else {
            execution_protocol.clone()
        };
        let execution_protocol = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &command.agent_id,
            execution_protocol.bootstrap.as_ref(),
            &execution_protocol.commands,
            &command.work_items,
            &command.wait_conditions,
            &[],
        )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;

        let mut trigger_wait_and_enqueue = if let Some(queue_entry) = command.queue_entry.as_ref() {
            let [message] = command.message_evidence.as_slice() else {
                bail!(
                            "TaskResult TriggerWaitAndEnqueue requires exactly one message for queue entry {}",
                            queue_entry.message_id
                        );
            };
            Some(match prepared_at {
                Some(at) => trigger_wait_and_enqueue_at_tx(tx, message, queue_entry, at)?,
                None => trigger_wait_and_enqueue_tx(tx, message, queue_entry)?,
            })
        } else {
            None
        };
        let task_existed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?1)",
            [&command.task.id],
            |row| row.get(0),
        )?;
        let task_applied = if interrupted_stop {
            super::repositories::upsert_interrupted_child_task_stop_tx(
                tx,
                original_stop.expect("validated original Stop"),
                &command.task,
            )?
        } else if let Some(OriginalChildTaskWriteProof::Binding(proof)) = &original_child {
            super::repositories::update_original_child_monitor_binding_tx(tx, proof, &command.task)?
        } else if let Some(OriginalChildTaskWriteProof::Running(proof)) = &original_child {
            super::repositories::update_original_child_running_tx(tx, proof, &command.task)?
        } else {
            upsert_task_tx(tx, &command.task)?
        };
        // A terminal delivery must roll back if its task-row write lost the LWW fence.
        if command.task_result_settlement.is_some() {
            let durable_task = tx
                .query_row(
                    "SELECT payload_json FROM tasks WHERE task_id = ?1",
                    [&command.task.id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| crate::runtime_db::repositories::decode_task_payload(&payload))
                .transpose()?;
            if !durable_task
                .as_ref()
                .is_some_and(|task| crate::runtime::is_terminal_task_status(&task.status))
            {
                bail!(
                    "terminal task result for task {} rejected: the durable task row stays non-terminal ({:?}); the terminal write was fenced off by the updated_at revision",
                    command.task.id,
                    durable_task.as_ref().map(|task| task.status.clone())
                );
            }
        }
        let mut task_write_keys = BTreeSet::new();
        let task_key = crate::runtime::resident_task::TaskKey::new(
            crate::runtime::resident_task::TaskFamily::Task,
            &command.task.id,
        );
        if task_applied {
            task_write_keys.insert(task_key.clone());
        }
        let task_observation_keys: BTreeSet<_> =
            task_existed.then_some(task_key).into_iter().collect();
        let mut applied = task_applied;
        let mut agent_identities = Vec::new();
        let mut deletion_result = None;
        if let Some(request) = command.agent_deletion.as_ref() {
            let (identity, job, created) = match (prepared_at, deletion_id) {
                (Some(at), Some(id)) => {
                    crate::runtime_db::repositories::ensure_agent_deletion_at_tx(
                        tx, request, id, at,
                    )?
                }
                _ => ensure_agent_deletion_tx(tx, request)?,
            };
            agent_identities.push(identity.clone());
            deletion_result = Some(super::input_mutation_receipts::InputTaskDeletionResult {
                identity,
                job,
                created,
            });
            applied |= created;
        }
        if let Some(prepared) = prepared_task_results {
            anyhow::ensure!(
                command.task_result_settlement.is_some(),
                "Task omitted frozen Result intent"
            );
            let ack = match original_task_cleanup {
                Some(proof) => prepared.execute_original_task_cleanup(proof)?,
                None => prepared.execute()?,
            };
            use super::task_result_settlement::TaskResultWriteOutcome;
            let TaskResultWriteOutcome::Changed(changed) = ack.outcome else {
                bail!("Task pending Result returned a different operation")
            };
            applied |= changed;
            task_write_keys.extend(ack.actual_result_ids.into_iter().map(|id| {
                crate::runtime::resident_task::TaskKey::new(
                    crate::runtime::resident_task::TaskFamily::ResultSettlement,
                    id,
                )
            }));
        } else if let Some(settlement) = command.task_result_settlement.as_ref() {
            applied |=
                crate::runtime_db::task_result_settlement::upsert_pending_tx(tx, settlement)?;
        }
        if let Some(result) = trigger_wait_and_enqueue.as_ref() {
            applied |= result.applied();
        }
        let mut work_items = Vec::new();
        for work_item in &command.work_items {
            let work_item_applied = apply_work_item_mutation_tx(tx, work_item)?;
            applied |= work_item_applied;
            if work_item_applied {
                work_items.push(work_item.record().clone());
            }
        }
        let mut wait_condition_writes = trigger_wait_and_enqueue
            .as_mut()
            .map(TriggerWaitAndEnqueueResult::take_wait_writes)
            .unwrap_or_default();
        for condition in &command.wait_conditions {
            let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
            applied |= !writes.wait_ids.is_empty();
            wait_condition_writes.extend(writes)?;
        }
        let agent_state_applied = apply_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        applied |= agent_state_applied;
        let mut message_index_changes = Vec::new();
        if let Some(result) = trigger_wait_and_enqueue.as_ref() {
            if result.message_inserted {
                message_index_changes.push(RuntimeIndexChange::for_message(&result.message));
            }
            let _ = &result.outcome;
        } else {
            for message in &command.message_evidence {
                let (message, inserted) = append_message_tx(tx, message)?;
                if inserted {
                    applied = true;
                    message_index_changes.push(RuntimeIndexChange::for_message(&message));
                }
            }
        }
        applied |= command.commit_on_idempotent;
        applied |= execution_protocol
            .as_ref()
            .is_some_and(|prepared| prepared.has_writes());
        if !applied {
            return Ok((
                TransitionCommit {
                    effects: Box::new(PostCommitEffects {
                        task_write_keys,
                        task_observation_keys,
                        audit_events: trigger_wait_and_enqueue
                            .as_ref()
                            .map(|result| {
                                result
                                    .audit_events
                                    .iter()
                                    .cloned()
                                    .map(AuditEventAck::new)
                                    .collect::<Result<Vec<_>>>()
                            })
                            .transpose()?
                            .unwrap_or_default(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                deletion_result,
            ));
        }
        let (execution_protocol, input_evidence_delta) =
            execution_protocol_repository::persist_execution_commands_with_cleanup_input_facts_tx(
                tx,
                execution_protocol,
                self.input_scope.as_ref(),
                self.cleanup_input,
            )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        let mut index_changes = command.index_changes.clone();
        index_changes.extend(message_index_changes);
        let mut value = finish_transition_with_cleanup_tx(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
            applied,
            &command.agent_id,
            &command.audit_events,
            &index_changes,
            command.fault,
            PostCommitEffects {
                task_write_keys,
                task_observation_keys,
                agent_state: command.agent_state.clone(),
                agent_identities,
                work_items,
                wait_condition_writes,
                messages: command.message_evidence.clone(),
                execution_protocol,
                input_evidence_delta,
                current_queue_write_ids: command
                    .message_evidence
                    .iter()
                    .map(|message| message.id.clone())
                    .chain(
                        command
                            .queue_entry
                            .iter()
                            .map(|entry| entry.message_id.clone()),
                    )
                    .collect(),
                queued_messages: command
                    .queue_entry
                    .as_ref()
                    .filter(|entry| entry.status == QueueEntryStatus::Queued)
                    .into_iter()
                    .flat_map(|entry| {
                        command
                            .message_evidence
                            .iter()
                            .filter(move |message| message.id == entry.message_id)
                            .cloned()
                    })
                    .collect(),
                tasks: task_applied
                    .then_some(command.task.clone())
                    .into_iter()
                    .collect(),
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )?;
        if let Some(result) = trigger_wait_and_enqueue {
            let mut events = AuditEventAck::from_events(result.audit_events)?;
            events.append(&mut value.effects.audit_events);
            value.effects.audit_events = events;
        }
        Ok((value, deletion_result))
    }
}

pub(super) const WAIT_TRIGGERED_AUDIT_PREFIX: &str = "audit:wait-triggered:";
pub(super) const WAIT_STALE_AUDIT_PREFIX: &str = "audit:wait-trigger-stale:";

pub(super) fn wait_trigger_audit_id(
    message_id: &str,
    wait_id: Option<&str>,
    stale: bool,
) -> String {
    if stale {
        format!("{WAIT_STALE_AUDIT_PREFIX}{message_id}")
    } else if let Some(wait_id) = wait_id {
        format!("{WAIT_TRIGGERED_AUDIT_PREFIX}{message_id}:{wait_id}")
    } else {
        format!("{WAIT_TRIGGERED_AUDIT_PREFIX}{message_id}")
    }
}

pub(super) fn trigger_wait_and_enqueue_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    queue_entry: &QueueEntryRecord,
) -> Result<TriggerWaitAndEnqueueResult> {
    trigger_wait_and_enqueue_with_audit_time_tx(tx, message, queue_entry, None)
}

pub(super) fn trigger_wait_and_enqueue_at_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    queue_entry: &QueueEntryRecord,
    audit_created_at: chrono::DateTime<Utc>,
) -> Result<TriggerWaitAndEnqueueResult> {
    trigger_wait_and_enqueue_with_audit_time_tx(tx, message, queue_entry, Some(audit_created_at))
}

fn trigger_wait_conditions_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    limit: Option<usize>,
) -> Result<Vec<WaitConditionRecord>> {
    let mut statement = tx.prepare(
        "SELECT payload_json FROM wait_conditions
         WHERE agent_id = ?1 AND status IN ('active', 'triggered')
         ORDER BY updated_at DESC, created_at DESC, wait_condition_id DESC LIMIT ?2",
    )?;
    let limit = limit.map(i64::try_from).transpose()?.unwrap_or(-1);
    let mut rows = statement.query(params![agent_id, limit])?;
    let mut conditions = Vec::new();
    while let Some(row) = rows.next()? {
        let payload = row.get_ref(0)?.as_str()?;
        crate::diagnostics::resource_io::admit_json_payload(payload)?;
        crate::diagnostics::resource_io::charge_owned_metadata(
            std::mem::size_of::<WaitConditionRecord>() as u64,
            1,
        )?;
        conditions.push(
            serde_json::from_str(payload)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?,
        );
    }
    Ok(conditions)
}

fn trigger_wait_and_enqueue_with_audit_time_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    queue_entry: &QueueEntryRecord,
    audit_created_at: Option<chrono::DateTime<Utc>>,
) -> Result<TriggerWaitAndEnqueueResult> {
    if message.id != queue_entry.message_id
        || message.agent_id != queue_entry.agent_id
        || queue_entry.status != QueueEntryStatus::Queued
    {
        bail!("TriggerWaitAndEnqueue message and queue entry do not share one admission identity");
    }
    validate_queue_mutation_tx(tx, &QueueMutation::Upsert(queue_entry.clone()))?;
    let existing_admission = tx.query_row(
        "SELECT
            EXISTS(SELECT 1 FROM messages WHERE message_id = ?1)
            OR EXISTS(SELECT 1 FROM queue_entries WHERE message_id = ?1)",
        [&message.id],
        |row| row.get::<_, bool>(0),
    )?;

    let conditions = trigger_wait_conditions_tx(tx, &message.agent_id, None)?;

    let selection = crate::wake_contract::select_wait_to_trigger(message, &conditions)?;
    let mut triggered_waits: Vec<(WaitConditionRecord, crate::wake_contract::WakeMatch<'_>)> =
        Vec::new();
    let outcome = match selection {
        crate::wake_contract::WaitTriggerSelection::Match { condition, wake } => {
            if !wait_generation_matches_tx(tx, message, condition)? {
                crate::diagnostics::resource_io::admit_cloned_value(&condition.id)?;
                TriggerWaitAndEnqueueOutcome::Stale {
                    wait_id: condition.id.clone(),
                }
            } else if condition.status == WaitConditionStatus::Triggered {
                crate::diagnostics::resource_io::admit_cloned_value(&condition.id)?;
                TriggerWaitAndEnqueueOutcome::Duplicate {
                    wait_id: condition.id.clone(),
                }
            } else if existing_admission {
                TriggerWaitAndEnqueueOutcome::DuplicateMessage
            } else {
                let trigger_id =
                    agent_message_reply_trigger_tx(tx, message)?.unwrap_or(&message.id);
                let already_claimed = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id = ?1 AND trigger_message_id = ?2 AND wait_condition_id != ?3)",
                    params![message.agent_id, trigger_id, condition.id], |row| row.get::<_, bool>(0))?;
                if already_claimed {
                    let (message, message_inserted) = append_message_tx(tx, message)?;
                    let queue_applied = upsert_queue_entry_tx(tx, queue_entry)?;
                    return Ok(TriggerWaitAndEnqueueResult {
                        message,
                        message_inserted,
                        queue_applied,
                        wait_applied: false,
                        wait_writes: WaitConditionWrites::default(),
                        audit_events: Vec::new(),
                        existing_audit_events: Vec::new(),
                        outcome: TriggerWaitAndEnqueueOutcome::DuplicateMessage,
                    });
                }
                let wait_id = stage_triggered_wait(
                    &mut triggered_waits,
                    condition,
                    wake,
                    trigger_id,
                    queue_entry.updated_at,
                )?;
                TriggerWaitAndEnqueueOutcome::Triggered { wait_id }
            }
        }
        crate::wake_contract::WaitTriggerSelection::StaleExact { wait_id } => {
            TriggerWaitAndEnqueueOutcome::Stale { wait_id }
        }
        crate::wake_contract::WaitTriggerSelection::NoMatch => {
            TriggerWaitAndEnqueueOutcome::NoMatch
        }
    };

    let (message, message_inserted) = append_message_tx(tx, message)?;
    let queue_applied = upsert_queue_entry_tx(tx, queue_entry)?;
    let mut wait_writes = WaitConditionWrites::default();
    let mut audit_events = Vec::new();
    let mut existing_audit_events = Vec::new();
    for (index, (triggered, wake)) in triggered_waits.iter().enumerate() {
        let writes = upsert_wait_condition_with_writes_tx(tx, triggered)?;
        let mut event = AuditEvent::legacy(
            "wait_condition_triggered",
            serde_json::json!({
                "agent_id": message.agent_id,
                "wait_condition_id": triggered.id,
                "trigger_message_id": triggered.trigger_message_id(),
                "work_item_id": triggered.work_item_id,
                "wake_source": wake.source,
                "subject_ref": wake.subject_ref,
            }),
        );
        // Keep the single-wait audit identity stable; extra task waiters
        // triggered by the same result get a per-wait suffix (#3124).
        event.id = wait_trigger_audit_id(
            &message.id,
            (index != 0).then_some(triggered.id.as_str()),
            false,
        );
        if let Some(created_at) = audit_created_at {
            event.created_at = created_at;
        }
        let (event, inserted) = append_audit_event_tx(tx, Some(&message.agent_id), &event)?;
        if inserted {
            audit_events.push(event);
        } else {
            existing_audit_events.push(event);
        }
        wait_writes.extend(writes)?;
    }
    if let TriggerWaitAndEnqueueOutcome::Stale { wait_id } = &outcome {
        let mut event = AuditEvent::legacy(
            "wait_trigger_correlation_stale",
            serde_json::json!({
                "agent_id": message.agent_id,
                "message_id": message.id,
                "wait_condition_id": wait_id,
                "work_item_id": message.work_item_id,
            }),
        );
        event.id = wait_trigger_audit_id(&message.id, None, true);
        if let Some(created_at) = audit_created_at {
            event.created_at = created_at;
        }
        let (event, inserted) = append_audit_event_tx(tx, Some(&message.agent_id), &event)?;
        if inserted {
            audit_events.push(event);
        } else {
            existing_audit_events.push(event);
        }
    }

    Ok(TriggerWaitAndEnqueueResult {
        message,
        message_inserted,
        queue_applied,
        wait_applied: !wait_writes.wait_ids.is_empty(),
        wait_writes,
        audit_events,
        existing_audit_events,
        outcome,
    })
}

fn stage_triggered_wait<'a>(
    staged: &mut Vec<(WaitConditionRecord, crate::wake_contract::WakeMatch<'a>)>,
    condition: &WaitConditionRecord,
    wake: crate::wake_contract::WakeMatch<'a>,
    trigger_id: &str,
    triggered_at: chrono::DateTime<Utc>,
) -> Result<String> {
    crate::diagnostics::resource_io::admit_cloned_value(condition)?;
    let mut triggered = condition.clone();
    crate::diagnostics::resource_io::admit_cloned_value(&trigger_id)?;
    triggered.mark_triggered(trigger_id, triggered_at);
    // The pool and this transition share one transaction, with no intervening writes.
    wait_condition_transition(condition, &triggered)?;
    crate::diagnostics::resource_io::admit_cloned_value(&triggered.id)?;
    let wait_id = triggered.id.clone();
    crate::diagnostics::resource_io::charge_owned_metadata(
        std::mem::size_of::<(WaitConditionRecord, crate::wake_contract::WakeMatch<'_>)>() as u64,
        1,
    )?;
    staged.push((triggered, wake));
    Ok(wait_id)
}

fn agent_message_reply_trigger_tx<'a>(
    tx: &Transaction<'_>,
    message: &'a MessageEnvelope,
) -> Result<Option<&'a str>> {
    let Some(reference) = crate::wake_contract::agent_message_reply_reference(message) else {
        return Ok(None);
    };
    let Some(delivery) = delivery_by_message_id_tx(tx, reference)? else {
        bail!("agent reply reference has no durable delivery");
    };
    if delivery.target_agent_id != message.agent_id
        || delivery.outcome != crate::types::AgentMessageDeliveryOutcome::Accepted
    {
        bail!("agent reply reference is not an accepted same-agent delivery");
    }
    let task_id = message
        .task_id
        .as_deref()
        .expect("validated task reply identity");
    let task: TaskRecord = serde_json::from_str(&tx.query_row(
        "SELECT payload_json FROM tasks WHERE task_id = ?1",
        [task_id],
        |row| row.get::<_, String>(0),
    )?)?;
    let detail = message.metadata.as_ref().and_then(|m| m.get("task_detail"));
    let response_delivery_id = detail
        .and_then(|d| d.get("response_delivery_id"))
        .and_then(serde_json::Value::as_str);
    let Some(crate::types::TaskRecoverySpec::AgentMessageWait {
        target_agent_id,
        after_delivery_rowid: Some(boundary),
        ..
    }) = task.recovery.as_ref()
    else {
        bail!("agent reply reference has no durable request boundary");
    };
    let reply_rowid =
        holon_storage::agent_message_delivery::delivery_rowid_on(tx, &delivery.delivery_id)?;
    if task.agent_id != message.agent_id
        || task.kind != crate::types::TaskKind::AgentMessageWait
        || response_delivery_id != Some(delivery.delivery_id.as_str())
        || delivery.caller.caller_agent_id.as_deref() != Some(target_agent_id.as_str())
        || reply_rowid <= *boundary
    {
        bail!("agent reply reference does not match the durable observation");
    }
    Ok(Some(reference))
}

fn wait_generation_matches_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    condition: &WaitConditionRecord,
) -> Result<bool> {
    let Some(raw_generation) = message.source_refs.get("wait_generation") else {
        return Ok(true);
    };
    let Ok(expected_generation) = raw_generation.parse::<u64>() else {
        return Ok(false);
    };
    let Some(work_item_id) = condition.work_item_id.as_deref() else {
        return Ok(false);
    };
    let state = execution_protocol_repository::load_state_tx(tx, &message.agent_id)?;
    Ok(state.work_items.get(work_item_id).is_some_and(|record| {
        matches!(
            &record.state,
            crate::domain::execution_protocol::WorkItemExecutionState::Waiting {
                generation,
                wait,
            } if *generation == expected_generation && wait.wait_id == condition.id
        )
    }))
}

pub(super) fn validate_wait_condition_expectation_tx(
    tx: &Transaction<'_>,
    expected: &WaitConditionExpectation,
) -> Result<()> {
    let actual = tx
        .query_row(
            "SELECT agent_id, status, updated_at
             FROM wait_conditions
             WHERE wait_condition_id = ?1",
            [&expected.id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let expected_status = crate::runtime_db::repositories::enum_string(&expected.status)?;
    let expected_updated_at = crate::runtime_db::repositories::timestamp(expected.updated_at);
    if actual
        .as_ref()
        .is_none_or(|(agent_id, status, updated_at)| {
            agent_id != &expected.agent_id
                || status != &expected_status
                || updated_at != &expected_updated_at
        })
    {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "wait_condition_trigger",
            &expected.id,
        )
        .into());
    }
    Ok(())
}

fn validate_task_expectation_tx(tx: &Transaction<'_>, expected: &TaskExpectation) -> Result<()> {
    let actual = tx
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id = ?1",
            [&expected.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<TaskRecord>(&payload))
        .transpose()?;
    if actual.as_ref().is_none_or(|task| {
        task.agent_id != expected.agent_id
            || task.work_item_id != expected.work_item_id
            || task.status != expected.status
            || task.updated_at != expected.updated_at
            || task.parent_message_id != expected.result_message_id
    }) {
        return Err(
            RuntimeStateTransitionConflict::concurrent_mutation("task_wait", &expected.id).into(),
        );
    }
    Ok(())
}

/// Resolve the live input scope of an agent inside a writer transaction.
pub(super) fn active_input_scope_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<InputEvidenceScope>> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id=?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let identity: crate::types::AgentIdentityRecord = serde_json::from_str(&payload)?;
    if identity.agent_id == agent_id
        && identity.incarnation > 0
        && identity.status == crate::types::AgentRegistryStatus::Active
    {
        Ok(Some(InputEvidenceScope {
            agent_id: agent_id.to_string(),
            identity_incarnation: identity.incarnation,
        }))
    } else {
        Ok(None)
    }
}

/// The live Current scope of an agent within startup recovery input scopes.
fn startup_current_recovery_scope<'a>(
    scopes: Option<&'a [StartupInputRecoveryScope]>,
    agent_id: &str,
) -> Option<&'a InputEvidenceScope> {
    scopes?.iter().find_map(|scope| match scope {
        StartupInputRecoveryScope::Current(scope) if scope.agent_id == agent_id => Some(scope),
        _ => None,
    })
}

fn finish_transition_tx(
    tx: &Transaction<'_>,
    input_scope: Option<&InputEvidenceScope>,
    applied: bool,
    agent_id: &str,
    audit_events: &[AuditEvent],
    index_changes: &[RuntimeIndexChange],
    fault: Option<TransitionFaultPoint>,
    effects: PostCommitEffects,
) -> Result<TransitionCommit> {
    finish_transition_with_cleanup_tx(
        tx,
        input_scope,
        None,
        applied,
        agent_id,
        audit_events,
        index_changes,
        fault,
        effects,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_transition_with_cleanup_tx(
    tx: &Transaction<'_>,
    input_scope: Option<&InputEvidenceScope>,
    cleanup: Option<&super::input_evidence_snapshot::ExistingAdmissionInputProof>,
    applied: bool,
    agent_id: &str,
    audit_events: &[AuditEvent],
    index_changes: &[RuntimeIndexChange],
    fault: Option<TransitionFaultPoint>,
    mut effects: PostCommitEffects,
) -> Result<TransitionCommit> {
    if !applied {
        return Ok(TransitionCommit::default());
    }

    crate::diagnostics::resource_io::charge_owned_metadata(
        u64::try_from(
            audit_events
                .len()
                .checked_mul(std::mem::size_of::<AuditEventAck>())
                .context("Audit ACK slots overflow")?,
        )?,
        audit_events.len(),
    )?;
    let mut committed_events = Vec::with_capacity(audit_events.len());
    for event in audit_events {
        let (event, inserted) =
            super::evidence::append_audit_event_ack_tx(tx, Some(agent_id), event)?;
        if inserted {
            committed_events.push(event);
        }
    }
    inject_fault(fault, TransitionFaultPoint::AfterAuditWrites)?;
    insert_runtime_index_changes_tx(tx, index_changes)?;
    link_transition_brief_created_events_tx(tx, &effects.briefs, &committed_events)?;
    materialize_committed_input_facts_tx(tx, agent_id, &mut effects)?;
    if let Some(scope) = input_scope {
        if let Some(proof) = cleanup {
            proof.validate_scope_tx(tx, scope)?;
        } else {
            super::input_evidence_writes::validate_input_evidence_scope_tx(tx, scope, agent_id)?;
        }
        use super::input_evidence_snapshot::CanonicalInputEvidence as Fact;
        let mut facts = Vec::new();
        facts.extend(effects.messages.iter().cloned().map(Fact::Message));
        facts.extend(effects.queued_messages.iter().cloned().map(Fact::Message));
        facts.extend(effects.turns.iter().cloned().map(Fact::Turn));
        facts.extend(effects.briefs.iter().cloned().map(Fact::Brief));
        facts.extend(
            effects
                .transcript_entries
                .iter()
                .cloned()
                .map(Fact::Transcript),
        );
        // The canonical writer still temporarily owns full tool evidence. Only
        // its bounded projection survives in the owner/root acknowledgement.
        facts.extend(
            std::mem::take(&mut effects.tool_executions)
                .into_iter()
                .map(Fact::ToolExecution),
        );
        let delta = if let Some(proof) = cleanup {
            super::input_evidence_snapshot::register_committed_cleanup_input_evidence_tx(
                tx, scope, &facts, proof,
            )?
        } else {
            super::input_evidence_snapshot::register_committed_input_evidence_tx(tx, scope, &facts)?
        };
        super::input_evidence_writes::merge_input_evidence_delta(
            &mut effects.input_evidence_delta,
            delta,
        )?;
    }
    inject_fault(fault, TransitionFaultPoint::BeforeCommit)?;

    effects.audit_events = committed_events;
    effects.notify_memory_index = !index_changes.is_empty();
    effects.fault = fault.filter(|point| point.is_post_commit());
    Ok(TransitionCommit {
        applied: true,
        effects: Box::new(effects),
        delivery_receipt: None,
    })
}

fn committed_input_payload_tx<T: serde::de::DeserializeOwned>(
    tx: &Transaction<'_>,
    table: &'static str,
    id_column: &'static str,
    id: &str,
    agent_id: &str,
) -> Result<T> {
    let payload: String = tx
        .query_row(
            &format!("SELECT payload_json FROM {table} WHERE {id_column} = ?1 AND agent_id = ?2"),
            params![id, agent_id],
            |row| row.get(0),
        )
        .with_context(|| format!("reading committed {table} fact {id} for agent {agent_id}"))?;
    serde_json::from_str(&payload).with_context(|| format!("decoding committed {table} fact {id}"))
}

fn materialize_committed_input_facts_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    effects: &mut PostCommitEffects,
) -> Result<()> {
    if let Some(protocol) = effects.execution_protocol.as_ref() {
        anyhow::ensure!(
            protocol.agent_id == agent_id,
            "committed execution protocol does not match transition agent {agent_id}"
        );
    }
    let mut seen = BTreeSet::new();
    effects.messages = effects
        .messages
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(tx, "messages", "evidence_id", &record.id, &record.agent_id)
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.turns = effects
        .turns
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.turn_id.clone())))
        .map(|record| {
            committed_input_payload_tx(
                tx,
                "turn_records",
                "turn_id",
                &record.turn_id,
                &record.agent_id,
            )
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.tool_executions = effects
        .tool_executions
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(
                tx,
                "tool_executions",
                "evidence_id",
                &record.id,
                &record.agent_id,
            )
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.briefs = effects
        .briefs
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(tx, "briefs", "evidence_id", &record.id, &record.agent_id)
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.transcript_entries = effects
        .transcript_entries
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(
                tx,
                "transcript_entries",
                "evidence_id",
                &record.id,
                &record.agent_id,
            )
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.queued_messages = effects
        .queued_messages
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(tx, "messages", "evidence_id", &record.id, &record.agent_id)
        })
        .collect::<Result<_>>()?;
    Ok(())
}

pub(super) fn agent_state_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<AgentState>> {
    super::context_inputs::ContextDurableRead::new(tx, agent_id).owned_state()
}

fn validate_agent_state_mutation_tx(
    tx: &Transaction<'_>,
    mutation: Option<&AgentStateMutation>,
) -> Result<()> {
    let Some(mutation) = mutation else {
        return Ok(());
    };
    if let Some(expected) = mutation.expected.as_ref() {
        let actual = agent_state_tx(tx, &mutation.record.id)?;
        if actual.as_ref() != Some(expected.as_ref())
            && actual.as_ref() != Some(mutation.record.as_ref())
        {
            return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                "agent_state",
                &mutation.record.id,
            )
            .into());
        }
    }
    Ok(())
}

fn validate_focus_target_tx(tx: &Transaction<'_>, state: &AgentState) -> Result<()> {
    let Some(work_item_id) = state.current_work_item_id.as_deref() else {
        return Ok(());
    };
    let target = tx
        .query_row(
            "SELECT agent_id, payload_json FROM work_items WHERE work_item_id = ?1",
            [work_item_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((owner_agent_id, payload_json)) = target else {
        return Err(RuntimeError::not_found(
            "work_item_not_found",
            format!(
                "cannot focus missing work item {work_item_id} for agent {}",
                state.id
            ),
        )
        .with_safe_context("work_item_id", work_item_id)
        .with_safe_context("agent_id", &state.id)
        .into());
    };
    let record: WorkItemRecord = serde_json::from_str(&payload_json)?;
    if owner_agent_id != state.id || record.agent_id != state.id {
        return Err(RuntimeError::policy(
            "work_item_access_denied",
            format!("cannot focus work item {work_item_id} owned by another agent"),
        )
        .with_safe_context("work_item_id", work_item_id)
        .with_safe_context("agent_id", &state.id)
        .into());
    }
    if record.state != WorkItemState::Open {
        return Err(RuntimeError::validation(
            "work_item_completed",
            format!("cannot focus completed work item {work_item_id}"),
        )
        .with_safe_context("work_item_id", work_item_id)
        .into());
    }
    Ok(())
}

fn validate_scheduler_claim_work_item_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    operation: QueueOperation,
    expectation: Option<&SchedulerClaimWorkItemExpectation>,
) -> Result<()> {
    let Some(expectation) = expectation else {
        return Ok(());
    };
    if operation != QueueOperation::Claim {
        return Err(anyhow!(
            "scheduler WorkItem claim guard is only valid for queue claim"
        ));
    }
    let expected = match expectation {
        SchedulerClaimWorkItemExpectation::Snapshot(record)
        | SchedulerClaimWorkItemExpectation::Runnable(record) => record,
    };
    let actual = tx
        .query_row(
            "SELECT payload_json FROM work_items WHERE work_item_id = ?1",
            [&expected.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<WorkItemRecord>(&payload))
        .transpose()?;
    if actual.as_ref() != Some(expected)
        || expected.agent_id != agent_id
        || expected.state != WorkItemState::Open
    {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "scheduler_claim_work_item",
            &expected.id,
        )
        .into());
    }
    // Explicit input and exact waits retain their existing scheduling rules;
    // this expectation only fences the snapshot used by provider planning.
    if matches!(expectation, SchedulerClaimWorkItemExpectation::Snapshot(_)) {
        return Ok(());
    }
    let mut statement = tx.prepare(
        "SELECT payload_json
         FROM wait_conditions
         WHERE agent_id = ?1
           AND work_item_id = ?2
           AND status = 'active'
         ORDER BY created_at ASC, wait_condition_id ASC",
    )?;
    let active_wait_conditions = statement
        .query_map([agent_id, expected.id.as_str()], |row| {
            row.get::<_, String>(0)
        })?
        .map(|row| Ok(serde_json::from_str::<WaitConditionRecord>(&row?)?))
        .collect::<Result<Vec<_>>>()?;
    let is_yielded = tx.query_row(
        "SELECT EXISTS(
               SELECT 1
               FROM work_item_continuations
               WHERE agent_id = ?1
                 AND suspended_work_item_id = ?2
                 AND state = 'active'
             )",
        [agent_id, expected.id.as_str()],
        |row| row.get::<_, bool>(0),
    )?;
    let trigger_delivery_by_id = BTreeMap::new();
    let scheduling = crate::work_item_scheduling::derive_work_item_scheduling(
        crate::work_item_scheduling::WorkItemSchedulingFacts {
            work_item: expected,
            is_current: false,
            is_yielded,
            active_wait_conditions: &active_wait_conditions,
            trigger_delivery_by_id: &trigger_delivery_by_id,
        },
    );
    if scheduling.scheduling_state != WorkItemSchedulingState::Runnable {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "scheduler_claim_work_item",
            &expected.id,
        )
        .into());
    }
    Ok(())
}

fn validate_work_item_continuation_tx(
    tx: &Transaction<'_>,
    incoming: &WorkItemContinuationFrame,
    expectations: &[WorkItemContinuationFrame],
) -> Result<()> {
    let existing = tx
        .query_row(
            "SELECT payload_json FROM work_item_continuations WHERE continuation_id = ?1",
            [&incoming.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<WorkItemContinuationFrame>(&payload))
        .transpose()?;
    if existing.as_ref() == Some(incoming) {
        return Ok(());
    }
    let expected = expectations
        .iter()
        .find(|expected| expected.id == incoming.id);
    if existing.as_ref() != expected {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "work_item_continuation",
            &incoming.id,
        )
        .into());
    }
    if let Some(existing) = existing {
        if existing.agent_id != incoming.agent_id
            || existing.suspended_work_item_id != incoming.suspended_work_item_id
            || existing.active_work_item_id != incoming.active_work_item_id
            || existing.return_policy != incoming.return_policy
            || incoming.updated_at < existing.updated_at
        {
            return Err(anyhow!(
                "work item continuation {} changed before runtime transition commit",
                incoming.id
            ));
        }
    }
    Ok(())
}

fn validate_active_work_item_continuations_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    expected: Option<&[WorkItemContinuationFrame]>,
    incoming: &[WorkItemContinuationFrame],
) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let mut statement = tx.prepare(
        "SELECT payload_json
         FROM work_item_continuations
         WHERE agent_id = ?1 AND state = 'active'
         ORDER BY continuation_id ASC",
    )?;
    let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
    let actual = rows
        .map(|row| {
            serde_json::from_str::<WorkItemContinuationFrame>(&row?).map_err(anyhow::Error::from)
        })
        .collect::<Result<Vec<_>>>()?;
    let actual = actual
        .into_iter()
        .map(|frame| (frame.id.clone(), frame))
        .collect::<BTreeMap<_, _>>();
    let expected = expected
        .iter()
        .cloned()
        .map(|frame| (frame.id.clone(), frame))
        .collect::<BTreeMap<_, _>>();
    let mut committed = expected.clone();
    for frame in incoming {
        if frame.state == WorkItemContinuationState::Active {
            committed.insert(frame.id.clone(), frame.clone());
        } else {
            committed.remove(&frame.id);
        }
    }
    if actual != expected && actual != committed {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "work_item_continuation_topology",
            agent_id,
        )
        .into());
    }
    Ok(())
}

fn validate_terminal_tool_execution_mutations_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    incoming: &[ToolExecutionRecord],
) -> Result<()> {
    for terminal in incoming {
        let wait_success = terminal.tool_name == crate::tool::names::WAIT_FOR
            && terminal.status == crate::types::ToolExecutionStatus::Success;
        anyhow::ensure!(
            terminal.agent_id == agent_id
                && (terminal.status == crate::types::ToolExecutionStatus::Interrupted
                    || wait_success)
                && terminal.completed_at.is_some(),
            "terminal tool execution mutation must be a completed interruption or WaitFor success for the same agent"
        );
        let existing = tx
            .query_row(
                "SELECT payload_json FROM tool_executions WHERE evidence_id = ?1",
                [&terminal.id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| serde_json::from_str::<ToolExecutionRecord>(&payload))
            .transpose()?;
        if existing.is_none() {
            anyhow::ensure!(
                wait_success,
                "deferred tool execution {} is missing",
                terminal.id
            );
            continue;
        }
        let existing = existing.expect("existing tool execution was checked");
        anyhow::ensure!(
            existing.status == crate::types::ToolExecutionStatus::Deferred
                && existing.agent_id == terminal.agent_id
                && existing.work_item_id == terminal.work_item_id
                && existing.turn_index == terminal.turn_index
                && existing.turn_id == terminal.turn_id
                && existing.tool_name == terminal.tool_name
                && existing.created_at == terminal.created_at
                && existing.authority_class == terminal.authority_class
                && existing.input == terminal.input
                && existing.invocation_surface == terminal.invocation_surface,
            "conflicting terminal tool execution mutation for {}",
            terminal.id
        );
    }
    Ok(())
}

fn interrupt_open_tool_executions_for_terminal_turn_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_record: &TurnRecord,
) -> Result<Vec<ToolExecutionRecord>> {
    let Some(terminal) = turn_record.terminal.as_ref() else {
        return Ok(Vec::new());
    };
    let mut statement = tx.prepare(
        "SELECT payload_json
         FROM tool_executions
         WHERE agent_id = ?1 AND turn_id = ?2
           AND json_extract(payload_json,'$.status') IN ('deferred','pending')
         ORDER BY created_at, evidence_id",
    )?;
    let open = statement
        .query_map(rusqlite::params![agent_id, turn_record.turn_id], |row| {
            row.get::<_, String>(0)
        })?
        .map(|row| Ok(serde_json::from_str::<ToolExecutionRecord>(&row?)?))
        .collect::<Result<Vec<_>>>()?;
    drop(statement);

    let reason = terminal
        .reason
        .as_deref()
        .filter(|reason| !reason.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("turn_terminal_{:?}", terminal.kind).to_lowercase());
    let mut interrupted = Vec::new();
    for mut record in open {
        if record.status == crate::types::ToolExecutionStatus::Pending {
            super::external_command_attempts::interrupt(&mut record, terminal.completed_at);
            insert_tool_evidence_tx(tx, &record)?;
            interrupted.push(record);
            continue;
        }
        let completion_request_id = record
            .output
            .pointer("/envelope/result/completion_request_id")
            .cloned();
        record.status = crate::types::ToolExecutionStatus::Interrupted;
        record.completed_at = Some(terminal.completed_at);
        record.duration_ms = terminal
            .completed_at
            .signed_duration_since(record.created_at)
            .num_milliseconds()
            .max(0) as u64;
        record.summary = format!("Interrupted: {reason}");
        record.output = serde_json::json!({
            "disposition": "interrupted",
            "reason": reason,
            "turn_terminal_kind": terminal.kind,
            "completion_request_id": completion_request_id,
        });
        insert_tool_evidence_tx(tx, &record)?;
        interrupted.push(record);
    }
    Ok(interrupted)
}

fn upsert_completion_tool_execution_tx(
    tx: &Transaction<'_>,
    tool_execution: &ToolExecutionRecord,
) -> Result<bool> {
    let existing = tx
        .query_row(
            "SELECT payload_json FROM tool_executions WHERE evidence_id = ?1",
            [&tool_execution.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<ToolExecutionRecord>(&payload))
        .transpose()?;
    if let Some(existing) = existing {
        if existing == *tool_execution {
            return Ok(false);
        }
        anyhow::ensure!(
            existing.status == crate::types::ToolExecutionStatus::Deferred
                && tool_execution.status == crate::types::ToolExecutionStatus::Success
                && existing.agent_id == tool_execution.agent_id
                && existing.work_item_id == tool_execution.work_item_id
                && existing.turn_index == tool_execution.turn_index
                && existing.turn_id == tool_execution.turn_id
                && existing.tool_name == tool_execution.tool_name
                && existing.created_at == tool_execution.created_at
                && existing.authority_class == tool_execution.authority_class
                && existing.input == tool_execution.input
                && existing.invocation_surface == tool_execution.invocation_surface,
            "conflicting CompleteWorkItem tool execution evidence for {}",
            tool_execution.id
        );
    }
    insert_tool_evidence_tx(tx, tool_execution)?;
    Ok(true)
}

fn validate_completion_transition_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    completion: &CompletionTransition,
) -> Result<()> {
    anyhow::ensure!(
        completion.tool_execution.agent_id == agent_id
            && completion.tool_execution.tool_name == crate::tool::names::COMPLETE_WORK_ITEM
            && completion.tool_execution.status == crate::types::ToolExecutionStatus::Success,
        "completion transition requires the committed CompleteWorkItem tool execution"
    );
    anyhow::ensure!(
        completion
            .work_items
            .iter()
            .any(|mutation| mutation.record().state == WorkItemState::Completed),
        "completion transition requires an atomic completed WorkItem mutation"
    );
    for continuation in &completion.continuations {
        let existing = tx
            .query_row(
                "SELECT payload_json FROM work_item_continuations WHERE continuation_id = ?1",
                [&continuation.id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| serde_json::from_str::<WorkItemContinuationFrame>(&payload))
            .transpose()?
            .ok_or_else(|| anyhow!("completion continuation frame is missing"))?;
        let matching_identity = existing.agent_id == agent_id
            && existing.suspended_work_item_id == continuation.suspended_work_item_id
            && existing.active_work_item_id == continuation.active_work_item_id;
        let valid_transition = existing.state == crate::types::WorkItemContinuationState::Active
            && matches!(
                continuation.state,
                crate::types::WorkItemContinuationState::Resumed
                    | crate::types::WorkItemContinuationState::Cancelled
            );
        anyhow::ensure!(
            matching_identity && (valid_transition || existing == *continuation),
            "completion continuation transition is stale or mismatched"
        );
    }
    Ok(())
}

fn validate_completion_execution_commands(
    completion: &CompletionTransition,
    commands: &[crate::domain::execution_protocol::ExecutionProtocolCommand],
) -> Result<()> {
    for continuation in &completion.continuations {
        if continuation.state != crate::types::WorkItemContinuationState::Resumed {
            continue;
        }
        anyhow::ensure!(
            commands.iter().any(|command| matches!(
                command,
                crate::domain::execution_protocol::ExecutionProtocolCommand::ResumeWorkItemContinuation(resume)
                    if resume.continuation_id == continuation.id
                        && resume.work_item_id == continuation.suspended_work_item_id
                        && resume.active_work_item_id == continuation.active_work_item_id
            )),
            "completion continuation requires a matching canonical resume command"
        );
    }
    Ok(())
}

fn apply_agent_state_mutation_tx(
    tx: &Transaction<'_>,
    mutation: Option<&AgentStateMutation>,
) -> Result<bool> {
    let Some(mutation) = mutation else {
        return Ok(false);
    };
    let durable = super::context_inputs::ContextDurableRead::new(tx, &mutation.record.id);
    if let Some(mut stored) = durable.owned_control_state()? {
        // Queue membership is committed by the Queue command.
        stored.pending = mutation.record.pending;
        if stored == *mutation.record {
            return Ok(false);
        }
    }
    upsert_agent_state_tx(tx, mutation.record.as_ref())?;
    Ok(true)
}

/// Compose a repository-owned WorkItem update without creating new execution authority.
pub(super) fn validate_work_item_mutation_tx(
    tx: &Transaction<'_>,
    mutation: &WorkItemMutation,
) -> Result<()> {
    validate_work_item_completion_contract(mutation.record())?;
    match mutation {
        WorkItemMutation::Insert { record }
        | WorkItemMutation::InsertForOperator { record, .. } => {
            if record.revision != 1 {
                return Err(anyhow!(
                    "work item {} insert requires revision 1",
                    record.id
                ));
            }
            let existing = tx
                .query_row(
                    "SELECT payload_json FROM work_items WHERE work_item_id = ?1",
                    [&record.id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(payload) = existing {
                if payload != serde_json::to_string(record)? {
                    insert_new_work_item_tx(tx, record)?;
                }
            }
        }
        WorkItemMutation::Update {
            record,
            expected_revision,
        } => {
            let existing = tx
                .query_row(
                    "SELECT revision, payload_json FROM work_items WHERE work_item_id = ?1",
                    [&record.id],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let Some((actual_revision, payload)) = existing else {
                update_expected_work_item_tx(tx, record, *expected_revision)?;
                return Ok(());
            };
            let existing_record: WorkItemRecord = serde_json::from_str(&payload)?;
            validate_work_item_state_transition(&existing_record, record)?;
            let actual_revision = u64::try_from(actual_revision)?;
            if actual_revision != *expected_revision
                && !(actual_revision == record.revision
                    && payload == serde_json::to_string(record)?)
            {
                update_expected_work_item_tx(tx, record, *expected_revision)?;
            }
        }
    }
    Ok(())
}

fn validate_work_item_completion_contract(record: &WorkItemRecord) -> Result<()> {
    match record.state {
        WorkItemState::Open => {
            anyhow::ensure!(
                record.completion_intent.is_none() && record.result_brief_id.is_none(),
                "open work item {} cannot carry completion binding",
                record.id
            );
        }
        WorkItemState::Completing => {
            let intent = record.completion_intent.as_ref().ok_or_else(|| {
                anyhow!(
                    "completing work item {} requires completion intent",
                    record.id
                )
            })?;
            anyhow::ensure!(
                intent.work_item_id == record.id
                    && matches!(
                        intent.report_state,
                        crate::types::CompletionReportState::Pending
                            | crate::types::CompletionReportState::Missing
                    )
                    && intent.result_brief_id.is_none()
                    && record.result_brief_id.is_none(),
                "completing work item {} has invalid completion intent",
                record.id
            );
        }
        WorkItemState::Completed => {
            let intent = record.completion_intent.as_ref().ok_or_else(|| {
                anyhow!(
                    "completed work item {} requires completion intent",
                    record.id
                )
            })?;
            let result_brief_id = record
                .result_brief_id
                .as_deref()
                .filter(|brief_id| !brief_id.trim().is_empty())
                .ok_or_else(|| {
                    anyhow!("completed work item {} requires result brief", record.id)
                })?;
            anyhow::ensure!(
                intent.work_item_id == record.id
                    && intent.report_state == crate::types::CompletionReportState::Bound
                    && intent.result_brief_id.as_deref() == Some(result_brief_id),
                "completed work item {} has inconsistent completion binding",
                record.id
            );
        }
    }
    Ok(())
}

fn validate_work_item_state_transition(
    existing: &WorkItemRecord,
    incoming: &WorkItemRecord,
) -> Result<()> {
    let allowed = matches!(
        (&existing.state, &incoming.state),
        (
            WorkItemState::Open,
            WorkItemState::Open | WorkItemState::Completing | WorkItemState::Completed
        ) | (
            WorkItemState::Completing,
            WorkItemState::Completing | WorkItemState::Completed
        ) | (WorkItemState::Completed, WorkItemState::Completed)
    );
    anyhow::ensure!(
        allowed,
        "invalid work item lifecycle transition {:?} -> {:?} for {}",
        existing.state,
        incoming.state,
        incoming.id
    );
    Ok(())
}

pub(super) fn apply_work_item_mutation_tx(
    tx: &Transaction<'_>,
    mutation: &WorkItemMutation,
) -> Result<bool> {
    match mutation {
        WorkItemMutation::Insert { record }
        | WorkItemMutation::InsertForOperator { record, .. } => {
            let existing = tx
                .query_row(
                    "SELECT payload_json FROM work_items WHERE work_item_id = ?1",
                    [&record.id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if existing.as_deref() == Some(serde_json::to_string(record)?.as_str()) {
                Ok(false)
            } else {
                let inserted = insert_new_work_item_tx(tx, record)?;
                if inserted {
                    if let WorkItemMutation::InsertForOperator { principal_id, .. } = mutation {
                        super::notifications::record_work_owner(tx, &record.id, principal_id)?;
                    }
                }
                Ok(inserted)
            }
        }
        WorkItemMutation::Update {
            record,
            expected_revision,
        } => update_expected_work_item_tx(tx, record, *expected_revision),
    }
}

fn validate_task_tx(tx: &Transaction<'_>, incoming: &TaskRecord) -> Result<()> {
    let existing = tx
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id = ?1",
            [&incoming.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<TaskRecord>(&payload))
        .transpose()?;
    if let Some(existing) = existing.as_ref() {
        task_transition(existing, incoming)?;
    }
    Ok(())
}

pub(super) fn validate_wait_condition_tx(
    tx: &Transaction<'_>,
    incoming: &WaitConditionRecord,
) -> Result<()> {
    let existing = tx
        .query_row(
            "SELECT payload_json FROM wait_conditions WHERE wait_condition_id = ?1",
            [&incoming.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<WaitConditionRecord>(&payload))
        .transpose()?;
    if let Some(existing) = existing.as_ref() {
        wait_condition_transition(existing, incoming)?;
    }
    if incoming.kind == crate::types::WaitConditionKind::Timer
        && matches!(
            incoming.status,
            WaitConditionStatus::Active | WaitConditionStatus::Triggered
        )
    {
        let valid = tx.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM timers t
               WHERE t.timer_id = ?1 AND t.agent_id = ?2
                 AND (t.status = 'paused'
                   OR (t.status = 'active' AND t.next_fire_at IS NOT NULL)
                   OR (t.status = 'completed' AND EXISTS(
                     SELECT 1 FROM timer_wakes w
                     WHERE w.timer_id = t.timer_id AND w.status = 'pending'))))",
            params![incoming.subject_ref, incoming.agent_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !valid {
            return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                "timer_wait",
                incoming.subject_ref.as_deref().unwrap_or(&incoming.id),
            )
            .into());
        }
    }
    Ok(())
}

fn validate_queue_mutation_tx(tx: &Transaction<'_>, mutation: &QueueMutation) -> Result<()> {
    let incoming = queue_mutation_record(mutation);
    let existing = tx
        .query_row(
            "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
            [&incoming.message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
        .transpose()?;
    if let QueueMutation::ParkProviderDispatch {
        expected,
        pause,
        source,
        ..
    } = mutation
    {
        let parking = &pause.parking;
        anyhow::ensure!(
            existing.as_ref().is_some_and(
                |record| record == expected && record.status == QueueEntryStatus::Dequeued
            ) && crate::runtime_db::provider_admission::read_parking(
                tx,
                &parking.agent_id,
                &parking.message_id
            )?
            .as_ref()
                == Some(parking),
            "provider pause source or parking changed before settlement"
        );
        let state = execution_protocol_repository::load_state_tx(tx, &parking.agent_id)?;
        anyhow::ensure!(
            state
                .attempts
                .get(&pause.attempt_id)
                .is_some_and(|attempt| attempt.state
                    == crate::domain::execution_protocol::ExecutionAttemptState::Open
                    && attempt.source_message_id.as_deref() == Some(source.id.as_str())),
            "provider pause requires the original open execution attempt"
        );
        let stored: String = tx.query_row(
            "SELECT payload_json FROM messages WHERE agent_id = ?1 AND message_id = ?2",
            params![source.agent_id, source.id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            serde_json::from_str::<MessageEnvelope>(&stored)? == **source,
            "provider pause cannot replace source evidence"
        );
    }
    match (mutation, existing.as_ref()) {
        (
            QueueMutation::Upsert(_)
            | QueueMutation::SettleWithProviderRecovery { .. }
            | QueueMutation::ParkProviderDispatch { .. },
            Some(existing),
        ) => {
            queue_entry_transition(existing, incoming)?;
        }
        (QueueMutation::CompareAndSet { expected, record }, _)
        | (
            QueueMutation::ConsumeSettledTaskResultRecovery {
                expected, record, ..
            },
            _,
        ) => {
            queue_entry_transition(expected, record)?;
        }
        _ => {}
    }
    Ok(())
}

fn queue_mutation_record(mutation: &QueueMutation) -> &QueueEntryRecord {
    match mutation {
        QueueMutation::Consume(record) | QueueMutation::Upsert(record) => record,
        QueueMutation::CompareAndSet { record, .. }
        | QueueMutation::SettleWithProviderRecovery { record, .. }
        | QueueMutation::ConsumeSettledTaskResultRecovery { record, .. }
        | QueueMutation::ParkProviderDispatch { record, .. } => record,
    }
}

fn advance_delivery_for_queue_transition_tx(
    tx: &Transaction<'_>,
    command: &QueueTransitionCommand,
    execution_protocol: &ExecutionProtocolTransition,
) -> Result<bool> {
    let record = queue_mutation_record(&command.mutation);
    let mut changed = false;
    if command.operation == QueueOperation::Claim && record.status == QueueEntryStatus::Dequeued {
        let admitted_attempt = execution_protocol.commands.iter().find_map(|command| {
            let crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(command) =
                command
            else {
                return None;
            };
            (command.attempt.source_message_id.as_deref() == Some(record.message_id.as_str()))
                .then_some(&command.attempt)
        });
        let bound_activation_id = delivery_by_message_id_tx(tx, &record.message_id)?
            .and_then(|delivery| delivery.activation_id);
        let stored_state = (admitted_attempt.is_none() && bound_activation_id.is_some())
            .then(|| execution_protocol_repository::load_state_tx(tx, &record.agent_id))
            .transpose()?;
        let attempt = admitted_attempt.or_else(|| {
            stored_state.as_ref().and_then(|state| {
                bound_activation_id
                    .as_deref()
                    .and_then(|attempt_id| state.attempts.get(attempt_id))
                    .or_else(|| {
                        state.attempts.values().find(|attempt| {
                            attempt.source_message_id.as_deref() == Some(record.message_id.as_str())
                            && attempt.state
                                == crate::domain::execution_protocol::ExecutionAttemptState::Open
                        })
                    })
            })
        });
        if let Some(attempt) = attempt {
            changed |= bind_delivery_execution_for_message_tx(tx, &record.message_id, attempt)?;
        }
    }
    let next = match (command.operation, &record.status) {
        (QueueOperation::Claim, QueueEntryStatus::Dequeued) => {
            Some(AgentMessageDeliveryState::Dispatched)
        }
        (QueueOperation::Interject, QueueEntryStatus::Interjected)
        | (QueueOperation::Settle, QueueEntryStatus::Processed) => {
            Some(AgentMessageDeliveryState::Consumed)
        }
        (
            QueueOperation::Settle | QueueOperation::RepairDrop,
            QueueEntryStatus::Aborted | QueueEntryStatus::Dropped | QueueEntryStatus::Quarantined,
        ) => Some(AgentMessageDeliveryState::Failed),
        _ => None,
    };
    let advanced = next
        .map(|next| {
            advance_delivery_state_for_message_tx(
                tx,
                &record.message_id,
                next,
                (next == AgentMessageDeliveryState::Failed)
                    .then_some("message queue processing terminated before consumption"),
            )
        })
        .transpose()
        .map(Option::unwrap_or_default)?;
    Ok(changed || advanced)
}

fn validate_delivery_queue_admission(
    command: &QueueTransitionCommand,
    delivery: &AgentMessageDeliveryRecord,
) -> Result<()> {
    let queue_record = queue_mutation_record(&command.mutation);
    let message_id = delivery
        .message_id
        .as_deref()
        .context("accepted delivery is missing message identity")?;
    anyhow::ensure!(
        message_id == queue_record.message_id,
        "delivery message identity does not match queue admission"
    );
    anyhow::ensure!(
        command.message_evidence.iter().any(|message| {
            message.id == message_id && message.agent_id == delivery.target_agent_id
        }),
        "delivery message identity does not match message evidence"
    );
    Ok(())
}

/// The indexed, append-only charges survive restarts and message pruning.
/// Only invoked for a newly applied source settlement, in the same write
/// transaction as successor admission. A rollback does not spend a slot.
fn charge_provider_recovery_successor_tx(
    tx: &Transaction<'_>,
    recovery: &MessageEnvelope,
    turn: &TurnRecord,
    source_message_id: &str,
) -> Result<Option<AuditEvent>> {
    const LIMIT: u32 = 8;
    let root = crate::runtime::provider_recovery::successor_budget_root(recovery)?;
    let baseline: Option<u32> = tx
        .query_row(
            "SELECT legacy_used FROM provider_recovery_budget_baselines
             WHERE agent_id = ?1 AND root_message_id = ?2",
            params![recovery.agent_id, root],
            |row| row.get(0),
        )
        .optional()?;
    let baseline = match baseline {
        Some(used) => used,
        None => {
            let (used, stop_reason) = legacy_provider_recovery_baseline_tx(
                tx,
                &recovery.agent_id,
                &root,
                source_message_id,
            )?;
            tx.execute(
                "INSERT INTO provider_recovery_budget_baselines (
                    agent_id, root_message_id, legacy_used, stop_reason
                 ) VALUES (?1, ?2, ?3, ?4)",
                params![recovery.agent_id, root, used, stop_reason],
            )?;
            used
        }
    };
    let charged: u32 = tx.query_row(
        "SELECT COUNT(*) FROM provider_recovery_successors
         WHERE agent_id = ?1 AND root_message_id = ?2",
        params![recovery.agent_id, root],
        |row| row.get(0),
    )?;
    let used = baseline + charged;
    if used >= LIMIT {
        return Ok(Some(AuditEvent::legacy(
            "provider_recovery_budget_exhausted",
            serde_json::json!({
                "agent_id": recovery.agent_id,
                "root_message_id": root,
                "source_turn_id": turn.turn_id,
                "used": used,
                "limit": LIMIT,
            }),
        )));
    }
    tx.execute(
        "INSERT INTO provider_recovery_successors (
             agent_id, root_message_id, source_turn_id, successor_message_id
         ) VALUES (?1, ?2, ?3, ?4)",
        params![recovery.agent_id, root, turn.turn_id, recovery.id],
    )?;
    Ok(None)
}

/// Follow indexed predecessors reachable from the settlement input, not a
/// scan of older messages. Persist only a proven lower bound; a gap does not
/// authorize adopting history or treating a storage error as missing proof.
fn legacy_provider_recovery_baseline_tx(
    tx: &Transaction<'_>,
    agent: &str,
    root: &str,
    source: &str,
) -> Result<(u32, Option<&'static str>)> {
    use crate::runtime::provider_recovery::{continuity_sources, explicit_successor_budget_root};
    const MAX_HOPS: u32 = 64;
    const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
    let mut remaining_bytes = MAX_PAYLOAD_BYTES;
    let mut visited = BTreeSet::new();
    let mut cursor = source.to_owned();
    for used in 0..MAX_HOPS {
        if cursor == root {
            return Ok((used, None));
        }
        visited.insert(cursor.clone());
        let payload = tx
            .query_row(
                "SELECT CASE WHEN length(CAST(payload_json AS BLOB)) <= ?3 THEN payload_json END
                 FROM messages WHERE agent_id = ?1 AND evidence_id = ?2",
                params![agent, cursor, remaining_bytes],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?;
        let payload = match payload {
            Some(Some(payload)) => payload,
            Some(None) => return Ok((used, Some("payload_bytes"))),
            None => return Ok((used, Some("missing_message"))),
        };
        remaining_bytes -= payload.len();
        let Ok(message) = serde_json::from_str::<MessageEnvelope>(&payload) else {
            return Ok((used, Some("invalid_message")));
        };
        if message.agent_id != agent || message.id != cursor {
            return Ok((used, Some("message_identity")));
        }
        if !matches!(explicit_successor_budget_root(&message), Ok(Some(id)) if id == root) {
            return Ok((used, Some("missing_or_different_explicit_root")));
        }
        let Ok(Some((turn, predecessor, terminal))) = continuity_sources(&message) else {
            return Ok((used, Some("unproven_continuity")));
        };
        if visited.contains(&predecessor) {
            return Ok((used, Some("cycle")));
        }
        let terminal = serde_json::to_value(terminal)?;
        let terminal = terminal
            .as_str()
            .context("expected textual Turn terminal kind")?;
        let proved = tx.query_row(
            "SELECT EXISTS (
               SELECT 1 FROM conversation_input_assignments a
               JOIN turn_records t ON t.turn_id = a.turn_id AND t.agent_id = a.agent_id
               JOIN messages m ON m.evidence_id = a.message_id AND m.agent_id = a.agent_id
               WHERE a.message_id = ?1 AND a.agent_id = ?2
                 AND a.turn_id = ?3 AND t.terminal_kind = ?4
                 AND t.trigger_message_id = a.message_id
             )",
            params![predecessor, agent, turn, terminal],
            |row| row.get::<_, bool>(0),
        )?;
        if !proved {
            return Ok((used, Some("unproven_source_assignment_or_terminal")));
        }
        cursor = predecessor;
    }
    Ok((MAX_HOPS, (cursor != root).then_some("depth_limit")))
}

fn validate_queue_operation(command: &QueueTransitionCommand) -> Result<()> {
    if let QueueMutation::SettleWithProviderRecovery { record, recovery } = &command.mutation {
        let turn = command
            .turn_record
            .as_ref()
            .context("provider recovery requires source Turn settlement")?;
        let (turn_id, source_id, kind) =
            crate::runtime::provider_recovery::continuity_sources(recovery)?
                .context("provider recovery requires continuity provenance")?;
        anyhow::ensure!(
            command.operation == QueueOperation::Settle
                && record.status == QueueEntryStatus::Processed
                && record.agent_id == command.agent_id
                && turn.agent_id == command.agent_id
                && recovery.agent_id == command.agent_id
                && recovery.id != record.message_id
                && command
                    .message_evidence
                    .iter()
                    .any(|message| message == recovery.as_ref())
                && command.message_evidence.iter().all(|message| {
                    message.id == record.message_id || message == recovery.as_ref()
                })
                && source_id == record.message_id
                && turn_id == turn.turn_id
                && turn
                    .terminal
                    .as_ref()
                    .is_some_and(|terminal| terminal.kind == kind),
            "invalid provider recovery settlement"
        );
        return Ok(());
    }
    if let QueueMutation::ParkProviderDispatch {
        record,
        pause,
        source,
        ..
    } = &command.mutation
    {
        anyhow::ensure!(
            command.operation == QueueOperation::Settle
                && record.status == QueueEntryStatus::Interrupted
                && record.agent_id == command.agent_id
                && source.agent_id == record.agent_id
                && source.id == record.message_id
                && pause.parking.agent_id == source.agent_id
                && pause.parking.message_id == source.id
                && pause.parking.reason == "chain_cooling"
                && command
                    .agent_state
                    .as_ref()
                    .is_some_and(|state| state.record.pending > 0)
                && command
                    .turn_record
                    .as_ref()
                    .is_some_and(|turn| turn.runtime_failure.is_none()
                        && turn
                            .terminal
                            .as_ref()
                            .is_some_and(|terminal| terminal.kind
                                == crate::types::TurnTerminalKind::Interrupted)),
            "invalid provider pause settlement"
        );
        return Ok(());
    }
    if let QueueMutation::ConsumeSettledTaskResultRecovery {
        expected,
        record,
        source,
    } = &command.mutation
    {
        if command.operation != QueueOperation::Settle
            || !matches!(
                expected.status,
                QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
            )
            || record.status != QueueEntryStatus::Processed
            || source.id != record.message_id
            || source.agent_id != record.agent_id
            || command.agent_id != source.agent_id
        {
            bail!("invalid settled task-result recovery queue consumption");
        }
        return Ok(());
    }
    if let QueueMutation::CompareAndSet { expected, record } = &command.mutation {
        if matches!(
            expected.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) && record.status == QueueEntryStatus::Interrupted
        {
            anyhow::ensure!(
                command.operation == QueueOperation::Settle
                    && command.agent_state.is_none()
                    && command.turn_record.is_none()
                    && command.scheduler_claim_work_item.is_none()
                    && command.transcript_entries.is_empty()
                    && command.brief_evidence.is_empty()
                    && record.message_id == expected.message_id
                    && record.agent_id == expected.agent_id
                    && record.agent_id == command.agent_id
                    && record.priority == expected.priority
                    && record.created_at == expected.created_at,
                "unclaimed input interruption must preserve its source without a claim or Turn"
            );
            return Ok(());
        }
    }
    let valid = matches!(
        (&command.operation, &command.mutation),
        (
            QueueOperation::Admit,
            QueueMutation::Upsert(QueueEntryRecord {
                status: QueueEntryStatus::Queued,
                ..
            })
        ) | (
            QueueOperation::Discard,
            QueueMutation::Upsert(QueueEntryRecord {
                status: QueueEntryStatus::Aborted,
                ..
            })
        ) | (
            QueueOperation::Claim,
            QueueMutation::Consume(QueueEntryRecord {
                status: QueueEntryStatus::Dequeued,
                ..
            })
        ) | (
            QueueOperation::Interject,
            QueueMutation::Consume(QueueEntryRecord {
                status: QueueEntryStatus::Interjected,
                ..
            })
        ) | (
            QueueOperation::Requeue,
            QueueMutation::CompareAndSet {
                expected: QueueEntryRecord {
                    status: QueueEntryStatus::Dequeued | QueueEntryStatus::Interrupted,
                    ..
                },
                record: QueueEntryRecord {
                    status: QueueEntryStatus::Queued,
                    ..
                },
            }
        ) | (
            QueueOperation::Settle,
            QueueMutation::Upsert(QueueEntryRecord {
                status: QueueEntryStatus::Processed
                    | QueueEntryStatus::Interrupted
                    | QueueEntryStatus::Aborted
                    | QueueEntryStatus::Dropped
                    | QueueEntryStatus::Quarantined,
                ..
            })
        ) | (
            QueueOperation::Settle,
            QueueMutation::CompareAndSet {
                expected: QueueEntryRecord {
                    status: QueueEntryStatus::Dequeued,
                    ..
                },
                record: QueueEntryRecord {
                    status: QueueEntryStatus::Processed
                        | QueueEntryStatus::Interrupted
                        | QueueEntryStatus::Aborted
                        | QueueEntryStatus::Dropped
                        | QueueEntryStatus::Quarantined,
                    ..
                },
            }
        ) | (
            QueueOperation::Settle,
            QueueMutation::CompareAndSet {
                expected: QueueEntryRecord {
                    status: QueueEntryStatus::Queued | QueueEntryStatus::Interrupted,
                    ..
                },
                record: QueueEntryRecord {
                    status: QueueEntryStatus::Dropped | QueueEntryStatus::Quarantined,
                    ..
                },
            }
        ) | (
            QueueOperation::RepairDrop,
            QueueMutation::CompareAndSet {
                expected: QueueEntryRecord {
                    status: QueueEntryStatus::Queued | QueueEntryStatus::Interrupted,
                    ..
                },
                record: QueueEntryRecord {
                    status: QueueEntryStatus::Dropped,
                    ..
                },
            }
        )
    );
    if !valid {
        bail!(
            "queue operation {:?} does not match its mutation or target status",
            command.operation
        );
    }
    Ok(())
}

pub(super) fn inject_fault(
    configured: Option<TransitionFaultPoint>,
    current: TransitionFaultPoint,
) -> Result<()> {
    #[cfg(test)]
    if current == TransitionFaultPoint::BeforeCommit {
        use super::persistence::{
            mark_persistence_failure, PersistenceCertainty, PersistenceFailurePhase,
        };
        let busy = || {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                None,
            )
            .into()
        };
        match configured {
            Some(TransitionFaultPoint::BeforeCommitBusy) => return Err(busy()),
            Some(TransitionFaultPoint::BeforeCommitIndeterminate) => {
                return Err(mark_persistence_failure(
                    busy(),
                    PersistenceCertainty::Indeterminate,
                    PersistenceFailurePhase::Rollback,
                    Some("injected rollback outcome unknown".into()),
                ));
            }
            Some(TransitionFaultPoint::BeforeCommitStateConflict) => {
                return Err(super::RuntimeStateTransitionConflict::concurrent_mutation(
                    "turn_terminal",
                    "injected-conflict",
                )
                .into());
            }
            _ => {}
        }
    }
    if configured == Some(current) {
        return Err(anyhow!("injected runtime transition fault at {current:?}"));
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "e")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::execution_protocol::{
            AdmitExecution, AdmittedFences, ExecutionAttempt, ExecutionAttemptState,
            ExecutionBinding, ExecutionOrigin, ExecutionOutcome, ExecutionOutcomeRecord,
            ExecutionPriority, ExecutionProtocolCommand, ExecutionProtocolState,
            ExecutionProvenance, ExecutionSource, ExecutionSourceIdentity, ExecutionTrust,
            SettleExecution, WaitReference, WorkItemExecutionRecord, WorkItemExecutionState,
            WorkItemOutcome,
        },
        runtime_db::{
            repositories::AgentDeletionAdmission, RuntimeIndexChange, RuntimeIndexOperation,
        },
        types::{
            AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
            AuthorityClass, BriefKind, CompletionReportRequirement, CompletionReportState,
            Priority, QueueEntryStatus, TaskKind, TaskStatus, ToolExecutionStatus,
            WaitConditionKind, WaitConditionStatus, WakeSource, WorkItemCompletionIntent,
            WorkItemContinuationState, WorkItemState,
        },
    };
    use chrono::Utc;
    use tempfile::TempDir;

    fn runtime_db() -> Result<(TempDir, RuntimeDb)> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("state/runtime.sqlite"),
            dir.path().join("state/runtime.lock"),
        )?;
        Ok((dir, db))
    }

    fn active_turn(
        agent_id: &str,
        turn_id: &str,
        turn_index: u64,
        message_id: Option<&str>,
        created_at: chrono::DateTime<Utc>,
    ) -> TurnRecord {
        let mut turn = TurnRecord::new(agent_id, turn_id, turn_index);
        turn.created_at = created_at;
        turn.trigger = message_id.map(|message_id| crate::types::TurnTriggerSummary {
            message_id: Some(message_id.to_string()),
            kind: crate::types::MessageKind::OperatorPrompt,
            origin: crate::types::MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            authority_class: AuthorityClass::OperatorInstruction,
            priority: Priority::Normal,
            trigger_kind: None,
            task_id: None,
        });
        turn
    }

    fn active_agent(agent_id: &str) -> AgentIdentityRecord {
        AgentIdentityRecord::new(
            agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        )
    }

    fn index_change(kind: &str, id: &str) -> RuntimeIndexChange {
        RuntimeIndexChange {
            agent_id: "agent-a".into(),
            source_kind: kind.into(),
            source_id: id.into(),
            source_ref: format!("{kind}:{id}"),
            operation: RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "transition_test".into(),
        }
    }

    fn work_item(id: &str) -> WorkItemRecord {
        let mut record = WorkItemRecord::new("agent-a", "transition test", WorkItemState::Open);
        record.id = id.into();
        record
    }

    fn wait_condition(id: &str, work_item_id: &str, task_id: &str) -> WaitConditionRecord {
        let now = Utc::now();
        WaitConditionRecord {
            id: id.into(),
            agent_id: "agent-a".into(),
            work_item_id: Some(work_item_id.into()),
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::Task,
            source: Some("test".into()),
            subject_ref: Some(task_id.into()),
            waiting_for: "waiting for task".into(),
            wake_sources: vec![WakeSource::TaskResult {
                task_id: task_id.into(),
            }],
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        }
    }

    fn deferred_completion_tool(
        turn_id: &str,
        created_at: chrono::DateTime<Utc>,
    ) -> ToolExecutionRecord {
        ToolExecutionRecord {
            id: "tool-deferred-completion".into(),
            agent_id: "agent-a".into(),
            work_item_id: Some("work-a".into()),
            turn_index: 1,
            turn_id: Some(turn_id.into()),
            tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
            created_at,
            completed_at: None,
            duration_ms: 1,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: ToolExecutionStatus::Deferred,
            input: serde_json::json!({"work_item_id": "work-a"}),
            output: serde_json::json!({
                "envelope": {
                    "result": {
                        "completion_request_id": "completion-request-a"
                    }
                }
            }),
            summary: "Awaiting the final operator-facing completion report.".into(),
            call_binding: None,
            invocation_surface: None,
        }
    }

    fn task(id: &str, status: TaskStatus) -> TaskRecord {
        let now = Utc::now();
        TaskRecord {
            id: id.into(),
            agent_id: "agent-a".into(),
            kind: TaskKind::CommandTask,
            status,
            created_at: now,
            updated_at: now,
            parent_message_id: None,
            work_item_id: Some("work-task".into()),
            summary: Some("transition task".into()),
            detail: None,
            recovery: None,
        }
    }

    fn message(id: &str) -> MessageEnvelope {
        let mut message = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::OperatorPrompt,
            crate::types::MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            crate::types::MessageBody::Text {
                text: "transition message index sentinel".into(),
            },
        );
        message.id = id.into();
        message
    }

    fn provider_recovery_budget_commands(
        source: &MessageEnvelope,
        root: &str,
        index: u64,
    ) -> (QueueTransitionCommand, QueueTransitionCommand) {
        use crate::types::{
            AdmissionContext, MessageBody, MessageDeliverySurface, MessageKind, MessageOrigin,
            TurnTerminalKind, TurnTerminalSummary,
        };

        let now = source.created_at;
        let mut queue = QueueEntryRecord {
            message_id: source.id.clone(),
            agent_id: source.agent_id.clone(),
            priority: source.priority.clone(),
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        };
        let mut command = QueueTransitionCommand {
            agent_id: source.agent_id.clone(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(queue.clone()),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: vec![source.clone()],
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        };
        let admission = command.clone();
        queue.status = QueueEntryStatus::Processed;
        queue.updated_at += chrono::Duration::seconds(1);
        let mut turn = active_turn(
            &source.agent_id,
            &format!("turn-{index}"),
            index,
            Some(&source.id),
            now,
        );
        turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(source));
        turn.input_message_ids = vec![source.id.clone()];
        turn.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::DeferredToFallback,
            reason: None,
            no_brief_reason: None,
            completed_at: queue.updated_at,
            duration_ms: 1000,
        });
        let mut recovery = MessageEnvelope::new(
            &source.agent_id,
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "model_lineage_recovery".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "recover".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        recovery.causation_id = Some(source.id.clone());
        recovery
            .source_refs
            .insert("source_message_id".into(), source.id.clone());
        recovery
            .source_refs
            .insert("source_turn_id".into(), turn.turn_id.clone());
        recovery.metadata = Some(serde_json::json!({"provider_recovery": {
            "fallback_model_ref": "anthropic/claude-sonnet-4-6",
            "fallback_attempt": 1,
            "root_message_id": root,
            "source_turn_id": turn.turn_id,
            "source_message_id": queue.message_id,
            "source_terminal_kind": "deferred_to_fallback",
            "source_round": 1
        }}));
        command.operation = QueueOperation::Settle;
        command.mutation = QueueMutation::SettleWithProviderRecovery {
            record: queue,
            recovery: Box::new(recovery.clone()),
        };
        command.message_evidence = vec![recovery];
        command.turn_record = Some(turn);
        (admission, command)
    }

    #[test]
    fn provider_recovery_successor_budget_survives_restart_and_settlement_retry() -> Result<()> {
        fn settle(
            db: &RuntimeDb,
            root: &str,
            index: u64,
        ) -> Result<(QueueTransitionCommand, TransitionCommit)> {
            let source = message(&format!("source-{index}"));
            let (admission, command) = provider_recovery_budget_commands(&source, root, index);
            assert!(db.transitions().commit_queue(&admission)?.applied);
            let committed = db.transitions().commit_queue(&command)?;
            assert!(committed.applied);
            Ok((command, committed))
        }

        let (dir, db) = runtime_db()?;
        for index in 1..=7 {
            let (command, commit) = settle(&db, "stable-root", index)?;
            assert_eq!(commit.effects.queued_messages.len(), 1);
            assert!(!db.transitions().commit_queue(&command)?.applied);
        }
        drop(db);
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("state/runtime.sqlite"),
            dir.path().join("state/runtime.lock"),
        )?;
        let (_, eighth) = settle(&db, "stable-root", 8)?;
        assert_eq!(eighth.effects.queued_messages.len(), 1);
        let (ninth, exhausted) = settle(&db, "stable-root", 9)?;
        assert!(exhausted.effects.queued_messages.is_empty());
        let event = exhausted
            .effects
            .audit_events
            .iter()
            .find(|event| event.kind == "provider_recovery_budget_exhausted")
            .context("missing budget diagnostic from committed settlement")?;
        assert_eq!(event.data["agent_id"], "agent-a");
        assert_eq!(event.data["root_message_id"], "stable-root");
        assert_eq!(event.data["used"], 8);
        assert_eq!(event.data["limit"], 8);
        assert!(db
            .messages()
            .by_id(Some("agent-a"), &ninth.message_evidence[0].id)?
            .is_none());
        assert_eq!(
            db.queue_entries().latest("source-9")?.unwrap().status,
            QueueEntryStatus::Processed,
        );
        assert!(!db.transitions().commit_queue(&ninth)?.applied);
        let (_, independent) = settle(&db, "independent-root", 10)?;
        assert_eq!(independent.effects.queued_messages.len(), 1);
        Ok(())
    }

    #[test]
    fn provider_recovery_budget_counts_v125_history_on_first_settlement() -> Result<()> {
        let (dir, db) = runtime_db()?;
        drop(db);
        let path = dir.path().join("state/runtime.sqlite");
        let lock = dir.path().join("state/runtime.lock");
        let mut seed = rusqlite::Connection::open(&path)?;
        let mut legacy = message("legacy-root");
        // Use the canonical v125 writes without the v126 budget seam. The
        // last historical successor remains queued until the first settlement.
        let tx = seed.transaction()?;
        crate::runtime_db::migrations::rewind_to_v125_schema_for_test(&tx)?;
        tx.execute_batch(
            "DELETE FROM schema_migrations WHERE version > 125;
             PRAGMA user_version = 125;",
        )?;
        append_message_tx(&tx, &legacy)?;
        for index in 1..=8 {
            let (_, command) = provider_recovery_budget_commands(&legacy, "legacy-root", index);
            let QueueMutation::SettleWithProviderRecovery { record, recovery } = command.mutation
            else {
                unreachable!()
            };
            crate::runtime_db::repositories::upsert_queue_entry_tx(&tx, &record)?;
            crate::runtime_db::repositories::upsert_turn_record_tx(
                &tx,
                command.turn_record.as_ref().unwrap(),
            )?;
            legacy = append_message_tx(&tx, &recovery)?.0;
        }
        let (admission, denied) = provider_recovery_budget_commands(&legacy, "legacy-root", 9);
        let QueueMutation::Upsert(queued) = admission.mutation else {
            unreachable!()
        };
        crate::runtime_db::repositories::upsert_queue_entry_tx(&tx, &queued)?;
        tx.execute_batch("SAVEPOINT baseline_gap")?;
        assert_eq!(
            tx.execute(
                "DELETE FROM conversation_input_assignments WHERE message_id='legacy-root'",
                [],
            )?,
            1,
        );
        assert_eq!(
            legacy_provider_recovery_baseline_tx(&tx, "agent-a", "legacy-root", &legacy.id)?,
            (7, Some("unproven_source_assignment_or_terminal")),
        );
        tx.execute_batch("ROLLBACK TO baseline_gap; RELEASE baseline_gap;")?;
        tx.commit()?;
        drop(seed);

        let db = RuntimeDb::open_and_migrate(&path, &lock)?;
        let baseline =
            |db: &RuntimeDb| {
                db.transaction(|tx| {
                    Ok(tx.query_row(
                    "SELECT legacy_used, stop_reason FROM provider_recovery_budget_baselines
                     WHERE agent_id='agent-a' AND root_message_id='legacy-root'",
                    [],
                    |row| Ok((row.get::<_, u32>(0)?, row.get::<_, Option<String>>(1)?)),
                ).optional()?)
                })
            };
        assert_eq!(baseline(&db)?, None);
        let commit = db.transitions().commit_queue(&denied)?;
        assert!(commit.applied);
        assert!(commit.effects.queued_messages.is_empty());
        assert_eq!(baseline(&db)?, Some((8, None)));
        assert_eq!(
            db.queue_entries().latest(&legacy.id)?.unwrap().status,
            QueueEntryStatus::Processed,
        );
        assert!(db
            .messages()
            .by_id(Some("agent-a"), &denied.message_evidence[0].id)?
            .is_none());
        let exhausted = |commit: &TransitionCommit, root: &str| {
            assert!(commit.effects.audit_events.iter().any(|event| {
                event.kind == "provider_recovery_budget_exhausted"
                    && event.data["root_message_id"] == root
                    && event.data["used"] == 8
                    && event.data["limit"] == 8
            }));
        };
        exhausted(&commit, "legacy-root");

        let mut fresh = message("fresh-root");
        let (admission, _) = provider_recovery_budget_commands(&fresh, "fresh-root", 20);
        assert!(db.transitions().commit_queue(&admission)?.applied);
        for index in 20..28 {
            let (_, command) = provider_recovery_budget_commands(&fresh, "fresh-root", index);
            let commit = db.transitions().commit_queue(&command)?;
            assert_eq!(commit.effects.queued_messages.len(), 1);
            fresh = command.message_evidence[0].clone();
        }
        drop(db);
        let db = RuntimeDb::open_and_migrate(&path, &lock)?;
        assert_eq!(baseline(&db)?, Some((8, None)));
        assert!(!db.transitions().commit_queue(&denied)?.applied);
        let (_, fresh_ninth) = provider_recovery_budget_commands(&fresh, "fresh-root", 28);
        let commit = db.transitions().commit_queue(&fresh_ninth)?;
        assert!(commit.applied);
        assert!(commit.effects.queued_messages.is_empty());
        exhausted(&commit, "fresh-root");
        Ok(())
    }

    #[test]
    fn queue_transition_indexes_new_message_evidence_once() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
        let mut input = message("message-index-queue");
        input
            .source_refs
            .insert("origin".into(), "trusted-origin:fixed".into());
        let command = QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: "message-index-queue".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: vec![input],
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        };

        let first = db.transitions().commit_queue(&command)?;
        assert!(first.applied);
        assert!(first.effects.notify_memory_index);
        let stored = db
            .messages()
            .by_id(Some("agent-a"), "message-index-queue")?
            .unwrap();
        assert!(command.message_evidence[0].message_seq.is_none());
        assert_eq!(stored.message_seq, Some(1));
        assert_eq!(first.effects.messages, vec![stored.clone()]);
        assert_eq!(first.effects.queued_messages, vec![stored]);
        let rows = db.runtime_index_outbox().read_after("agent-a", 0, 10)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source_ref, "message:message-index-queue");
        assert_eq!(rows[0].reason.as_deref(), Some("message_written"));

        let replay = db.transitions().commit_queue(&command)?;
        assert!(!replay.applied);
        assert!(replay.effects.messages.is_empty());
        assert!(replay.effects.queued_messages.is_empty());
        assert_eq!(
            db.runtime_index_outbox()
                .read_after("agent-a", 0, 10)?
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn task_transition_indexes_message_evidence_and_rolls_back_atomically() -> Result<()> {
        for fault in [Some(TransitionFaultPoint::AfterCanonicalWrites), None] {
            let (_dir, db) = runtime_db()?;
            db.agent_identities().upsert(&active_agent("agent-a"))?;
            let message = message("message-index-task");
            let command = TaskTransitionCommand {
                agent_id: "agent-a".into(),
                expected_owner_incarnation: 1,
                task: task("task-message-index", TaskStatus::Completed),
                task_result_settlement: None,
                agent_deletion: None,
                queue_entry: None,
                work_items: Vec::new(),
                expected_wait_conditions: Vec::new(),
                wait_conditions: Vec::new(),
                agent_state: None,
                message_evidence: vec![message.clone()],
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: false,
                commit_on_idempotent: false,
                fault,
            };

            if fault.is_some() {
                db.transitions().commit_task(&command).unwrap_err();
                assert!(db.messages().by_id(Some("agent-a"), &message.id)?.is_none());
                assert_eq!(
                    db.runtime_index_outbox()
                        .high_watermark_for_agent("agent-a")?,
                    0
                );
            } else {
                let commit = db.transitions().commit_task(&command)?;
                assert!(commit.applied);
                assert!(commit.effects.notify_memory_index);
                assert_eq!(
                    commit.effects.messages,
                    vec![db.messages().by_id(Some("agent-a"), &message.id)?.unwrap()]
                );
                assert_eq!(commit.effects.messages[0].message_seq, Some(1));
                assert_eq!(
                    db.runtime_index_outbox()
                        .read_after("agent-a", 0, 10)?
                        .len(),
                    1
                );
                assert!(!db.transitions().commit_task(&command)?.applied);
            }
        }
        Ok(())
    }

    #[test]
    fn terminal_ephemeral_child_deletion_is_atomic_and_idempotent() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let mut terminal_task = task("task-terminal-child", TaskStatus::Completed);
        terminal_task.kind = TaskKind::ChildAgentTask;
        terminal_task.detail = Some(serde_json::json!({
            "child_agent_id": "worker-without-name-convention",
        }));
        let parent = AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.agent_identities().upsert(&parent)?;
        let child = AgentIdentityRecord::new(
            "worker-without-name-convention",
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some("agent-a".into()),
            Some(terminal_task.id.clone()),
        )
        .with_lineage_parent_agent_id(Some("agent-a".into()));
        let relations = crate::runtime_db::agent_relations::supervised_creation_records(
            &child,
            "agent-a",
            &terminal_task.id,
            None,
        );
        db.agent_identities()
            .create_with_relations(&child, &relations)?;

        let command = |fault| TaskTransitionCommand {
            agent_id: "agent-a".into(),
            expected_owner_incarnation: 1,
            task: terminal_task.clone(),
            agent_deletion: Some(AgentDeletionRequest {
                agent_id: child.agent_id.clone(),
                admission: AgentDeletionAdmission::TerminalEphemeralChild {
                    parent_agent_id: "agent-a".into(),
                    task_id: terminal_task.id.clone(),
                },
                requested_by: "parent_task_terminal".into(),
                cascade_private_children: false,
            }),
            task_result_settlement: None,
            queue_entry: None,
            work_items: Vec::new(),
            expected_wait_conditions: Vec::new(),
            wait_conditions: Vec::new(),
            agent_state: None,
            message_evidence: Vec::new(),
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: false,
            commit_on_idempotent: false,
            fault,
        };

        db.transitions()
            .commit_task(&command(Some(TransitionFaultPoint::AfterCanonicalWrites)))
            .unwrap_err();
        assert!(db.tasks().latest(&terminal_task.id)?.is_none());
        assert_eq!(
            db.agent_identities()
                .latest(&child.agent_id)?
                .expect("child identity")
                .status,
            crate::types::AgentRegistryStatus::Active
        );
        assert!(db
            .agent_deletions()
            .latest_for_agent(&child.agent_id)?
            .is_none());

        assert!(db.transitions().commit_task(&command(None))?.applied);
        let first_job = db
            .agent_deletions()
            .latest_for_agent(&child.agent_id)?
            .expect("terminal deletion job");
        assert_eq!(first_job.mode, crate::types::AgentDeletionMode::Delete);
        assert_eq!(
            db.agent_identities()
                .latest(&child.agent_id)?
                .expect("deleting child identity")
                .status,
            crate::types::AgentRegistryStatus::Deleting
        );
        assert!(!db.transitions().commit_task(&command(None))?.applied);
        assert_eq!(
            db.agent_deletions().latest_for_agent(&child.agent_id)?,
            Some(first_job.clone())
        );

        crate::runtime_db::agent_deletion_cleanup::settle_execution(
            &db,
            &child.agent_id,
            child.incarnation,
            Utc::now(),
        )?;
        crate::runtime_db::agent_deletion_cleanup::purge_private_history(
            &db,
            &child.agent_id,
            child.incarnation,
            Utc::now(),
        )?;
        let (_, completed_job) = db.agent_deletions().finalize(&first_job)?;
        assert!(!db.transitions().commit_task(&command(None))?.applied);
        assert_eq!(
            db.agent_deletions().latest_for_agent(&child.agent_id)?,
            Some(completed_job)
        );
        Ok(())
    }

    #[test]
    fn terminal_child_deletion_rejects_non_ephemeral_canonical_relations() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let mut terminal_task = task("task-retained-child", TaskStatus::Completed);
        terminal_task.kind = TaskKind::ChildAgentTask;
        terminal_task.detail = Some(serde_json::json!({
            "child_agent_id": "retained-child",
        }));
        let parent = AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.agent_identities().upsert(&parent)?;
        let child = AgentIdentityRecord::new(
            "retained-child",
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some("agent-a".into()),
            Some(terminal_task.id.clone()),
        )
        .with_lineage_parent_agent_id(Some("agent-a".into()));
        let mut relations = crate::runtime_db::agent_relations::supervised_creation_records(
            &child,
            "agent-a",
            &terminal_task.id,
            None,
        );
        relations
            .durability
            .as_mut()
            .expect("canonical durability")
            .durability = crate::types::AgentCanonicalDurability::Persistent;
        db.agent_identities()
            .create_with_relations(&child, &relations)?;

        let command = TaskTransitionCommand {
            agent_id: "agent-a".into(),
            expected_owner_incarnation: 1,
            task: terminal_task.clone(),
            agent_deletion: Some(AgentDeletionRequest {
                agent_id: child.agent_id.clone(),
                admission: AgentDeletionAdmission::TerminalEphemeralChild {
                    parent_agent_id: "agent-a".into(),
                    task_id: terminal_task.id.clone(),
                },
                requested_by: "parent_task_terminal".into(),
                cascade_private_children: false,
            }),
            task_result_settlement: None,
            queue_entry: None,
            work_items: Vec::new(),
            expected_wait_conditions: Vec::new(),
            wait_conditions: Vec::new(),
            agent_state: None,
            message_evidence: Vec::new(),
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: false,
            commit_on_idempotent: false,
            fault: None,
        };

        let error = db
            .transitions()
            .commit_task(&command)
            .expect_err("persistent child must not be deleted");
        assert!(error
            .to_string()
            .contains("canonical relations are not resolved"));
        assert!(db.tasks().latest(&terminal_task.id)?.is_none());
        assert_eq!(
            db.agent_identities()
                .latest(&child.agent_id)?
                .expect("retained child identity")
                .status,
            crate::types::AgentRegistryStatus::Active
        );
        assert!(db
            .agent_deletions()
            .latest_for_agent(&child.agent_id)?
            .is_none());
        Ok(())
    }

    fn startup_recovery_snapshot(db: &RuntimeDb) -> Result<Vec<Vec<String>>> {
        db.transaction(|tx| {
            let mut snapshot = Vec::new();
            for table in [
                "queue_entries", "turn_records", "execution_protocol_attempts",
                "execution_protocol_work_items", "execution_protocol_outcomes",
                "agent_message_deliveries", "messages", "tasks", "wait_conditions", "work_items",
            ] {
                let mut statement = tx.prepare(&format!("SELECT payload_json FROM {table} ORDER BY payload_json"))?;
                snapshot.push(statement.query_map([], |row| row.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?);
            }
            let mut audit = tx.prepare("SELECT audit_event_id || data_json FROM audit_events ORDER BY audit_event_id")?;
            snapshot.push(audit.query_map([], |row| row.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?);
            let mut statement = tx.prepare(
                "SELECT command_kind || command_identity || payload_hash || references_json
                 FROM execution_protocol_command_results ORDER BY agent_id, command_kind, command_identity",
            )?;
            snapshot.push(statement.query_map([], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?);
            Ok(snapshot)
        })
    }

    #[test]
    fn startup_recovery_sweeps_all_agents_without_turn_claim_or_work_item() -> Result<()> {
        let (dir, db) = runtime_db()?;
        for agent_id in ["agent-a", "agent-b", "agent-c"] {
            let mut admission = execution_admission("message", "attempt", "work");
            let ExecutionProtocolCommand::Admit(command) = &mut admission.commands[0] else {
                unreachable!()
            };
            command.attempt.agent_id = agent_id.into();
            command.attempt.binding = ExecutionBinding::AgentLifecycle {
                agent_id: agent_id.into(),
            };
            command.attempt.admitted_fences.work_item_source_revision = None;
            command.attempt.admitted_fences.work_item_generation = None;
            let state = crate::domain::execution_protocol::admit_execution(
                &ExecutionProtocolState::empty(agent_id),
                command,
            )
            .map_err(anyhow::Error::msg)?
            .state;
            db.transaction(|tx| persist_state_tx(tx, &state))?;
        }
        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_execution_attempts, 3);
        assert_eq!(
            report.recovered_execution_agent_ids,
            vec!["agent-a", "agent-b", "agent-c"]
        );
        assert_eq!(report.interrupted_turns, 0);
        assert_eq!(report.queue_entries_changed, 0);
        let after = startup_recovery_snapshot(&db)?;
        drop(db);
        let reopened = RuntimeDb::open_and_migrate(
            dir.path().join("state/runtime.sqlite"),
            dir.path().join("state/runtime.lock"),
        )?;
        assert_eq!(
            reopened
                .recover_interrupted_runtime_state_at_startup()?
                .interrupted_execution_attempts,
            0
        );
        assert_eq!(startup_recovery_snapshot(&reopened)?, after);
        Ok(())
    }

    #[test]
    fn startup_recovery_exact_task_result_claims_are_atomic_and_bounded() -> Result<()> {
        for case in [
            "equal",
            "advanced",
            "cancelled",
            "missing_wait",
            "ambiguous_wait",
            "missing_task",
            "missing_work",
            "bounded",
            "terminal",
        ] {
            let (dir, db) = runtime_db()?;
            db.agent_identities().upsert(&active_agent("agent-a"))?;
            let mut result = message("result-startup");
            result.kind = crate::types::MessageKind::TaskResult;
            result.origin = crate::types::MessageOrigin::Task {
                task_id: "task-startup".into(),
            };
            result.authority_class = AuthorityClass::RuntimeInstruction;
            result.admission_context = Some(crate::types::AdmissionContext::RuntimeOwned);
            result.delivery_surface = Some(crate::types::MessageDeliverySurface::TaskRejoin);
            result.task_id = Some("task-startup".into());
            result.work_item_id = Some("work-startup".into());
            let mut task_record = task("task-startup", TaskStatus::Completed);
            task_record.work_item_id = result.work_item_id.clone();
            task_record.parent_message_id = Some(result.id.clone());
            task_record.detail = Some(serde_json::json!({
                "rejoin_obligation_id": "task-startup", "rejoin_generation": 1, "parent_turn_id": "parent-turn"
            }));
            let mut work = work_item("work-startup");
            work.revision = if case == "advanced" { 2 } else { 1 };
            let mut wait = wait_condition("wait-startup", "work-startup", "task-startup");
            wait.status = if case == "cancelled" {
                WaitConditionStatus::Cancelled
            } else {
                WaitConditionStatus::Resolved
            };
            wait.trigger_message_id = Some(result.id.clone());
            let mut admission = execution_admission(
                &result.id,
                "activation:message:result-startup",
                "work-startup",
            );
            let ExecutionProtocolCommand::Admit(command) = &mut admission.commands[0] else {
                unreachable!()
            };
            command.attempt.source.identity = ExecutionSourceIdentity::TaskResult {
                task_id: "task-startup".into(),
                result_message_id: result.id.clone(),
            };
            command.attempt.admitted_fences.rejoin =
                Some(task_record.rejoin_fence().map_err(anyhow::Error::msg)?);
            let state = crate::domain::execution_protocol::admit_execution(
                admission.bootstrap.as_ref().unwrap(),
                command,
            )
            .map_err(anyhow::Error::msg)?
            .state;
            db.transaction(|tx| {
                persist_state_tx(tx, &state)?;
                append_message_tx(tx, &result)?;
                if case != "missing_task" {
                    upsert_task_tx(tx, &task_record)?;
                }
                if case != "missing_work" {
                    let mut initial = work.clone();
                    initial.revision = 1;
                    insert_new_work_item_tx(tx, &initial)?;
                    if work.revision > 1 {
                        update_expected_work_item_tx(tx, &work, 1)?;
                    }
                }
                if case != "missing_wait" {
                    upsert_wait_condition_tx(tx, &wait)?;
                }
                if case == "ambiguous_wait" {
                    let mut second = wait.clone();
                    second.id = "wait-other".into();
                    second.trigger_message_id = None;
                    upsert_wait_condition_tx(tx, &second)?;
                    // Simulate contradictory legacy payload facts without weakening
                    // the canonical unique trigger index.
                    second.trigger_message_id = Some(result.id.clone());
                    tx.execute(
                        "UPDATE wait_conditions SET payload_json = ?1 WHERE wait_condition_id = ?2",
                        params![serde_json::to_string(&second)?, second.id],
                    )?;
                }
                if case == "bounded" {
                    // A valid predecessor makes this an already-replayed exact result.
                    let next = crate::domain::execution_protocol::interrupt_execution(
                        &state,
                        &crate::domain::execution_protocol::InterruptExecution {
                            attempt_id: "activation:message:result-startup".into(),
                            outcome_id: "outcome:prior".into(),
                            reason: "prior interruption".into(),
                            interrupted_at: Utc::now().to_rfc3339(),
                        },
                    )
                    .map_err(anyhow::Error::msg)?
                    .state;
                    let mut leaf = state.attempts["activation:message:result-startup"].clone();
                    leaf.attempt_id = "activation:recovered:result-startup".into();
                    leaf.recovery_of_attempt_id = Some("activation:message:result-startup".into());
                    leaf.admitted_fences.work_item_generation = Some(2);
                    let next = crate::domain::execution_protocol::admit_execution(
                        &next,
                        &AdmitExecution { attempt: leaf },
                    )
                    .map_err(anyhow::Error::msg)?
                    .state;
                    persist_state_tx(tx, &next)?;
                }
                upsert_queue_entry_tx(
                    tx,
                    &QueueEntryRecord {
                        message_id: result.id.clone(),
                        agent_id: "agent-a".into(),
                        priority: Priority::Normal,
                        status: QueueEntryStatus::Dequeued,
                        created_at: Utc::now(),
                        updated_at: Utc::now(),
                    },
                )?;
                if case == "terminal" {
                    let mut turn = active_turn(
                        "agent-a",
                        "terminal-startup",
                        1,
                        Some(&result.id),
                        Utc::now(),
                    );
                    turn.terminal = Some(TurnTerminalSummary {
                        kind: TurnTerminalKind::Completed,
                        reason: None,
                        duration_ms: 0,
                        no_brief_reason: None,
                        completed_at: Utc::now(),
                    });
                    upsert_turn_record_tx(tx, &turn)?;
                }
                Ok(())
            })?;
            let before = startup_recovery_snapshot(&db)?;
            for fault in [
                TransitionFaultPoint::AfterValidation,
                TransitionFaultPoint::AfterCanonicalWrites,
                TransitionFaultPoint::AfterAuditWrites,
                TransitionFaultPoint::BeforeCommit,
            ] {
                db.recover_interrupted_runtime_state_at_startup_with_fault(Some(fault))
                    .unwrap_err();
                assert_eq!(startup_recovery_snapshot(&db)?, before, "{case}: {fault:?}");
            }
            let report = db.recover_interrupted_runtime_state_at_startup()?;
            assert_eq!(report.interrupted_execution_attempts, 1, "{case}");
            let recovered = db
                .transitions()
                .load_execution_protocol_state_if_initialized("agent-a")?
                .unwrap();
            assert!(recovered.open_attempt().is_none(), "{case}");
            if matches!(case, "equal" | "advanced") {
                assert_eq!(
                    recovered.work_items["work-startup"].generation(),
                    2,
                    "{case}"
                );
                assert_eq!(
                    recovered.work_items["work-startup"].source_revision, work.revision,
                    "{case}"
                );
                let kind = if case == "equal" {
                    "recover_unadvanced_task_result_claim"
                } else {
                    "recover_interrupted_task_result_claim"
                };
                let count = db.transaction(|tx| Ok(tx.query_row(
                    "SELECT COUNT(*) FROM execution_protocol_command_results WHERE agent_id = 'agent-a' AND command_kind = ?1",
                    [kind], |row| row.get::<_, i64>(0),
                )?))?;
                assert_eq!(count, 1, "{case}");
            }
            let expected = match case {
                "equal" | "advanced" => QueueEntryStatus::Queued,
                "terminal" => QueueEntryStatus::Processed,
                _ => QueueEntryStatus::Quarantined,
            };
            assert_eq!(
                db.queue_entries().latest_all()?[0].status,
                expected,
                "{case}"
            );
            let after = startup_recovery_snapshot(&db)?;
            drop(db);
            let reopened = RuntimeDb::open_and_migrate(
                dir.path().join("state/runtime.sqlite"),
                dir.path().join("state/runtime.lock"),
            )?;
            assert_eq!(
                reopened
                    .recover_interrupted_runtime_state_at_startup()?
                    .interrupted_execution_attempts,
                0
            );
            assert_eq!(startup_recovery_snapshot(&reopened)?, after, "{case}");
        }
        Ok(())
    }

    fn execution_admission(
        message_id: &str,
        attempt_id: &str,
        work_item_id: &str,
    ) -> ExecutionProtocolTransition {
        let mut bootstrap = ExecutionProtocolState::empty("agent-a");
        bootstrap.work_items.insert(
            work_item_id.into(),
            WorkItemExecutionRecord {
                source_revision: 1,
                state: WorkItemExecutionState::Runnable {
                    generation: 1,
                    recovery_ref: None,
                },
            },
        );
        ExecutionProtocolTransition {
            bootstrap: Some(bootstrap),
            commands: vec![ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
                attempt: ExecutionAttempt {
                    input_projection: None,
                    attempt_id: attempt_id.into(),
                    agent_id: "agent-a".into(),
                    source_message_id: Some(message_id.into()),
                    source: ExecutionSource {
                        identity: ExecutionSourceIdentity::QueueMessage {
                            message_id: message_id.into(),
                        },
                        generation: 1,
                    },
                    binding: ExecutionBinding::WorkItem {
                        work_item_id: work_item_id.into(),
                    },
                    provenance: ExecutionProvenance {
                        origin: ExecutionOrigin::System,
                        trust: ExecutionTrust::RuntimeInstruction,
                        priority: ExecutionPriority::Normal,
                        correlation_id: None,
                        causation_id: None,
                    },
                    admitted_fences: AdmittedFences {
                        source_revision: 1,
                        work_item_source_revision: Some(1),
                        work_item_generation: Some(1),
                        rejoin: None,
                        agent_control_revision: 1,
                        host_registry_revision: 1,
                    },
                    state: ExecutionAttemptState::Open,
                    run_id: None,
                    turn_id: None,
                    recovery_of_attempt_id: None,
                    terminal_outcome_id: None,
                    admitted_at: "2026-08-01T00:00:00Z".into(),
                    terminal_at: None,
                },
            }))],
        }
    }

    #[test]
    fn work_item_transition_faults_roll_back_all_durable_facts() -> Result<()> {
        for fault in [
            TransitionFaultPoint::AfterValidation,
            TransitionFaultPoint::AfterCanonicalWrites,
            TransitionFaultPoint::AfterAuditWrites,
            TransitionFaultPoint::BeforeCommit,
        ] {
            let (_dir, db) = runtime_db()?;
            let record = work_item("work-fault");
            let error = db
                .transitions()
                .commit_work_item(&WorkItemTransitionCommand {
                    agent_id: "agent-a".into(),
                    mutation: WorkItemMutation::Insert {
                        record: record.clone(),
                    },
                    agent_state: None,
                    brief_evidence: Vec::new(),
                    audit_events: vec![AuditEvent::legacy("work_item_test", serde_json::json!({}))],
                    index_changes: vec![index_change("work_item", &record.id)],
                    notify_scheduler: true,
                    fault: Some(fault),
                })
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("injected runtime transition fault"));
            assert!(db.work_items().latest(&record.id)?.is_none());
            assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
            assert_eq!(
                db.runtime_index_outbox()
                    .high_watermark_for_agent("agent-a")?,
                0
            );
        }
        Ok(())
    }

    #[test]
    fn work_item_transition_links_brief_created_event_evidence() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let record = work_item("work-brief-link");
        let mut brief = BriefRecord::new(
            "agent-a",
            crate::types::BriefKind::Result,
            "transition linked brief",
            None,
            None,
        );
        brief.work_item_id = Some(record.id.clone());
        let event = crate::types::brief_created_event_for(&brief)?;

        let commit = db
            .transitions()
            .commit_work_item(&WorkItemTransitionCommand {
                agent_id: "agent-a".into(),
                mutation: WorkItemMutation::Insert {
                    record: record.clone(),
                },
                agent_state: None,
                brief_evidence: vec![brief.clone()],
                audit_events: vec![event],
                index_changes: vec![index_change("work_item", &record.id)],
                notify_scheduler: true,
                fault: None,
            })?;

        let stored = db
            .evidence()
            .brief_by_id("agent-a", &brief.id)?
            .expect("brief evidence stored");
        assert_eq!(commit.effects.briefs, vec![stored.clone()]);
        assert!(brief.created_event_seq.is_none());
        let linkage = stored.created_event_seq.expect("brief linked to event");
        let events = db.audit_events().recent(Some("agent-a"), 10)?;
        let brief_created: Vec<&crate::types::AuditEvent> = events
            .iter()
            .filter(|event| event.kind == "brief_created")
            .collect();
        assert_eq!(brief_created.len(), 1);
        assert_eq!(brief_created[0].event_seq, linkage);
        Ok(())
    }

    #[test]
    fn work_item_transition_brief_linkage_faults_roll_back_record_and_event() -> Result<()> {
        // Crash points before commit cover: before the record write
        // (AfterValidation), after the record but before event/seq writes
        // (AfterCanonicalWrites), after the event and sequence writes
        // (AfterAuditWrites), and immediately before commit (BeforeCommit).
        // Every one must leave neither the Brief, its event, nor its
        // linkage behind; a retry then reuses the stable identity.
        for fault in [
            TransitionFaultPoint::AfterValidation,
            TransitionFaultPoint::AfterCanonicalWrites,
            TransitionFaultPoint::AfterAuditWrites,
            TransitionFaultPoint::BeforeCommit,
        ] {
            let (_dir, db) = runtime_db()?;
            let record = work_item("work-brief-fault");
            let mut brief = BriefRecord::new(
                "agent-a",
                crate::types::BriefKind::Result,
                "faulted brief",
                None,
                None,
            );
            brief.work_item_id = Some(record.id.clone());
            let event = crate::types::brief_created_event_for(&brief)?;
            let error = db
                .transitions()
                .commit_work_item(&WorkItemTransitionCommand {
                    agent_id: "agent-a".into(),
                    mutation: WorkItemMutation::Insert {
                        record: record.clone(),
                    },
                    agent_state: None,
                    brief_evidence: vec![brief.clone()],
                    audit_events: vec![event],
                    index_changes: Vec::new(),
                    notify_scheduler: true,
                    fault: Some(fault),
                })
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("injected runtime transition fault"));
            assert!(db.evidence().brief_by_id("agent-a", &brief.id)?.is_none());
            assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());

            // The retry after the simulated crash commits exactly one
            // linked event.
            db.transitions()
                .commit_work_item(&WorkItemTransitionCommand {
                    agent_id: "agent-a".into(),
                    mutation: WorkItemMutation::Insert {
                        record: record.clone(),
                    },
                    agent_state: None,
                    brief_evidence: vec![brief.clone()],
                    audit_events: vec![crate::types::brief_created_event_for(&brief)?],
                    index_changes: Vec::new(),
                    notify_scheduler: true,
                    fault: None,
                })?;
            let stored = db
                .evidence()
                .brief_by_id("agent-a", &brief.id)?
                .expect("brief stored after retry");
            let events = db.audit_events().recent(Some("agent-a"), 10)?;
            let brief_created: Vec<_> = events
                .iter()
                .filter(|event| event.kind == "brief_created")
                .collect();
            assert_eq!(brief_created.len(), 1);
            assert_eq!(stored.created_event_seq, Some(brief_created[0].event_seq));
        }
        Ok(())
    }

    #[test]
    fn work_item_transition_replay_does_not_duplicate_audit_or_outbox() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let record = work_item("work-replay");
        let command = WorkItemTransitionCommand {
            agent_id: "agent-a".into(),
            mutation: WorkItemMutation::Insert {
                record: record.clone(),
            },
            agent_state: None,
            brief_evidence: Vec::new(),
            audit_events: vec![AuditEvent::legacy("work_item_test", serde_json::json!({}))],
            index_changes: vec![index_change("work_item", &record.id)],
            notify_scheduler: true,
            fault: None,
        };
        assert!(db.transitions().commit_work_item(&command)?.applied);
        assert!(!db.transitions().commit_work_item(&command)?.applied);
        assert_eq!(db.audit_events().recent(Some("agent-a"), 10)?.len(), 1);
        assert_eq!(
            db.runtime_index_outbox()
                .read_after("agent-a", 0, 10)?
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn agent_deletion_focus_transition_is_atomic_fenced_and_idempotent() -> Result<()> {
        use crate::domain::execution_protocol::{
            ExecutionProtocolState, WorkItemExecutionRecord, WorkItemExecutionState,
        };
        for fault in [
            Some(TransitionFaultPoint::AfterValidation),
            Some(TransitionFaultPoint::AfterCanonicalWrites),
            Some(TransitionFaultPoint::AfterAuditWrites),
            Some(TransitionFaultPoint::BeforeCommit),
            None,
        ] {
            let (_dir, db) = runtime_db()?;
            let identity = active_agent("agent-a");
            db.agent_identities().upsert(&identity)?;
            let work = work_item("delete-focused-work");
            db.work_items().insert_new(&work)?;
            let mut initial = AgentState::new("agent-a");
            initial.current_work_item_id = Some(work.id.clone());
            initial.current_turn_work_item_id = Some(work.id.clone());
            db.agent_states().upsert_for_fixture(&initial)?;
            let mut execution = ExecutionProtocolState::empty("agent-a");
            execution.work_items.insert(
                work.id.clone(),
                WorkItemExecutionRecord {
                    source_revision: work.revision,
                    state: WorkItemExecutionState::Runnable {
                        generation: 1,
                        recovery_ref: None,
                    },
                },
            );
            db.transaction(|tx| persist_state_tx(tx, &execution))?;
            let mut released = initial.clone();
            released.current_work_item_id = None;
            released.current_turn_work_item_id = None;
            let mut brief =
                BriefRecord::new("agent-a", BriefKind::Result, "agent deleted", None, None);
            brief.work_item_id = Some(work.id.clone());
            let mut completed = work.clone();
            completed.revision += 1;
            completed.state = WorkItemState::Completed;
            completed.result_brief_id = Some(brief.id.clone());
            completed.result_summary = Some(brief.text.clone());
            let now = Utc::now();
            completed.completion_intent = Some(WorkItemCompletionIntent {
                work_item_id: work.id.clone(),
                source_activation_id: None,
                source_message_id: None,
                source_turn_id: None,
                expected_work_revision: work.revision,
                report_requirement: CompletionReportRequirement::Required,
                report_state: CompletionReportState::Bound,
                result_brief_id: Some(brief.id.clone()),
                created_at: now,
                updated_at: now,
            });
            let mutation = WorkItemMutation::Update {
                record: completed.clone(),
                expected_revision: work.revision,
            };
            // The normal path must still reject terminalizing a focused item.
            assert!(db
                .transitions()
                .commit_work_item(&WorkItemTransitionCommand {
                    agent_id: "agent-a".into(),
                    mutation: mutation.clone(),
                    agent_state: None,
                    brief_evidence: vec![brief.clone()],
                    audit_events: Vec::new(),
                    index_changes: Vec::new(),
                    notify_scheduler: false,
                    fault: None,
                })
                .is_err());
            let mut command = WorkItemFocusTransitionCommand {
                agent_id: "agent-a".into(),
                work_items: vec![mutation],
                wait_conditions: Vec::new(),
                active_continuation_expectations: None,
                continuation_expectations: Vec::new(),
                continuations: Vec::new(),
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(initial.clone())),
                    record: Box::new(released.clone()),
                },
                brief_evidence: vec![brief.clone()],
                audit_events: vec![AuditEvent::legacy("deleted_work", serde_json::json!({}))],
                index_changes: vec![index_change("work_item", &work.id)],
                notify_scheduler: true,
                fault,
            };
            assert!(
                db.transitions()
                    .commit_agent_deletion_work_item(&command)
                    .is_err(),
                "deletion retirement cannot be used by a running agent"
            );
            db.agent_deletions()
                .begin("agent-a", identity.revision, "operator", false)?;
            let audits = db.audit_events().recent(Some("agent-a"), 100)?;
            let mut stale = command.clone();
            stale.agent_state.expected.as_mut().unwrap().pending += 1;
            assert!(db
                .transitions()
                .commit_agent_deletion_work_item(&stale)
                .is_err());
            let result = db.transitions().commit_agent_deletion_work_item(&command);
            if fault.is_some() {
                assert!(result.is_err());
                assert_eq!(db.agent_states().latest("agent-a")?, Some(initial));
                assert_eq!(db.work_items().latest(&work.id)?, Some(work));
                assert_eq!(
                    db.transitions()
                        .load_execution_protocol_state_if_initialized("agent-a")?,
                    Some(execution)
                );
                assert!(db.evidence().brief_by_id("agent-a", &brief.id)?.is_none());
                assert_eq!(db.audit_events().recent(Some("agent-a"), 100)?, audits);
                assert!(db
                    .runtime_index_outbox()
                    .read_after("agent-a", 0, 100)?
                    .is_empty());
            } else {
                assert!(result?.applied);
                command.fault = None;
                assert!(
                    !db.transitions()
                        .commit_agent_deletion_work_item(&command)?
                        .applied
                );
                assert_eq!(db.agent_states().latest("agent-a")?, Some(released));
                assert_eq!(db.work_items().latest(&work.id)?, Some(completed));
                let state = db
                    .transitions()
                    .load_execution_protocol_state_if_initialized("agent-a")?
                    .unwrap();
                assert!(matches!(&state.work_items[&work.id].state,
                    WorkItemExecutionState::Terminal { completion, .. } if completion == &brief.id));
                assert_eq!(
                    db.runtime_index_outbox()
                        .read_after("agent-a", 0, 100)?
                        .len(),
                    1
                );
                assert_eq!(
                    db.audit_events().recent(Some("agent-a"), 100)?.len(),
                    audits.len() + 1
                );
            }
        }
        Ok(())
    }

    #[test]
    fn work_item_focus_transition_faults_roll_back_focus_and_continuation() -> Result<()> {
        for fault in [
            TransitionFaultPoint::AfterValidation,
            TransitionFaultPoint::AfterCanonicalWrites,
            TransitionFaultPoint::AfterAuditWrites,
            TransitionFaultPoint::BeforeCommit,
        ] {
            let (_dir, db) = runtime_db()?;
            let first = work_item("work-first");
            let second = work_item("work-second");
            db.work_items().insert_new(&first)?;
            db.work_items().insert_new(&second)?;
            let mut initial_state = AgentState::new("agent-a");
            initial_state.current_work_item_id = Some(first.id.clone());
            db.agent_states().upsert_for_fixture(&initial_state)?;
            let mut next_state = initial_state.clone();
            next_state.current_work_item_id = Some(second.id.clone());
            let continuation = WorkItemContinuationFrame::new_on_completed(
                "agent-a",
                first.id.clone(),
                second.id.clone(),
                None,
            );

            db.transitions()
                .commit_work_item_focus(&WorkItemFocusTransitionCommand {
                    agent_id: "agent-a".into(),
                    work_items: Vec::new(),
                    wait_conditions: Vec::new(),
                    active_continuation_expectations: None,
                    continuation_expectations: Vec::new(),
                    continuations: vec![continuation],
                    agent_state: AgentStateMutation {
                        expected: Some(Box::new(initial_state.clone())),
                        record: Box::new(next_state),
                    },
                    brief_evidence: Vec::new(),
                    audit_events: vec![AuditEvent::legacy(
                        "work_item_picked",
                        serde_json::json!({}),
                    )],
                    index_changes: Vec::new(),
                    notify_scheduler: true,
                    fault: Some(fault),
                })
                .unwrap_err();

            assert_eq!(db.agent_states().latest("agent-a")?, Some(initial_state));
            assert!(db.work_item_continuations().latest_all()?.is_empty());
            assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn work_item_focus_transition_restores_caller_atomically_with_completion() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let caller = work_item("work-caller");
        let mut active = work_item("work-active");
        let now = Utc::now();
        active.state = WorkItemState::Completing;
        active.completion_intent = Some(WorkItemCompletionIntent {
            work_item_id: active.id.clone(),
            source_activation_id: None,
            source_message_id: None,
            source_turn_id: None,
            expected_work_revision: active.revision,
            report_requirement: CompletionReportRequirement::Required,
            report_state: CompletionReportState::Pending,
            result_brief_id: None,
            created_at: now,
            updated_at: now,
        });
        active.updated_at = now;
        db.work_items().insert_new(&caller)?;
        db.work_items().insert_new(&active)?;
        let frame = WorkItemContinuationFrame::new_on_completed(
            "agent-a",
            caller.id.clone(),
            active.id.clone(),
            None,
        );
        db.work_item_continuations().upsert(&frame)?;
        let initial_state = AgentState::new("agent-a");
        db.agent_states().upsert_for_fixture(&initial_state)?;
        let mut next_state = initial_state.clone();
        next_state.current_work_item_id = Some(caller.id.clone());
        next_state.current_turn_work_item_id = Some(caller.id.clone());
        let mut result_brief = BriefRecord::new(
            "agent-a",
            BriefKind::Result,
            "transition completed",
            None,
            None,
        );
        result_brief.work_item_id = Some(active.id.clone());
        let mut completed = active.clone();
        completed.revision = 2;
        completed.state = WorkItemState::Completed;
        completed.result_brief_id = Some(result_brief.id.clone());
        completed.result_summary = Some(result_brief.text.clone());
        completed.completion_intent = Some(WorkItemCompletionIntent {
            work_item_id: active.id.clone(),
            source_activation_id: None,
            source_message_id: None,
            source_turn_id: None,
            expected_work_revision: active.revision,
            report_requirement: CompletionReportRequirement::Required,
            report_state: CompletionReportState::Bound,
            result_brief_id: Some(result_brief.id.clone()),
            created_at: now,
            updated_at: now,
        });
        completed.updated_at = now;
        let resumed = frame.clone().resume("active_work_item_completed");

        db.transitions()
            .commit_work_item_focus(&WorkItemFocusTransitionCommand {
                agent_id: "agent-a".into(),
                work_items: vec![WorkItemMutation::Update {
                    record: completed.clone(),
                    expected_revision: active.revision,
                }],
                wait_conditions: Vec::new(),
                active_continuation_expectations: None,
                continuation_expectations: vec![frame],
                continuations: vec![resumed],
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(initial_state)),
                    record: Box::new(next_state.clone()),
                },
                brief_evidence: vec![result_brief],
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: true,
                fault: None,
            })?;

        assert_eq!(db.agent_states().latest("agent-a")?, Some(next_state));
        assert_eq!(
            db.work_items().latest(&active.id)?.unwrap().state,
            WorkItemState::Completed
        );
        assert_eq!(
            db.work_item_continuations().latest_all()?[0].state,
            WorkItemContinuationState::Resumed
        );
        Ok(())
    }

    #[test]
    fn completion_transition_accepts_matching_active_continuation_cancellation() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let active = work_item("work-active");
        let mut completed = active.clone();
        completed.state = WorkItemState::Completed;
        completed.revision += 1;
        let frame = WorkItemContinuationFrame::new_on_completed(
            "agent-a",
            "work-completed-caller",
            active.id.clone(),
            None,
        );
        db.work_item_continuations().upsert(&frame)?;
        let now = Utc::now();
        let completion = CompletionTransition {
            requires_execution_continuation: true,
            work_items: vec![WorkItemMutation::Update {
                record: completed,
                expected_revision: active.revision,
            }],
            wait_conditions: Vec::new(),
            continuation_expectations: vec![frame.clone()],
            continuations: vec![frame.cancel("suspended_work_item_not_open")],
            tool_execution: ToolExecutionRecord {
                id: "tool-cancel-orphan-continuation".into(),
                agent_id: "agent-a".into(),
                work_item_id: Some(active.id),
                turn_index: 1,
                turn_id: Some("turn-cancel-orphan-continuation".into()),
                tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
                created_at: now,
                completed_at: Some(now),
                duration_ms: 1,
                authority_class: AuthorityClass::RuntimeInstruction,
                status: ToolExecutionStatus::Success,
                input: serde_json::json!({}),
                output: serde_json::json!({}),
                summary: "completed WorkItem".into(),
                call_binding: None,
                invocation_surface: None,
            },
            index_changes: Vec::new(),
        };
        let mut connection = db.connection()?;
        let tx = connection.transaction()?;

        validate_completion_transition_tx(&tx, "agent-a", &completion)?;
        Ok(())
    }

    #[test]
    fn continuation_update_rejects_stale_expected_frame() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let frame = WorkItemContinuationFrame::new_on_completed(
            "agent-a",
            "work-parent",
            "work-active",
            None,
        );
        db.work_item_continuations().upsert(&frame)?;
        let concurrent = frame.clone().resume("concurrent_resolution");
        db.work_item_continuations().upsert(&concurrent)?;
        let stale_update = frame.clone().cancel("stale_resolution");
        let mut connection = db.connection()?;
        let tx = connection.transaction()?;

        let error = validate_work_item_continuation_tx(&tx, &stale_update, &[frame]).unwrap_err();

        let conflict = error
            .downcast_ref::<RuntimeStateTransitionConflict>()
            .expect("stale continuation frame should return typed conflict");
        assert_eq!(conflict.domain(), "work_item_continuation");
        assert_eq!(conflict.record_id(), stale_update.id);
        assert_eq!(conflict.code(), "revision_conflict");
        assert!(conflict.retryable());
        assert_eq!(db.work_item_continuations().recent(1)?, vec![concurrent]);
        Ok(())
    }

    #[test]
    fn focus_transition_rejects_stale_active_continuation_topology() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let initial_state = AgentState::new("agent-a");
        db.agent_states().upsert_for_fixture(&initial_state)?;
        let frame = WorkItemContinuationFrame::new_on_completed(
            "agent-a",
            "work-parent",
            "work-active",
            None,
        );
        db.work_item_continuations().upsert(&frame)?;
        let competing = WorkItemContinuationFrame::new_on_completed(
            "agent-a",
            "work-parent",
            "work-competing",
            None,
        );
        db.work_item_continuations().upsert(&competing)?;
        let mut next_state = initial_state.clone();
        next_state.current_work_item_id = Some("work-parent".into());

        let error = db
            .transitions()
            .commit_work_item_focus(&WorkItemFocusTransitionCommand {
                agent_id: "agent-a".into(),
                work_items: Vec::new(),
                wait_conditions: Vec::new(),
                active_continuation_expectations: Some(vec![frame.clone()]),
                continuation_expectations: vec![frame.clone()],
                continuations: vec![frame.clone().resume("explicit_pick")],
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(initial_state.clone())),
                    record: Box::new(next_state),
                },
                brief_evidence: Vec::new(),
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: true,
                fault: None,
            })
            .unwrap_err();

        let conflict = error
            .downcast_ref::<RuntimeStateTransitionConflict>()
            .expect("stale topology should return typed conflict");
        assert_eq!(conflict.domain(), "work_item_continuation_topology");
        assert_eq!(conflict.record_id(), "agent-a");
        assert_eq!(conflict.code(), "revision_conflict");
        assert!(conflict.retryable());
        assert_eq!(db.agent_states().latest("agent-a")?, Some(initial_state));
        assert_eq!(
            db.work_item_continuations()
                .active_for_agent("agent-a")?
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn focus_transition_active_continuation_topology_fence_is_idempotent() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let parent = work_item("work-parent");
        let active = work_item("work-active");
        db.work_items().insert_new(&parent)?;
        db.work_items().insert_new(&active)?;
        let mut initial_state = AgentState::new("agent-a");
        initial_state.current_work_item_id = Some(active.id.clone());
        db.agent_states().upsert_for_fixture(&initial_state)?;
        let frame = WorkItemContinuationFrame::new_on_completed(
            "agent-a",
            parent.id.clone(),
            active.id,
            None,
        );
        db.work_item_continuations().upsert(&frame)?;
        let mut next_state = initial_state.clone();
        next_state.current_work_item_id = Some(parent.id);
        let command = WorkItemFocusTransitionCommand {
            agent_id: "agent-a".into(),
            work_items: Vec::new(),
            wait_conditions: Vec::new(),
            active_continuation_expectations: Some(vec![frame.clone()]),
            continuation_expectations: vec![frame.clone()],
            continuations: vec![frame.resume("explicit_pick")],
            agent_state: AgentStateMutation {
                expected: Some(Box::new(initial_state)),
                record: Box::new(next_state.clone()),
            },
            brief_evidence: Vec::new(),
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: true,
            fault: None,
        };

        db.transitions().commit_work_item_focus(&command)?;
        db.transitions().commit_work_item_focus(&command)?;

        assert_eq!(db.agent_states().latest("agent-a")?, Some(next_state));
        assert!(db
            .work_item_continuations()
            .active_for_agent("agent-a")?
            .is_empty());
        Ok(())
    }

    #[test]
    fn concurrent_focus_commands_require_the_same_expected_agent_state() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let first = work_item("work-first");
        let second = work_item("work-second");
        db.work_items().insert_new(&first)?;
        db.work_items().insert_new(&second)?;
        let initial_state = AgentState::new("agent-a");
        db.agent_states().upsert_for_fixture(&initial_state)?;
        let command = |target: &WorkItemRecord| {
            let mut next_state = initial_state.clone();
            next_state.current_work_item_id = Some(target.id.clone());
            WorkItemFocusTransitionCommand {
                agent_id: "agent-a".into(),
                work_items: Vec::new(),
                wait_conditions: Vec::new(),
                active_continuation_expectations: None,
                continuation_expectations: Vec::new(),
                continuations: Vec::new(),
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(initial_state.clone())),
                    record: Box::new(next_state),
                },
                brief_evidence: Vec::new(),
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: true,
                fault: None,
            }
        };

        assert!(
            db.transitions()
                .commit_work_item_focus(&command(&first))?
                .applied
        );
        let error = db
            .transitions()
            .commit_work_item_focus(&command(&second))
            .unwrap_err();
        let conflict = error
            .downcast_ref::<RuntimeStateTransitionConflict>()
            .expect("concurrent agent state mutation should return typed conflict");
        assert_eq!(conflict.domain(), "agent_state");
        assert_eq!(conflict.record_id(), "agent-a");
        assert_eq!(conflict.code(), "revision_conflict");
        assert!(conflict.retryable());
        assert_eq!(
            db.agent_states()
                .latest("agent-a")?
                .and_then(|state| state.current_work_item_id),
            Some(first.id)
        );
        Ok(())
    }

    #[test]
    fn wait_transition_rolls_back_work_item_wait_audit_and_outbox_together() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let initial = work_item("work-wait");
        db.work_items().insert_new(&initial)?;
        let mut blocked = initial.clone();
        blocked.revision = 2;
        blocked.blocked_by = Some("waiting for task".into());
        blocked.updated_at = Utc::now();
        let wait = wait_condition("wait-1", &initial.id, "task-1");

        db.transitions()
            .commit_wait(&WaitTransitionCommand {
                task_result_admission: None,
                agent_id: "agent-a".into(),
                work_items: vec![WorkItemMutation::Update {
                    record: blocked,
                    expected_revision: 1,
                }],
                expected_wait_conditions: Vec::new(),
                wait_conditions: vec![wait],
                timer_wake: None,
                agent_state: None,
                audit_events: vec![AuditEvent::legacy("wait_registered", serde_json::json!({}))],
                index_changes: vec![index_change("work_item", &initial.id)],
                notify_scheduler: true,
                fault: Some(TransitionFaultPoint::AfterAuditWrites),
            })
            .unwrap_err();

        assert_eq!(db.work_items().latest(&initial.id)?.unwrap(), initial);
        assert!(db.wait_conditions().latest_all()?.is_empty());
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        assert_eq!(
            db.runtime_index_outbox()
                .high_watermark_for_agent("agent-a")?,
            0
        );
        Ok(())
    }

    #[test]
    fn queue_settlement_fault_preserves_claimable_queue_entry() -> Result<()> {
        for fault in [
            TransitionFaultPoint::AfterCanonicalWrites,
            TransitionFaultPoint::AfterAuditWrites,
            TransitionFaultPoint::BeforeCommit,
        ] {
            let (_dir, db) = runtime_db()?;
            let now = Utc::now();
            let queued = QueueEntryRecord {
                message_id: "message-1".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            };
            db.queue_entries().upsert(&queued)?;
            let mut initial_state = AgentState::new("agent-a");
            initial_state.pending = 1;
            db.agent_states().upsert_for_fixture(&initial_state)?;
            let mut settled_state = initial_state.clone();
            settled_state.pending = 0;
            let transcript = TranscriptEntry::new(
                "agent-a",
                crate::types::TranscriptEntryKind::IncomingMessage,
                None,
                Some(queued.message_id.clone()),
                serde_json::json!({}),
            );
            let mut processed = queued.clone();
            processed.status = QueueEntryStatus::Processed;
            processed.updated_at = now + chrono::Duration::seconds(1);

            db.transitions()
                .commit_queue(&QueueTransitionCommand {
                    agent_id: "agent-a".into(),
                    operation: QueueOperation::Settle,
                    mutation: QueueMutation::Upsert(processed),
                    scheduler_claim_work_item: None,
                    agent_state: Some(AgentStateMutation {
                        expected: Some(Box::new(initial_state.clone())),
                        record: Box::new(settled_state),
                    }),
                    message_evidence: Vec::new(),
                    transcript_entries: vec![transcript],
                    turn_record: None,
                    audit_events: vec![AuditEvent::legacy("queue_settled", serde_json::json!({}))],
                    notify_scheduler: true,
                    fault: Some(fault),
                    brief_evidence: Vec::new(),
                })
                .unwrap_err();

            let latest = db.queue_entries().latest_all()?;
            assert_eq!(latest.len(), 1);
            assert_eq!(latest[0].status, QueueEntryStatus::Queued);
            assert_eq!(db.agent_states().latest("agent-a")?, Some(initial_state));
            assert!(db.transcript_entries().all(Some("agent-a"))?.is_empty());
            assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn queue_terminal_settlement_interrupts_deferred_completion_tool_for_all_exit_reasons(
    ) -> Result<()> {
        for (case, reason, queue_status) in [
            ("cancel", "operator_aborted", QueueEntryStatus::Interrupted),
            ("shutdown", "daemon_shutdown", QueueEntryStatus::Interrupted),
            ("runtime-error", "runtime_error", QueueEntryStatus::Aborted),
            ("restart", "runtime_restart", QueueEntryStatus::Interrupted),
        ] {
            let (_dir, db) = runtime_db()?;
            let now = Utc::now();
            let message_id = format!("message-deferred-completion-{case}");
            let turn_id = format!("turn-deferred-completion-{case}");
            let queued = QueueEntryRecord {
                message_id,
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Dequeued,
                created_at: now,
                updated_at: now,
            };
            db.queue_entries().upsert(&queued)?;
            let deferred = deferred_completion_tool(&turn_id, now);
            db.evidence().append_tool_execution(&deferred)?;
            let terminal = crate::types::TurnTerminalRecord {
                turn_id,
                turn_index: 1,
                kind: crate::types::TurnTerminalKind::Aborted,
                reason: Some(reason.into()),
                last_assistant_message: None,
                no_brief_reason: None,
                checkpoint: None,
                completed_at: now + chrono::Duration::seconds(2),
                duration_ms: 2_000,
            };
            let mut turn = TurnRecord::new("agent-a", &terminal.turn_id, terminal.turn_index);
            turn.tool_execution_ids = vec![deferred.id.clone()];
            turn.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(&terminal));
            let mut settled_queue = queued;
            settled_queue.status = queue_status;
            settled_queue.updated_at = terminal.completed_at;

            let commit = db.transitions().commit_queue_with_execution_protocol(
                &QueueTransitionCommand {
                    agent_id: "agent-a".into(),
                    operation: QueueOperation::Settle,
                    mutation: QueueMutation::Upsert(settled_queue),
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: Some(turn),
                    audit_events: Vec::new(),
                    notify_scheduler: false,
                    fault: None,
                    brief_evidence: Vec::new(),
                },
                &ExecutionProtocolTransition::default(),
            )?;
            assert!(commit.applied);

            let interrupted = db
                .evidence()
                .tool_execution_by_id("agent-a", &deferred.id)?
                .expect("terminal settlement must retain the tool execution");
            assert_eq!(commit.effects.tool_executions, vec![interrupted.clone()]);
            assert_eq!(
                commit.effects.turns,
                vec![db
                    .turn_records()
                    .by_id(Some("agent-a"), &terminal.turn_id)?
                    .unwrap()]
            );
            assert_eq!(interrupted.status, ToolExecutionStatus::Interrupted);
            assert_eq!(interrupted.completed_at, Some(terminal.completed_at));
            assert_eq!(interrupted.output["reason"], reason);
            assert_eq!(
                interrupted.output["completion_request_id"],
                "completion-request-a"
            );
        }
        Ok(())
    }

    #[test]
    fn queue_terminal_fault_rolls_back_deferred_tool_interruption() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
        let queued = QueueEntryRecord {
            message_id: "message-deferred-completion-fault".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Dequeued,
            created_at: now,
            updated_at: now,
        };
        db.queue_entries().upsert(&queued)?;
        let deferred = deferred_completion_tool("turn-deferred-completion-fault", now);
        db.evidence().append_tool_execution(&deferred)?;
        let terminal = crate::types::TurnTerminalRecord {
            turn_id: "turn-deferred-completion-fault".into(),
            turn_index: 1,
            kind: crate::types::TurnTerminalKind::Aborted,
            reason: Some("runtime_restart".into()),
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: now + chrono::Duration::seconds(2),
            duration_ms: 2_000,
        };
        let mut turn = TurnRecord::new("agent-a", &terminal.turn_id, terminal.turn_index);
        turn.tool_execution_ids = vec![deferred.id.clone()];
        turn.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(&terminal));
        let mut interrupted_queue = queued.clone();
        interrupted_queue.status = QueueEntryStatus::Interrupted;
        interrupted_queue.updated_at = terminal.completed_at;

        db.transitions()
            .commit_queue_with_execution_protocol(
                &QueueTransitionCommand {
                    agent_id: "agent-a".into(),
                    operation: QueueOperation::Settle,
                    mutation: QueueMutation::Upsert(interrupted_queue),
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: Some(turn),
                    audit_events: Vec::new(),
                    notify_scheduler: false,
                    fault: Some(TransitionFaultPoint::AfterCanonicalWrites),
                    brief_evidence: Vec::new(),
                },
                &ExecutionProtocolTransition::default(),
            )
            .unwrap_err();

        assert_eq!(db.queue_entries().latest_all()?, vec![queued]);
        assert_eq!(
            db.evidence()
                .tool_execution_by_id("agent-a", &deferred.id)?
                .expect("deferred record must remain after rollback"),
            deferred
        );
        assert!(db
            .turn_records()
            .recent_for_agent("agent-a", 10)?
            .is_empty());
        Ok(())
    }

    #[test]
    fn queue_claim_and_execution_admission_roll_back_together() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
        let queued = QueueEntryRecord {
            message_id: "message-execution-fault".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        };
        db.queue_entries().upsert(&queued)?;
        let mut claimed = queued.clone();
        claimed.status = QueueEntryStatus::Dequeued;
        claimed.updated_at += chrono::Duration::seconds(1);

        db.transitions()
            .commit_queue_with_execution_protocol(
                &QueueTransitionCommand {
                    agent_id: "agent-a".into(),
                    operation: QueueOperation::Claim,
                    mutation: QueueMutation::Consume(claimed),
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: None,
                    audit_events: Vec::new(),
                    notify_scheduler: false,
                    fault: Some(TransitionFaultPoint::AfterCanonicalWrites),
                    brief_evidence: Vec::new(),
                },
                &execution_admission(
                    &queued.message_id,
                    "attempt-execution-fault",
                    "work-execution-fault",
                ),
            )
            .unwrap_err();

        assert_eq!(db.queue_entries().latest_all()?, vec![queued]);
        let connection = db.connection()?;
        let partitions: i64 = connection.query_row(
            "SELECT COUNT(*) FROM execution_protocol_partitions",
            [],
            |row| row.get(0),
        )?;
        let attempts: i64 = connection.query_row(
            "SELECT COUNT(*) FROM execution_protocol_attempts",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(partitions, 0);
        assert_eq!(attempts, 0);
        Ok(())
    }

    #[test]
    fn completion_commit_replay_is_a_noop_after_agent_state_advances() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
        let mut open = work_item("work-completion-replay");
        open.updated_at = now;
        db.work_items().insert_new(&open)?;
        db.agent_identities().upsert(&AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ))?;
        let mut initial_state = AgentState::new("agent-a");
        initial_state.current_work_item_id = Some(open.id.clone());
        initial_state.current_turn_work_item_id = Some(open.id.clone());
        db.agent_states().upsert_for_fixture(&initial_state)?;

        let queued = QueueEntryRecord {
            message_id: "message-completion-replay".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        };
        db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(queued.clone()),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &execution_admission(&queued.message_id, "attempt-completion-replay", &open.id),
        )?;
        let mut dequeued = queued.clone();
        dequeued.status = QueueEntryStatus::Dequeued;
        dequeued.updated_at = now + chrono::Duration::seconds(1);
        db.transitions().commit_queue(&QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Claim,
            mutation: QueueMutation::Consume(dequeued.clone()),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        })?;

        let turn_id = "turn-completion-replay";
        let mut brief = BriefRecord::new(
            "agent-a",
            BriefKind::Result,
            "completion replay result",
            None,
            None,
        );
        brief.work_item_id = Some(open.id.clone());
        brief.turn_id = Some(turn_id.into());
        brief.related_message_id = Some(queued.message_id.clone());
        let mut completed = open.clone();
        completed.revision = 2;
        completed.state = WorkItemState::Completed;
        completed.result_brief_id = Some(brief.id.clone());
        completed.result_summary = Some(brief.text.clone());
        completed.completion_intent = Some(WorkItemCompletionIntent {
            work_item_id: completed.id.clone(),
            source_activation_id: Some("attempt-completion-replay".into()),
            source_message_id: Some(queued.message_id.clone()),
            source_turn_id: Some(turn_id.into()),
            expected_work_revision: open.revision,
            report_requirement: CompletionReportRequirement::Required,
            report_state: CompletionReportState::Bound,
            result_brief_id: Some(brief.id.clone()),
            created_at: now,
            updated_at: now,
        });
        completed.updated_at = now + chrono::Duration::seconds(2);
        let tool_execution = ToolExecutionRecord {
            id: "tool-completion-replay".into(),
            agent_id: "agent-a".into(),
            work_item_id: Some(open.id.clone()),
            turn_index: 1,
            turn_id: Some(turn_id.into()),
            tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
            created_at: now,
            completed_at: Some(now + chrono::Duration::seconds(2)),
            duration_ms: 1,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({"work_item_id": open.id}),
            output: serde_json::json!({"status": "completed"}),
            summary: "completed WorkItem".into(),
            call_binding: None,
            invocation_surface: None,
        };
        let mut turn = TurnRecord::new("agent-a", turn_id, 1);
        turn.current_work_item_id = Some(open.id.clone());
        turn.input_message_ids = vec![queued.message_id.clone()];
        turn.tool_execution_ids = vec![tool_execution.id.clone()];
        turn.produced_brief_ids = vec![brief.id.clone()];
        turn.completed_work_item_ids = vec![open.id.clone()];
        turn.created_at = now;
        let mut processed = dequeued;
        processed.status = QueueEntryStatus::Processed;
        processed.updated_at = now + chrono::Duration::seconds(2);
        let mut committed_state = initial_state.clone();
        committed_state.current_work_item_id = None;
        committed_state.current_turn_work_item_id = None;
        committed_state.current_turn_id = Some(turn_id.into());
        let audit = AuditEvent::legacy(
            "completion_commit_replay",
            serde_json::json!({"work_item_id": open.id}),
        );
        let index_change = index_change("work_item", &open.id);
        let command = QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Settle,
            mutation: QueueMutation::Upsert(processed),
            scheduler_claim_work_item: None,
            agent_state: Some(AgentStateMutation {
                expected: Some(Box::new(initial_state)),
                record: Box::new(committed_state.clone()),
            }),
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: Some(turn),
            audit_events: vec![audit],
            notify_scheduler: true,
            fault: None,
            brief_evidence: vec![brief.clone()],
        };
        let execution = ExecutionProtocolTransition {
            bootstrap: None,
            commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                outcome: ExecutionOutcomeRecord {
                    outcome_id: "outcome-completion-replay".into(),
                    attempt_id: "attempt-completion-replay".into(),
                    outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Complete {
                        completion: brief.id.clone(),
                    }),
                    created_at: now.to_rfc3339(),
                },
            })],
        };
        let completion = CompletionTransition {
            requires_execution_continuation: true,
            work_items: vec![WorkItemMutation::Update {
                record: completed,
                expected_revision: open.revision,
            }],
            wait_conditions: Vec::new(),
            continuation_expectations: Vec::new(),
            continuations: Vec::new(),
            tool_execution,
            index_changes: vec![index_change],
        };

        assert!(
            db.transitions()
                .commit_queue_with_completion(&command, &execution, &completion)?
                .applied
        );
        assert!(
            !db.transitions()
                .commit_queue_with_completion(&command, &execution, &completion)?
                .applied
        );
        assert_eq!(db.agent_states().latest("agent-a")?, Some(committed_state));
        assert_eq!(db.audit_events().recent(Some("agent-a"), 10)?.len(), 1);
        assert_eq!(
            db.runtime_index_outbox()
                .read_after("agent-a", 0, 10)?
                .len(),
            1
        );
        let connection = db.connection()?;
        for (table, expected) in [
            ("queue_entries", 1_i64),
            ("work_items", 1),
            ("turn_records", 1),
            ("briefs", 1),
            ("tool_executions", 1),
            ("execution_protocol_outcomes", 1),
        ] {
            let count: i64 =
                connection.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })?;
            assert_eq!(count, expected, "{table} must remain exactly-once");
        }
        Ok(())
    }

    #[test]
    fn wait_registration_and_execution_settlement_roll_back_together() -> Result<()> {
        for fault in [
            TransitionFaultPoint::AfterValidation,
            TransitionFaultPoint::AfterCanonicalWrites,
            TransitionFaultPoint::AfterAuditWrites,
            TransitionFaultPoint::BeforeCommit,
        ] {
            let (_dir, db) = runtime_db()?;
            let now = Utc::now();
            db.agent_states()
                .upsert_for_fixture(&AgentState::new("agent-a"))?;
            db.agent_identities().upsert(&AgentIdentityRecord::new(
                "agent-a",
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ))?;
            let admission = execution_admission("message-wait", "attempt-wait", "work-wait");
            db.transitions().commit_queue_with_execution_protocol(
                &QueueTransitionCommand {
                    agent_id: "agent-a".into(),
                    operation: QueueOperation::Admit,
                    mutation: QueueMutation::Upsert(QueueEntryRecord {
                        message_id: "message-wait".into(),
                        agent_id: "agent-a".into(),
                        priority: Priority::Normal,
                        status: QueueEntryStatus::Queued,
                        created_at: now,
                        updated_at: now,
                    }),
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: None,
                    audit_events: Vec::new(),
                    notify_scheduler: false,
                    fault: None,
                    brief_evidence: Vec::new(),
                },
                &admission,
            )?;
            let wait = wait_condition("wait-execution", "work-wait", "task-wait");
            let settlement = ExecutionProtocolTransition {
                bootstrap: None,
                commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                    outcome: ExecutionOutcomeRecord {
                        outcome_id: "outcome-wait".into(),
                        attempt_id: "attempt-wait".into(),
                        outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Wait {
                            wait: WaitReference {
                                wait_id: wait.id.clone(),
                            },
                        }),
                        created_at: now.to_rfc3339(),
                    },
                })],
            };
            db.transitions()
                .commit_wait_with_execution_protocol(
                    &WaitTransitionCommand {
                        task_result_admission: None,
                        agent_id: "agent-a".into(),
                        work_items: Vec::new(),
                        expected_wait_conditions: Vec::new(),
                        wait_conditions: vec![wait.clone()],
                        timer_wake: None,
                        agent_state: None,
                        audit_events: Vec::new(),
                        index_changes: Vec::new(),
                        notify_scheduler: false,
                        fault: Some(fault),
                    },
                    &settlement,
                )
                .unwrap_err();

            assert!(db.wait_conditions().latest_all()?.is_empty());
            let state = db
                .transitions()
                .load_execution_protocol_state_if_initialized("agent-a")?
                .expect("admission state");
            assert_eq!(
                state.attempts["attempt-wait"].state,
                ExecutionAttemptState::Open
            );

            db.transitions().commit_wait_with_execution_protocol(
                &WaitTransitionCommand {
                    task_result_admission: None,
                    agent_id: "agent-a".into(),
                    work_items: Vec::new(),
                    expected_wait_conditions: Vec::new(),
                    wait_conditions: vec![wait],
                    timer_wake: None,
                    agent_state: None,
                    audit_events: Vec::new(),
                    index_changes: Vec::new(),
                    notify_scheduler: false,
                    fault: None,
                },
                &settlement,
            )?;
            let state = db
                .transitions()
                .load_execution_protocol_state_if_initialized("agent-a")?
                .expect("settled state");
            assert_eq!(
                state.attempts["attempt-wait"].state,
                ExecutionAttemptState::Settled
            );
            assert_eq!(db.wait_conditions().latest_all()?.len(), 1);
        }
        Ok(())
    }

    // #3816 G1: a queue claim that resolves a wait and unblocks its Open
    // WorkItem must synchronize the execution registration in the same
    // transaction. Claims without a WorkItem-bound Admit command used to
    // advance only the durable revision, stranding the registration behind
    // durable state and dooming every later settlement of that WorkItem.
    #[test]
    fn queue_claim_wait_resolution_advances_execution_registration() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
        let scope = InputEvidenceScope {
            agent_id: "agent-a".into(),
            identity_incarnation: 1,
        };
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        let open = work_item("work-claim-wait");
        // A Ready owner has bootstrapped Task before accepting result sources.
        db.transaction(|tx| {
            crate::runtime_db::task_snapshot::prepare_task_domain_snapshot_with_budget_tx(
                tx,
                &scope,
                &crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
                    recovery_at: None,
                    query: Default::default(),
                    capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
                    record_limit: 4096,
                    byte_limit: 4 * 1024 * 1024,
                },
                &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
                    crate::config::StateMemoryLimits::default(),
                )?,
            )?
            .require_current()?;
            Ok(())
        })?;
        // Fixture Work must be qualified before the scoped queue claim reads it.
        let insert = PreparedInputTransition::work(
            scope.clone(),
            "insert-work-claim-wait".into(),
            now,
            WorkItemTransitionCommand {
                agent_id: "agent-a".into(),
                mutation: WorkItemMutation::Insert {
                    record: open.clone(),
                },
                agent_state: None,
                brief_evidence: Vec::new(),
                audit_events: Vec::new(),
                index_changes: vec![index_change("work_item", &open.id)],
                notify_scheduler: false,
                fault: None,
            },
            ExecutionProtocolTransition::default(),
            false,
        )?;
        db.transitions_in_scope(&scope)
            .commit_prepared_transition(&insert)?;
        let admission = execution_admission(
            "message-admit-claim",
            "attempt-claim-wait",
            "work-claim-wait",
        );
        let mut source_message = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::InternalFollowup,
            crate::types::MessageOrigin::System {
                subsystem: "fixture".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            crate::types::MessageBody::Text {
                text: "execution that registers the wait".into(),
            },
        );
        source_message.id = "message-admit-claim".into();
        source_message.created_at = now;
        let mut turn = TurnRecord::new("agent-a", "turn-claim-wait", 1);
        turn.current_work_item_id = Some(open.id.clone());
        turn.owner = Some(crate::types::TurnOwner::WorkItem {
            work_item_id: open.id.clone(),
        });
        turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(
            &source_message,
        ));
        turn.input_message_ids.push(source_message.id.clone());
        db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: "message-admit-claim".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: vec![source_message],
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &admission,
        )?;
        // The settling Attempt requires an assigned Turn qualified in this
        // incarnation; an unscoped fixture write leaves only the Turn body.
        let source_claim = QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Claim,
            mutation: QueueMutation::Consume(QueueEntryRecord {
                message_id: "message-admit-claim".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Dequeued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: Some(turn),
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        };
        let source_claim = PreparedInputTransition::queue(
            scope.clone(),
            "claim-source-claim-wait".into(),
            now,
            PreparedQueueTransition::new(source_claim),
        )?;
        db.transitions_in_scope(&scope)
            .commit_prepared_transition(&source_claim)?;
        let mut wait = wait_condition("wait-claim-wait", "work-claim-wait", "task-claim-wait");
        wait.updated_at = now;
        let register_wait = PreparedInputTransition::wait(
            scope.clone(),
            "register-wait-claim-wait".into(),
            now,
            WaitTransitionCommand {
                task_result_admission: None,
                agent_id: "agent-a".into(),
                work_items: Vec::new(),
                expected_wait_conditions: Vec::new(),
                wait_conditions: vec![wait.clone()],
                timer_wake: None,
                agent_state: None,
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: false,
                fault: None,
            },
            ExecutionProtocolTransition {
                bootstrap: None,
                commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                    outcome: ExecutionOutcomeRecord {
                        outcome_id: "outcome-claim-wait".into(),
                        attempt_id: "attempt-claim-wait".into(),
                        outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Wait {
                            wait: WaitReference {
                                wait_id: wait.id.clone(),
                            },
                        }),
                        created_at: now.to_rfc3339(),
                    },
                })],
            },
            None,
        )?;
        db.transitions_in_scope(&scope)
            .commit_prepared_transition(&register_wait)?;
        // The wait fires for a runtime-owned task result message.
        let mut triggered = wait.clone();
        triggered.status = WaitConditionStatus::Triggered;
        triggered.trigger_message_id = Some("message-claim-trigger".into());
        triggered.triggered_at = Some(now + chrono::Duration::seconds(1));
        triggered.updated_at = now + chrono::Duration::seconds(1);
        let trigger_wait = PreparedInputTransition::wait(
            scope.clone(),
            "trigger-wait-claim-wait".into(),
            now + chrono::Duration::seconds(1),
            WaitTransitionCommand {
                task_result_admission: None,
                agent_id: "agent-a".into(),
                work_items: Vec::new(),
                expected_wait_conditions: vec![WaitConditionExpectation {
                    id: wait.id.clone(),
                    agent_id: "agent-a".into(),
                    status: wait.status.clone(),
                    updated_at: wait.updated_at,
                }],
                wait_conditions: vec![triggered.clone()],
                timer_wake: None,
                agent_state: None,
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: false,
                fault: None,
            },
            ExecutionProtocolTransition::default(),
            None,
        )?;
        db.transitions_in_scope(&scope)
            .commit_prepared_transition(&trigger_wait)?;
        let mut trigger_message = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::TaskResult,
            crate::types::MessageOrigin::Task {
                task_id: "task-claim-wait".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            crate::types::MessageBody::Text {
                text: "task result triggers the registered wait".into(),
            },
        );
        trigger_message.id = "message-claim-trigger".into();
        trigger_message.task_id = Some("task-claim-wait".into());
        trigger_message.created_at = now;
        let trigger_admission = PreparedInputTransition::queue(
            scope.clone(),
            "admit-claim-trigger".into(),
            now,
            PreparedQueueTransition::new(QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: trigger_message.id.clone(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: vec![trigger_message],
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            }),
        )?;
        db.transitions_in_scope(&scope)
            .commit_prepared_transition(&trigger_admission)?;
        // The claim resolves the triggered wait and unblocks the WorkItem
        // (revision 1 -> 2) without carrying a WorkItem-bound Admit command.
        let mut resolved = triggered.clone();
        resolved.status = WaitConditionStatus::Resolved;
        resolved.updated_at = now + chrono::Duration::seconds(2);
        resolved.resolved_at = Some(now + chrono::Duration::seconds(2));
        let mut unblocked = open.clone();
        unblocked.revision = 2;
        unblocked.blocked_by = None;
        unblocked.updated_at = now + chrono::Duration::seconds(2);
        let claim = QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Claim,
            mutation: QueueMutation::Consume(QueueEntryRecord {
                message_id: "message-claim-trigger".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Dequeued,
                created_at: now,
                updated_at: now + chrono::Duration::seconds(2),
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        };
        let mut claim = PreparedQueueTransition::new(claim);
        claim.wait_transition = Some(QueueWaitTransition {
            expected: WaitConditionExpectation {
                id: triggered.id.clone(),
                agent_id: "agent-a".into(),
                status: triggered.status.clone(),
                updated_at: triggered.updated_at,
            },
            record: resolved,
            merged_wait_conditions: Vec::new(),
            work_item: Some(WorkItemMutation::Update {
                record: unblocked.clone(),
                expected_revision: open.revision,
            }),
            index_changes: vec![index_change("work_item", &open.id)],
        });
        let claim = PreparedInputTransition::queue(
            scope.clone(),
            "claim-trigger-with-wait-resolution".into(),
            now + chrono::Duration::seconds(2),
            claim,
        )?;
        db.transitions_in_scope(&scope)
            .commit_prepared_transition(&claim)?;
        assert_eq!(
            db.work_items()
                .latest(&open.id)?
                .expect("durable row")
                .revision,
            2
        );
        let protocol = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("execution protocol partition");
        assert_eq!(
            protocol.work_items[&open.id].source_revision, 2,
            "queue claim wait resolution must advance the execution registration \
             in the same transaction as the durable revision"
        );
        // With the invariant intact, the next settlement touching this
        // WorkItem must succeed instead of bailing on stranded revisions.
        let mut next = unblocked.clone();
        next.revision = 3;
        next.updated_at = now + chrono::Duration::seconds(3);
        let follow_up = wait_condition("wait-claim-next", "work-claim-wait", "task-claim-next");
        db.transitions().commit_wait_with_execution_protocol(
            &WaitTransitionCommand {
                task_result_admission: None,
                agent_id: "agent-a".into(),
                work_items: vec![WorkItemMutation::Update {
                    record: next,
                    expected_revision: unblocked.revision,
                }],
                expected_wait_conditions: Vec::new(),
                wait_conditions: vec![follow_up],
                timer_wake: None,
                agent_state: None,
                audit_events: Vec::new(),
                index_changes: vec![index_change("work_item", &open.id)],
                notify_scheduler: false,
                fault: None,
            },
            &ExecutionProtocolTransition::default(),
        )?;
        let protocol = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("execution protocol partition");
        assert_eq!(protocol.work_items[&open.id].source_revision, 3);
        Ok(())
    }

    // #3816 G1 (completion channel): a turn that completes one WorkItem
    // while co-updating another registered Open WorkItem in the same
    // completion commit must synchronize the open registration too. The
    // completion channel used to bypass synchronization entirely, stranding
    // the sibling registration behind its durable revision.
    #[test]
    fn completion_transition_advances_cotouched_open_work_item_registration() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
        let mut completed_item = work_item("work-comp-cotouch");
        completed_item.updated_at = now;
        let mut sibling = work_item("work-open-cotouch");
        sibling.updated_at = now;
        db.work_items().insert_new(&completed_item)?;
        db.work_items().insert_new(&sibling)?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        let mut initial_state = AgentState::new("agent-a");
        initial_state.current_work_item_id = Some(completed_item.id.clone());
        initial_state.current_turn_work_item_id = Some(completed_item.id.clone());
        db.agent_states().upsert_for_fixture(&initial_state)?;
        let queued = QueueEntryRecord {
            message_id: "message-completion-cotouch".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        };
        let mut bootstrap = ExecutionProtocolState::empty("agent-a");
        for record in [&completed_item, &sibling] {
            bootstrap.work_items.insert(
                record.id.clone(),
                WorkItemExecutionRecord {
                    source_revision: 1,
                    state: WorkItemExecutionState::Runnable {
                        generation: 1,
                        recovery_ref: None,
                    },
                },
            );
        }
        let admission = ExecutionProtocolTransition {
            bootstrap: Some(bootstrap),
            commands: vec![ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
                attempt: ExecutionAttempt {
                    input_projection: None,
                    attempt_id: "attempt-completion-cotouch".into(),
                    agent_id: "agent-a".into(),
                    source_message_id: Some(queued.message_id.clone()),
                    source: ExecutionSource {
                        identity: ExecutionSourceIdentity::QueueMessage {
                            message_id: queued.message_id.clone(),
                        },
                        generation: 1,
                    },
                    binding: ExecutionBinding::WorkItem {
                        work_item_id: completed_item.id.clone(),
                    },
                    provenance: ExecutionProvenance {
                        origin: ExecutionOrigin::System,
                        trust: ExecutionTrust::RuntimeInstruction,
                        priority: ExecutionPriority::Normal,
                        correlation_id: None,
                        causation_id: None,
                    },
                    admitted_fences: AdmittedFences {
                        source_revision: 1,
                        work_item_source_revision: Some(1),
                        work_item_generation: Some(1),
                        rejoin: None,
                        agent_control_revision: 1,
                        host_registry_revision: 1,
                    },
                    state: ExecutionAttemptState::Open,
                    run_id: None,
                    turn_id: None,
                    recovery_of_attempt_id: None,
                    terminal_outcome_id: None,
                    admitted_at: "2026-08-01T00:00:00Z".into(),
                    terminal_at: None,
                },
            }))],
        };
        db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(queued.clone()),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &admission,
        )?;
        let mut brief = BriefRecord::new(
            "agent-a",
            crate::types::BriefKind::Result,
            "cotouched completion",
            None,
            None,
        );
        brief.work_item_id = Some(completed_item.id.clone());
        let mut terminal = completed_item.clone();
        terminal.revision = 2;
        terminal.state = WorkItemState::Completed;
        terminal.result_brief_id = Some(brief.id.clone());
        terminal.result_summary = Some(brief.text.clone());
        terminal.completion_intent = Some(WorkItemCompletionIntent {
            work_item_id: terminal.id.clone(),
            source_activation_id: Some("attempt-completion-cotouch".into()),
            source_message_id: Some(queued.message_id.clone()),
            source_turn_id: Some("turn-completion-cotouch".into()),
            expected_work_revision: completed_item.revision,
            report_requirement: CompletionReportRequirement::Required,
            report_state: CompletionReportState::Bound,
            result_brief_id: Some(brief.id.clone()),
            created_at: now,
            updated_at: now,
        });
        terminal.updated_at = now + chrono::Duration::seconds(2);
        let mut advanced_sibling = sibling.clone();
        advanced_sibling.revision = 2;
        advanced_sibling
            .objective
            .push_str(" co-updated in completion");
        advanced_sibling.updated_at = now + chrono::Duration::seconds(2);
        let tool_execution = ToolExecutionRecord {
            id: "tool-completion-cotouch".into(),
            agent_id: "agent-a".into(),
            work_item_id: Some(completed_item.id.clone()),
            turn_index: 1,
            turn_id: Some("turn-completion-cotouch".into()),
            tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
            created_at: now,
            completed_at: Some(now + chrono::Duration::seconds(2)),
            duration_ms: 1,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({"work_item_id": completed_item.id}),
            output: serde_json::json!({"status": "completed"}),
            summary: "completed WorkItem".into(),
            call_binding: None,
            invocation_surface: None,
        };
        let mut turn = TurnRecord::new("agent-a", "turn-completion-cotouch", 1);
        turn.current_work_item_id = Some(completed_item.id.clone());
        turn.input_message_ids = vec![queued.message_id.clone()];
        turn.tool_execution_ids = vec![tool_execution.id.clone()];
        turn.produced_brief_ids = vec![brief.id.clone()];
        turn.completed_work_item_ids = vec![completed_item.id.clone()];
        turn.created_at = now;
        let mut processed = queued.clone();
        processed.status = QueueEntryStatus::Processed;
        processed.updated_at = now + chrono::Duration::seconds(2);
        let initial_state = db
            .agent_states()
            .latest("agent-a")?
            .context("missing State")?;
        let mut committed_state = initial_state.clone();
        committed_state.pending = 0;
        committed_state.current_work_item_id = None;
        committed_state.current_turn_work_item_id = None;
        committed_state.current_turn_id = Some("turn-completion-cotouch".into());
        let command = QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Settle,
            mutation: QueueMutation::Upsert(processed),
            scheduler_claim_work_item: None,
            agent_state: Some(AgentStateMutation {
                expected: Some(Box::new(initial_state)),
                record: Box::new(committed_state.clone()),
            }),
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: Some(turn),
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: vec![brief.clone()],
        };
        let execution = ExecutionProtocolTransition {
            bootstrap: None,
            commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                outcome: ExecutionOutcomeRecord {
                    outcome_id: "outcome-completion-cotouch".into(),
                    attempt_id: "attempt-completion-cotouch".into(),
                    outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Complete {
                        completion: brief.id.clone(),
                    }),
                    created_at: now.to_rfc3339(),
                },
            })],
        };
        let completion = CompletionTransition {
            requires_execution_continuation: false,
            work_items: vec![
                WorkItemMutation::Update {
                    record: terminal.clone(),
                    expected_revision: completed_item.revision,
                },
                WorkItemMutation::Update {
                    record: advanced_sibling.clone(),
                    expected_revision: sibling.revision,
                },
            ],
            wait_conditions: Vec::new(),
            continuation_expectations: Vec::new(),
            continuations: Vec::new(),
            tool_execution,
            index_changes: vec![index_change("work_item", &completed_item.id)],
        };
        assert!(
            db.transitions()
                .commit_queue_with_completion(&command, &execution, &completion)?
                .applied
        );
        assert_eq!(
            db.work_items()
                .latest(&sibling.id)?
                .expect("sibling row")
                .revision,
            2
        );
        let protocol = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("execution protocol partition");
        assert_eq!(
            protocol.work_items[&sibling.id].source_revision, 2,
            "completion channel co-updates must advance the open sibling registration +             in the same transaction as its durable revision"
        );
        Ok(())
    }

    // #3816 P2: a pre-existing durable-ahead drift (for example written
    // before this invariant was enforced) must keep failing closed at the
    // next settlement instead of being silently adopted.
    #[test]
    fn settlement_rejects_preexisting_durable_ahead_drift() -> Result<()> {
        let (dir, db) = runtime_db()?;
        let now = Utc::now();
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        let open = work_item("work-drift");
        db.transitions()
            .commit_work_item(&WorkItemTransitionCommand {
                agent_id: "agent-a".into(),
                mutation: WorkItemMutation::Insert {
                    record: open.clone(),
                },
                agent_state: None,
                brief_evidence: Vec::new(),
                audit_events: Vec::new(),
                index_changes: vec![index_change("work_item", &open.id)],
                notify_scheduler: false,
                fault: None,
            })?;
        let admission = execution_admission("message-admit-drift", "attempt-drift", "work-drift");
        db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: "message-admit-drift".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &admission,
        )?;
        let wait = wait_condition("wait-drift", "work-drift", "task-drift");
        db.transitions().commit_wait_with_execution_protocol(
            &WaitTransitionCommand {
                task_result_admission: None,
                agent_id: "agent-a".into(),
                work_items: Vec::new(),
                expected_wait_conditions: Vec::new(),
                wait_conditions: vec![wait],
                timer_wake: None,
                agent_state: None,
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: false,
                fault: None,
            },
            &ExecutionProtocolTransition {
                bootstrap: None,
                commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
                    outcome: ExecutionOutcomeRecord {
                        outcome_id: "outcome-drift".into(),
                        attempt_id: "attempt-drift".into(),
                        outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Wait {
                            wait: WaitReference {
                                wait_id: "wait-drift".into(),
                            },
                        }),
                        created_at: now.to_rfc3339(),
                    },
                })],
            },
        )?;
        // Simulate a legacy writer that stranded the durable revision ahead
        // of the execution registration (source=1, durable=2).
        let mut drifted = open.clone();
        drifted.revision = 2;
        drifted.updated_at = now + chrono::Duration::seconds(1);
        db.transaction(|tx| {
            tx.execute(
                "UPDATE work_items SET revision = ?1, payload_json = ?2 WHERE work_item_id = ?3",
                rusqlite::params![
                    drifted.revision,
                    serde_json::to_string(&drifted)?,
                    drifted.id
                ],
            )?;
            Ok(())
        })?;
        let mut next = drifted.clone();
        next.revision = 3;
        next.updated_at = now + chrono::Duration::seconds(2);
        let follow_up = wait_condition("wait-drift-next", "work-drift", "task-drift-next");
        let error = db
            .transitions()
            .commit_wait_with_execution_protocol(
                &WaitTransitionCommand {
                    task_result_admission: None,
                    agent_id: "agent-a".into(),
                    work_items: vec![WorkItemMutation::Update {
                        record: next.clone(),
                        expected_revision: drifted.revision,
                    }],
                    expected_wait_conditions: Vec::new(),
                    wait_conditions: vec![follow_up],
                    timer_wake: None,
                    agent_state: None,
                    audit_events: Vec::new(),
                    index_changes: vec![index_change("work_item", &open.id)],
                    notify_scheduler: false,
                    fault: None,
                },
                &ExecutionProtocolTransition::default(),
            )
            .expect_err("pre-existing drift must fail closed");
        assert!(
            error
                .to_string()
                .contains("does not match durable revision"),
            "unexpected error: {error:#}"
        );
        // The same failure must survive a restart: reopening the database
        // cannot silently adopt the drifted revision.
        drop(db);
        let reopened = RuntimeDb::open_and_migrate(
            dir.path().join("state/runtime.sqlite"),
            dir.path().join("state/runtime.lock"),
        )?;
        // The rolled-back commit left durable revision 2; retry from there.
        let retry = next.clone();
        let retry_wait = wait_condition("wait-drift-retry", "work-drift", "task-drift-retry");
        let error = reopened
            .transitions()
            .commit_wait_with_execution_protocol(
                &WaitTransitionCommand {
                    task_result_admission: None,
                    agent_id: "agent-a".into(),
                    work_items: vec![WorkItemMutation::Update {
                        record: retry,
                        expected_revision: drifted.revision,
                    }],
                    expected_wait_conditions: Vec::new(),
                    wait_conditions: vec![retry_wait],
                    timer_wake: None,
                    agent_state: None,
                    audit_events: Vec::new(),
                    index_changes: vec![index_change("work_item", &open.id)],
                    notify_scheduler: false,
                    fault: None,
                },
                &ExecutionProtocolTransition::default(),
            )
            .expect_err("drift must stay rejected after restart");
        assert!(
            error
                .to_string()
                .contains("does not match durable revision"),
            "unexpected error after restart: {error:#}"
        );
        Ok(())
    }

    #[test]
    fn execution_admission_command_is_idempotent_across_queue_commits() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        db.agent_identities().upsert(&AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ))?;
        let transition =
            execution_admission("message-execution", "attempt-execution", "work-execution");
        let conflicting =
            execution_admission("different-message", "attempt-execution", "work-execution");
        for (message_id, transition) in [
            ("queue-write-1", &transition),
            ("queue-write-2", &transition),
            ("queue-write-conflict", &conflicting),
        ] {
            let now = Utc::now();
            let commit = db.transitions().commit_queue_with_execution_protocol(
                &QueueTransitionCommand {
                    agent_id: "agent-a".into(),
                    operation: QueueOperation::Admit,
                    mutation: QueueMutation::Upsert(QueueEntryRecord {
                        message_id: message_id.into(),
                        agent_id: "agent-a".into(),
                        priority: Priority::Normal,
                        status: QueueEntryStatus::Queued,
                        created_at: now,
                        updated_at: now,
                    }),
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: None,
                    audit_events: Vec::new(),
                    notify_scheduler: false,
                    fault: None,
                    brief_evidence: Vec::new(),
                },
                transition,
            );
            if message_id == "queue-write-conflict" {
                let error = commit.expect_err("the same command identity has a different payload");
                assert!(
                    format!("{error:#}").contains("execution protocol command identity conflict"),
                    "unexpected error: {error:#}"
                );
            } else {
                assert!(commit?.applied);
            }
        }

        let connection = db.connection()?;
        let attempts: i64 = connection.query_row(
            "SELECT COUNT(*) FROM execution_protocol_attempts
             WHERE agent_id = 'agent-a' AND attempt_id = 'attempt-execution'",
            [],
            |row| row.get(0),
        )?;
        let command_results: i64 = connection.query_row(
            "SELECT COUNT(*) FROM execution_protocol_command_results
             WHERE agent_id = 'agent-a'
               AND command_kind = 'admit_execution'
               AND command_identity = 'attempt-execution'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(attempts, 1);
        assert_eq!(command_results, 1);
        Ok(())
    }

    #[test]
    fn startup_recovery_settles_open_execution_attempts() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        db.agent_identities().upsert(&AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ))?;
        let transition =
            execution_admission("message-execution", "attempt-execution", "work-execution");
        let now = Utc::now();
        let commit = db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: "message-execution".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &transition,
        )?;
        assert!(commit.applied);
        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("admission state");
        assert_eq!(
            state.attempts["attempt-execution"].state,
            ExecutionAttemptState::Open
        );

        // Guard the failure mode being fixed: while the restart-interrupted
        // attempt stays open, the domain rejects any later admission for the
        // agent with a non-retryable protocol error.
        let blocked = execution_admission("message-blocked", "attempt-blocked", "work-execution");
        let blocked_command = match &blocked.commands[0] {
            ExecutionProtocolCommand::Admit(command) => command.as_ref().clone(),
            other => panic!("expected admit command, got {other:?}"),
        };
        let rejection =
            crate::domain::execution_protocol::admit_execution(&state, &blocked_command)
                .expect_err("open attempt must block later admissions before recovery");
        assert!(rejection.contains("already owns an open execution attempt"));

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_turns, 0);
        assert_eq!(report.interrupted_execution_attempts, 1);

        assert_eq!(report.recovered_execution_agent_ids, vec!["agent-a"]);

        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("recovered state");
        assert_eq!(
            state.attempts["attempt-execution"].state,
            ExecutionAttemptState::Interrupted
        );
        match &state.work_items["work-execution"].state {
            WorkItemExecutionState::Runnable { recovery_ref, .. } => {
                assert_eq!(recovery_ref.as_deref(), Some("interrupted"));
            }
            other => panic!("recovered work item should be runnable, got {other:?}"),
        }

        // After recovery the same admission passes the domain guard once the
        // scheduling generation fence matches the interrupted hand-off.
        let unblocked = execution_admission("message-blocked", "attempt-blocked", "work-execution");
        let mut unblocked_command = match &unblocked.commands[0] {
            ExecutionProtocolCommand::Admit(command) => command.as_ref().clone(),
            other => panic!("expected admit command, got {other:?}"),
        };
        unblocked_command
            .attempt
            .admitted_fences
            .work_item_generation = Some(2);
        crate::domain::execution_protocol::admit_execution(&state, &unblocked_command)
            .expect("admission must succeed after startup recovery settles the open attempt");

        // Recovery is idempotent: a second run settles nothing new.
        let repeated = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(repeated.interrupted_execution_attempts, 0);
        assert!(repeated.recovered_execution_agent_ids.is_empty());
        let recovery_audits = db
            .audit_events()
            .recent(Some("agent-a"), 10)?
            .iter()
            .filter(|event| event.kind == "startup_interrupted_execution_attempt_recovered")
            .count();
        assert_eq!(recovery_audits, 1);
        Ok(())
    }

    fn poisoned_replay_turn(turn_id: &str, terminal_kind: TurnTerminalKind) -> TurnRecord {
        let now = Utc::now();
        let mut turn = TurnRecord::new("agent-a", turn_id, 2);
        turn.created_at = now;
        turn.current_work_item_id = Some("work-execution".into());
        turn.trigger = Some(crate::types::TurnTriggerSummary {
            message_id: Some("message-execution".into()),
            kind: crate::types::MessageKind::OperatorPrompt,
            origin: crate::types::MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            authority_class: AuthorityClass::OperatorInstruction,
            priority: Priority::Normal,
            trigger_kind: None,
            task_id: None,
        });
        turn.input_message_ids = vec!["message-execution".into()];
        let mut batch = crate::types::LiveInputBatchRecord {
            activation_id: "attempt-execution".into(),
            safe_point: crate::types::LiveInputSafePoint::new("attempt-execution", 1),
            cutoff: now,
            max_items: 8,
            max_bytes: 24 * 1024,
            rendered_bytes: 0,
            result_identities: vec!["result:task-execution:1".into()],
            ordinary_message_ids: Vec::new(),
            items: vec![crate::types::IdleInputBatchItem {
                message_id: "message-execution".into(),
                source_ref: "message:message-execution".into(),
                rendered: String::new(),
            }],
        };
        batch.rendered_bytes = batch.rendered_text().len();
        turn.live_input_batches.push(batch);
        turn.terminal = Some(TurnTerminalSummary {
            kind: terminal_kind,
            reason: Some("fixture_terminal".into()),
            no_brief_reason: None,
            completed_at: now,
            duration_ms: 5,
        });
        turn
    }

    /// Run with HOLON_LIB_TEST_SHARD=b cargo test --lib startup_recovery_history_cost
    /// -- --ignored --nocapture. Counts SQLite work in the actual recovery transaction.
    #[test]
    #[ignore = "synthetic startup recovery baseline"]
    fn startup_recovery_history_cost() -> Result<()> {
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_test_writer()
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        tracing::dispatcher::with_default(&dispatch, || {
            for candidates in [0, 3] {
                for (turns, interrupted) in [(256, 8), (16_384, 8), (16_384, 128)] {
                    let (_dir, db) = runtime_db()?;
                    seed_startup_recovery_history(&db, turns, interrupted, candidates)?;
                    let ticks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                    db.writer
                        .connection_mutex()
                        .lock()
                        .unwrap()
                        .progress_handler(
                            100,
                            Some({
                                let ticks = ticks.clone();
                                move || {
                                    ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    false
                                }
                            }),
                        );
                    let result = db.recover_interrupted_runtime_state_at_startup();
                    db.writer
                        .connection_mutex()
                        .lock()
                        .unwrap()
                        .progress_handler(0, None::<fn() -> bool>);
                    let report = result?;
                    assert_eq!(report.interrupted_attempts_finalized, candidates);
                    assert_eq!(report.queue_entries_changed, candidates);
                    assert_eq!(
                        report.interrupted_execution_attempts,
                        usize::from(candidates > 0)
                    );
                    let vm_steps = ticks.load(std::sync::atomic::Ordering::Relaxed) * 100;
                    // At most two Turn walks per affected Agent, even with
                    // many interrupted attempts. Keep the bound independent of wall time.
                    let step_bound = 32_000 + turns * 80 + (interrupted + candidates) * 1_000;
                    assert!(
                        vm_steps < step_bound,
                        "{vm_steps} steps exceeds {step_bound}"
                    );
                    println!(
                        "startup_recovery_history turns={turns} interrupted={interrupted} \
                         candidates={candidates} vm_steps_rounded_down={vm_steps}"
                    );
                    let repeated = db.recover_interrupted_runtime_state_at_startup()?;
                    assert_eq!(repeated.interrupted_attempts_finalized, 0);
                    assert_eq!(repeated.queue_entries_changed, 0);
                }
            }
            Ok(())
        })
    }

    #[test]
    fn startup_terminal_lookup_uses_trigger_index_and_excludes_interrupted() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        db.transaction(|tx| {
            let now = Utc::now();
            for (agent, id, kind, offset, trigger) in [
                ("agent-a", "t-z", TurnTerminalKind::Aborted, 0, "source"),
                ("agent-a", "t-a", TurnTerminalKind::Completed, 0, "source"),
                (
                    "agent-a",
                    "t-mid",
                    TurnTerminalKind::Interrupted,
                    1,
                    "source",
                ),
                (
                    "agent-b",
                    "t-other-agent",
                    TurnTerminalKind::Aborted,
                    2,
                    "source",
                ),
                (
                    "agent-a",
                    "t-other-trigger",
                    TurnTerminalKind::Aborted,
                    2,
                    "different",
                ),
            ] {
                let mut turn = active_turn(agent, id, 1, Some(trigger), now);
                turn.terminal = Some(TurnTerminalSummary {
                    kind,
                    reason: None,
                    no_brief_reason: None,
                    completed_at: now + chrono::Duration::seconds(offset),
                    duration_ms: 1,
                });
                upsert_turn_record_tx(tx, &turn)?;
            }
            let mut lookups = StartupTerminalLookups::default();
            assert_eq!(
                lookups.lookup(tx, "agent-a", "source")?,
                Some(QueueEntryStatus::Processed)
            );
            assert_eq!(
                lookups.lookup(tx, "agent-b", "source")?,
                Some(QueueEntryStatus::Aborted)
            );
            assert_eq!(lookups.lookup(tx, "agent-a", "missing")?, None);
            let plan = tx.query_row(
                &format!("EXPLAIN QUERY PLAN {}", StartupTerminalLookups::SQL),
                ["agent-a", "source"],
                |row| row.get::<_, String>(3),
            )?;
            assert!(
                plan.contains("idx_turn_records_startup_terminal_source"),
                "{plan}"
            );
            Ok(())
        })
    }

    #[test]
    fn startup_recovery_requires_unique_attachment_before_checking_terminal() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        seed_startup_recovery_history(&db, 0, 0, 3)?;
        db.transaction(|tx| {
            // Even a second Turn with a different source and an Interrupted
            // terminal makes the raw attachment ambiguous.
            let mut duplicate = poisoned_replay_turn("duplicate", TurnTerminalKind::Interrupted);
            duplicate.live_input_batches[0].activation_id = "attempt-00000".into();
            upsert_turn_record_tx(tx, &duplicate)?;

            let payload: String = tx.query_row(
                "SELECT payload_json FROM turn_records WHERE turn_id = 'attached-00001'",
                [],
                |row| row.get(0),
            )?;
            let mut idle: TurnRecord = serde_json::from_str(&payload)?;
            let batch = idle.live_input_batches.remove(0);
            idle.idle_input_batch = Some(crate::types::IdleInputBatchRecord {
                activation_id: Some(batch.activation_id),
                anchor_message_id: batch.items[0].message_id.clone(),
                sender_agent_id: "sender".into(),
                cutoff: batch.cutoff,
                max_items: batch.max_items,
                max_bytes: batch.max_bytes,
                rendered_bytes: batch.rendered_bytes,
                items: batch.items,
            });
            upsert_turn_record_tx(tx, &idle)?;
            Ok(())
        })?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_attempts_finalized, 2);
        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("recovered partition");
        assert_eq!(
            state.attempts["attempt-00000"].state,
            ExecutionAttemptState::Interrupted
        );
        assert_eq!(
            state.attempts["attempt-00001"].state,
            ExecutionAttemptState::Settled
        );
        assert_eq!(
            state.attempts["attempt-00002"].state,
            ExecutionAttemptState::Settled
        );
        assert_eq!(
            db.recover_interrupted_runtime_state_at_startup()?
                .interrupted_attempts_finalized,
            0
        );
        Ok(())
    }

    fn seed_startup_recovery_history(
        db: &RuntimeDb,
        turns: usize,
        interrupted: usize,
        candidates: usize,
    ) -> Result<()> {
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        db.transaction(|tx| {
            let now = Utc::now();
            let mut unrelated = poisoned_replay_turn("unrelated-turn", TurnTerminalKind::Completed);
            unrelated.live_input_batches[0].activation_id = "unrelated-activation".into();
            for index in 0..turns {
                unrelated.turn_id = format!("history-{index}");
                unrelated.turn_index = index as u64 + 1;
                unrelated.trigger.as_mut().unwrap().message_id = Some(format!("older-{index}"));
                upsert_turn_record_tx(tx, &unrelated)?;
            }

            let mut state = ExecutionProtocolState::empty("agent-a");
            for index in 0..(interrupted + candidates) {
                let id = format!("attempt-{index:05}");
                let message = format!("source-{index:05}");
                let mut admission = execution_admission(&message, &id, "work-execution");
                let ExecutionProtocolCommand::Admit(admit) = admission.commands.remove(0) else {
                    unreachable!()
                };
                let mut attempt = admit.attempt;
                let needs_repair = index >= interrupted;
                let is_open = needs_repair && index + 1 == interrupted + candidates;
                let mut turn = poisoned_replay_turn(
                    &format!("attached-{index:05}"),
                    if needs_repair {
                        TurnTerminalKind::Aborted
                    } else {
                        TurnTerminalKind::Interrupted
                    },
                );
                turn.turn_index = (turns + index + 1) as u64;
                turn.trigger.as_mut().unwrap().message_id = Some(message.clone());
                turn.input_message_ids = vec![message.clone()];
                let batch = &mut turn.live_input_batches[0];
                batch.activation_id = id.clone();
                batch.safe_point = crate::types::LiveInputSafePoint::new(&id, 1);
                batch.items[0].message_id = message.clone();
                batch.items[0].source_ref = format!("message:{message}");
                upsert_turn_record_tx(tx, &turn)?;
                if is_open {
                    state.work_items.insert(
                        "work-execution".into(),
                        WorkItemExecutionRecord {
                            source_revision: 1,
                            state: WorkItemExecutionState::Runnable {
                                generation: 1,
                                recovery_ref: None,
                            },
                        },
                    );
                } else {
                    let outcome_id = format!("outcome-{id}");
                    let timestamp = now.to_rfc3339();
                    attempt.state = ExecutionAttemptState::Interrupted;
                    attempt.terminal_at = Some(timestamp.clone());
                    attempt.terminal_outcome_id = Some(outcome_id.clone());
                    state.outcomes.insert(
                        outcome_id.clone(),
                        ExecutionOutcomeRecord {
                            outcome_id,
                            attempt_id: id.clone(),
                            outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Interrupted {
                                reason: "historical interruption".into(),
                            }),
                            created_at: timestamp,
                        },
                    );
                }
                state.attempts.insert(id, attempt);
                if needs_repair {
                    upsert_queue_entry_tx(
                        tx,
                        &QueueEntryRecord {
                            agent_id: "agent-a".into(),
                            message_id: message,
                            priority: Priority::Normal,
                            status: if is_open {
                                QueueEntryStatus::Dequeued
                            } else {
                                QueueEntryStatus::Interrupted
                            },
                            created_at: now,
                            updated_at: now,
                        },
                    )?;
                }
            }
            crate::domain::execution_protocol::assert_invariants(&state)
                .map_err(|error| anyhow!(error))?;
            persist_state_tx(tx, &state)
        })
    }

    fn insert_admitted_replay_settlement(db: &RuntimeDb, now: chrono::DateTime<Utc>) -> Result<()> {
        let record = crate::runtime_db::task_result_settlement::TaskResultSettlementRecord {
            source_projection: None,
            reply_projection: None,
            result_identity: "result:task-execution:1".into(),
            agent_id: "agent-a".into(),
            task_id: "task-execution".into(),
            message_id: "message-execution".into(),
            work_item_id: Some("work-execution".into()),
            rejoin_generation: 1,
            source: crate::domain::execution_protocol::TaskRejoinSource::ParentTurn {
                parent_turn_id: "turn-parent".into(),
            },
            task_status: "completed".into(),
            state:
                crate::runtime_db::task_result_settlement::TaskResultSettlementState::CallerAdmitted,
            activation_id: Some("attempt-execution".into()),
            disposition: None,
            created_at: now,
            updated_at: now,
            admitted_at: Some(now),
            settled_at: None,
            deferred_reason: None,
            deferred_at: None,
            next_recheck_at: Some(now - chrono::Duration::hours(1)),
            recovery_epoch: 0,
            recovery_attempts: 0,
            last_recovery_root_attempt_id: None,
            last_recovery_admitted_at: None,
            recovery_paused_at: None,
            recovery_diagnostic_at: None,
        };
        db.transaction(|tx| {
            let payload = serde_json::to_string(&record)?;
            tx.execute(
                "INSERT INTO task_result_settlements (
                   result_identity, agent_id, task_id, message_id, work_item_id,
                   rejoin_generation, parent_turn_id, state, activation_id, disposition,
                   created_at, updated_at, admitted_at, settled_at,
                   deferred_reason, deferred_at, next_recheck_at, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                rusqlite::params![
                    record.result_identity,
                    record.agent_id,
                    record.task_id,
                    record.message_id,
                    record.work_item_id,
                    record.rejoin_generation,
                    record.source.parent_turn_id().unwrap(),
                    "caller_admitted",
                    record.activation_id,
                    record.disposition.map(crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition::as_str),
                    now.to_rfc3339(),
                    now.to_rfc3339(),
                    now.to_rfc3339(),
                    record.settled_at.map(|at| at.to_rfc3339()),
                    record.deferred_reason,
                    record.deferred_at.map(|at| at.to_rfc3339()),
                    record.next_recheck_at.map(|at| at.to_rfc3339()),
                    payload,
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn startup_finalization_keeps_qualified_execution_source_in_sync() -> Result<()> {
        startup_finalization_input_case(false, true)
    }

    #[test]
    fn startup_interrupt_then_finalize_publishes_only_final_input_facts() -> Result<()> {
        startup_finalization_input_case(true, true)
    }

    #[test]
    fn startup_finalization_does_not_qualify_untracked_history() -> Result<()> {
        startup_finalization_input_case(false, false)
    }

    fn startup_finalization_input_case(initially_open: bool, qualify_attempt: bool) -> Result<()> {
        use crate::runtime::resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key,
        };
        use crate::runtime_db::input_evidence_snapshot::{
            legacy_recovery::ExclusiveStartupInputRecovery, register_committed_input_evidence_tx,
            validate_existing_input_evidence_tx, CanonicalInputEvidence as Fact,
        };
        let (dir, db) = runtime_db()?;
        let scope = InputEvidenceScope {
            agent_id: "agent-a".into(),
            identity_incarnation: 1,
        };
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        db.transaction(|tx| {
            let mut message = MessageEnvelope::new(
                "agent-a",
                crate::types::MessageKind::OperatorPrompt,
                crate::types::MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                crate::types::MessageBody::Text {
                    text: "synthetic startup input".into(),
                },
            );
            message.id = "message-execution".into();
            message.turn_id = Some("turn-execution".into());
            let message = append_message_tx(tx, &message)?.0;
            let mut turn = poisoned_replay_turn("turn-execution", TurnTerminalKind::Aborted);
            turn.current_work_item_id = None;
            turn.owner = Some(crate::types::TurnOwner::Conversation {
                interaction_id: message.id.clone(),
            });
            upsert_turn_record_tx(tx, &turn)?;
            let mut admission =
                execution_admission("message-execution", "attempt-execution", "unused");
            admission.bootstrap = Some(ExecutionProtocolState::empty("agent-a"));
            let ExecutionProtocolCommand::Admit(admit) = &mut admission.commands[0] else {
                unreachable!()
            };
            admit.attempt.binding = ExecutionBinding::Conversation {
                interaction_id: message.id.clone(),
            };
            admit.attempt.turn_id = Some(turn.turn_id.clone());
            admit.attempt.admitted_fences.work_item_generation = None;
            admit.attempt.admitted_fences.work_item_source_revision = None;
            if !initially_open {
                admission.commands.push(ExecutionProtocolCommand::Interrupt(
                    crate::domain::execution_protocol::InterruptExecution {
                        attempt_id: "attempt-execution".into(),
                        outcome_id: "original-interruption".into(),
                        reason: "synthetic interruption".into(),
                        interrupted_at: Utc::now().to_rfc3339(),
                    },
                ));
            }
            let prepared = execution_protocol_repository::validate_execution_commands_tx(
                tx,
                "agent-a",
                admission.bootstrap.as_ref(),
                &admission.commands,
                &[],
                &[],
                &[],
            )?;
            let (_, mut facts) =
                execution_protocol_repository::persist_execution_commands_with_touched_facts_tx(
                    tx, prepared,
                )?;
            if !qualify_attempt {
                facts.clear();
            }
            facts.extend([Fact::Message(message), Fact::Turn(turn)]);
            register_committed_input_evidence_tx(tx, &scope, &facts)?;
            Ok(())
        })?;
        let lease_path = dir.path().join("state/runtime-maintenance.lock");
        let lease = super::super::RuntimeDbLock::try_lock(&lease_path)?;
        let handoff = tokio::sync::Mutex::new(());
        let guard = handoff.try_lock().unwrap();
        let capability = ExclusiveStartupInputRecovery::for_pre_activation_host(
            &db,
            &lease,
            &lease_path,
            &guard,
        )?;
        let scopes = db.startup_input_recovery_scopes(&["agent-a".into()])?;
        let ledger = crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
            crate::config::StateMemoryLimits::default(),
        )?;
        let before = db.connection()?.query_row("SELECT payload_json FROM execution_protocol_attempts WHERE agent_id='agent-a' AND attempt_id='attempt-execution'", [], |row| row.get::<_, String>(0))?;
        let failed = db.recover_interrupted_runtime_state_at_startup_inner(
            Some(TransitionFaultPoint::BeforeCommit),
            Some(&scopes),
            Some((&capability, &ledger, None)),
            None,
        );
        assert!(format!("{:#}", failed.expect_err("fault must roll back"))
            .contains("injected runtime transition fault"));
        assert_eq!(db.connection()?.query_row("SELECT payload_json FROM execution_protocol_attempts WHERE agent_id='agent-a' AND attempt_id='attempt-execution'", [], |row| row.get::<_, String>(0))?, before);
        let result = db.recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes(
            &scopes,
            &capability,
            &ledger,
            None,
        )?;
        assert_eq!(result.report.interrupted_attempts_finalized, 1);
        db.transaction(|tx| {
            if !qualify_attempt {
                assert!(!super::super::input_evidence_snapshot::existing_input_evidence_member_tx(tx, &scope, &Key::new(Family::Attempt, "attempt-execution"))?);
                return Ok(());
            }
            validate_existing_input_evidence_tx(tx, &scope, &Key::new(Family::Attempt, "attempt-execution"))?;
            let state: String = tx.query_row(
                "SELECT lifecycle_state FROM execution_protocol_attempts WHERE agent_id='agent-a' AND identity_incarnation=1 AND attempt_id='attempt-execution'",
                [], |row| row.get(0),
            )?;
            assert_eq!(state, "settled");
            Ok(())
        })?;
        let repeated =
            db.recover_interrupted_runtime_state_at_startup_in_scopes(&scopes, &capability)?;
        assert_eq!(repeated.report.interrupted_attempts_finalized, 0);
        Ok(())
    }

    #[test]
    fn startup_recovery_finalizes_poisoned_interrupted_replay_pair() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        let now = Utc::now();

        // Production drift shape: an open attempt claims a task-result message
        // whose attached turn already aborted without settling the attempt.
        let admission =
            execution_admission("message-execution", "attempt-execution", "work-execution");
        db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: "message-execution".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &admission,
        )?;
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: "message-execution".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Dequeued,
            created_at: now,
            updated_at: now,
        })?;
        db.turn_records().upsert(&poisoned_replay_turn(
            "turn-execution",
            TurnTerminalKind::Aborted,
        ))?;
        insert_admitted_replay_settlement(&db, now)?;

        // One startup both interrupts the open attempt for the aborted source
        // and finalizes the poisoned pair instead of leaving a replay anchor
        // that would hard-fail every later claim (#3607).
        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_execution_attempts, 1);
        assert_eq!(report.interrupted_attempts_finalized, 1);

        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("recovered state");
        assert_eq!(
            state.attempts["attempt-execution"].state,
            ExecutionAttemptState::Settled
        );
        assert_eq!(
            db.queue_entries()
                .latest("message-execution")?
                .unwrap()
                .status,
            QueueEntryStatus::Aborted
        );
        let settled = db
            .task_result_settlements()
            .latest_for_message("message-execution")?
            .expect("settlement record");
        assert_eq!(
            settled.state,
            crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
        );
        assert_eq!(
            settled.disposition,
            Some(
                crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition::InterruptedReplaySourceFinal
            )
        );
        let finalized_audits = db
            .audit_events()
            .recent(Some("agent-a"), 20)?
            .iter()
            .filter(|event| event.kind == "startup_interrupted_attempt_finalized")
            .count();
        assert_eq!(finalized_audits, 1);

        // Idempotent: nothing left to finalize on the next restart.
        let repeated = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(repeated.interrupted_attempts_finalized, 0);
        assert_eq!(
            db.task_result_settlements()
                .latest_for_message("message-execution")?
                .unwrap()
                .disposition,
            Some(
                crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition::InterruptedReplaySourceFinal
            )
        );
        Ok(())
    }

    #[test]
    fn startup_recovery_finalizes_completed_replay_pair_as_processed() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        let now = Utc::now();
        let admission =
            execution_admission("message-execution", "attempt-execution", "work-execution");
        db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: "message-execution".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &admission,
        )?;
        // Legacy poison shape: queue entry stuck Interrupted while the
        // attached turn already completed.
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: "message-execution".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Interrupted,
            created_at: now,
            updated_at: now,
        })?;
        db.turn_records().upsert(&poisoned_replay_turn(
            "turn-execution",
            TurnTerminalKind::Completed,
        ))?;
        insert_admitted_replay_settlement(&db, now)?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_attempts_finalized, 1);
        assert_eq!(
            db.queue_entries()
                .latest("message-execution")?
                .unwrap()
                .status,
            QueueEntryStatus::Processed
        );
        let settled = db
            .task_result_settlements()
            .latest_for_message("message-execution")?
            .expect("settlement record");
        assert_eq!(
            settled.disposition,
            Some(
                crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition::ModelDelivered
            )
        );
        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("recovered state");
        assert_eq!(
            state.attempts["attempt-execution"].state,
            ExecutionAttemptState::Settled
        );
        Ok(())
    }

    #[test]
    fn startup_recovery_interrupts_and_quarantines_retained_claim_without_message() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        db.agent_identities().upsert(&AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ))?;
        // A previous startup interrupted this source, but never consumed it.
        // Its historical terminal marker must not abort the next retained claim.
        db.turn_records().upsert(&active_turn(
            "agent-a",
            "turn-previous-startup",
            1,
            Some("message-execution"),
            Utc::now(),
        ))?;
        assert_eq!(
            db.recover_interrupted_runtime_state_at_startup()?
                .interrupted_turns,
            1
        );
        assert_eq!(
            db.turn_records()
                .by_id(Some("agent-a"), "turn-previous-startup")?
                .expect("historical turn")
                .terminal
                .map(|terminal| terminal.kind),
            Some(TurnTerminalKind::Interrupted)
        );
        let transition = execution_admission(
            "message-execution",
            "activation:message:message-execution",
            "work-execution",
        );
        let now = Utc::now();
        let commit = db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: "message-execution".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &transition,
        )?;
        assert!(commit.applied);
        let claimed = db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Claim,
                mutation: QueueMutation::Consume(QueueEntryRecord {
                    message_id: "message-execution".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Dequeued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &ExecutionProtocolTransition::default(),
        )?;
        assert!(claimed.applied);

        let before = startup_recovery_snapshot(&db)?;
        for fault in [
            TransitionFaultPoint::AfterValidation,
            TransitionFaultPoint::AfterCanonicalWrites,
            TransitionFaultPoint::AfterAuditWrites,
            TransitionFaultPoint::BeforeCommit,
        ] {
            db.recover_interrupted_runtime_state_at_startup_with_fault(Some(fault))
                .unwrap_err();
            assert_eq!(startup_recovery_snapshot(&db)?, before);
        }
        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_execution_attempts, 1);
        assert_eq!(report.recovered_execution_agent_ids, vec!["agent-a"]);
        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("admission state");
        assert_eq!(
            state.attempts["activation:message:message-execution"].state,
            ExecutionAttemptState::Interrupted
        );
        assert_eq!(
            db.queue_entries().latest_all()?[0].status,
            QueueEntryStatus::Quarantined
        );
        let after = startup_recovery_snapshot(&db)?;
        assert_eq!(
            db.recover_interrupted_runtime_state_at_startup()?
                .interrupted_execution_attempts,
            0
        );
        assert_eq!(startup_recovery_snapshot(&db)?, after);
        Ok(())
    }

    #[test]
    fn startup_recovery_settles_open_attempts_for_deleting_identities() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        let mut identity = AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.agent_identities().upsert(&identity)?;
        let transition =
            execution_admission("message-execution", "attempt-execution", "work-execution");
        let now = Utc::now();
        let commit = db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: "message-execution".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &transition,
        )?;
        assert!(commit.applied);

        // Delete flows flip the registry status to Deleting before the
        // runtime unloads; a restart in that window must not skip the
        // still-open attempt, or the id blocks its next incarnation.
        identity.status = crate::types::AgentRegistryStatus::Deleting;
        db.agent_identities().upsert(&identity)?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_execution_attempts, 1);
        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("recovered state");
        assert_eq!(
            state.attempts["attempt-execution"].state,
            ExecutionAttemptState::Interrupted
        );
        Ok(())
    }

    #[test]
    fn startup_recovery_repairs_deleting_identity_dequeued_claim_with_open_attempt() -> Result<()> {
        // A restart inside the deletion window can leave the identity
        // `Deleting` while its activation claim is still `dequeued` and the
        // execution attempt still open. Bootstrap claim reconciliation and
        // recovery-agent selection only cover active identities, so startup
        // recovery itself must settle both the claim and the attempt;
        // otherwise the pair strands together and the open attempt blocks
        // every later admission for the agent's next incarnation.
        let (_dir, db) = runtime_db()?;
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        let mut identity = AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.agent_identities().upsert(&identity)?;
        let transition = execution_admission(
            "message-execution",
            "activation:message:message-execution",
            "work-execution",
        );
        let now = Utc::now();
        let commit = db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: "message-execution".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &transition,
        )?;
        assert!(commit.applied);
        let claimed = db.transitions().commit_queue_with_execution_protocol(
            &QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Claim,
                mutation: QueueMutation::Consume(QueueEntryRecord {
                    message_id: "message-execution".into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Dequeued,
                    created_at: now,
                    updated_at: now,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &ExecutionProtocolTransition::default(),
        )?;
        assert!(claimed.applied);

        // Delete flows flipped the registry status before the runtime
        // unloaded; the restart hit before the claim settled.
        identity.status = crate::types::AgentRegistryStatus::Deleting;
        db.agent_identities().upsert(&identity)?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_execution_attempts, 1);
        let state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("recovered state");
        assert_eq!(
            state.attempts["activation:message:message-execution"].state,
            ExecutionAttemptState::Interrupted
        );
        // The stranded dequeued claim followed the attempt to a terminal
        // status instead of lingering for an identity with no runtime.
        let claim: QueueEntryRecord = serde_json::from_str(&db.connection()?.query_row(
            "SELECT payload_json FROM queue_entries
                 WHERE agent_id = 'agent-a' AND message_id = 'message-execution'",
            [],
            |row| row.get::<_, String>(0),
        )?)?;
        assert_eq!(claim.status, QueueEntryStatus::Interrupted);
        let claim_recovery_audits = db
            .audit_events()
            .recent(Some("agent-a"), 10)?
            .iter()
            .filter(|event| {
                event.kind == "orphaned_queue_claim_recovered"
                    && event.data["reason"] == "identity_inactive_attempt_interrupted_at_startup"
            })
            .count();
        assert_eq!(claim_recovery_audits, 1);

        // Recovery is idempotent: a rerun settles nothing new.
        let repeated = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(repeated.interrupted_execution_attempts, 0);
        Ok(())
    }

    #[test]
    fn startup_recovery_fails_closed_on_unsettleable_open_attempt() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        // Orphaned open attempt row with no execution protocol partition:
        // validation cannot even prepare the interrupt, so recovery must
        // fail closed with agent/attempt context instead of silently
        // continuing with the attempt still blocking later admissions.
        db.connection()?.execute(
            "INSERT INTO execution_protocol_attempts (
               agent_id, attempt_id, lifecycle_state,
               source_identity_json, source_generation, recovery_of_attempt_id,
               terminal_outcome_id, payload_json
             ) VALUES ('agent-orphan', 'attempt-orphan', 'open', '{}', 1, NULL, NULL, '{}')",
            [],
        )?;

        let error = db
            .recover_interrupted_runtime_state_at_startup()
            .expect_err("recovery must fail closed on unsettleable open attempt");
        let message = format!("{error:#}");
        assert!(
            message.contains("agent-orphan") && message.contains("attempt-orphan"),
            "error must carry agent and attempt context: {message}"
        );
        // The failed transaction rolled back: the attempt is still open and
        // nothing was reported as settled.
        let still_open: i64 = db.connection()?.query_row(
            "SELECT COUNT(*) FROM execution_protocol_attempts
             WHERE agent_id = 'agent-orphan' AND lifecycle_state = 'open'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(still_open, 1);
        Ok(())
    }

    #[test]
    fn queue_compare_and_set_rejects_changed_claim_without_side_effects() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let now = Utc::now();
        let expected = QueueEntryRecord {
            message_id: "message-recovery-cas".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Dequeued,
            created_at: now,
            updated_at: now,
        };
        db.queue_entries().upsert(&expected)?;
        let mut refreshed = expected.clone();
        refreshed.updated_at += chrono::Duration::seconds(1);
        db.queue_entries().upsert(&refreshed)?;
        let mut processed = expected.clone();
        processed.status = QueueEntryStatus::Processed;
        processed.updated_at += chrono::Duration::seconds(2);

        let commit = db.transitions().commit_queue(&QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Settle,
            mutation: QueueMutation::CompareAndSet {
                expected,
                record: processed,
            },
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: vec![AuditEvent::legacy(
                "stale_recovery_claim_settled",
                serde_json::json!({}),
            )],
            notify_scheduler: true,
            fault: None,
            brief_evidence: Vec::new(),
        })?;

        assert!(!commit.applied);
        assert_eq!(db.queue_entries().latest_all()?, vec![refreshed]);
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        Ok(())
    }

    #[test]
    fn queue_claim_revalidates_runnable_work_item_inside_transaction() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let work_item = work_item("work-stale-claim");
        db.work_items().insert_new(&work_item)?;
        db.wait_conditions().upsert(&wait_condition(
            "wait-stale-claim",
            &work_item.id,
            "task-1",
        ))?;
        let now = Utc::now();
        let queued = QueueEntryRecord {
            message_id: "message-stale-claim".into(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        };
        db.queue_entries().upsert(&queued)?;
        let mut claimed = queued.clone();
        claimed.status = QueueEntryStatus::Dequeued;
        claimed.updated_at += chrono::Duration::seconds(1);

        let error = db
            .transitions()
            .commit_queue(&QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Claim,
                mutation: QueueMutation::Consume(claimed),
                scheduler_claim_work_item: Some(SchedulerClaimWorkItemExpectation::Runnable(
                    work_item.clone(),
                )),
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: vec![AuditEvent::legacy(
                    "queue_entry_claimed",
                    serde_json::json!({}),
                )],
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            })
            .unwrap_err();

        let conflict = error
            .downcast_ref::<RuntimeStateTransitionConflict>()
            .expect("non-runnable WorkItem claim should return typed conflict");
        assert_eq!(conflict.domain(), "scheduler_claim_work_item");
        assert_eq!(conflict.record_id(), work_item.id);
        assert!(conflict.retryable());
        assert_eq!(db.queue_entries().latest_all()?, vec![queued]);
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        Ok(())
    }

    #[test]
    fn terminal_task_wait_release_is_atomic_and_idempotent() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        let mut initial_work = work_item("work-task");
        initial_work.blocked_by = Some("waiting for task".into());
        db.work_items().insert_new(&initial_work)?;
        let active_wait = wait_condition("wait-task", &initial_work.id, "task-1");
        db.wait_conditions().upsert(&active_wait)?;
        let running = task("task-1", TaskStatus::Running);
        db.tasks().upsert(&running)?;

        let mut terminal = running.clone();
        terminal.status = TaskStatus::Completed;
        terminal.updated_at += chrono::Duration::seconds(1);
        let mut resolved = active_wait.clone();
        resolved.status = WaitConditionStatus::Resolved;
        resolved.updated_at = terminal.updated_at;
        resolved.resolved_at = Some(terminal.updated_at);
        let mut cleared = initial_work.clone();
        cleared.revision = 2;
        cleared.blocked_by = None;
        cleared.updated_at = terminal.updated_at;
        let command = TaskTransitionCommand {
            agent_id: "agent-a".into(),
            expected_owner_incarnation: 1,
            task: terminal.clone(),
            task_result_settlement: None,
            agent_deletion: None,
            queue_entry: None,
            work_items: vec![WorkItemMutation::Update {
                record: cleared.clone(),
                expected_revision: 1,
            }],
            expected_wait_conditions: Vec::new(),
            wait_conditions: vec![resolved],
            agent_state: None,
            message_evidence: Vec::new(),
            audit_events: vec![
                AuditEvent::legacy("task_terminal", serde_json::json!({})),
                AuditEvent::legacy("wait_resolved", serde_json::json!({})),
            ],
            index_changes: vec![
                index_change("task", &terminal.id),
                index_change("work_item", &cleared.id),
            ],
            notify_scheduler: true,
            commit_on_idempotent: false,
            fault: Some(TransitionFaultPoint::AfterCanonicalWrites),
        };
        db.transitions().commit_task(&command).unwrap_err();
        assert_eq!(
            db.tasks().latest(&running.id)?.unwrap().status,
            TaskStatus::Running
        );
        assert_eq!(
            db.work_items().latest(&initial_work.id)?.unwrap(),
            initial_work
        );
        assert_eq!(
            db.wait_conditions().latest_all()?[0].status,
            WaitConditionStatus::Active
        );
        assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
        assert_eq!(
            db.runtime_index_outbox()
                .high_watermark_for_agent("agent-a")?,
            0
        );

        let command = TaskTransitionCommand {
            fault: None,
            ..command
        };
        assert!(db.transitions().commit_task(&command)?.applied);
        assert!(!db.transitions().commit_task(&command)?.applied);
        assert_eq!(
            db.tasks().latest(&terminal.id)?.unwrap().status,
            TaskStatus::Completed
        );
        assert_eq!(db.work_items().latest(&cleared.id)?.unwrap(), cleared);
        assert_eq!(
            db.wait_conditions().latest_all()?[0].status,
            WaitConditionStatus::Resolved
        );
        assert_eq!(db.audit_events().recent(Some("agent-a"), 10)?.len(), 2);
        assert_eq!(
            db.runtime_index_outbox()
                .read_after("agent-a", 0, 10)?
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn terminal_task_wait_release_rolls_back_execution_revision_with_durable_facts() -> Result<()> {
        for fault in [
            TransitionFaultPoint::AfterValidation,
            TransitionFaultPoint::AfterCanonicalWrites,
            TransitionFaultPoint::AfterAuditWrites,
            TransitionFaultPoint::BeforeCommit,
        ] {
            let (_dir, db) = runtime_db()?;
            db.agent_identities().upsert(&active_agent("agent-a"))?;
            let mut initial_work = work_item("work-task");
            initial_work.blocked_by = Some("waiting for task".into());
            db.work_items().insert_new(&initial_work)?;
            let active_wait = wait_condition("wait-task", &initial_work.id, "task-1");
            db.wait_conditions().upsert(&active_wait)?;
            let running = task("task-1", TaskStatus::Running);
            db.tasks().upsert(&running)?;

            let mut execution = ExecutionProtocolState::empty("agent-a");
            execution.work_items.insert(
                initial_work.id.clone(),
                WorkItemExecutionRecord {
                    source_revision: initial_work.revision,
                    state: WorkItemExecutionState::Waiting {
                        generation: initial_work.revision,
                        wait: WaitReference {
                            wait_id: active_wait.id.clone(),
                        },
                    },
                },
            );
            db.transaction(|tx| persist_state_tx(tx, &execution))?;

            let mut terminal = running.clone();
            terminal.status = TaskStatus::Completed;
            terminal.updated_at += chrono::Duration::seconds(1);
            let mut resolved = active_wait.clone();
            resolved.status = WaitConditionStatus::Resolved;
            resolved.updated_at = terminal.updated_at;
            resolved.resolved_at = Some(terminal.updated_at);
            let mut cleared = initial_work.clone();
            cleared.revision += 1;
            cleared.blocked_by = None;
            cleared.updated_at = terminal.updated_at;
            let command = TaskTransitionCommand {
                agent_id: "agent-a".into(),
                expected_owner_incarnation: 1,
                task: terminal,
                task_result_settlement: None,
                agent_deletion: None,
                queue_entry: None,
                work_items: vec![WorkItemMutation::Update {
                    record: cleared,
                    expected_revision: initial_work.revision,
                }],
                expected_wait_conditions: Vec::new(),
                wait_conditions: vec![resolved],
                agent_state: None,
                message_evidence: Vec::new(),
                audit_events: Vec::new(),
                index_changes: Vec::new(),
                notify_scheduler: true,
                commit_on_idempotent: false,
                fault: Some(fault),
            };

            db.transitions()
                .commit_task_with_execution_protocol(
                    &command,
                    &ExecutionProtocolTransition::default(),
                )
                .unwrap_err();

            assert_eq!(
                db.tasks().latest(&running.id)?.unwrap().status,
                TaskStatus::Running
            );
            assert_eq!(
                db.work_items().latest(&initial_work.id)?.unwrap(),
                initial_work
            );
            assert_eq!(
                db.wait_conditions().latest_all()?[0].status,
                WaitConditionStatus::Active
            );
            let persisted = db
                .transitions()
                .load_execution_protocol_state_if_initialized("agent-a")?
                .expect("execution authority");
            assert_eq!(
                persisted.work_items[&initial_work.id].source_revision,
                initial_work.revision
            );
            assert!(matches!(
                persisted.work_items[&initial_work.id].state,
                WorkItemExecutionState::Waiting { .. }
            ));
        }
        Ok(())
    }

    #[test]
    fn startup_recovery_atomically_interrupts_orphaned_claim_turn_and_is_idempotent() -> Result<()>
    {
        let (_dir, db) = runtime_db()?;
        let agent_id = "startup-orphaned-claim";
        let message_id = "message-startup-orphaned-claim";
        let turn_id = "turn-startup-orphaned-claim";
        let created_at = Utc::now() - chrono::Duration::seconds(5);
        db.agent_identities().upsert(&active_agent(agent_id))?;
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: message_id.into(),
            agent_id: agent_id.into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Dequeued,
            created_at,
            updated_at: created_at,
        })?;
        db.turn_records().upsert(&active_turn(
            agent_id,
            turn_id,
            1,
            Some(message_id),
            created_at,
        ))?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.recovered_queue_agent_ids, vec![agent_id]);
        assert_eq!(report.queue_entries_changed, 1);
        assert_eq!(report.interrupted_turns, 1);
        assert_eq!(report.superseded_turns, 0);
        assert_eq!(report.orphaned_claim_turns, 1);
        assert_eq!(report.daemon_restart_turns, 0);

        let queue = db.queue_entries().latest_all()?.pop().unwrap();
        assert_eq!(queue.status, QueueEntryStatus::Interrupted);
        let turn = db.turn_records().by_id(Some(agent_id), turn_id)?.unwrap();
        let terminal = turn.terminal.as_ref().unwrap();
        assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
        assert_eq!(
            terminal.reason.as_deref(),
            Some("startup_recovery/orphaned_queue_claim")
        );
        assert_eq!(
            terminal.no_brief_reason,
            Some(TurnNoBriefReason::Interrupted)
        );
        let connection = db.connection()?;
        let revision = connection.query_row(
            "SELECT summary_revision, detail_revision, result_settled
             FROM conversation_turn_revisions
             WHERE agent_id = ?1 AND turn_id = ?2",
            params![agent_id, turn_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            },
        )?;
        assert!(revision.0 >= 2);
        assert!(revision.1 >= 1);
        assert!(revision.2);
        assert_eq!(
            db.audit_events()
                .recent(Some(agent_id), 20)?
                .into_iter()
                .filter(|event| event.kind == "startup_interrupted_turn_recovered")
                .count(),
            1
        );

        let second = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(second, StartupRuntimeRecoveryReport::default());
        let second_revision = connection.query_row(
            "SELECT summary_revision, detail_revision, result_settled
             FROM conversation_turn_revisions
             WHERE agent_id = ?1 AND turn_id = ?2",
            params![agent_id, turn_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            },
        )?;
        assert_eq!(second_revision, revision);
        assert_eq!(
            db.audit_events()
                .recent(Some(agent_id), 20)?
                .into_iter()
                .filter(|event| event.kind == "startup_interrupted_turn_recovered")
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn startup_recovery_preserves_existing_brief_settlement() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let agent_id = "startup-existing-brief";
        let turn_id = "turn-startup-existing-brief";
        let created_at = Utc::now() - chrono::Duration::seconds(2);
        db.turn_records()
            .upsert(&active_turn(agent_id, turn_id, 1, None, created_at))?;
        let mut brief = BriefRecord::new(
            agent_id,
            BriefKind::Result,
            "persisted before terminal transition",
            None,
            None,
        );
        brief.turn_id = Some(turn_id.into());
        brief.turn_index = Some(1);
        db.evidence().append_brief(&brief)?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_turns, 1);
        let recovered = db.turn_records().by_id(Some(agent_id), turn_id)?.unwrap();
        assert_eq!(recovered.produced_brief_ids, vec![brief.id]);
        let terminal = recovered.terminal.unwrap();
        assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
        assert_eq!(terminal.no_brief_reason, None);
        Ok(())
    }

    #[test]
    fn startup_recovery_quarantines_external_side_effect_before_orphaned_claim() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let agent_id = "startup-external-side-effect";
        let message_id = "message-startup-external-side-effect";
        let turn_id = "turn-startup-external-side-effect";
        let created_at = Utc::now() - chrono::Duration::seconds(5);
        db.agent_identities().upsert(&active_agent(agent_id))?;
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: message_id.into(),
            agent_id: agent_id.into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Dequeued,
            created_at,
            updated_at: created_at,
        })?;
        let mut turn = active_turn(agent_id, turn_id, 1, Some(message_id), created_at);
        turn.external_side_effect_possible = true;
        turn.external_side_effect_tool_call_id = Some("external-tool-call".into());
        db.turn_records().upsert(&turn)?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_turns, 1);
        assert_eq!(report.daemon_restart_turns, 1);
        assert_eq!(report.orphaned_claim_turns, 0);
        assert_eq!(
            db.queue_entries().latest_all()?.pop().unwrap().status,
            QueueEntryStatus::Aborted
        );
        let recovered = db.turn_records().by_id(Some(agent_id), turn_id)?.unwrap();
        assert_eq!(
            recovered.terminal.unwrap().reason.as_deref(),
            Some("startup_recovery/external_side_effect_indeterminate")
        );
        assert_eq!(
            db.audit_events()
                .recent(Some(agent_id), 20)?
                .into_iter()
                .filter(
                    |event| event.kind == "startup_external_side_effect_indeterminate"
                        && event.data["tool_call_id"] == "external-tool-call"
                )
                .count(),
            1
        );

        assert_eq!(
            db.recover_interrupted_runtime_state_at_startup()?,
            StartupRuntimeRecoveryReport::default()
        );
        Ok(())
    }

    #[test]
    fn startup_recovery_ignores_terminal_history_payloads() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let agent_id = "startup-bounded-history";
        let turn = active_turn(
            agent_id,
            "turn-startup-bounded-history",
            2,
            None,
            Utc::now() - chrono::Duration::seconds(2),
        );
        db.turn_records().upsert(&turn)?;
        db.connection()?.execute(
            "INSERT INTO turn_records (
                turn_id, turn_index, agent_id, terminal_kind, created_at, payload_json
             ) VALUES (?1, ?2, ?3, 'completed', ?4, 'not-json')",
            params![
                "turn-corrupt-terminal-history",
                1_i64,
                agent_id,
                crate::runtime_db::repositories::timestamp(
                    turn.created_at - chrono::Duration::seconds(1),
                ),
            ],
        )?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_turns, 1);
        assert_eq!(report.daemon_restart_turns, 1);
        Ok(())
    }

    #[test]
    fn startup_recovery_rolls_back_queue_changes_on_failure() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let agent_id = "startup-rollback";
        let message_id = "message-startup-rollback";
        let created_at = Utc::now() - chrono::Duration::seconds(2);
        db.agent_identities().upsert(&active_agent(agent_id))?;
        let queue = QueueEntryRecord {
            message_id: message_id.into(),
            agent_id: agent_id.into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Dequeued,
            created_at,
            updated_at: created_at,
        };
        db.queue_entries().upsert(&queue)?;
        let turn = active_turn(
            agent_id,
            "turn-startup-rollback",
            1,
            Some(message_id),
            created_at,
        );
        db.turn_records().upsert(&turn)?;

        db.recover_interrupted_runtime_state_at_startup_with_fault(Some(
            TransitionFaultPoint::AfterCanonicalWrites,
        ))
        .unwrap_err();

        assert_eq!(db.queue_entries().latest_all()?, vec![queue]);
        assert_eq!(
            db.turn_records().by_id(Some(agent_id), &turn.turn_id)?,
            Some(turn)
        );
        assert!(db.audit_events().recent(Some(agent_id), 20)?.is_empty());
        Ok(())
    }

    #[test]
    fn startup_recovery_prioritizes_replay_source_and_preserves_terminal_turns() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let agent_id = "startup-replay-source";
        let created_at = Utc::now() - chrono::Duration::seconds(5);
        let source = active_turn(
            agent_id,
            "turn-startup-source",
            1,
            Some("message-startup-source"),
            created_at,
        );
        let mut replacement = active_turn(
            agent_id,
            "turn-startup-replacement",
            2,
            Some("message-startup-source"),
            created_at + chrono::Duration::seconds(1),
        );
        replacement.replay = Some(crate::types::TurnReplayProvenance {
            source_message_id: "message-startup-source".into(),
            source_turn_id: source.turn_id.clone(),
            reason: "interrupted_queue_claim_reentry".into(),
            prior_terminal: None,
        });
        replacement.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: None,
            completed_at: created_at + chrono::Duration::seconds(2),
            duration_ms: 1_000,
        });
        let mut aborted = active_turn(
            agent_id,
            "turn-startup-aborted",
            3,
            None,
            created_at + chrono::Duration::seconds(2),
        );
        aborted.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Aborted,
            reason: Some("operator_abort".into()),
            no_brief_reason: Some(TurnNoBriefReason::Aborted),
            completed_at: created_at + chrono::Duration::seconds(3),
            duration_ms: 1_000,
        });
        db.turn_records().upsert(&source)?;
        db.turn_records().upsert(&replacement)?;
        db.turn_records().upsert(&aborted)?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_turns, 1);
        assert_eq!(report.superseded_turns, 1);
        assert_eq!(report.orphaned_claim_turns, 0);
        assert_eq!(report.daemon_restart_turns, 0);
        let recovered_source = db
            .turn_records()
            .by_id(Some(agent_id), &source.turn_id)?
            .unwrap();
        assert_eq!(
            recovered_source
                .terminal
                .as_ref()
                .and_then(|terminal| terminal.reason.as_deref()),
            Some("startup_recovery/superseded_by_replay")
        );
        assert_eq!(
            db.turn_records()
                .by_id(Some(agent_id), &replacement.turn_id)?,
            Some(replacement)
        );
        assert_eq!(
            db.turn_records().by_id(Some(agent_id), &aborted.turn_id)?,
            Some(aborted)
        );
        Ok(())
    }

    #[test]
    fn startup_recovery_interrupts_unassociated_active_turns() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let agent_id = "startup-daemon-restart";
        let turn = active_turn(
            agent_id,
            "turn-startup-daemon-restart",
            1,
            None,
            Utc::now() - chrono::Duration::seconds(2),
        );
        db.turn_records().upsert(&turn)?;

        let report = db.recover_interrupted_runtime_state_at_startup()?;
        assert_eq!(report.interrupted_turns, 1);
        assert_eq!(report.daemon_restart_turns, 1);
        let recovered = db
            .turn_records()
            .by_id(Some(agent_id), &turn.turn_id)?
            .unwrap();
        assert_eq!(
            recovered
                .terminal
                .as_ref()
                .and_then(|terminal| terminal.reason.as_deref()),
            Some("startup_recovery/daemon_restart")
        );
        Ok(())
    }

    #[test]
    fn compound_input_facts_include_actual_sequences_and_brief_linkage() -> Result<()> {
        for fault in [
            Some(TransitionFaultPoint::AfterCanonicalWrites),
            Some(TransitionFaultPoint::AfterAuditWrites),
            Some(TransitionFaultPoint::BeforeCommit),
        ] {
            let (_dir, db) = runtime_db()?;
            let message = message("message-compound-facts");
            let mut turn = TurnRecord::new("agent-a", "turn-compound-facts", 1);
            turn.created_at = message.created_at;
            turn.input_message_ids = vec![message.id.clone()];
            let transcript = TranscriptEntry::new(
                "agent-a",
                crate::types::TranscriptEntryKind::AssistantRound,
                Some(1),
                Some(message.id.clone()),
                serde_json::json!({"turn_id": turn.turn_id, "text": "result"}),
            );
            let mut brief = BriefRecord::new(
                "agent-a",
                BriefKind::Result,
                "compound result",
                Some(message.id.clone()),
                None,
            );
            brief.turn_id = Some(turn.turn_id.clone());
            turn.produced_brief_ids = vec![brief.id.clone()];
            let mut command = QueueTransitionCommand {
                agent_id: "agent-a".into(),
                operation: QueueOperation::Admit,
                mutation: QueueMutation::Upsert(QueueEntryRecord {
                    message_id: message.id.clone(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: message.created_at,
                    updated_at: message.created_at,
                }),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: vec![message.clone()],
                transcript_entries: vec![transcript.clone()],
                turn_record: Some(turn.clone()),
                audit_events: vec![crate::types::brief_created_event_for(&brief)?],
                notify_scheduler: false,
                fault,
                brief_evidence: vec![brief.clone()],
            };
            db.transitions().commit_queue(&command).unwrap_err();
            assert!(db.messages().by_id(Some("agent-a"), &message.id)?.is_none());
            assert!(db
                .transcript_entries()
                .by_id(Some("agent-a"), &transcript.id)?
                .is_none());
            assert!(db
                .turn_records()
                .by_id(Some("agent-a"), &turn.turn_id)?
                .is_none());
            assert!(db.evidence().brief_by_id("agent-a", &brief.id)?.is_none());
            assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
            command.fault = None;
            let commit = db.transitions().commit_queue(&command)?;
            let stored_message = db.messages().by_id(Some("agent-a"), &message.id)?.unwrap();
            let stored_transcript = db
                .transcript_entries()
                .by_id(Some("agent-a"), &transcript.id)?
                .unwrap();
            let stored_brief = db.evidence().brief_by_id("agent-a", &brief.id)?.unwrap();
            assert_eq!(stored_message.message_seq, Some(1));
            assert_eq!(stored_transcript.transcript_seq, Some(1));
            assert_eq!(commit.effects.messages, vec![stored_message.clone()]);
            assert_eq!(commit.effects.queued_messages, vec![stored_message]);
            assert_eq!(commit.effects.transcript_entries, vec![stored_transcript]);
            assert_eq!(
                commit.effects.turns,
                vec![db
                    .turn_records()
                    .by_id(Some("agent-a"), &turn.turn_id)?
                    .unwrap()]
            );
            assert_eq!(commit.effects.briefs, vec![stored_brief.clone()]);
            assert_eq!(
                stored_brief.created_event_seq,
                Some(commit.effects.audit_events[0].event_seq)
            );
            assert!(message.message_seq.is_none());
            assert!(transcript.transcript_seq.is_none());
            assert!(brief.created_event_seq.is_none());
        }
        Ok(())
    }

    #[test]
    fn committed_turn_fact_is_sql_retained_version_not_older_command() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        let mut stored_turn = TurnRecord::new("agent-a", "turn-retained-fact", 1);
        let terminal = TurnTerminalSummary {
            kind: TurnTerminalKind::Interrupted,
            reason: Some("newer durable result".into()),
            no_brief_reason: Some(TurnNoBriefReason::Interrupted),
            completed_at: stored_turn.created_at + chrono::Duration::seconds(2),
            duration_ms: 2000,
        };
        stored_turn.terminal = Some(terminal.clone());
        db.turn_records().upsert(&stored_turn)?;
        let mut older_turn = stored_turn.clone();
        older_turn.terminal.as_mut().unwrap().completed_at -= chrono::Duration::seconds(1);
        older_turn.terminal.as_mut().unwrap().reason = Some("older command".into());
        let now = Utc::now();
        let commit = db.transitions().commit_queue(&QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: "message-retained-fact".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: Some(older_turn),
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        })?;
        assert!(commit.applied);
        assert_eq!(commit.effects.turns, vec![stored_turn]);
        assert_eq!(commit.effects.turns[0].terminal, Some(terminal));
        Ok(())
    }

    #[test]
    fn protocol_facts_are_read_from_sql_after_persist_and_rollback_with_command() -> Result<()> {
        let (_dir, db) = runtime_db()?;
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("agent-a"))?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        // A real SQL trigger distinguishes readback from returning the prepared
        // reducer value. The timestamp change preserves aggregate invariants.
        db.connection()?.execute_batch(
            "CREATE TRIGGER canonical_protocol_timestamp AFTER INSERT ON execution_protocol_attempts
             BEGIN
               UPDATE execution_protocol_attempts
               SET payload_json = json_set(payload_json, '$.admitted_at', '2026-08-01T00:00:01Z')
               WHERE agent_id = NEW.agent_id AND attempt_id = NEW.attempt_id;
             END;",
        )?;
        let now = Utc::now();
        let mut command = QueueTransitionCommand {
            agent_id: "agent-a".into(),
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: "message-protocol-facts".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: now,
                updated_at: now,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: Some(TransitionFaultPoint::BeforeCommit),
            brief_evidence: Vec::new(),
        };
        let protocol = execution_admission(
            "message-protocol-facts",
            "attempt-protocol-facts",
            "work-protocol-facts",
        );
        db.transitions()
            .commit_queue_with_execution_protocol(&command, &protocol)
            .unwrap_err();
        assert!(db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .is_none());
        assert!(db.queue_entries().latest_all()?.is_empty());
        let count: i64 = db.connection()?.query_row(
            "SELECT COUNT(*) FROM execution_protocol_command_results WHERE agent_id = 'agent-a'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0);
        command.fault = None;
        let commit = db
            .transitions()
            .commit_queue_with_execution_protocol(&command, &protocol)?;
        let stored = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .unwrap();
        assert_eq!(commit.effects.execution_protocol.as_ref(), Some(&stored));
        assert_eq!(
            stored.attempts["attempt-protocol-facts"].admitted_at,
            "2026-08-01T00:00:01Z"
        );
        let ExecutionProtocolCommand::Admit(original) = &protocol.commands[0] else {
            unreachable!()
        };
        assert_eq!(original.attempt.admitted_at, "2026-08-01T00:00:00Z");
        let replay = db
            .transitions()
            .commit_queue_with_execution_protocol(&command, &protocol)?;
        assert!(!replay.applied);
        assert!(replay.effects.execution_protocol.is_none());
        Ok(())
    }
}

#[cfg(holon_lib_test_shard = "e")]
#[cfg(test)]
#[path = "transition_wait_footprint_tests.rs"]
mod wait_footprint_tests;
